//! Groups: many optional messages that are queued, sent, counted and cancelled
//! together, such as one campaign.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#campaigns-automations-and-in-app-messages).

use std::fmt;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgConnection};
use underlay_email::{DeliveryOutcome, EmailAddress, MessageKind, OutcomeReason};
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::delivery::{begin, Delivery, Recipient, MAX_RECIPIENTS};
use crate::error::{DeliveryError, DeliveryResult};
use crate::jobs::{caught, enqueue_group, is_group_live, send_is_due};
use crate::limits::settle_claims;
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::product::{MessageChange, Template};
use crate::purposes::StoredPurposes;
use crate::queue::{erasures_of, find, NewMessage, Queued, Sent};
use crate::restore::is_held;
use crate::send::is_paused;
use crate::words::{Channel, MessageStatus};

pub(crate) const GROUP_CANCELLED: &str = "group_cancelled";

/// How long one job sends before it lets others go first, and the most messages it
/// looks at.
const SLICE: Duration = Duration::from_secs(5);
const SLICE_ROWS: i64 = 100;
/// How long a group waits after `try_later`, unless the provider says.
const SLOW_DOWN: Duration = Duration::from_secs(30);
const LONGEST_SLOW_DOWN: Duration = Duration::from_secs(60);
/// One mailbox can make the provider say `try_later`, or give no clear answer. This many
/// in a row is the provider.
const TROUBLE_IN_A_ROW: u32 = 3;

/// An optional email to queue as part of a group, or alone. A service message is another type,
/// and does not fit:
///
/// ```compile_fail,E0308
/// # async fn send(
/// #     delivery: underlay_delivery::Delivery,
/// #     conn: &mut sqlx::PgConnection,
/// #     receipt: underlay_delivery::ServiceMessage,
/// # ) {
/// let group = uuid::Uuid::now_v7();
/// delivery.queue_group(conn, group, &[receipt]).await;
/// # }
/// ```
#[derive(Clone)]
pub struct OptionalMessage {
    sent: Sent,
    template: Template,
}

impl OptionalMessage {
    /// `who` is as for [`ServiceMessage`](crate::ServiceMessage::new). For someone with
    /// an account, answer [`check`](crate::DeliveryProduct::check) only with an address
    /// they have proved, or anyone could sign up somebody else's.
    ///
    /// `happened_at` is when the campaign was started, or when the event behind an
    /// automation happened. Give the same time each time it is queued again.
    pub fn new(
        purpose: impl Into<String>,
        who: Recipient,
        happened_at: DateTime<Utc>,
        template: Template,
    ) -> Self {
        Self {
            sent: Sent::new(purpose, who, happened_at),
            template,
        }
    }

    /// When it is no longer worth sending. Without this, 72 hours after it is queued,
    /// and never more than 14 days.
    pub fn until(mut self, expires_at: DateTime<Utc>) -> Self {
        self.sent.expires_at = Some(expires_at);
        self
    }

    /// One message for each person in a group, whatever else about it changes.
    fn key(&self, group: Uuid, canonical: Option<&CanonicalAddress>) -> DeliveryResult<String> {
        let who = match (self.sent.who.person, canonical) {
            (Some(person), _) => format!("person:{person}"),
            (None, Some(address)) => {
                format!("contact:{}", String::from_utf8_lossy(address.as_bytes()))
            }
            (None, None) => return Err(DeliveryError::NoAddress),
        };
        Ok(format!("underlay:group:{group}:{who}"))
    }
}

impl fmt::Debug for OptionalMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OptionalMessage")
            .field("purpose", &self.sent.purpose)
            .field("template", &self.template)
            .finish_non_exhaustive()
    }
}

/// What became of one part of a group. The four add up to the messages given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct GroupQueued {
    /// Added now.
    pub queued: u64,
    /// The group already had a message for them.
    pub repeated: u64,
    /// Left out: their records are being deleted.
    pub erased: u64,
    /// Left out: no mail can go to such an address.
    pub unusable: u64,
}

/// Where a group's messages have got to. Each message has one status, so these add up.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GroupCounts {
    statuses: Vec<(String, i64)>,
    /// How many messages had any counted link opened at least once, by anyone or
    /// anything. A mail scanner that opens links counts too, so this is not how many
    /// people read or clicked. Opening links again changes nothing. It falls when
    /// someone is deleted, because their clicks go with them.
    pub clicked: i64,
}

