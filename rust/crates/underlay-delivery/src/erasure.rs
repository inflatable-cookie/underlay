//! Deleting a person's delivery records, one kind at a time.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#deleting-a-person).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{AssertSqlSafe, PgConnection};
use underlay_db::{ask_before_delete, DeleteGuard, DeleteRefused};
use underlay_email::EmailAddress;
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::consent::newest_first;
use crate::delivery::{begin, canonical_all, Delivery};
use crate::error::{DeliveryError, DeliveryResult};
use crate::events::message_kind;
use crate::keys::{LiveKeys, Lookup};
use crate::locks::{enter, lock_addresses, lock_list_shared, lock_people, Isolation};
use crate::product::MessageChange;
use crate::purposes::StoredPurposes;
use crate::stops::{At, NewStop, MERGED};
use crate::totals::{keep_totals, GoneMessage};
use crate::words::{
    Decision, ErasureKind, MessageStatus, SuppressionReason, SuppressionScope, SuppressionSource,
};

const ERASED: &str = "erased";

/// The class of consent records.
const CONSENT: &str = "delivery.consent";

/// A person, their addresses or both. It cannot be printed.
#[derive(Clone)]
pub struct Subject {
    pub(crate) person: Option<Uuid>,
    pub(crate) addresses: Vec<SubjectAddress>,
}

/// An address, and when it was theirs. It cannot be printed.
///
/// A mailbox can have earlier and later owners. So on its own an address finds no
/// row that names nobody, such as a message to someone with no account. With a
/// time, it finds those written in it.
#[derive(Clone)]
pub struct SubjectAddress {
    address: EmailAddress,
    theirs: Option<(DateTime<Utc>, DateTime<Utc>)>,
}

impl SubjectAddress {
    /// Theirs, but nobody has confirmed since when.
    pub fn new(address: EmailAddress) -> Self {
        Self {
            address,
            theirs: None,
        }
    }

    /// Staff confirmed, with evidence, that this person alone held the address from
    /// `from` until just before `to`. Never for a shared mailbox.
    pub fn theirs(mut self, from: DateTime<Utc>, to: DateTime<Utc>) -> Self {
        self.theirs = Some((from, to));
        self
    }
}

impl From<EmailAddress> for SubjectAddress {
    fn from(address: EmailAddress) -> Self {
        Self::new(address)
    }
}

impl fmt::Debug for SubjectAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SubjectAddress([REDACTED])")
    }
}

/// Every address of a subject under every key, with its time, as arrays for
/// `unnest`. No time is null, which matches nothing.
#[derive(Default)]
pub(crate) struct Given {
    pub(crate) keys: Vec<String>,
    pub(crate) hashes: Vec<Vec<u8>>,
    pub(crate) from: Vec<Option<DateTime<Utc>>>,
    pub(crate) to: Vec<Option<DateTime<Utc>>>,
}

impl Subject {
    /// Someone with an account. Add every address the product knows is theirs.
    pub fn person(person: Uuid) -> Self {
        Self {
            person: Some(person),
            addresses: Vec::new(),
        }
    }

    /// Someone known only by an address.
    pub fn contact(address: impl Into<SubjectAddress>) -> Self {
        Self {
            person: None,
            addresses: vec![address.into()],
        }
    }

    /// Another address that is certainly theirs.
    pub fn with_address(mut self, address: impl Into<SubjectAddress>) -> Self {
        self.addresses.push(address.into());
        self
    }

    fn canonical(&self) -> DeliveryResult<Vec<CanonicalAddress>> {
        canonical_all(self.addresses.iter().map(|given| &given.address))
    }

    pub(crate) fn given(&self, keys: &LiveKeys<'_>) -> DeliveryResult<Given> {
        let mut all = Given::default();
        for SubjectAddress { address, theirs } in &self.addresses {
            let lookup = keys.address_lookup([&CanonicalAddress::new(address)?]);
            let count = lookup.keys.len();
            all.keys.extend(lookup.keys);
            all.hashes.extend(lookup.hashes);
            all.from
                .extend(std::iter::repeat_n(theirs.map(|(from, _)| from), count));
            all.to
                .extend(std::iter::repeat_n(theirs.map(|(_, to)| to), count));
        }
        Ok(all)
    }
}

impl fmt::Debug for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Subject([REDACTED])")
    }
}

/// A kind of record that can be cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EraseKind {
    /// Messages, their attempts, provider events and clicks.
    Messages,
    /// Messages in the app, and their clicks.
    InApp,
    /// Stops. A live one stays as a hash, or we would mail someone who said stop.
    Stops,
    /// What they agreed to and turned off. Every withdrawal became a stop when the
    /// erasure started.
    Consent {
        /// `None` deletes the records now. With a time, they stay until then as
        /// evidence without the person or the address, whose hash stays. Only for a product whose lawyer
        /// says it needs them.
        keep_until: Option<DateTime<Utc>>,
    },
    /// Unsubscribe links. One in an old email still works, by its hash.
    Tokens,
    /// What they were sent that may be sent only so often. "Once ever" ends with it.
    Throttles,
}

impl EraseKind {
    /// The class a hold is on.
    fn class(self) -> &'static str {
        match self {
            Self::Messages => "delivery.messages",
            Self::Stops => "delivery.stops",
            Self::Consent { .. } => CONSENT,
            Self::Tokens => "delivery.tokens",
            Self::InApp => "delivery.in_app",
            Self::Throttles => "delivery.throttles",
        }
    }

    fn stored(self) -> ErasureKind {
        match self {
            Self::Messages => ErasureKind::Messages,
            Self::Stops => ErasureKind::Stops,
            Self::Consent { .. } => ErasureKind::Consent,
            Self::Tokens => ErasureKind::Tokens,
            Self::InApp => ErasureKind::InApp,
            Self::Throttles => ErasureKind::Throttles,
        }
    }
}

/// Proof of one step of an erasure. Save it in the same transaction. It holds
/// row IDs and nothing about the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[must_use = "save the receipt in the same transaction"]
pub struct ErasureReceipt {
    pub erasure_id: Uuid,
    /// The kind cleared, by its stored word. `None` for the start.
    pub kind: Option<&'static str>,
    /// When it was first done.
    pub at: DateTime<Utc>,
    /// It was done before. Then `tables` has only rows that joined since.
    pub repeated: bool,
    pub tables: Vec<TableReceipt>,
}

