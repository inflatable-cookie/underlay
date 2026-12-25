//! One attempt: the check, the call and the result.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#check).

use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgConnection};
use underlay_db::DeleteGuard;
use underlay_email::{
    DeliveryOutcome, EmailAddress, EmailContent, MessageKind, MessageLookup, OutcomeReason,
    OutgoingEmail, UnsubscribeUrl, PROVIDER_CALL_TIME,
};
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::clicks::MessageLinks;
use crate::delivery::{begin, canonical_all, once_more, Delivery};
use crate::erasure::join_erased;
use crate::error::{DeliveryError, DeliveryResult};
use crate::events::{message_kind, MAX_LOOKS};
use crate::groups::GROUP_CANCELLED;
use crate::jobs::enqueue;
use crate::keys::LiveKeys;
use crate::limits::{settle_claims, take, Claimant};
use crate::links::Named;
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::product::{DeliveryAlert, MessageChange, MessageRef, Template};
use crate::purposes::StoredPurposes;
use crate::restore::is_held;
use crate::words::{Channel, MessageStatus};

/// The most attempts for one message. `not_ready` uses none.
const MAX_ATTEMPTS: i64 = 4;
/// How long to wait after each, unless the provider says.
const WAITS: [Duration; 3] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
];
/// How often one message tests a paused stream. Just under a minute, so that each
/// run of the sweep finds it due.
const TEST_EVERY: Duration = Duration::from_secs(55);
/// How long to wait before writing a result again.
const WRITE_AGAIN: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(3),
];

pub(crate) const ERASED: &str = "erased";
const QUIET_HOURS: &str = "quiet_hours";
const THROTTLED: &str = "throttled";

/// A message as stored.
#[derive(FromRow)]
pub(crate) struct Stored {
    pub(crate) id: Uuid,
    in_app: bool,
    kind: String,
    purpose: String,
    is_code: bool,
    template_key: Option<String>,
    template_version: Option<String>,
    inputs: Option<serde_json::Value>,
    person_id: Option<Uuid>,
    address: Option<String>,
    pub(crate) status: String,
    pub(crate) erasure_id: Option<Uuid>,
    group_id: Option<Uuid>,
    group_cancelled: bool,
    created_at: DateTime<Utc>,
    forgotten: bool,
    /// The database's clock when this was read.
    now: DateTime<Utc>,
    /// Seconds until it expires.
    pub(crate) left: f64,
    /// Whether `not_before` is still ahead.
    not_yet: bool,
}

impl Stored {
    pub(crate) async fn read(
        conn: &mut PgConnection,
        id: Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(
            "SELECT id, channel = 'in_app' AS in_app, kind, purpose, is_code, template_key, template_version, inputs, person_id,
                    address, status, erasure_id, group_id, created_at,
                    EXISTS (SELECT FROM delivery.message_group g
                        WHERE g.id = group_id AND g.cancelled_at IS NOT NULL) AS group_cancelled,
                    forgotten_at IS NOT NULL AS forgotten,
                    clock_timestamp() AS now,
                    extract(epoch FROM expires_at - clock_timestamp())::float8 AS left,
                    coalesce(not_before > clock_timestamp(), FALSE) AS not_yet
             FROM delivery.message WHERE id = $1 AND channel IN ('email', 'in_app')",
        )
        .bind(id)
        .fetch_optional(conn)
        .await
    }

    /// Lock the row, then read it. `None` if it is no longer for the same person
    /// and address, whose locks the caller holds.
    async fn lock(&self, conn: &mut PgConnection) -> DeliveryResult<Option<Self>> {
        sqlx::query("SELECT FROM delivery.message WHERE id = $1 FOR NO KEY UPDATE")
            .bind(self.id)
            .execute(&mut *conn)
            .await?;
        let now = Self::read(conn, self.id).await?;
        Ok(now.filter(|now| now.person_id == self.person_id && now.address == self.address))
    }

    /// Read it again as part of an erasure, if a contact asked to be deleted since it was
    /// saved. An address given with no time marks no row, so each step looks. Needs the
    /// locks of the row and the address.
    async fn unless_erased(
        self,
        conn: &mut PgConnection,
        guard: Option<&dyn DeleteGuard>,
        keys: &LiveKeys<'_>,
    ) -> DeliveryResult<Self> {
        if self.person_id.is_some() || !join_erased(conn, guard, keys, &[self.id]).await? {
            return Ok(self);
        }
        Ok(Self::read(conn, self.id).await?.unwrap_or(self))
    }

    /// Lock the row if nobody else has it.
    async fn is_free(&self, conn: &mut PgConnection) -> DeliveryResult<bool> {
        let own: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message WHERE id = $1 FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(self.id)
        .fetch_optional(conn)
        .await?;
        Ok(own.is_some())
    }