impl GroupCounts {
    /// How many messages have this status now. A message moves on: one that was `Sent`
    /// is later `Delivered` or `Bounced`, if the provider tells us.
    pub fn of(&self, status: MessageStatus) -> i64 {
        let found = self
            .statuses
            .iter()
            .find(|(word, _)| word == status.as_str());
        found.map_or(0, |(_, count)| *count)
    }

    /// Every message that was queued, whatever became of it.
    pub fn total(&self) -> i64 {
        self.statuses.iter().map(|(_, count)| count).sum()
    }
}

#[derive(FromRow)]
struct Cancelled {
    id: Uuid,
    purpose: String,
    person_id: Option<Uuid>,
    address: Option<String>,
    doubt: bool,
}

impl Delivery {
    /// Queue one optional email, such as an automation's. It commits or rolls back with the
    /// caller's own change, and is sent once for each key, after everything more urgent.
    ///
    /// `key` is as for [`ServiceMessage`](crate::ServiceMessage::new), made from the
    /// automation, the event and the person. All messages share one set of keys.
    ///
    /// # Errors
    ///
    /// As [`queue`](Self::queue), and `NoUnsubscribeSettings` or `NoStream` if nothing
    /// optional can be sent.
    pub async fn queue_optional(
        &self,
        conn: &mut PgConnection,
        key: &str,
        message: &OptionalMessage,
    ) -> DeliveryResult<Queued> {
        self.can_send_optional()?;
        let (sent, template) = (&message.sent, &message.template);
        let kind = Some(MessageKind::Optional);
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self
            .queue_in(conn, key, sent, template, Channel::Email, kind)
            .await;
        entered.leave(conn, result).await
    }

    fn can_send_optional(&self) -> DeliveryResult<()> {
        if self.settings.unsubscribe.is_none() {
            return Err(DeliveryError::NoUnsubscribeSettings);
        }
        if self.streams.names(MessageKind::Optional).is_none() {
            return Err(DeliveryError::NoStream);
        }
        Ok(())
    }