/// The rows of one table that changed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct TableReceipt {
    pub table: &'static str,
    /// Messages that will not be sent.
    pub cancelled: Vec<Uuid>,
    /// Rows that are now part of the erasure.
    pub marked: Vec<Uuid>,
    pub added: Vec<Uuid>,
    /// Rows kept without anything about the person.
    pub cleared: Vec<Uuid>,
    pub deleted: Vec<Uuid>,
}

impl TableReceipt {
    fn has_rows(&self) -> bool {
        !(self.cleared.is_empty() && self.deleted.is_empty())
    }

    fn of(table: &'static str) -> Self {
        Self {
            table,
            ..Self::default()
        }
    }
}

impl Delivery {
    /// The addresses on this person's own rows. Call before starting an erasure,
    /// and pass on those that are certainly theirs. One may be a typing mistake.
    pub async fn subject_addresses(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
    ) -> DeliveryResult<Vec<EmailAddress>> {
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT address FROM delivery.message WHERE person_id = $1 AND address IS NOT NULL
             UNION
             SELECT a.address FROM delivery.attempt a
             JOIN delivery.message m ON m.id = a.message_id
             WHERE m.person_id = $1 AND a.address IS NOT NULL
             UNION
             SELECT address FROM delivery.suppression
             WHERE person_id = $1 AND address IS NOT NULL
             UNION
             SELECT s.address FROM delivery.suppression s
             JOIN delivery.message m ON m.id = s.message_id
             WHERE m.person_id = $1 AND s.person_id IS NULL AND s.address IS NOT NULL
             UNION
             SELECT address FROM delivery.consent_record
             WHERE person_id = $1 AND address IS NOT NULL
             UNION
             SELECT address FROM delivery.unsubscribe_token
             WHERE person_id = $1 AND address IS NOT NULL
             ORDER BY 1",
        )
        .bind(person)
        .fetch_all(conn)
        .await?;
        let mut seen = BTreeSet::new();
        let mut addresses = Vec::new();
        for address in stored {
            let address = EmailAddress::new(address).map_err(|_| crate::AddressError)?;
            if seen.insert(CanonicalAddress::new(&address)?) {
                addresses.push(address);
            }
        }
        Ok(addresses)
    }

    /// Mark everything of this person's and cancel what is waiting. Nothing kept
    /// about them can send from then on. Must come before [`erase`](Self::erase).
    ///
    /// `id` is a new random ID. The same one again changes nothing, whatever times
    /// it gives: the rows were marked the first time.
    ///
    /// Everything they had turned off becomes a stop, kept as a hash.
    pub async fn start_erasure(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        subject: &Subject,
    ) -> DeliveryResult<ErasureReceipt> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.start_erasure_in(conn, id, subject).await;
        entered.leave(conn, result).await
    }

    /// Clear one kind. Kinds can go in any order, years apart. Refused while a hold
    /// keeps any of it. If the subject has an address, that is anyone's hold on the kind,
    /// because a row that names nobody might be theirs.
    pub async fn erase(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        kind: EraseKind,
    ) -> DeliveryResult<ErasureReceipt> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.erase_in(conn, id, kind).await;
        entered.leave(conn, result).await
    }

    /// [`start_erasure`](Self::start_erasure), then [`erase`](Self::erase) for
    /// every kind. Refused whole while a hold keeps any of it: then call the two yourself.
    /// `keep_consent_until` is normally `None`: see [`EraseKind::Consent`].
    pub async fn forget_person(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        subject: &Subject,
        keep_consent_until: Option<DateTime<Utc>>,
    ) -> DeliveryResult<Vec<ErasureReceipt>> {
        let kinds = [
            EraseKind::Messages,
            EraseKind::Stops,
            EraseKind::Consent {
                keep_until: keep_consent_until,
            },
            EraseKind::Tokens,
            EraseKind::InApp,
            EraseKind::Throttles,
        ];
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = async {
            let by_address = !subject.addresses.is_empty();
            self.ask_first(conn, &kinds, subject.person, by_address)
                .await?;
            let mut receipts = vec![self.start_erasure_in(conn, id, subject).await?];
            for kind in kinds {
                receipts.push(self.erase_in(conn, id, kind).await?);
            }
            Ok(receipts)
        }
        .await;
        entered.leave(conn, result).await
    }

    /// Comes before every other lock. A row found by its address names nobody, so
    /// anyone's hold keeps it.
    async fn ask_first(
        &self,
        conn: &mut PgConnection,
        kinds: &[EraseKind],
        person: Option<Uuid>,
        by_address: bool,
    ) -> DeliveryResult<()> {
        let guard = self.settings.delete_guard.as_deref();
        for kind in kinds {
            ask_before_delete(guard, conn, kind.class(), person).await?;
            if by_address && person.is_some() {
                ask_before_delete(guard, conn, kind.class(), None).await?;
            }
        }
        Ok(())
    }

    async fn start_erasure_in(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        subject: &Subject,
    ) -> DeliveryResult<ErasureReceipt> {
        let addresses = subject.canonical()?;
        let keys = self.live_keys(conn).await?;
        lock_people(conn, subject.person).await?;
        // Their lock keeps the addresses on their consent records as they are.
        let mut every = consent_addresses(conn, subject.person).await?;
        every.extend(addresses.iter().cloned());
        lock_addresses(conn, &every).await?;
        // A list that is being saved must be seen here, or see this.
        lock_list_shared(conn).await?;

        let receipt = |at, repeated, tables| ErasureReceipt {
            erasure_id: id,
            kind: None,
            at,
            repeated,
            tables,
        };
        if let Some(at) = started_before(conn, &keys, id, subject.person, &addresses).await? {
            return Ok(receipt(at, true, Vec::new()));
        }
        let at: Option<DateTime<Utc>> = sqlx::query_scalar(
            "INSERT INTO delivery.erasure (id, person_id, started_at)
             VALUES ($1, $2, clock_timestamp())
             ON CONFLICT (id) DO NOTHING RETURNING started_at",
        )
        .bind(id)
        .bind(subject.person)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(at) = at else {
            // Someone else used this ID while we looked. The person lock was not
            // shared, so it was for another person.
            return match started_before(conn, &keys, id, subject.person, &addresses).await? {
                Some(at) => Ok(receipt(at, true, Vec::new())),
                None => Err(DeliveryError::Busy),
            };
        };
        for address in &addresses {
            let hash = keys.address(address)?;
            sqlx::query(
                "INSERT INTO delivery.erasure_address (erasure_id, address_key_id, address_hash)
                 VALUES ($1, $2, $3)",
            )
            .bind(id)
            .bind(hash.key_id())
            .bind(hash.hash().as_slice())
            .execute(&mut *conn)
            .await?;
        }

        let given = subject.given(&keys)?;
        let tables = self
            .mark_all(conn, &keys, id, subject.person, &addresses, &given)
            .await?;
        Ok(receipt(at, false, tables))
    }

    /// Rows about this person that were written after their erasure started, by code that
    /// did not check, join it now. [`erase`](Self::erase) then clears them, also those of a
    /// kind that it cleared before.
    pub async fn mark_late(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        person: Uuid,
    ) -> DeliveryResult<()> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.mark_late_in(conn, id, person).await;
        entered.leave(conn, result).await
    }

    async fn mark_late_in(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        person: Uuid,
    ) -> DeliveryResult<()> {
        let keys = self.live_keys(conn).await?;
        lock_people(conn, Some(person)).await?;
        let addresses = consent_addresses(conn, Some(person)).await?;
        lock_addresses(conn, &addresses).await?;
        lock_list_shared(conn).await?;
        // Null once its history is over.
        let whose: Option<Uuid> = sqlx::query_scalar(
            "SELECT person_id FROM delivery.erasure WHERE id = $1 FOR NO KEY UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DeliveryError::ErasureNotStarted)?;
        if whose.is_some_and(|whose| whose != person) {
            return Err(DeliveryError::ErasureDiffers);
        }
        self.mark_all(conn, &keys, id, Some(person), &[], &Given::default())
            .await?;
        Ok(())
    }

    /// Mark what is theirs and in no erasure yet. Needs the locks of a start.
    async fn mark_all(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        id: Uuid,
        person: Option<Uuid>,
        addresses: &[CanonicalAddress],
        given: &Given,
    ) -> DeliveryResult<Vec<TableReceipt>> {
        let messages = self.mark_messages(conn, id, person, given).await?;
        let events = mark_events(conn, id, &messages.marked, given).await?;
        let mut stops = mark_stops(conn, id, person, &messages.marked, given).await?;
        let (consent, turned_off) = mark_consent(conn, id, person, given).await?;
        for (address, purpose, since) in turned_off {
            let own = [address];
            for canonical in own.iter().chain(addresses) {
                let stop = NewStop {
                    at: At::Address(canonical),
                    address: None,
                    scope: SuppressionScope::Purpose(purpose.clone()),
                    reason: SuppressionReason::Unsubscribed,
                    source: SuppressionSource::Erasure,
                    person: None,
                    erasure: Some(id),
                    message: None,
                    stopped_at: Some(since),
                };
                let kept = crate::stops::keep(conn, keys, &stop).await?;
                if !kept.repeated {
                    stops.added.push(kept.id);
                }
            }
        }
        let tokens = mark_tokens(conn, id, person, &messages.marked, given).await?;
        let throttles = mark_throttles(conn, id, person, &messages.marked, given).await?;
        Ok(vec![messages, events, stops, consent, tokens, throttles])
    }

    /// Leave the receipt, including the start time that old stops still use.
    pub(crate) async fn compact_erasures(&self) -> DeliveryResult<()> {
        let history_days = i32::try_from(self.settings.history_days).unwrap_or(i32::MAX);
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        let cutoff: Option<DateTime<Utc>> = sqlx::query_scalar(
            "WITH cutoff AS (
                 SELECT (now() AT TIME ZONE 'UTC' - make_interval(days => $1)) AT TIME ZONE 'UTC' AS at
             )
             SELECT at FROM cutoff WHERE EXISTS (
                 SELECT FROM delivery.erasure WHERE subject_cleared_at IS NULL
                   AND started_at < cutoff.at
                   AND EXISTS (SELECT FROM delivery.erasure_kind k WHERE k.erasure_id = erasure.id)
             )",
        )
        .bind(history_days)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(cutoff) = cutoff else { return Ok(()) };
        let guard = self.settings.delete_guard.as_deref();
        if !may_clear(&mut tx, guard, "delivery.erasures").await? {
            return Ok(());
        }
        let keys = self.live_keys(&mut tx).await?;
        // An erasure that is old enough can only join an older contact message.
        // Use the same lookup as the sender, including addresses under another key.
        let waiting: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message WHERE created_at <= $1
                 AND person_id IS NULL AND address IS NOT NULL AND erasure_id IS NULL
                 AND status IN ('listed', 'queued', 'sending')",
        )
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await?;
        let needed: BTreeSet<Uuid> = erased_contacts(&mut tx, &keys, &waiting)
            .await?
            .into_iter()
            .map(|(_, erasure)| erasure)
            .collect();
        let needed: Vec<_> = needed.into_iter().collect();
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT e.id FROM delivery.erasure e
             WHERE e.subject_cleared_at IS NULL AND e.started_at < $1
               AND (SELECT count(*) FROM delivery.erasure_kind k WHERE k.erasure_id = e.id
                    AND k.kind = ANY($2)) = cardinality($2)
               AND (SELECT max(k.cleared_at) FROM delivery.erasure_kind k WHERE k.erasure_id = e.id)
                   < $1
               AND NOT EXISTS (SELECT FROM delivery.message m WHERE m.erasure_id = e.id)
               AND NOT EXISTS (SELECT FROM delivery.provider_event v WHERE v.erasure_id = e.id
                   AND v.received_at >= $1)
               AND e.id <> ALL($3)
             ORDER BY e.started_at, e.id LIMIT 100 FOR UPDATE OF e SKIP LOCKED",
        )
        .bind(cutoff)
        .bind(
            ErasureKind::ALL
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>(),
        )
        .bind(&needed)
        .fetch_all(&mut *tx)
        .await?;
        // A late event may have committed while this batch was taking its locks.
        let cleared: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE delivery.erasure e SET person_id = NULL, subject_cleared_at = clock_timestamp()
             WHERE id = ANY($1)
                 AND NOT EXISTS (SELECT FROM delivery.message m WHERE m.erasure_id = e.id)
                 AND NOT EXISTS (SELECT FROM delivery.provider_event v WHERE v.erasure_id = e.id
                     AND v.received_at >= $2)
             RETURNING id",
        )
        .bind(&ids)
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM delivery.erasure_address WHERE erasure_id = ANY($1)")
            .bind(&cleared)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Clear what joined an erasure late, while a hold or a shut door kept its kind.
    pub(crate) async fn clear_late(&self) -> DeliveryResult<()> {
        for (kind, waiting) in LATE {
            let mut tx = begin(&self.pool).await?;
            let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
            let erasures: Vec<Uuid> = sqlx::query_scalar(waiting).fetch_all(&mut *tx).await?;
            let guard = self.settings.delete_guard.as_deref();
            if erasures.is_empty() || !may_clear(&mut tx, guard, kind.class()).await? {
                continue;
            }
            for id in erasures {
                let _ = clear_kind(&mut tx, id, kind).await?;
            }
            tx.commit().await?;
        }
        Ok(())
    }

    async fn mark_messages(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        person: Option<Uuid>,
        given: &Given,
    ) -> DeliveryResult<TableReceipt> {
        let marked: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message m
             WHERE erasure_id IS NULL AND (person_id = $1 OR (person_id IS NULL AND EXISTS (
                 SELECT FROM unnest($2::text[], $3::bytea[], $4::timestamptz[],
                     $5::timestamptz[]) AS g (key, hash, since, until)
                 WHERE g.key = m.address_key_id AND g.hash = m.address_hash
                     AND m.created_at >= g.since AND m.created_at < g.until)))
             ORDER BY id FOR NO KEY UPDATE",
        )
        .bind(person)
        .bind(&given.keys)
        .bind(&given.hashes)
        .bind(&given.from)
        .bind(&given.to)
        .fetch_all(&mut *conn)
        .await?;
        sqlx::query("UPDATE delivery.message SET erasure_id = $1 WHERE id = ANY($2)")
            .bind(id)
            .bind(&marked)
            .execute(&mut *conn)
            .await?;
        let cancelled: Vec<(Uuid, String, String)> = sqlx::query_as(
            "UPDATE delivery.message
             SET status = $2, reason = $3, status_at = clock_timestamp()
             WHERE id = ANY($1) AND status IN ('listed', 'queued')
             RETURNING id, kind, purpose",
        )
        .bind(&marked)
        .bind(MessageStatus::Cancelled.as_str())
        .bind(ERASED)
        .fetch_all(&mut *conn)
        .await?;
        let mut receipt = TableReceipt {
            marked,
            ..TableReceipt::of("message")
        };
        for (message_id, kind, purpose) in cancelled {
            receipt.cancelled.push(message_id);
            let change = MessageChange {
                message_id,
                purpose,
                kind: message_kind(&kind),
                person_id: None,
                address: None,
                status: Some(MessageStatus::Cancelled),
                status_changed: true,
                event: None,
            };
            self.product.changed(conn, &change).await?;
        }
        receipt.cancelled.sort_unstable();
        Ok(receipt)
    }

    async fn erase_in(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        kind: EraseKind,
    ) -> DeliveryResult<ErasureReceipt> {
        let (person, by_address): (Option<Uuid>, bool) = sqlx::query_as(
            "SELECT person_id, EXISTS (SELECT FROM delivery.erasure_address WHERE erasure_id = $1)
             FROM delivery.erasure WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DeliveryError::ErasureNotStarted)?;
        self.ask_first(conn, &[kind], person, by_address).await?;
        self.live_keys(conn).await?;
        lock_people(conn, person).await?;
        sqlx::query("SELECT FROM delivery.erasure WHERE id = $1 FOR NO KEY UPDATE")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        let word = kind.stored().as_str();
        let first: Option<DateTime<Utc>> = sqlx::query_scalar(
            "INSERT INTO delivery.erasure_kind (erasure_id, kind, cleared_at)
             VALUES ($1, $2, clock_timestamp())
             ON CONFLICT DO NOTHING RETURNING cleared_at",
        )
        .bind(id)
        .bind(word)
        .fetch_optional(&mut *conn)
        .await?;
        // Rows may have joined since the first time.
        let mut tables = clear_kind(conn, id, kind).await?;
        if kind == EraseKind::Messages {
            // A stop or token of a late message may name nobody, so no other call would look
            // for it.
            let guard = self.settings.delete_guard.as_deref();
            let mut again = clear_again(conn, guard, id).await?;
            again.retain(TableReceipt::has_rows);
            tables.extend(again);
        }
        let at = match first {
            Some(at) => at,
            None => {
                tables.retain(TableReceipt::has_rows);
                sqlx::query_scalar(
                    "SELECT cleared_at FROM delivery.erasure_kind
                     WHERE erasure_id = $1 AND kind = $2",
                )
                .bind(id)
                .bind(word)
                .fetch_one(conn)
                .await?
            }
        };
        Ok(ErasureReceipt {
            erasure_id: id,
            kind: Some(word),
            at,
            repeated: first.is_none(),
            tables,
        })
    }
}