    /// Whether an attempt may start.
    fn is_waiting(&self) -> bool {
        let waiting = if self.is_code {
            MessageStatus::Sending
        } else {
            MessageStatus::Queued
        };
        self.status == waiting.as_str()
    }

    fn channel(&self) -> Channel {
        if self.in_app {
            Channel::InApp
        } else {
            Channel::Email
        }
    }

    /// Who its throttle counts for. `fixed` is its own address.
    pub(crate) fn claimant<'a>(&self, fixed: &'a [CanonicalAddress]) -> Option<Claimant<'a>> {
        let contact = fixed.first().map(Claimant::Contact);
        self.person_id.map(Claimant::Person).or(contact)
    }

    pub(crate) fn fixed(&self) -> DeliveryResult<Option<EmailAddress>> {
        let address = self.address.as_ref().map(EmailAddress::new);
        Ok(address.transpose().map_err(|_| crate::AddressError)?)
    }

    pub(crate) fn message_ref(&self) -> DeliveryResult<MessageRef> {
        let template = self.template_key.clone().zip(self.template_version.clone());
        Ok(MessageRef {
            id: self.id,
            purpose: self.purpose.clone(),
            channel: self.channel(),
            person_id: self.person_id,
            address: self.fixed()?,
            template: template.map(|(key, version)| Template {
                key,
                version,
                inputs: self.inputs.clone().unwrap_or_default(),
            }),
        })
    }
}

/// An attempt that is written down, and must now be made or closed.
struct Attempt {
    id: Uuid,
    email: OutgoingEmail,
    since: Clock,
    /// Seconds from `since` until the message expires.
    expires_in: f64,
}

/// `Instant` stops while the machine sleeps, and the wall clock can be set back.
/// The longer of the two misses neither.
struct Clock(Instant, SystemTime);

impl Clock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed().max(self.1.elapsed().unwrap_or_default())
    }
}

/// How an attempt ended.
pub(crate) struct Answer {
    pub(crate) outcome: DeliveryOutcome,
    /// `false` if the provider was never asked, or nobody heard its answer.
    pub(crate) heard: bool,
}

/// What follows an attempt that was certainly not accepted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    /// Try again if the rules allow it.
    Retry,
    /// End here. For the last try of a code.
    Fail,
}

enum Looked<T> {
    Done(T),
    /// The message changed hands before we had its locks.
    Again,
}

/// Look, lock and look again until nothing moved in between.
macro_rules! until_steady {
    ($call:expr) => {{
        for _ in 0..MAX_LOOKS {
            if let Looked::Done(done) = once_more!($call)? {
                return Ok(done);
            }
        }
        Err(DeliveryError::Busy)
    }};
}

impl Delivery {
    /// Send a queued message, if it still waits and every check passes. `None` if no
    /// attempt was made, as for one that is only shown in the app.
    pub(crate) async fn send_queued(&self, id: Uuid) -> DeliveryResult<Option<DeliveryOutcome>> {
        if self.settings.shutdown.is_signaled() {
            return Ok(None);
        }
        let mut conn = self.pool.acquire().await?;
        let message = Stored::read(&mut conn, id).await?;
        drop(conn);
        let Some(message) = message.filter(|message| message.is_waiting() && !message.is_code)
        else {
            return Ok(None);
        };
        let (stored, message) = (&message, message.message_ref()?);
        if !message
            .template
            .as_ref()
            .is_some_and(|template| self.product.has_template(template))
        {
            return Ok(None);
        }
        if stored.in_app {
            self.begin_attempt(id, None).await?;
            return Ok(None);
        }
        let links = MessageLinks {
            message: id,
            queued_at: stored.created_at,
            unsubscribe: self.unsubscribe_url(stored)?,
            clicks: self.settings.clicks.as_ref(),
        };
        let content = self.product.render(&message, &links).await?;
        self.attempt(id, &content, Next::Retry).await
    }

    /// `None` for service mail, which carries no such link.
    fn unsubscribe_url(&self, message: &Stored) -> DeliveryResult<Option<UnsubscribeUrl>> {
        if message_kind(&message.kind) == MessageKind::Service {
            return Ok(None);
        }
        let settings = self.settings.unsubscribe.as_ref();
        let settings = settings.ok_or(DeliveryError::NoUnsubscribeSettings)?;
        settings.of_message(message.id).map(Some)
    }

