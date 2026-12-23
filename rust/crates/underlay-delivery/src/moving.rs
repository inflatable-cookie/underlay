//! Moving service mail from a product's own outbox without losing or repeating any.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#moving-without-losing-or-repeating).

use std::fmt;
use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_email::MessageKind;
use uuid::Uuid;

use crate::delivery::{begin, exclusive, once_more, Build, Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::events::MAX_LOOKS;
use crate::locks::{enter, Isolation};
use crate::purposes::StoredPurposes;
use crate::queue::{find, NewMessage, Queued, Sent, OLDEST};
use crate::restore::{is_forgotten, is_held, RESTORED};
use crate::send::{set_status, Stored, ERASED, SUPPRESSED};
use crate::stops::{any_cleared, erasure_of, stopped, Erasures};
use crate::words::{ErasureKind, MessageStatus};

const COPIED: &str = "copied:2b";
/// Long enough for anything the previous build had begun to reach its tables.
const BETWEEN_COPIES: Duration = Duration::from_secs(60);

/// A service email in the product's own outbox.
#[derive(Clone)]
pub struct OldSend {
    key: String,
    sent: Sent,
    state: OldState,
    provider: Option<(String, String)>,
}

/// Where the product's own code has got to with a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldState {
    /// Waiting for its first try, or being sent now, with the old lease still good.
    Waiting,
    /// The last try was certainly refused, and another is due.
    Refused,
    /// A try was left open past its lease, or its reason does not prove a refusal.
    Unclear,
    Sent,
    /// Over, and certainly not sent.
    Over,
}

impl OldState {
    const fn status(self) -> MessageStatus {
        match self {
            Self::Waiting => MessageStatus::OldSender,
            Self::Refused => MessageStatus::Takeover,
            Self::Unclear => MessageStatus::Unknown,
            Self::Sent => MessageStatus::Sent,
            Self::Over => MessageStatus::Failed,
        }
    }

    /// Whether the old code would still send it.
    const fn may_send(self) -> bool {
        matches!(self, Self::Waiting | Self::Refused)
    }
}

impl OldSend {
    /// Build `key` exactly as the product will for
    /// [`ServiceMessage`](crate::ServiceMessage).
    pub fn new(
        key: impl Into<String>,
        purpose: impl Into<String>,
        who: Recipient,
        happened_at: DateTime<Utc>,
        state: OldState,
    ) -> Self {
        Self {
            key: key.into(),
            sent: Sent::new(purpose, who, happened_at),
            state,
            provider: None,
        }
    }

    /// When it is no longer worth sending. Without this, 24 hours from now.
    pub fn until(mut self, expires_at: DateTime<Utc>) -> Self {
        self.sent.expires_at = expires_at;
        self
    }

    /// The provider's name, as in its events, and its ID for the message. Without
    /// them a later bounce matches nothing, and stops the address only by hash.
    pub fn accepted_as(
        mut self,
        provider: impl Into<String>,
        message_id: impl Into<String>,
    ) -> Self {
        self.provider = Some((provider.into(), message_id.into()));
        self
    }
}

impl fmt::Debug for OldSend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OldSend")
            .field("purpose", &self.sent.purpose)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// Whether the product's own code may send a message now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "only `Send` allows a send"]
pub enum OldCheck {
    /// Send it, and give the provider this message ID.
    Send(Uuid),
    /// Held after a restore. Keep it for later.
    Wait,
    /// It was sent, stopped, taken over or closed. Close the old row too.
    Close,
}

/// Which rows a call works from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum From {
    /// Read earlier, so another process may have moved on since.
    Copy,
    /// Locked by the old code, in this transaction.
    OldCode,
}

struct Kept {
    message: Queued,
    changed: bool,
}