/// When this erasure was started, if it was. Refuses a second one for the same
/// person, and the same ID for somebody else.
async fn started_before(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    id: Uuid,
    person: Option<Uuid>,
    addresses: &[CanonicalAddress],
) -> DeliveryResult<Option<DateTime<Utc>>> {
    if let Some(person) = person {
        let first: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM delivery.erasure WHERE person_id = $1 AND id <> $2")
                .bind(person)
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?;
        if let Some(first) = first {
            return Err(DeliveryError::ErasureExists { first });
        }
    }
    let found: Option<(Option<Uuid>, DateTime<Utc>, bool)> = sqlx::query_as(
        "SELECT person_id, started_at, subject_cleared_at IS NOT NULL
         FROM delivery.erasure WHERE id = $1 FOR NO KEY UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((stored_person, started_at, cleared)) = found else {
        return Ok(None);
    };
    if cleared {
        return Ok(Some(started_at));
    }
    let stored: Vec<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT address_key_id, address_hash FROM delivery.erasure_address WHERE erasure_id = $1",
    )
    .bind(id)
    .fetch_all(conn)
    .await?;
    // The key may have changed since, so compare under every key.
    let given: Vec<_> = addresses
        .iter()
        .map(|address| keys.address_lookup([address]))
        .collect();
    let all_stored_given = stored
        .iter()
        .all(|(key, hash)| given.iter().any(|lookup| lookup.holds(key, hash)));
    let all_given_stored = given
        .iter()
        .all(|lookup| stored.iter().any(|(key, hash)| lookup.holds(key, hash)));
    if stored_person == person && all_stored_given && all_given_stored {
        Ok(Some(started_at))
    } else {
        Err(DeliveryError::ErasureDiffers)
    }
}