    /// Check, call and record, once. `None` if a check said no.
    ///
    /// # Errors
    ///
    /// Nothing was sent.
    pub(crate) async fn attempt(
        &self,
        id: Uuid,
        content: &EmailContent,
        next: Next,
    ) -> DeliveryResult<Option<DeliveryOutcome>> {
        let Some(attempt) = self.begin_attempt(id, Some(content)).await? else {
            return Ok(None);
        };
        let answer = self.call(&attempt).await;
        for wait in WRITE_AGAIN {
            match self.finish_attempt(attempt.id, &answer, next).await {
                Ok(()) => return Ok(Some(answer.outcome)),
                Err(_) => tokio::time::sleep(wait).await,
            }
        }
        if let Err(error) = self.finish_attempt(attempt.id, &answer, next).await {
            // The open attempt becomes unknown once its lease is over.
            tracing::error!(message_id = %id, %error, "a delivery result was not stored");
        }
        Ok(Some(answer.outcome))
    }

    /// Check a message and start its attempt. One for the app has no content or attempt,
    /// and is shown instead.
    async fn begin_attempt(
        &self,
        id: Uuid,
        content: Option<&EmailContent>,
    ) -> DeliveryResult<Option<Attempt>> {
        until_steady!(self.try_begin(id, content))
    }