impl Delivery {
    /// Say where the old code has got to with a message.
    ///
    /// Call it in the transaction that adds the row to the old outbox, and add
    /// nothing if `new` is `false`: the key was used before. Call it again in each
    /// transaction that records a result there, with the row locked. Before locking an
    /// old row call [`lock_recipients`](Self::lock_recipients), because `queue` locks
    /// them in that order.
    ///
    /// # Errors
    ///
    /// `PersonErased` if their messages are already cleared. Add nothing.
    pub async fn record_old_send(
        &self,
        conn: &mut PgConnection,
        old: &OldSend,
    ) -> DeliveryResult<Queued> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.keep_old(conn, old, From::OldCode).await;
        Ok(entered.leave(conn, result).await?.message)
    }

    /// Whether the old code may send this now. Call it in the transaction in which
    /// it claims its row, before every try, and check the old stop table too. It locks
    /// as [`record_old_send`](Self::record_old_send) does.
    ///
    /// # Errors
    ///
    /// Do not send after any error.
    pub async fn check_old_send(
        &self,
        conn: &mut PgConnection,
        old: &OldSend,
    ) -> DeliveryResult<OldCheck> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.check_old_in(conn, old).await;
        entered.leave(conn, result).await
    }

    async fn check_old_in(
        &self,
        conn: &mut PgConnection,
        old: &OldSend,
    ) -> DeliveryResult<OldCheck> {
        let Some(address) = &old.sent.who.address else {
            return Err(DeliveryError::NoAddress);
        };
        let canonical = crate::CanonicalAddress::new(address)?;
        let kind = MessageKind::Service;
        let waiting = OldSend {
            state: OldState::Waiting,
            ..old.clone()
        };
        let kept = match self.keep_old(conn, &waiting, From::OldCode).await {
            Err(DeliveryError::PersonErased) => return Ok(OldCheck::Close),
            kept => kept?,
        };
        let Some(message) = Stored::read(conn, kept.message.id).await? else {
            return Ok(OldCheck::Close);
        };
        if !["old_sender", "takeover"].contains(&message.status.as_str()) {
            return Ok(OldCheck::Close);
        }
        if is_held(conn, kind, self.settings.restore).await? {
            return Ok(OldCheck::Wait);
        }
        let keys = self.live_keys(conn).await?;
        let purposes = StoredPurposes::read(conn).await?;
        let chain = purposes.chain(&old.sent.purpose);
        let ended = if message.erasure_id.is_some() {
            Some((MessageStatus::Cancelled, Some(ERASED)))
        } else if message.left <= 0.0 {
            Some((MessageStatus::Expired, None))
        } else if stopped(conn, &keys, &canonical, kind, &chain).await? {
            Some((MessageStatus::Skipped, Some(SUPPRESSED)))
        } else {
            None
        };
        if let Some((status, reason)) = ended {
            self.end(conn, &message, status, reason).await?;
            return Ok(OldCheck::Close);
        }
        set_status(conn, message.id, MessageStatus::OldSender, None).await?;
        Ok(OldCheck::Send(message.id))
    }

    async fn keep_old(
        &self,
        conn: &mut PgConnection,
        old: &OldSend,
        from: From,
    ) -> DeliveryResult<Kept> {
        let sent = &old.sent;
        let (keys, canonical) = self.lock_sent(conn, sent).await?;
        let erasure = match sent.who.person {
            Some(person) => erasure_of(conn, person).await?,
            None => None,
        };
        // One that names nobody may have been in an erasure made since.
        let mut erasures: Vec<_> = erasure.into_iter().collect();
        if let (None, Some(address)) = (sent.who.person, &canonical) {
            let given = Erasures::given(conn, &keys.address_lookup([address])).await?;
            erasures = given.since(sent.happened_at);
        }
        if any_cleared(conn, &erasures, ErasureKind::Messages).await? {
            return Err(DeliveryError::PersonErased);
        }

        for _ in 0..MAX_LOOKS {
            let kept = match find(conn, &keys, &old.key).await? {
                Some(known) => {
                    // The key of a message queued here is in the old outbox too, as sent.
                    // A copy that believed it would lose the message.
                    let status = match from {
                        From::Copy if known.ours => None,
                        _ => moved(&known.status, old.state, from),
                    };
                    if let Some(status) = status {
                        set_status(conn, known.id, status, None).await?;
                    }
                    Kept {
                        message: Queued {
                            id: known.id,
                            new: false,
                        },
                        changed: status.is_some(),
                    }
                }
                None => {
                    let (status, reason) = self.first_status(conn, old, erasure).await?;
                    let new = NewMessage {
                        key: Some(&old.key),
                        sent,
                        canonical: canonical.as_ref(),
                        template: None,
                        status,
                        reason,
                        erasure,
                    };
                    let Some(id) = new.insert(conn, &keys).await? else {
                        continue;
                    };
                    Kept {
                        message: Queued { id, new: true },
                        changed: true,
                    }
                }
            };
            if let (true, Some((provider, theirs))) = (kept.changed, &old.provider) {
                self.name_old(
                    conn,
                    kept.message.id,
                    provider,
                    theirs,
                    canonical.as_ref(),
                    &keys,
                )
                .await?;
            }
            return Ok(kept);
        }
        Err(DeliveryError::Busy)
    }

    /// The status of an old message that is new here.
    async fn first_status(
        &self,
        conn: &mut PgConnection,
        old: &OldSend,
        erasure: Option<Uuid>,
    ) -> DeliveryResult<(MessageStatus, Option<&'static str>)> {
        let sent = &old.sent;
        let kind = MessageKind::Service;
        if !old.state.may_send() {
            return Ok((old.state.status(), None));
        }
        if erasure.is_some() {
            return Ok((MessageStatus::Cancelled, Some(ERASED)));
        }
        // The backup may be older than its send.
        if is_forgotten(conn, kind, self.settings.restore, sent.happened_at).await? {
            return Ok((MessageStatus::Unknown, Some(RESTORED)));
        }
        if sent.expires_at <= Utc::now() || sent.happened_at < Utc::now() - OLDEST {
            return Ok((MessageStatus::Expired, None));
        }
        Ok((old.state.status(), None))
    }

    /// Record the provider's own ID, so that its events find the message.
    async fn name_old(
        &self,
        conn: &mut PgConnection,
        message: Uuid,
        provider: &str,
        theirs: &str,
        address: Option<&crate::CanonicalAddress>,
        keys: &crate::keys::LiveKeys<'_>,
    ) -> DeliveryResult<()> {
        let hash = address.map(|address| keys.address(address)).transpose()?;
        sqlx::query(
            "INSERT INTO delivery.attempt
                 (id, message_id, number, provider, stream, address, address_hash, address_key_id,
                  started_at, lease_until, finished_at, outcome, provider_message_id)
             SELECT $1, m.id, coalesce((SELECT max(number) FROM delivery.attempt
                         WHERE message_id = m.id), 0) + 1,
                 $3, 'old', m.address, $4, $5, now(), now(), now(), 'accepted', $6
             FROM delivery.message m WHERE m.id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(message)
        .bind(provider)
        .bind(hash.as_ref().map(|hash| hash.hash().as_slice()))
        .bind(hash.as_ref().map(|hash| hash.key_id()))
        .bind(theirs)
        .execute(&mut *conn)
        .await?;
        // The old code already told staff of anything the provider held back.
        self.apply_waiting(conn, provider, theirs, message).await?;
        Ok(())
    }

    /// Copy rows of the old outbox here. Not in a transaction. Returns how many
    /// were new or had moved on.
    ///
    /// Copy everything from the last 30 days, finished rows too, or a repeated event
    /// could send one again. Safe to repeat, and while both builds run.
    pub async fn copy_old_sends(&self, old: &[OldSend]) -> DeliveryResult<u64> {
        let mut changed = 0;
        for old in old {
            changed += u64::from(once_more!(self.copy_old_send(old))?);
        }
        if changed > 0 {
            self.not_copied().await?;
        }
        Ok(changed)
    }

    async fn copy_old_send(&self, old: &OldSend) -> DeliveryResult<bool> {
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        match self.keep_old(&mut tx, old, From::Copy).await {
            Ok(kept) => {
                tx.commit().await?;
                Ok(kept.changed)
            }
            // The erasure cleared it here, and clears it there.
            Err(DeliveryError::PersonErased) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Something was uncopied, so Switch may not start until the final copy.
    pub(crate) async fn not_copied(&self) -> DeliveryResult<()> {
        if self.settings.build == Build::Ready {
            sqlx::query("DELETE FROM delivery.marker WHERE name = $1")
                .bind(COPIED)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// Make the final copy, and let the build that switches start.
    ///
    /// Run it from Ready, once someone has made sure that no process of the previous
    /// build is left. `copy` copies every old stop and send with
    /// [`copy_stops`](Self::copy_stops) and
    /// [`copy_old_sends`](Self::copy_old_sends), and returns how many were not here
    /// yet ([`CopiedStops::changed`](crate::CopiedStops::changed)). It is called
    /// twice, a minute apart. A product with no old outbox returns 0.
    ///
    /// # Errors
    ///
    /// `CopyNotFinished` if the second copy still found something. Whatever writes
    /// there must stop first.
    pub async fn finish_copy<F, C>(&self, copy: F) -> DeliveryResult<()>
    where
        F: FnMut() -> C,
        C: Future<Output = DeliveryResult<u64>>,
    {
        self.finish_copy_after(BETWEEN_COPIES, copy).await
    }

    pub(crate) async fn finish_copy_after<F, C>(
        &self,
        wait: Duration,
        mut copy: F,
    ) -> DeliveryResult<()>
    where
        F: FnMut() -> C,
        C: Future<Output = DeliveryResult<u64>>,
    {
        copy().await?;
        tokio::time::sleep(wait).await;
        let found = copy().await?;
        if found > 0 {
            return Err(DeliveryError::CopyNotFinished { found });
        }
        sqlx::query(
            "INSERT INTO delivery.marker (name, value, set_at) VALUES ($1, '', clock_timestamp())
             ON CONFLICT (name) DO UPDATE SET set_at = excluded.set_at",
        )
        .bind(COPIED)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Check that the build before Ready may be put back, and close the way forward
    /// to Switch until the next [`finish_copy`](Self::finish_copy).
    ///
    /// Copy the stops back first, and stop every other process. Then deploy the
    /// previous build at once: a stop that comes in between can be missed.
    ///
    /// # Errors
    ///
    /// `NoWayBack` says what is in the way. Messages finish and stops can be copied,
    /// but a stop kept only as a hash is for good: the previous build would mail
    /// someone who said stop, or whose address does not work.
    pub async fn prepare_way_back(&self) -> DeliveryResult<()> {
        let mut tx = exclusive(&self.pool).await?;
        let unfinished: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM delivery.message WHERE status IN ('queued', 'sending')",
        )
        .fetch_one(&mut *tx)
        .await?;
        let (stops_to_copy, stops_only_here): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE address IS NOT NULL AND erasure_id IS NULL),
                    count(*) FILTER (WHERE address IS NULL OR erasure_id IS NOT NULL)
             FROM delivery.suppression WHERE released_at IS NULL AND import_key IS NULL",
        )
        .fetch_one(&mut *tx)
        .await?;
        if unfinished + stops_to_copy + stops_only_here > 0 {
            return Err(DeliveryError::NoWayBack {
                unfinished,
                stops_to_copy,
                stops_only_here,
            });
        }
        sqlx::query("DELETE FROM delivery.marker WHERE name = $1")
            .bind(COPIED)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(crate) async fn is_copied(conn: &mut PgConnection) -> DeliveryResult<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM delivery.marker WHERE name = $1)")
            .bind(COPIED)
            .fetch_one(conn)
            .await?,
    )
}

/// Where the old code's news moves a message that is here already. `None` leaves
/// it.
fn moved(status: &str, state: OldState, from: From) -> Option<MessageStatus> {
    use MessageStatus as S;
    let here = S::parse(status)?;
    let moves = match state {
        OldState::Waiting => false,
        // Only the old code knows that it has not begun another try since.
        OldState::Refused => here == S::OldSender && from == From::OldCode,
        // `queued` here means the old code sent one that was taken from it. That
        // cannot be undone, so at least do not send it again.
        OldState::Unclear => matches!(here, S::OldSender | S::Takeover | S::Queued),
        OldState::Sent => matches!(here, S::OldSender | S::Takeover | S::Queued | S::Unknown),
        OldState::Over => matches!(here, S::OldSender | S::Takeover),
    };
    moves.then(|| state.status())
}