/// The messages among these that wait to be sent to a contact whose address was given to an
/// erasure since they were saved, each with the latest one. With no time, that erasure
/// marked no row.
///
/// Compared under every key, because either hash may be older than a new one.
pub(crate) async fn erased_contacts(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    ids: &[Uuid],
) -> DeliveryResult<Vec<(Uuid, Uuid)>> {
    let contacts: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, address FROM delivery.message m
         WHERE id = ANY($1) AND status IN ('listed', 'queued', 'sending')
             AND person_id IS NULL AND address IS NOT NULL AND erasure_id IS NULL
             AND EXISTS (SELECT FROM delivery.erasure e WHERE e.started_at >= m.created_at)",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    let (mut entries, mut every) = (Vec::new(), Lookup::default());
    for (id, address) in contacts {
        let address = EmailAddress::new(address).map_err(|_| crate::AddressError)?;
        let lookup = keys.address_lookup([&CanonicalAddress::new(&address)?]);
        entries.extend(lookup.keys.iter().map(|_| id));
        every.keys.extend(lookup.keys);
        every.hashes.extend(lookup.hashes);
    }
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(
        "SELECT DISTINCT ON (m.id) m.id, e.id
         FROM unnest($1::uuid[], $2::text[], $3::bytea[]) AS g (id, key, hash)
         JOIN delivery.message m ON m.id = g.id
         JOIN delivery.erasure_address a ON a.address_key_id = g.key AND a.address_hash = g.hash
         JOIN delivery.erasure e ON e.id = a.erasure_id AND e.started_at >= m.created_at
         ORDER BY m.id, e.started_at DESC, e.id",
    )
    .bind(&entries)
    .bind(&every.keys)
    .bind(&every.hashes)
    .fetch_all(conn)
    .await?)
}