    async fn try_begin(
        &self,
        id: Uuid,
        content: Option<&EmailContent>,
    ) -> DeliveryResult<Looked<Option<Attempt>>> {
        let since = Clock(Instant::now(), SystemTime::now());
        let mut tx = begin(&self.pool).await?;
        let conn = &mut *tx;
        // Nothing follows in this transaction, so its lock limit can stay.
        let _entered = enter(conn, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(conn).await?;
        let Some(seen) = Stored::read(conn, id).await?.filter(Stored::is_waiting) else {
            return Ok(Looked::Done(None));
        };
        lock_people(conn, seen.person_id).await?;
        let fixed = canonical_all(&seen.fixed()?)?;
        if seen.person_id.is_none() {
            lock_addresses(conn, &fixed).await?;
        }
        let check = self.product.check(conn, &seen.message_ref()?).await?;
        let to = match check.to {
            Err(reason) => Err(reason),
            Ok(_) if seen.in_app => Ok(None),
            Ok(None) => Err("no_address"),
            Ok(Some(to)) => match CanonicalAddress::new(&to) {
                Err(_) => Err("address_unusable"),
                // It was made for one address, and may go nowhere else.
                Ok(canonical) if fixed.first().is_some_and(|fixed| *fixed != canonical) => {
                    Err("address_changed")
                }
                Ok(canonical) => Ok(Some((to, canonical))),
            },
        };
        let found = to.as_ref().ok().and_then(Option::as_ref);
        lock_addresses(conn, found.map(|(_, canonical)| canonical)).await?;
        // Before the time left is read, so that no delay after that adds to it.
        let read_at = since.elapsed();
        // A cancel can hold a whole group for a while. Waiting for it here would keep a
        // code to this person waiting too.
        if seen.group_id.is_some() && !seen.is_free(conn).await? {
            return Ok(Looked::Done(None));
        }
        let Some(message) = seen.lock(conn).await? else {
            return Ok(Looked::Again);
        };
        let (open, doubt) = earlier(conn, id).await?;
        if !message.is_waiting() || open {
            return Ok(Looked::Done(None));
        }
        let message = message
            .unless_erased(conn, self.settings.delete_guard.as_deref(), &keys)
            .await?;

        let purposes = StoredPurposes::read(conn).await?;
        let kind = message_kind(&message.kind);
        let purpose = self.purposes.kind(&purposes, &message.purpose);
        let not_here = if self.settings.shutdown.is_signaled() {
            Some("shutting_down")
        } else if is_held(conn, kind, self.settings.restore).await? {
            Some("held")
        } else if purpose.is_err() {
            Some("purpose_unknown")
        } else {
            None
        };
        if let Some(reason) = not_here {
            if message.is_code {
                self.end(conn, &message, MessageStatus::Failed, Some(reason))
                    .await?;
                tx.commit().await?;
            }
            return Ok(Looked::Done(None));
        }

        let optional = kind == MessageKind::Optional;
        let ended = if message.erasure_id.is_some() {
            Some((MessageStatus::Cancelled, Some(ERASED)))
        } else if message.group_cancelled {
            Some((MessageStatus::Cancelled, Some(GROUP_CANCELLED)))
        } else if message.left <= 0.0 {
            Some((MessageStatus::Expired, None))
        } else if let Err(reason) = to {
            Some((MessageStatus::Skipped, Some(reason)))
        } else if purpose? != kind {
            Some((MessageStatus::Skipped, Some("purpose_changed")))
        } else if optional && !purposes.is_on(&message.purpose, message.channel()) {
            Some((MessageStatus::Skipped, Some("purpose_off")))
        } else {
            None
        };
        // A second job for the same message, or a late one, must not bring a retry
        // forward. Whatever set `not_before` has queued the job for then.
        if ended.is_none() && message.not_yet {
            return Ok(Looked::Done(None));
        }
        let to = match (ended, to) {
            (None, Ok(to)) => to,
            (ended, _) => {
                let (status, reason) = ended.unwrap_or((MessageStatus::Skipped, None));
                return self.no_attempt(tx, &message, status, reason, doubt).await;
            }
        };
        let person = message.person_id;
        let refused = match (&to, person) {
            (Some((_, canonical)), _) => {
                self.refused(conn, &keys, &purposes, person, canonical, &message.purpose)
                    .await?
            }
            (None, Some(person)) => {
                self.refused_in_app(conn, &purposes, person, &message.purpose)
                    .await?
            }
            (None, None) => Some("no_person"),
        };
        if refused.is_some() {
            let status = MessageStatus::Skipped;
            return self.no_attempt(tx, &message, status, refused, doubt).await;
        }
        let quiet = check.quiet.filter(|_| optional);
        if let Some(end) = quiet.and_then(|hours| hours.end_after(message.now)) {
            return self.wait_until(tx, &message, end, doubt).await;
        }
        // The last check of all, so that nothing is reserved for a message that does not go.
        // Leaving without a commit gives it back.
        let throttle = check.throttle.as_ref().filter(|_| optional);
        let throttle = throttle.zip(message.claimant(&fixed));
        let (Some(to), Some(content)) = (to, content) else {
            if let Some((throttle, who)) = throttle {
                if !take(conn, &keys, who, throttle, id).await? {
                    let (status, reason) = (MessageStatus::Skipped, Some(THROTTLED));
                    return self.no_attempt(tx, &message, status, reason, doubt).await;
                }
            }
            self.end(conn, &message, MessageStatus::Sent, None).await?;
            tx.commit().await?;
            return Ok(Looked::Done(None));
        };
        let unsubscribe = self.unsubscribe_url(&message)?;
        let email = match unsubscribe.clone() {
            None => OutgoingEmail::service(id, to.0.clone(), content.clone()),
            Some(url) => OutgoingEmail::optional(id, to.0.clone(), content.clone(), url),
        };
        let Ok(email) = email else {
            let (status, reason) = (MessageStatus::Skipped, Some("address_unusable"));
            return self.no_attempt(tx, &message, status, reason, doubt).await;
        };
        let whole = content_bytes(&email, self.refuses_duplicates_for(kind).is_some());
        if doubt
            && !self
                .may_repeat(conn, id, kind, &keys.content_lookup(&whole))
                .await?
        {
            let reason = Some("cannot_repeat");
            return self
                .no_attempt(tx, &message, MessageStatus::Unknown, reason, doubt)
                .await;
        }
        let Some((provider, stream)) = self.streams.names(kind) else {
            // Nobody holds a code for later, so it ends now. Anything else waits for a
            // stream to be named.
            if message.is_code {
                let reason = Some("no_stream");
                self.end(conn, &message, MessageStatus::Failed, reason)
                    .await?;
                tx.commit().await?;
            }
            return Ok(Looked::Done(None));
        };
        // Before the pause, which may give this message the stream's one test of the minute.
        // A throttled message would use that up and test nothing.
        if let Some((throttle, who)) = throttle {
            if !take(conn, &keys, who, throttle, id).await? {
                let (status, reason) = (MessageStatus::Skipped, Some(THROTTLED));
                return self.no_attempt(tx, &message, status, reason, doubt).await;
            }
        }
        if !passes_pause(conn, provider, &stream).await? {
            if message.is_code {
                self.end(conn, &message, MessageStatus::Failed, Some("paused"))
                    .await?;
                tx.commit().await?;
            }
            return Ok(Looked::Done(None));
        }

        if let (Some(url), Some(settings)) = (&unsubscribe, &self.settings.unsubscribe) {
            let token = settings.token_in(url);
            let shown = |body: &str| body.contains(token);
            if !shown(email.text()) || !email.html().is_none_or(shown) {
                return Err(DeliveryError::product(
                    "the template leaves out the unsubscribe link",
                ));
            }
            let who = Named {
                person,
                purpose: &message.purpose,
                canonical: &to.1,
            };
            settings
                .store(conn, &keys, url, &who, &to.0, Some(id))
                .await?;
        }

        let attempt = Uuid::now_v7();
        let address = keys.address(&to.1)?;
        // A code is short enough to guess, so not even a hash of it is kept.
        let content = if message.is_code {
            None
        } else {
            Some(keys.content(&whole)?)
        };
        sqlx::query(
            "INSERT INTO delivery.attempt
                 (id, message_id, number, provider, stream, address, address_hash, address_key_id,
                  content_hash, content_key_id, started_at, lease_until)
             SELECT $1, $2, coalesce(max(number), 0) + 1, $3, $4, $5, $6, $7, $8, $9,
                    clock_timestamp(), clock_timestamp() + make_interval(secs => $10)
             FROM delivery.attempt WHERE message_id = $2",
        )
        .bind(attempt)
        .bind(id)
        .bind(provider)
        .bind(stream)
        .bind(&to.0.email)
        .bind(address.hash().as_slice())
        .bind(address.key_id())
        .bind(content.as_ref().map(|content| content.hash().as_slice()))
        .bind(content.as_ref().map(|content| content.key_id()))
        .bind(self.lease.as_secs_f64())
        .execute(&mut *conn)
        .await?;
        set_status(conn, id, MessageStatus::Sending, None).await?;
        tx.commit().await?;
        Ok(Looked::Done(Some(Attempt {
            id: attempt,
            email,
            expires_in: message.left + read_at.as_secs_f64(),
            since,
        })))
    }

    /// A check said no.
    async fn no_attempt(
        &self,
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        message: &Stored,
        status: MessageStatus,
        reason: Option<&str>,
        doubt: bool,
    ) -> DeliveryResult<Looked<Option<Attempt>>> {
        // An earlier try may have arrived, and nothing here says that it did not.
        let status = if doubt {
            MessageStatus::Unknown
        } else {
            status
        };
        self.end(&mut tx, message, status, reason).await?;
        tx.commit().await?;
        Ok(Looked::Done(None))
    }

    /// It is quiet where they are. Try again when it ends, unless that is too late.
    async fn wait_until(
        &self,
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        message: &Stored,
        end: DateTime<Utc>,
        doubt: bool,
    ) -> DeliveryResult<Looked<Option<Attempt>>> {
        if (end - message.now).as_seconds_f64() >= message.left {
            let (status, reason) = (MessageStatus::Expired, Some(QUIET_HOURS));
            return self.no_attempt(tx, message, status, reason, doubt).await;
        }
        sqlx::query(
            "UPDATE delivery.message
             SET not_before = $2, reason = $3, status_at = clock_timestamp() WHERE id = $1",
        )
        .bind(message.id)
        .bind(end)
        .bind(QUIET_HOURS)
        .execute(&mut *tx)
        .await?;
        // The sweep wakes a group.
        if message.group_id.is_none() {
            enqueue(&mut tx, message.id, message_kind(&message.kind), Some(end)).await?;
        }
        tx.commit().await?;
        Ok(Looked::Done(None))
    }

    /// Whether the provider would refuse this if it took it before: it is the same
    /// content, and soon enough.
    async fn may_repeat(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        kind: MessageKind,
        content: &crate::keys::Lookup,
    ) -> DeliveryResult<bool> {
        let names = self.streams.names(kind);
        let (Some(refuses), Some((provider, stream))) = (self.refuses_duplicates_for(kind), names)
        else {
            return Ok(false);
        };
        Ok(sqlx::query_scalar(
            "SELECT coalesce(bool_and(
                 started_at + make_interval(secs => $2)
                     > clock_timestamp() + make_interval(secs => $3)
                 AND (content_key_id, content_hash) IN
                     (SELECT * FROM unnest($4::text[], $5::bytea[]))
                 AND (provider, stream) = ($6, $7)), FALSE)
             FROM delivery.attempt WHERE message_id = $1 AND outcome = 'unknown'",
        )
        .bind(id)
        .bind(refuses.as_secs_f64())
        .bind(self.lease.as_secs_f64())
        .bind(&content.keys)
        .bind(&content.hashes)
        .bind(provider)
        .bind(stream)
        .fetch_one(conn)
        .await?)
    }

    fn refuses_duplicates_for(&self, kind: MessageKind) -> Option<Duration> {
        self.streams.supports(kind)?.refuses_duplicates_for
    }

    /// Make the call, unless this process slept for too long since the check.
    async fn call(&self, attempt: &Attempt) -> Answer {
        let gone = attempt.since.elapsed();
        if gone + PROVIDER_CALL_TIME >= self.lease || gone.as_secs_f64() >= attempt.expires_in {
            return Answer {
                outcome: DeliveryOutcome::TryLater {
                    reason: OutcomeReason::TimedOut,
                    wait: None,
                },
                heard: false,
            };
        }
        // Adapters keep to the call time. This is for one that does not.
        let limit = PROVIDER_CALL_TIME + Duration::from_secs(2);
        let outcome = tokio::time::timeout(limit, self.streams.deliver(&attempt.email))
            .await
            .unwrap_or(DeliveryOutcome::Unknown {
                reason: OutcomeReason::TimedOut,
            });
        let outcome = match outcome {
            DeliveryOutcome::Unknown { .. } => self
                .look_up(attempt.email.kind(), attempt.email.message_id())
                .await
                .unwrap_or(outcome),
            outcome => outcome,
        };
        Answer {
            outcome,
            heard: true,
        }
    }

    /// Whether the provider has the message after all.
    pub(crate) async fn look_up(
        &self,
        kind: MessageKind,
        message: Uuid,
    ) -> Option<DeliveryOutcome> {
        self.streams.supports(kind).filter(|can| can.lookup)?;
        let lookup = self.streams.lookup(kind, message);
        match tokio::time::timeout(PROVIDER_CALL_TIME, lookup).await {
            Ok(MessageLookup::Found {
                provider_message_id,
            }) => Some(DeliveryOutcome::Accepted {
                provider_message_id: Some(provider_message_id),
            }),
            _ => None,
        }
    }

    /// Record how an attempt ended, and what follows. A late answer may settle an
    /// unknown message, and never causes a send.
    pub(crate) async fn finish_attempt(
        &self,
        attempt: Uuid,
        answer: &Answer,
        next: Next,
    ) -> DeliveryResult<()> {
        until_steady!(self.try_finish(attempt, answer, next))
    }

    async fn try_finish(
        &self,
        attempt: Uuid,
        answer: &Answer,
        next: Next,
    ) -> DeliveryResult<Looked<()>> {
        let outcome = &answer.outcome;
        let mut tx = begin(&self.pool).await?;
        let conn = &mut *tx;
        let _entered = enter(conn, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(conn).await?;
        let find = "SELECT message_id, address, outcome, provider, stream
             FROM delivery.attempt WHERE id = $1";
        type Row = (Uuid, Option<String>, Option<String>, String, String);
        let find = || sqlx::query_as::<_, Row>(find).bind(attempt);
        let Some((id, used, ..)) = find().fetch_optional(&mut *conn).await? else {
            return Ok(Looked::Done(()));
        };
        let Some(seen) = Stored::read(conn, id).await? else {
            return Ok(Looked::Done(()));
        };
        lock_people(conn, seen.person_id).await?;
        let used: Vec<_> = used
            .iter()
            .chain(&seen.address)
            .map(|address| EmailAddress::new(address).map_err(|_| crate::AddressError))
            .collect::<Result<_, _>>()?;
        lock_addresses(conn, &canonical_all(&used)?).await?;
        let Some(message) = seen.lock(conn).await? else {
            return Ok(Looked::Again);
        };
        let (_, _, before, provider, stream) = find().fetch_one(&mut *conn).await?;

        // An event, or the sweep, may have been first.
        let late = before.is_some();
        let provider_message_id = match outcome {
            DeliveryOutcome::Accepted {
                provider_message_id,
            } => provider_message_id.as_deref(),
            _ => None,
        }
        .filter(|_| !message.forgotten);
        let settles = !late || before.as_deref() == Some("unknown");
        if settles {
            sqlx::query(
                "UPDATE delivery.attempt
                 SET outcome = $2, reason = $3, finished_at = clock_timestamp() WHERE id = $1",
            )
            .bind(attempt)
            .bind(outcome.as_str())
            .bind(outcome.reason().map(OutcomeReason::as_str))
            .execute(&mut *conn)
            .await?;
        }
        sqlx::query(
            "UPDATE delivery.attempt SET provider_message_id = coalesce(provider_message_id, $2)
             WHERE id = $1",
        )
        .bind(attempt)
        .bind(provider_message_id)
        .execute(&mut *conn)
        .await?;

        if message.status == MessageStatus::Sending.as_str() && !late {
            // What was accepted has gone. Anything else ends here, or waits again.
            let message = if matches!(outcome, DeliveryOutcome::Accepted { .. }) {
                message
            } else {
                message
                    .unless_erased(conn, self.settings.delete_guard.as_deref(), &keys)
                    .await?
            };
            self.follow(conn, &message, outcome, next).await?;
        } else if ["unknown", "queued", "sending"].contains(&message.status.as_str())
            && matches!(outcome, DeliveryOutcome::Accepted { .. })
        {
            self.end(conn, &message, MessageStatus::Sent, None).await?;
        }
        let mut alerts = Vec::new();
        if let Some(provider_message_id) = provider_message_id {
            alerts = self
                .apply_waiting(conn, &keys, &provider, provider_message_id, id)
                .await?;
        }
        if answer.heard {
            match outcome {
                DeliveryOutcome::NotReady { reason } => {
                    if pause(conn, &provider, &stream).await? {
                        alerts.push(DeliveryAlert::StreamPaused {
                            provider,
                            stream,
                            reason: reason.as_str(),
                        });
                    }
                }
                _ => end_pause(conn, &provider, &stream).await?,
            }
        }
        tx.commit().await?;
        for alert in alerts {
            self.product.alert(&alert);
        }
        Ok(Looked::Done(()))
    }

    /// Move a message on from the attempt that was open.
    async fn follow(
        &self,
        conn: &mut PgConnection,
        message: &Stored,
        outcome: &DeliveryOutcome,
        next: Next,
    ) -> DeliveryResult<()> {
        let reason = outcome.reason().map(OutcomeReason::as_str);
        let kind = message_kind(&message.kind);
        let (used, doubt): (i64, bool) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE outcome <> 'not_ready'),
                    coalesce(bool_or(outcome = 'unknown'), FALSE)
             FROM delivery.attempt WHERE message_id = $1",
        )
        .bind(message.id)
        .fetch_one(&mut *conn)
        .await?;
        let wait = match outcome {
            DeliveryOutcome::Accepted { .. } => {
                return self.end(conn, message, MessageStatus::Sent, None).await;
            }
            DeliveryOutcome::Refused { .. } => None,
            DeliveryOutcome::NotReady { .. } if !message.is_code => Some(TEST_EVERY),
            DeliveryOutcome::NotReady { .. } => None,
            // Safe only because the provider refuses a second copy.
            DeliveryOutcome::Unknown { .. }
                if message.is_code || self.refuses_duplicates_for(kind).is_none() =>
            {
                None
            }
            DeliveryOutcome::Unknown { .. } => standard_wait(used),
            DeliveryOutcome::TryLater { .. } if message.is_code => {
                if next == Next::Retry {
                    // It stays `sending`, and whoever holds the content goes on.
                    return Ok(());
                }
                None
            }
            DeliveryOutcome::TryLater { wait, .. } => {
                standard_wait(used).map(|standard| wait.unwrap_or(standard))
            }
        };
        let given_up = if message.erasure_id.is_some() {
            Some(ERASED)
        } else if message.group_cancelled {
            Some(GROUP_CANCELLED)
        } else {
            None
        };
        if let Some(wait) = wait.filter(|_| given_up.is_none()) {
            let at: Option<DateTime<Utc>> = sqlx::query_scalar(
                "UPDATE delivery.message
                 SET status = 'queued', reason = $3, status_at = clock_timestamp(),
                     not_before = clock_timestamp() + make_interval(secs => $2)
                 WHERE id = $1 AND expires_at > clock_timestamp() + make_interval(secs => $2)
                 RETURNING not_before",
            )
            .bind(message.id)
            // Longer than any message lives, and still a time Postgres can hold.
            .bind(wait.as_secs_f64().min(1e8))
            .bind(reason)
            .fetch_optional(&mut *conn)
            .await?;
            if at.is_some() {
                // The sweep picks one message at a time for a paused stream. A group has
                // one job for them all.
                if !matches!(outcome, DeliveryOutcome::NotReady { .. })
                    && message.group_id.is_none()
                {
                    enqueue(conn, message.id, kind, at).await?;
                }
                return Ok(());
            }
        }
        let (status, reason) = if doubt {
            (MessageStatus::Unknown, reason)
        } else if given_up.is_some() && !matches!(outcome, DeliveryOutcome::Refused { .. }) {
            (MessageStatus::Cancelled, given_up)
        } else {
            (MessageStatus::Failed, reason)
        };
        self.end(conn, message, status, reason).await
    }

    /// End a message that gets no further try: a code given up for this reason, or
    /// anything past its time.
    pub(crate) async fn close(&self, id: Uuid, gave_up: Option<&str>) -> DeliveryResult<()> {
        until_steady!(self.try_close(id, gave_up))
    }

    async fn try_close(&self, id: Uuid, gave_up: Option<&str>) -> DeliveryResult<Looked<()>> {
        let mut tx = begin(&self.pool).await?;
        let conn = &mut *tx;
        let _entered = enter(conn, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(conn).await?;
        let Some(seen) = Stored::read(conn, id).await? else {
            return Ok(Looked::Done(()));
        };
        lock_people(conn, seen.person_id).await?;
        lock_addresses(conn, &canonical_all(&seen.fixed()?)?).await?;
        let Some(message) = seen.lock(conn).await? else {
            return Ok(Looked::Again);
        };
        let (open, doubt) = earlier(conn, id).await?;
        let waits = message.is_waiting();
        let over = gave_up.is_some() || message.left <= 0.0;
        // After a restore, only the release can say what became of the rest.
        let kind = message_kind(&message.kind);
        let held = !message.is_code && is_held(conn, kind, self.settings.restore).await?;
        if open || !waits || !over || held {
            return Ok(Looked::Done(()));
        }
        let message = message
            .unless_erased(conn, self.settings.delete_guard.as_deref(), &keys)
            .await?;
        let erased = message.erasure_id.is_some();
        let status = if doubt {
            MessageStatus::Unknown
        } else if erased {
            MessageStatus::Cancelled
        } else if message.is_code {
            MessageStatus::Failed
        } else {
            MessageStatus::Expired
        };
        let reason = if erased { Some(ERASED) } else { gave_up };
        self.end(conn, &message, status, reason).await?;
        tx.commit().await?;
        Ok(Looked::Done(()))
    }

    /// Give a message its last status, and tell the product.
    pub(crate) async fn end(
        &self,
        conn: &mut PgConnection,
        message: &Stored,
        status: MessageStatus,
        reason: Option<&str>,
    ) -> DeliveryResult<()> {
        set_status(conn, message.id, status, reason).await?;
        settle_claims(conn, &[message.id]).await?;
        let erased = message.erasure_id.is_some();
        let change = MessageChange {
            message_id: message.id,
            purpose: message.purpose.clone(),
            kind: message_kind(&message.kind),
            person_id: message.person_id.filter(|_| !erased),
            address: message.fixed()?.filter(|_| !erased),
            status: Some(status),
            status_changed: true,
            event: None,
        };
        self.product.changed(conn, &change).await
    }
}