    /// Queue one part of a group, at most 200 messages. It commits or rolls back with
    /// the caller's own change. Each person gets one message in a group, however often
    /// a part is repeated and whichever parts name them.
    ///
    /// `group` is the product's own ID for it, such as the campaign's. Who may be sent
    /// this, and at what address, is checked again just before each message goes.
    ///
    /// Queue one part in a transaction, before any other call here, `lock_recipients`
    /// too. It takes those locks itself, in an order that keeps nobody waiting.
    ///
    /// # Errors
    ///
    /// Nothing was queued. `GroupCancelled`: queue no more parts. `Expired`: the
    /// campaign started over 30 days ago or before a restore, or its end has passed.
    pub async fn queue_group(
        &self,
        conn: &mut PgConnection,
        group: Uuid,
        messages: &[OptionalMessage],
    ) -> DeliveryResult<GroupQueued> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.queue_group_in(conn, group, messages).await;
        entered.leave(conn, result).await
    }

    async fn queue_group_in(
        &self,
        conn: &mut PgConnection,
        group: Uuid,
        messages: &[OptionalMessage],
    ) -> DeliveryResult<GroupQueued> {
        let kind = MessageKind::Optional;
        if messages.len() > MAX_RECIPIENTS {
            return Err(DeliveryError::TooManyRecipients);
        }
        self.can_send_optional()?;
        let mut counts = GroupQueued::default();
        let mut usable = Vec::with_capacity(messages.len());
        for message in messages {
            self.knows(&message.template)?;
            let address = message.sent.who.address.as_ref().map(CanonicalAddress::new);
            match address.transpose() {
                Ok(address) => usable.push((message, address)),
                Err(_) => counts.unusable += 1,
            }
        }

        let keys = self.live_keys(conn).await?;
        // Before the people. Waiting here for another part must not hold up a code to
        // anyone in this one.
        let cancelled = lock_group(conn, group).await?;
        lock_people(conn, usable.iter().filter_map(|(m, _)| m.sent.who.person)).await?;
        lock_addresses(conn, usable.iter().filter_map(|(_, a)| a.as_ref())).await?;
        let purposes = StoredPurposes::read(conn).await?;
        for message in messages {
            self.purposes
                .for_new(&purposes, &message.sent.purpose, Channel::Email, Some(kind))?;
        }
        if cancelled {
            return Err(DeliveryError::GroupCancelled);
        }
        for (message, canonical) in &usable {
            let (sent, canonical) = (&message.sent, canonical.as_ref());
            let key = message.key(group, canonical)?;
            if find(conn, &keys, &key).await?.is_some() {
                counts.repeated += 1;
                continue;
            }
            if !erasures_of(conn, &keys, sent, canonical).await?.is_empty() {
                counts.erased += 1;
                continue;
            }
            let new = NewMessage {
                key: Some(&key),
                channel: Channel::Email,
                kind,
                group: Some(group),
                sent,
                expires_at: self.end_of(conn, sent, kind).await?,
                canonical,
                template: Some(&message.template),
                status: MessageStatus::Queued,
                reason: None,
                erasure: None,
            };
            match new.insert(conn, &keys).await? {
                Some(_) => counts.queued += 1,
                None => counts.repeated += 1,
            }
        }
        if counts.queued > 0 {
            wake_group(conn, group, None, Duration::ZERO).await?;
        }
        Ok(counts)
    }

    /// Stop a group for good, and return how many waiting messages that ended. It may
    /// come before the first part is queued, or between two.
    ///
    /// A message that is being sent at this moment may still arrive. It is not tried
    /// again. Cancelling again changes nothing.
    pub async fn cancel_group(&self, conn: &mut PgConnection, group: Uuid) -> DeliveryResult<u64> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.cancel_group_in(conn, group).await;
        entered.leave(conn, result).await
    }

    async fn cancel_group_in(&self, conn: &mut PgConnection, group: Uuid) -> DeliveryResult<u64> {
        // It keeps a restore release out.
        self.live_keys(conn).await?;
        lock_group(conn, group).await?;
        sqlx::query(
            "UPDATE delivery.message_group SET cancelled_at = clock_timestamp()
             WHERE id = $1 AND cancelled_at IS NULL",
        )
        .bind(group)
        .execute(&mut *conn)
        .await?;
        // The release ends them, as messages that may have gone before the restore.
        if is_held(conn, MessageKind::Optional, self.settings.restore).await? {
            return Ok(0);
        }
        // Also those being sent: one that goes back to `queued` while we wait for it
        // would otherwise be missed.
        sqlx::query(
            "SELECT FROM delivery.message WHERE group_id = $1 AND status IN ('queued', 'sending')
             ORDER BY id FOR NO KEY UPDATE",
        )
        .bind(group)
        .execute(&mut *conn)
        .await?;
        let cancelled: Vec<Cancelled> = sqlx::query_as(
            "WITH waiting AS (
                 SELECT m.id, EXISTS (
                     SELECT FROM delivery.attempt a
                     WHERE a.message_id = m.id AND a.outcome = 'unknown') AS doubt
                 FROM delivery.message m WHERE m.group_id = $1 AND m.status = 'queued'
             )
             UPDATE delivery.message m
             SET status = CASE WHEN doubt THEN 'unknown' ELSE 'cancelled' END, reason = $2,
                 status_at = clock_timestamp(), not_before = NULL
             FROM waiting WHERE m.id = waiting.id
             RETURNING m.id, m.purpose, m.person_id, m.address, waiting.doubt",
        )
        .bind(group)
        .bind(GROUP_CANCELLED)
        .fetch_all(&mut *conn)
        .await?;
        let ids: Vec<_> = cancelled.iter().map(|message| message.id).collect();
        settle_claims(conn, &ids).await?;
        let mut count = 0;
        for message in cancelled {
            let address = message.address.map(EmailAddress::new).transpose();
            let change = MessageChange {
                message_id: message.id,
                purpose: message.purpose,
                kind: MessageKind::Optional,
                person_id: message.person_id,
                address: address.map_err(|_| crate::AddressError)?,
                // An earlier try may have arrived.
                status: Some(if message.doubt {
                    MessageStatus::Unknown
                } else {
                    MessageStatus::Cancelled
                }),
                status_changed: true,
                event: None,
            };
            self.product.changed(conn, &change).await?;
            count += 1;
        }
        Ok(count)
    }

    /// Where a group's messages have got to. All zero for a group nobody queued.
    pub async fn group_counts(
        &self,
        conn: &mut PgConnection,
        group: Uuid,
    ) -> DeliveryResult<GroupCounts> {
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT status, count(*), count(*) FILTER (WHERE EXISTS (
                 SELECT FROM delivery.click c WHERE c.message_id = m.id))
             FROM delivery.message m WHERE group_id = $1 GROUP BY status",
        )
        .bind(group)
        .fetch_all(conn)
        .await?;
        Ok(GroupCounts {
            clicked: rows.iter().map(|(_, _, clicked)| clicked).sum(),
            statuses: rows
                .into_iter()
                .map(|(status, count, _)| (status, count))
                .collect(),
        })
    }

    /// Send some of a group's messages, then leave the rest to a new job, so that
    /// everything more urgent goes first.
    pub(crate) async fn send_group(&self, group: Uuid, job: Uuid) -> DeliveryResult<()> {
        let started = Instant::now();
        // In no order, so that messages nobody can send do not keep out the rest.
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message
             WHERE group_id = $1 AND status = 'queued'
                 AND coalesce(not_before <= clock_timestamp(), TRUE)
             ORDER BY random() LIMIT $2",
        )
        .bind(group)
        .bind(SLICE_ROWS)
        .fetch_all(&self.pool)
        .await?;
        let mut tried = Vec::new();
        let mut wait = Duration::ZERO;
        let mut trouble = 0;
        for id in due {
            // The first always gets its turn, or a busy queue would stop the group.
            let over = !tried.is_empty()
                && (started.elapsed() >= SLICE || send_is_due(&self.pool).await?);
            if over || self.settings.shutdown.is_signaled() {
                break;
            }
            tried.push(id);
            match caught(self.send_queued(id)).await {
                Ok(Some(DeliveryOutcome::TryLater {
                    reason,
                    wait: asked,
                })) => {
                    trouble += 1;
                    if asked.is_some() || reason == OutcomeReason::RateLimited {
                        wait = asked.unwrap_or(SLOW_DOWN).min(LONGEST_SLOW_DOWN);
                        break;
                    }
                }
                // Each of these is lost for good, so a provider in trouble must not get
                // the whole group.
                Ok(Some(DeliveryOutcome::Unknown { .. })) => trouble += 1,
                // The sweep sends one message a minute to test a paused stream.
                Ok(Some(DeliveryOutcome::NotReady { .. })) => return Ok(()),
                Ok(None) if self.optional_is_paused().await? => return Ok(()),
                // The provider was not asked, so this says nothing about it.
                Ok(None) => {}
                Ok(Some(_)) => trouble = 0,
                Err(error) => {
                    // It stays queued. One message must not keep the others back.
                    tracing::warn!(message_id = %id, %error, "a message was not sent");
                }
            }
            if trouble == TROUBLE_IN_A_ROW {
                break;
            }
        }
        // Also when something urgent ended this early, or the count would start again.
        if trouble > 0 && wait.is_zero() {
            wait = SLOW_DOWN;
        }
        // If none of them moved, another process may do better. The sweep asks again in
        // a minute.
        let (moved, left): (bool, bool) = sqlx::query_as(
            "SELECT coalesce(bool_or(id = ANY($2) AND NOT due), FALSE), coalesce(bool_or(due), FALSE)
             FROM (
                 SELECT id, status = 'queued'
                     AND coalesce(not_before <= clock_timestamp(), TRUE) AS due
                 FROM delivery.message
                 WHERE group_id = $1 AND (status = 'queued' OR id = ANY($2))
             ) AS own",
        )
        .bind(group)
        .bind(&tried)
        .fetch_one(&self.pool)
        .await?;
        if moved && left {
            let mut tx = begin(&self.pool).await?;
            wake_group(&mut tx, group, Some(job), wait).await?;
            tx.commit().await?;
        }
        Ok(())
    }

    async fn optional_is_paused(&self) -> DeliveryResult<bool> {
        let Some((provider, stream)) = self.streams.names(MessageKind::Optional) else {
            return Ok(true);
        };
        let mut conn = self.pool.acquire().await?;
        is_paused(&mut conn, provider, &stream).await
    }
}

/// Make a job for a group unless it has one, other than `this`.
pub(crate) async fn wake_group(
    conn: &mut PgConnection,
    group: Uuid,
    this: Option<Uuid>,
    wait: Duration,
) -> DeliveryResult<()> {
    if is_group_live(conn, group, this).await? {
        return Ok(());
    }
    enqueue_group(conn, group, wait).await
}

/// Lock the group's row, made if there is none. Whether it was cancelled.
async fn lock_group(conn: &mut PgConnection, group: Uuid) -> DeliveryResult<bool> {
    sqlx::query(
        "INSERT INTO delivery.message_group (id, created_at) VALUES ($1, clock_timestamp())
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(group)
    .execute(&mut *conn)
    .await?;
    Ok(sqlx::query_scalar(
        "SELECT cancelled_at IS NOT NULL FROM delivery.message_group
         WHERE id = $1 FOR NO KEY UPDATE",
    )
    .bind(group)
    .fetch_one(conn)
    .await?)
}