/// The kinds that a message which joins late has rows of, and the erasures that still have
/// some although the kind was cleared.
const LATE: [(EraseKind, &str); 4] = [
    (
        EraseKind::Messages,
        "SELECT id FROM delivery.erasure e
         WHERE EXISTS (SELECT FROM delivery.message m WHERE m.erasure_id = e.id
                 AND m.forgotten_at IS NULL AND m.channel <> 'in_app')
             AND EXISTS (SELECT FROM delivery.erasure_kind k
                 WHERE k.erasure_id = e.id AND k.kind = 'messages')
         ORDER BY id LIMIT 100 FOR SHARE SKIP LOCKED",
    ),
    (
        EraseKind::Stops,
        "SELECT id FROM delivery.erasure e
         WHERE EXISTS (SELECT FROM delivery.suppression s WHERE s.erasure_id = e.id
                 AND num_nonnulls(s.address, s.person_id, s.message_id) > 0)
             AND EXISTS (SELECT FROM delivery.erasure_kind k
                 WHERE k.erasure_id = e.id AND k.kind = 'stops')
         ORDER BY id LIMIT 100 FOR SHARE SKIP LOCKED",
    ),
    (
        EraseKind::Tokens,
        "SELECT id FROM delivery.erasure e
         WHERE EXISTS (SELECT FROM delivery.unsubscribe_token t WHERE t.erasure_id = e.id
                 AND num_nonnulls(t.person_id, t.address) > 0)
             AND EXISTS (SELECT FROM delivery.erasure_kind k
                 WHERE k.erasure_id = e.id AND k.kind = 'tokens')
         ORDER BY id LIMIT 100 FOR SHARE SKIP LOCKED",
    ),
    (
        EraseKind::Throttles,
        "SELECT id FROM delivery.erasure e
         WHERE EXISTS (SELECT FROM delivery.throttle_claim c WHERE c.erasure_id = e.id)
             AND EXISTS (SELECT FROM delivery.erasure_kind k
                 WHERE k.erasure_id = e.id AND k.kind = 'throttles')
         ORDER BY id LIMIT 100 FOR SHARE SKIP LOCKED",
    ),
];