/// Whether an attempt is open, and whether one ended without a clear answer.
async fn earlier(conn: &mut PgConnection, message: Uuid) -> DeliveryResult<(bool, bool)> {
    Ok(sqlx::query_as(
        "SELECT coalesce(bool_or(outcome IS NULL), FALSE),
                coalesce(bool_or(outcome = 'unknown'), FALSE)
         FROM delivery.attempt WHERE message_id = $1",
    )
    .bind(message)
    .fetch_one(conn)
    .await?)
}

fn standard_wait(used: i64) -> Option<Duration> {
    let wait = usize::try_from(used - 1).ok().and_then(|n| WAITS.get(n));
    wait.copied().filter(|_| used < MAX_ATTEMPTS)
}

pub(crate) async fn set_status(
    conn: &mut PgConnection,
    id: Uuid,
    status: MessageStatus,
    reason: Option<&str>,
) -> DeliveryResult<()> {
    sqlx::query(
        "UPDATE delivery.message
         SET status = $2, reason = $3, status_at = clock_timestamp(), not_before = NULL
         WHERE id = $1",
    )
    .bind(id)
    .bind(status.as_str())
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

/// Everything the product chose about a message, with no two alike, and whether the
/// provider was told to refuse a second copy. It cannot refuse one if it was not.
fn content_bytes(email: &OutgoingEmail, once: bool) -> Vec<u8> {
    let named = |address: &EmailAddress| (address.name.clone(), address.email.clone());
    let parts = (
        named(email.to()),
        email.subject(),
        email.text(),
        email.html(),
        email.reply_to().map(named),
        once,
    );
    serde_json::to_vec(&parts).unwrap_or_default()
}

// A pause is a marker, so every process sees it. It is the last lock of all.

fn pause_name(provider: &str, stream: &str) -> String {
    format!("paused:{provider}:{stream}")
}

pub(crate) async fn is_paused(
    conn: &mut PgConnection,
    provider: &str,
    stream: &str,
) -> DeliveryResult<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM delivery.marker WHERE name = $1)")
            .bind(pause_name(provider, stream))
            .fetch_one(conn)
            .await?,
    )
}