/// May what this class still has of deleted contacts be cleared now? If not, it waits.
async fn may_clear(
    conn: &mut PgConnection,
    guard: Option<&dyn DeleteGuard>,
    class: &'static str,
) -> DeliveryResult<bool> {
    match ask_before_delete(guard, conn, class, None).await {
        Ok(()) => Ok(true),
        Err(DeleteRefused::Held | DeleteRefused::Restoring | DeleteRefused::LogUnread) => Ok(false),
        // This process was set up wrongly. What was asked of it must still end.
        Err(error @ (DeleteRefused::NoGuard | DeleteRefused::UnknownClass)) => {
            tracing::error!(%error, "what is left of deleted contacts cannot be cleared");
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

/// Clear what is marked and not cleared yet. Needs the lock of the erasure.
async fn clear_kind(
    conn: &mut PgConnection,
    id: Uuid,
    kind: EraseKind,
) -> DeliveryResult<Vec<TableReceipt>> {
    Ok(match kind {
        EraseKind::Messages => clear_messages(conn, id).await?,
        EraseKind::Stops => vec![clear_stops(conn, id).await?],
        EraseKind::Consent { keep_until } => vec![clear_consent(conn, id, keep_until).await?],
        EraseKind::Tokens => vec![clear_tokens(conn, id).await?],
        EraseKind::InApp => clear_in_app(conn, id).await?,
        EraseKind::Throttles => vec![clear_throttles(conn, id).await?],
    })
}

/// Let those messages join their erasure, as if its start had matched them, before they end.
/// Nobody is then told the address again. Needs the locks of the rows. Whether any joined.
///
/// They name nobody, so while anyone's hold keeps a kind they join it and are not cleared.
/// Nothing sends them, and [`Delivery::clear_late`] clears them once it may.
pub(crate) async fn join_erased(
    conn: &mut PgConnection,
    guard: Option<&dyn DeleteGuard>,
    keys: &LiveKeys<'_>,
    ids: &[Uuid],
) -> DeliveryResult<bool> {
    let mut joining = BTreeMap::<Uuid, Vec<Uuid>>::new();
    for (message, erasure) in erased_contacts(conn, keys, ids).await? {
        joining.entry(erasure).or_default().push(message);
    }
    for (&id, messages) in &joining {
        // A kind that is being cleared now would miss these rows, and not be seen here. An
        // erasure is locked before its messages, so this may not wait for it.
        let free: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.erasure WHERE id = $1 FOR SHARE SKIP LOCKED",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        if free.is_none() {
            return Err(DeliveryError::Busy);
        }
        sqlx::query("UPDATE delivery.message SET erasure_id = $1 WHERE id = ANY($2)")
            .bind(id)
            .bind(messages)
            .execute(&mut *conn)
            .await?;
        // None of them has caused a stop: an event that adds one ends its message.
        let given = Given::default();
        mark_events(conn, id, messages, &given).await?;
        mark_tokens(conn, id, None, messages, &given).await?;
        mark_throttles(conn, id, None, messages, &given).await?;
        let _ = clear_again(conn, guard, id).await?;
    }
    Ok(!joining.is_empty())
}

/// Clear what a late message brought along, of each kind that was cleared before. A kind that
/// is not cleared yet may be held, and clears it with the rest. Needs the lock of the erasure.
async fn clear_again(
    conn: &mut PgConnection,
    guard: Option<&dyn DeleteGuard>,
    id: Uuid,
) -> DeliveryResult<Vec<TableReceipt>> {
    let cleared: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM delivery.erasure_kind WHERE erasure_id = $1")
            .bind(id)
            .fetch_all(&mut *conn)
            .await?;
    let mut tables = Vec::new();
    for (kind, _) in LATE {
        let before = cleared.iter().any(|word| word == kind.stored().as_str());
        if before && may_clear(conn, guard, kind.class()).await? {
            tables.extend(clear_kind(conn, id, kind).await?);
        }
    }
    Ok(tables)
}

/// Events follow their message. One with no message is found by its hash and time.
async fn mark_events(
    conn: &mut PgConnection,
    id: Uuid,
    messages: &[Uuid],
    given: &Given,
) -> DeliveryResult<TableReceipt> {
    let mut marked: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE delivery.provider_event v SET erasure_id = $1
         WHERE erasure_id IS NULL AND (message_id = ANY($2) OR (message_id IS NULL AND EXISTS (
             SELECT FROM unnest($3::text[], $4::bytea[], $5::timestamptz[],
                 $6::timestamptz[]) AS g (key, hash, since, until)
             WHERE g.key = v.address_key_id AND g.hash = v.address_hash
                 AND v.received_at >= g.since AND v.received_at < g.until)))
         RETURNING id",
    )
    .bind(id)
    .bind(messages)
    .bind(&given.keys)
    .bind(&given.hashes)
    .bind(&given.from)
    .bind(&given.to)
    .fetch_all(conn)
    .await?;
    marked.sort_unstable();
    Ok(TableReceipt {
        marked,
        ..TableReceipt::of("provider_event")
    })
}

/// A stop that one of their messages caused follows it. Any other that names
/// nobody is found by its hash and time.
async fn mark_stops(
    conn: &mut PgConnection,
    id: Uuid,
    person: Option<Uuid>,
    messages: &[Uuid],
    given: &Given,
) -> DeliveryResult<TableReceipt> {
    let marked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM delivery.suppression s
         WHERE erasure_id IS NULL AND (person_id = $1 OR (person_id IS NULL AND (
             message_id = ANY($2) OR EXISTS (
                 SELECT FROM unnest($3::text[], $4::bytea[], $5::timestamptz[],
                     $6::timestamptz[]) AS g (key, hash, since, until)
                 WHERE g.key = s.address_key_id AND g.hash = s.address_hash
                     AND s.created_at >= g.since AND s.created_at < g.until))))
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(person)
    .bind(messages)
    .bind(&given.keys)
    .bind(&given.hashes)
    .bind(&given.from)
    .bind(&given.to)
    .fetch_all(&mut *conn)
    .await?;
    // Their own unsubscribe and one that named nobody now have the same owner,
    // and an owner has one live stop. Keep one, with the later time. One that comes late may
    // repeat what the erasure has.
    sqlx::query(
        "WITH live AS (
             SELECT id,
                 first_value(id) OVER same AS kept,
                 max(stopped_at) OVER (
                     PARTITION BY address_key_id, address_hash, scope) AS latest
             FROM delivery.suppression
             WHERE (id = ANY($1) OR erasure_id = $3)
                 AND released_at IS NULL AND reason = 'unsubscribed'
             WINDOW same AS (PARTITION BY address_key_id, address_hash, scope
                 ORDER BY erasure_id IS NULL, id)
         )
         UPDATE delivery.suppression s
         SET stopped_at = CASE WHEN live.id = live.kept THEN live.latest ELSE s.stopped_at END,
             released_at = CASE WHEN live.id <> live.kept THEN clock_timestamp() END,
             release_reason = CASE WHEN live.id <> live.kept THEN $2 END
         FROM live WHERE s.id = live.id",
    )
    .bind(&marked)
    .bind(MERGED)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE delivery.suppression SET erasure_id = $1 WHERE id = ANY($2)")
        .bind(id)
        .bind(&marked)
        .execute(conn)
        .await?;
    Ok(TableReceipt {
        marked,
        ..TableReceipt::of("suppression")
    })
}

/// The addresses on a person's own consent records.
async fn consent_addresses(
    conn: &mut PgConnection,
    person: Option<Uuid>,
) -> DeliveryResult<Vec<CanonicalAddress>> {
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT address FROM delivery.consent_record
         WHERE person_id = $1 AND address IS NOT NULL",
    )
    .bind(person)
    .fetch_all(conn)
    .await?;
    let addresses = stored.into_iter().map(|address| {
        let address = EmailAddress::new(address).map_err(|_| crate::AddressError)?;
        Ok(CanonicalAddress::new(&address)?)
    });
    addresses.collect()
}