/// Whether a message may use the stream: it is not paused, or this one is the
/// test for this minute.
async fn passes_pause(
    conn: &mut PgConnection,
    provider: &str,
    stream: &str,
) -> DeliveryResult<bool> {
    if !is_paused(conn, provider, stream).await? {
        return Ok(true);
    }
    let test = sqlx::query(
        "UPDATE delivery.marker SET set_at = clock_timestamp()
         WHERE name = $1 AND set_at <= clock_timestamp() - make_interval(secs => $2)",
    )
    .bind(pause_name(provider, stream))
    .bind(TEST_EVERY.as_secs_f64())
    .execute(conn)
    .await?;
    Ok(test.rows_affected() == 1)
}

/// `true` if it was not paused before.
async fn pause(conn: &mut PgConnection, provider: &str, stream: &str) -> DeliveryResult<bool> {
    let new = sqlx::query(
        "INSERT INTO delivery.marker (name, value, set_at) VALUES ($1, '', clock_timestamp())
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(pause_name(provider, stream))
    .execute(conn)
    .await?;
    Ok(new.rows_affected() == 1)
}

async fn end_pause(conn: &mut PgConnection, provider: &str, stream: &str) -> DeliveryResult<()> {
    sqlx::query("DELETE FROM delivery.marker WHERE name = $1")
        .bind(pause_name(provider, stream))
        .execute(conn)
        .await?;
    Ok(())
}