/// Say what the next statements may change in consent records. The trigger refuses
/// anything else. Empty means nothing.
pub(crate) async fn change_consent(
    conn: &mut PgConnection,
    doing: &'static str,
) -> DeliveryResult<()> {
    sqlx::query("SELECT set_config('delivery.consent_change', $1, TRUE)")
        .bind(doing)
        .execute(conn)
        .await?;
    Ok(())
}

/// A purpose that was turned off, the address it was for and when.
type TurnedOff = (CanonicalAddress, String, DateTime<Utc>);

/// Mark their consent records, and list every purpose whose answer was no.
async fn mark_consent(
    conn: &mut PgConnection,
    id: Uuid,
    person: Option<Uuid>,
    given: &Given,
) -> DeliveryResult<(TableReceipt, Vec<TurnedOff>)> {
    type Row = (
        Uuid,
        Option<Uuid>,
        Option<String>,
        Option<String>,
        String,
        DateTime<Utc>,
    );
    // An imported choice was theirs if they made it while the address was theirs,
    // whenever it was imported.
    let rows: Vec<Row> = sqlx::query_as(concat!(
        "SELECT id, person_id, address, purpose, decision, decided_at
         FROM delivery.consent_record c
         WHERE erasure_id IS NULL AND (person_id = $1 OR (person_id IS NULL AND EXISTS (
             SELECT FROM unnest($2::text[], $3::bytea[], $4::timestamptz[],
                 $5::timestamptz[]) AS g (key, hash, since, until)
             WHERE g.key = c.address_key_id AND g.hash = c.address_hash
                 AND c.decided_at >= g.since AND c.decided_at < g.until)))",
        newest_first!()
    ))
    .bind(person)
    .bind(&given.keys)
    .bind(&given.hashes)
    .bind(&given.from)
    .bind(&given.to)
    .fetch_all(&mut *conn)
    .await?;
    let purposes = StoredPurposes::read(conn).await?;
    let mut marked = Vec::with_capacity(rows.len());
    let mut answered = BTreeSet::new();
    let mut turned_off = Vec::new();
    for (row, owner, address, purpose, decision, decided_at) in rows {
        marked.push(row);
        // They lifted a stop on everything, which answers for no purpose.
        let Some(purpose) = purpose else {
            continue;
        };
        let canonical = match address {
            Some(address) => {
                let address = EmailAddress::new(address).map_err(|_| crate::AddressError)?;
                Some(CanonicalAddress::new(&address)?)
            }
            None => None,
        };
        // A person has one answer, and a contact one at each address.
        let whose = owner.is_none().then(|| canonical.clone()).flatten();
        let mut newest = false;
        for name in purposes.chain(&purpose) {
            newest |= answered.insert((owner, whose.clone(), name.to_owned()));
        }
        if newest && decision != Decision::Granted.as_str() {
            turned_off.extend(canonical.map(|canonical| (canonical, purpose, decided_at)));
        }
    }
    marked.sort_unstable();
    change_consent(conn, "erasure").await?;
    sqlx::query("UPDATE delivery.consent_record SET erasure_id = $1 WHERE id = ANY($2)")
        .bind(id)
        .bind(&marked)
        .execute(&mut *conn)
        .await?;
    change_consent(conn, "").await?;
    let receipt = TableReceipt {
        marked,
        ..TableReceipt::of("consent_record")
    };
    Ok((receipt, turned_off))
}

/// A token made for one of their messages follows it. Any other that names nobody is found
/// by its hash and time.
async fn mark_tokens(
    conn: &mut PgConnection,
    id: Uuid,
    person: Option<Uuid>,
    messages: &[Uuid],
    given: &Given,
) -> DeliveryResult<TableReceipt> {
    let mut marked: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE delivery.unsubscribe_token t SET erasure_id = $1
         WHERE erasure_id IS NULL AND (person_id = $2 OR (person_id IS NULL AND (
             message_id = ANY($3) OR EXISTS (
                 SELECT FROM unnest($4::text[], $5::bytea[], $6::timestamptz[],
                     $7::timestamptz[]) AS g (key, hash, since, until)
                 WHERE g.key = t.address_key_id AND g.hash = t.address_hash
                     AND t.created_at >= g.since AND t.created_at < g.until))))
         RETURNING id",
    )
    .bind(id)
    .bind(person)
    .bind(messages)
    .bind(&given.keys)
    .bind(&given.hashes)
    .bind(&given.from)
    .bind(&given.to)
    .fetch_all(conn)
    .await?;
    marked.sort_unstable();
    Ok(TableReceipt {
        marked,
        ..TableReceipt::of("unsubscribe_token")
    })
}

/// A claim made for one of their messages follows it. Any other that names nobody is
/// found by its hash and time.
async fn mark_throttles(
    conn: &mut PgConnection,
    id: Uuid,
    person: Option<Uuid>,
    messages: &[Uuid],
    given: &Given,
) -> DeliveryResult<TableReceipt> {
    let mut marked: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE delivery.throttle_claim c SET erasure_id = $1
         WHERE erasure_id IS NULL AND (person_id = $2 OR (person_id IS NULL AND (
             message_id = ANY($3) OR EXISTS (
                 SELECT FROM unnest($4::text[], $5::bytea[], $6::timestamptz[],
                     $7::timestamptz[]) AS g (key, hash, since, until)
                 WHERE g.key = c.address_key_id AND g.hash = c.address_hash
                     AND c.reserved_at >= g.since AND c.reserved_at < g.until))))
         RETURNING id",
    )
    .bind(id)
    .bind(person)
    .bind(messages)
    .bind(&given.keys)
    .bind(&given.hashes)
    .bind(&given.from)
    .bind(&given.to)
    .fetch_all(conn)
    .await?;
    marked.sort_unstable();
    Ok(TableReceipt {
        marked,
        ..TableReceipt::of("throttle_claim")
    })
}

async fn clear_throttles(conn: &mut PgConnection, id: Uuid) -> DeliveryResult<TableReceipt> {
    let mut deleted: Vec<Uuid> = sqlx::query_scalar(
        "DELETE FROM delivery.throttle_claim WHERE erasure_id = $1 RETURNING id",
    )
    .bind(id)
    .fetch_all(conn)
    .await?;
    deleted.sort_unstable();
    Ok(TableReceipt {
        deleted,
        ..TableReceipt::of("throttle_claim")
    })
}

async fn clear_in_app(conn: &mut PgConnection, id: Uuid) -> DeliveryResult<Vec<TableReceipt>> {
    let messages: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM delivery.message WHERE erasure_id = $1 AND channel = 'in_app'
         ORDER BY id FOR UPDATE",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    let mut clicks: Vec<Uuid> =
        sqlx::query_scalar("DELETE FROM delivery.click WHERE message_id = ANY($1) RETURNING id")
            .bind(&messages)
            .fetch_all(&mut *conn)
            .await?;
    clicks.sort_unstable();
    // Their group keeps a total that names nobody.
    let gone: Vec<GoneMessage> = sqlx::query_as(AssertSqlSafe(format!(
        "DELETE FROM delivery.message WHERE id = ANY($1) RETURNING {}",
        GoneMessage::RETURNING
    )))
    .bind(&messages)
    .fetch_all(&mut *conn)
    .await?;
    keep_totals(conn, &gone).await?;
    let deleted = [("message", messages), ("click", clicks)];
    let deleted = deleted.into_iter().map(|(table, deleted)| TableReceipt {
        deleted,
        ..TableReceipt::of(table)
    });
    Ok(deleted.collect())
}

async fn clear_consent(
    conn: &mut PgConnection,
    id: Uuid,
    keep_until: Option<DateTime<Utc>>,
) -> DeliveryResult<TableReceipt> {
    let mut receipt = TableReceipt::of("consent_record");
    change_consent(conn, "erasure").await?;
    if keep_until.is_some() {
        receipt.cleared = sqlx::query_scalar(
            "UPDATE delivery.consent_record
             SET forgotten_at = clock_timestamp(), keep_until = $2, person_id = NULL,
                 address = NULL, actor = NULL, evidence = NULL, import_key = NULL
             WHERE erasure_id = $1 AND forgotten_at IS NULL RETURNING id",
        )
        .bind(id)
        .bind(keep_until)
        .fetch_all(&mut *conn)
        .await?;
        receipt.cleared.sort_unstable();
    } else {
        receipt.deleted = sqlx::query_scalar(
            "DELETE FROM delivery.consent_record
             WHERE erasure_id = $1 AND forgotten_at IS NULL RETURNING id",
        )
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        receipt.deleted.sort_unstable();
    }
    change_consent(conn, "").await?;
    Ok(receipt)
}

/// The hashes stay, so that a link in an old email still stops mail.
async fn clear_tokens(conn: &mut PgConnection, id: Uuid) -> DeliveryResult<TableReceipt> {
    let mut cleared: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE delivery.unsubscribe_token SET person_id = NULL, address = NULL
         WHERE erasure_id = $1 AND num_nonnulls(person_id, address) > 0 RETURNING id",
    )
    .bind(id)
    .fetch_all(conn)
    .await?;
    cleared.sort_unstable();
    Ok(TableReceipt {
        cleared,
        ..TableReceipt::of("unsubscribe_token")
    })
}

/// Messages, attempts and events are one kind, because a late result or event
/// could put an address back. In-app messages are a kind of their own.
async fn clear_messages(conn: &mut PgConnection, id: Uuid) -> DeliveryResult<Vec<TableReceipt>> {
    let messages: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM delivery.message
         WHERE erasure_id = $1 AND forgotten_at IS NULL AND channel <> 'in_app'
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE delivery.message
         SET forgotten_at = clock_timestamp(), person_id = NULL, address = NULL, inputs = NULL
         WHERE id = ANY($1)",
    )
    .bind(&messages)
    .execute(&mut *conn)
    .await?;
    // Counting a click locks its message, so none can be added after this.
    let mut clicks: Vec<Uuid> =
        sqlx::query_scalar("DELETE FROM delivery.click WHERE message_id = ANY($1) RETURNING id")
            .bind(&messages)
            .fetch_all(&mut *conn)
            .await?;
    clicks.sort_unstable();
    let mut attempts: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE delivery.attempt
         SET address = NULL, address_hash = NULL, address_key_id = NULL, content_hash = NULL,
             content_key_id = NULL, provider_message_id = NULL
         WHERE message_id = ANY($1) RETURNING id",
    )
    .bind(&messages)
    .fetch_all(&mut *conn)
    .await?;
    attempts.sort_unstable();
    let mut events: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE delivery.provider_event
         SET provider_message_id = NULL, address_hash = NULL, address_key_id = NULL
         WHERE erasure_id = $1
             AND num_nonnulls(provider_message_id, address_hash, address_key_id) > 0
         RETURNING id",
    )
    .bind(id)
    .fetch_all(conn)
    .await?;
    events.sort_unstable();
    let cleared = [
        ("message", messages),
        ("attempt", attempts),
        ("provider_event", events),
    ];
    let cleared = cleared.into_iter().map(|(table, cleared)| TableReceipt {
        cleared,
        ..TableReceipt::of(table)
    });
    let deleted = TableReceipt {
        deleted: clicks,
        ..TableReceipt::of("click")
    };
    Ok(cleared.chain([deleted]).collect())
}

/// One that was lifted after its name was cleared stays: an older bounce must not undo that.
async fn clear_stops(conn: &mut PgConnection, id: Uuid) -> DeliveryResult<TableReceipt> {
    let stops: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, released_at IS NOT NULL FROM delivery.suppression
         WHERE erasure_id = $1
             AND (num_nonnulls(address, person_id, message_id) > 0
                 OR released_at < (SELECT cleared_at FROM delivery.erasure_kind
                     WHERE erasure_id = $1 AND kind = 'stops'))
         ORDER BY id FOR UPDATE",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    let (lifted, live): (Vec<_>, Vec<_>) = stops.into_iter().partition(|(_, lifted)| *lifted);
    let ids = |rows: Vec<(Uuid, bool)>| rows.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
    let (deleted, cleared) = (ids(lifted), ids(live));
    sqlx::query("DELETE FROM delivery.suppression WHERE id = ANY($1)")
        .bind(&deleted)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE delivery.suppression
         SET address = NULL, person_id = NULL, message_id = NULL
         WHERE id = ANY($1)",
    )
    .bind(&cleared)
    .execute(conn)
    .await?;
    Ok(TableReceipt {
        cleared,
        deleted,
        ..TableReceipt::of("suppression")
    })
}
