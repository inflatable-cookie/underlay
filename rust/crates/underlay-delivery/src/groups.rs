//! Groups: many optional messages that are queued, sent, counted and cancelled
//! together, such as one campaign.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#campaigns-automations-and-in-app-messages).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgConnection};
use underlay_email::{DeliveryOutcome, EmailAddress, MessageKind, OutcomeReason};
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::delivery::{begin, Delivery, Recipient};
use crate::erasure::{erased_contacts, join_erased};
use crate::error::{DeliveryError, DeliveryResult};
use crate::jobs::{caught, enqueue_group, is_group_live, send_is_due};
use crate::keys::Lookup;
use crate::limits::settle_claims;
use crate::locks::{enter, lock_list, Isolation};
use crate::product::{MessageChange, Template};
use crate::purposes::StoredPurposes;
use crate::queue::{Queued, Sent};
use crate::restore::is_held;
use crate::send::{is_paused, Stored, ERASED};
use crate::words::{Channel, KeyUse, MessageStatus};

pub(crate) const GROUP_CANCELLED: &str = "group_cancelled";
/// Migration 0002 names this too.
const UNUSABLE: &str = "address_unusable";

/// How many people one statement saves.
const SAVE_ROWS: usize = 1000;
/// The most entries of a list that are queued at a time.
const PART_ROWS: i64 = 200;
const LEFT_OUT_ROWS: i64 = 200;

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

/// One optional email to queue, such as an automation's.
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
    /// `happened_at` is when the event behind it happened. Give the same time each time it is queued again.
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

    /// The product's own ID for what this is sent for, such as a campaign or an automation.
    /// It is stored as `delivery.message.source_id`, which is indexed. It stays when a
    /// person is deleted, so never put anything about a person in it.
    pub fn from_source(mut self, source: impl Into<String>) -> Self {
        self.sent.source_id = Some(source.into());
        self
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

/// What everyone in a group gets, such as one campaign. A service message is another type,
/// and does not fit:
///
/// ```compile_fail,E0308
/// # async fn send(
/// #     delivery: underlay_delivery::Delivery,
/// #     conn: &mut sqlx::PgConnection,
/// #     receipt: underlay_delivery::ServiceMessage,
/// # ) {
/// let group = uuid::Uuid::now_v7();
/// delivery.queue_group(conn, group, &receipt, &[]).await;
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct GroupMessage {
    purpose: String,
    started_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
    source_id: Option<String>,
    template: Template,
}

impl GroupMessage {
    /// `started_at` is when the campaign was started, from the product's own record of it.
    /// A contact who was deleted since then is left out.
    pub fn new(purpose: impl Into<String>, started_at: DateTime<Utc>, template: Template) -> Self {
        Self {
            purpose: purpose.into(),
            started_at,
            expires_at: None,
            source_id: None,
            template,
        }
    }

    /// When it is no longer worth sending. Without this, 72 hours after it is handed over,
    /// and never more than 14 days.
    pub fn until(mut self, expires_at: DateTime<Utc>) -> Self {
        self.expires_at = Some(expires_at);
        self
    }

    /// The product's own ID for what this is sent for, such as a campaign or an automation.
    /// It is stored as `delivery.message.source_id`, which is indexed. It stays when a
    /// person is deleted, so never put anything about a person in it.
    pub fn from_source(mut self, source: impl Into<String>) -> Self {
        self.source_id = Some(source.into());
        self
    }
}

/// What became of the people handed over. The four add up to everyone given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct GroupQueued {
    /// Saved, to be queued and sent.
    pub queued: u64,
    /// Named twice, or the group has its list already.
    pub repeated: u64,
    /// Left out: their records are being deleted.
    pub erased: u64,
    /// Left out: no mail can go to such an address.
    pub unusable: u64,
}

/// Someone who will not get a group's message, or may not have.
#[derive(Clone)]
#[non_exhaustive]
pub struct LeftOut {
    pub message_id: Uuid,
    /// `None` for a contact, and for anyone whose records are being deleted.
    pub person_id: Option<Uuid>,
    /// Only if it was given with the list, and never once their records are being deleted.
    /// One that no mail can go to was not stored.
    pub address: Option<EmailAddress>,
    /// `Unknown` is in doubt. The others did not get it.
    pub status: MessageStatus,
    /// A short fixed word, such as `erased` or `address_unusable`.
    pub reason: Option<String>,
}

impl fmt::Debug for LeftOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LeftOut")
            .field("message_id", &self.message_id)
            .field("status", &self.status)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// People to save, as arrays for `unnest`.
#[derive(Default)]
struct Entries {
    ids: Vec<Uuid>,
    dedupe: Vec<Vec<u8>>,
    people: Vec<Option<Uuid>>,
    addresses: Vec<Option<String>>,
    hashes: Vec<Option<Vec<u8>>>,
    unusable: Vec<bool>,
}

/// Where a group's messages have got to. Each message has one status, so these add up.
///
/// The counts include the messages that [clean-up](crate::SendSettings::history_days)
/// has deleted, so the answer is the same before and after. They name nobody, so they
/// outlive the people they count: erasing someone changes no count.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GroupCounts {
    counts: Vec<(String, Option<String>, i64)>,
    /// How many messages had any counted link opened at least once, by anyone or
    /// anything. A mail scanner that opens links counts too, so this is not how many
    /// people read or clicked. Opening links again changes nothing. It does not fall
    /// when a click record expires or someone is deleted, because a bare count names
    /// nobody.
    pub clicked: i64,
    /// How many in-app messages were read. A read message is still `Sent`, so this is
    /// a part of [`of`](Self::of)`(Sent)`, not another status. It stays when the message
    /// is deleted, and is 0 for a group of emails.
    pub read: i64,
}

impl GroupCounts {
    /// How many messages have this status now. A message moves on: one that was `Sent`
    /// is later `Delivered` or `Bounced`, if the provider tells us.
    pub fn of(&self, status: MessageStatus) -> i64 {
        self.sum(|word, _| word == status.as_str())
    }

    /// How many have this status for this reason, such as `Skipped` and
    /// `address_unusable`, or `Cancelled` and `erased`.
    pub fn because(&self, status: MessageStatus, reason: &str) -> i64 {
        self.sum(|word, why| word == status.as_str() && why == Some(reason))
    }

    /// Everyone who was handed over, whatever became of their message.
    pub fn total(&self) -> i64 {
        self.sum(|_, _| true)
    }

    fn sum(&self, wanted: impl Fn(&str, Option<&str>) -> bool) -> i64 {
        let rows = self.counts.iter();
        rows.filter(|(status, reason, _)| wanted(status, reason.as_deref()))
            .map(|(_, _, count)| count)
            .sum()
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

    /// Hand over everyone who is to get one message, such as a campaign's whole audience.
    /// It commits or rolls back with the caller's own change, and after that needs nothing
    /// more: the group's own job queues and sends it. Tens of thousands are fine.
    ///
    /// `group` is the product's own ID for it, such as the campaign's. It has one list, so
    /// handing one over again changes nothing. Each person gets one message, however often
    /// they are named. `who` is as for [`OptionalMessage::new`]. Who may be sent this, and at
    /// what address, is checked again just before each message goes.
    ///
    /// Make it the only call here in its transaction, and commit soon after it. Until then a
    /// deletion of anyone waits, and so does handing over any other group. Nobody's code does.
    ///
    /// # Errors
    ///
    /// Nothing was saved. `GroupCancelled`: it was cancelled first. `Expired`: the
    /// campaign started over 30 days ago or before a restore, or its end has passed.
    /// `Busy`: a deletion or another group's list took over 5 seconds to commit, so hand it
    /// over again.
    pub async fn queue_group(
        &self,
        conn: &mut PgConnection,
        group: Uuid,
        message: &GroupMessage,
        who: &[Recipient],
    ) -> DeliveryResult<GroupQueued> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.queue_group_in(conn, group, message, who).await;
        entered.leave(conn, result).await
    }

    async fn queue_group_in(
        &self,
        conn: &mut PgConnection,
        group: Uuid,
        message: &GroupMessage,
        who: &[Recipient],
    ) -> DeliveryResult<GroupQueued> {
        let kind = MessageKind::Optional;
        self.can_send_optional()?;
        self.knows(&message.template)?;
        let keys = self.live_keys(conn).await?;
        let cancelled = lock_group(conn, group).await?;
        let purposes = StoredPurposes::read(conn).await?;
        self.purposes
            .for_new(&purposes, &message.purpose, Channel::Email, Some(kind))?;
        if cancelled {
            return Err(DeliveryError::GroupCancelled);
        }
        let given = who.len() as u64;
        let has_list: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT FROM delivery.message WHERE group_id = $1)")
                .bind(group)
                .fetch_one(&mut *conn)
                .await?;
        if has_list {
            return Ok(GroupQueued {
                repeated: given,
                ..GroupQueued::default()
            });
        }
        let expires_at = self
            .end_of(conn, message.expires_at, message.started_at, kind)
            .await?;

        let mut seen = HashSet::with_capacity(who.len());
        // Each contact under every key, to find a deletion of theirs.
        let (mut contacts, mut every) = (Vec::new(), Lookup::default());
        for part in who.chunks(SAVE_ROWS) {
            let mut entries = Entries::default();
            for who in part {
                let canonical = who.address.as_ref().map(CanonicalAddress::new);
                let unusable = matches!(canonical, Some(Err(_)));
                let canonical = canonical.and_then(Result::ok);
                let key = key_of(group, who, canonical.as_ref())?;
                if !seen.insert(key.clone()) {
                    continue;
                }
                let id = Uuid::now_v7();
                let hash = canonical.as_ref().map(|address| keys.address(address));
                if let (None, Some(address)) = (who.person, &canonical) {
                    let lookup = keys.address_lookup([address]);
                    contacts.extend(lookup.keys.iter().map(|_| id));
                    every.keys.extend(lookup.keys);
                    every.hashes.extend(lookup.hashes);
                }
                let address = who.address.as_ref().filter(|_| !unusable);
                entries.ids.push(id);
                entries.dedupe.push(keys.dedupe(&key)?.hash().to_vec());
                entries.people.push(who.person);
                entries
                    .addresses
                    .push(address.map(|address| address.email.clone()));
                entries
                    .hashes
                    .push(hash.transpose()?.map(|hash| hash.hash().to_vec()));
                entries.unusable.push(unusable);
            }
            sqlx::query(
                "INSERT INTO delivery.message
                     (id, dedupe_hash, dedupe_key_id, channel, kind, purpose, template_key,
                      template_version, inputs, person_id, address, address_hash,
                      address_key_id, expires_at, status, reason, status_at, group_id,
                      source_id)
                 SELECT id, dedupe, $7, 'email', 'optional', $9, $10, $11, $12, person, address,
                     hash, CASE WHEN hash IS NOT NULL THEN $8 END, $13,
                     CASE WHEN unusable THEN 'skipped' ELSE 'listed' END,
                     CASE WHEN unusable THEN $14 END, clock_timestamp(), $15, $16
                 FROM unnest($1::uuid[], $2::bytea[], $3::uuid[], $4::text[], $5::bytea[],
                     $6::bool[]) AS e (id, dedupe, person, address, hash, unusable)",
            )
            .bind(&entries.ids)
            .bind(&entries.dedupe)
            .bind(&entries.people)
            .bind(&entries.addresses)
            .bind(&entries.hashes)
            .bind(&entries.unusable)
            .bind(keys.current_id(KeyUse::Dedupe)?)
            .bind(keys.current_id(KeyUse::Address)?)
            .bind(&message.purpose)
            .bind(&message.template.key)
            .bind(&message.template.version)
            .bind(&message.template.inputs)
            .bind(expires_at)
            .bind(UNUSABLE)
            .bind(group)
            .bind(&message.source_id)
            .execute(&mut *conn)
            .await?;
        }

        // Last, so that a deletion waits only for what is left. One that starts later sees
        // these rows, and this sees every other.
        lock_list(conn).await?;
        leave_out_erased(conn, group, message.started_at, &contacts, &every).await?;
        let (queued, erased, unusable): (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE status = 'listed'),
                 count(*) FILTER (WHERE status = 'cancelled'),
                 count(*) FILTER (WHERE status = 'skipped')
             FROM delivery.message WHERE group_id = $1",
        )
        .bind(group)
        .fetch_one(&mut *conn)
        .await?;
        if queued > 0 {
            wake_group(conn, group, None, Duration::ZERO).await?;
        }
        Ok(GroupQueued {
            queued: queued.unsigned_abs(),
            repeated: given - seen.len() as u64,
            erased: erased.unsigned_abs(),
            unusable: unusable.unsigned_abs(),
        })
    }

    /// Stop a group for good, and return how many waiting messages that ended. It may
    /// come before the list is handed over, or while it is being queued.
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
        let keys = self.live_keys(conn).await?;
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
        let waiting: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message WHERE group_id = $1 AND status IN ('listed', 'queued', 'sending')
             ORDER BY id FOR NO KEY UPDATE",
        )
        .bind(group)
        .fetch_all(&mut *conn)
        .await?;
        join_erased(conn, self.settings.delete_guard.as_deref(), &keys, &waiting).await?;
        let cancelled: Vec<Cancelled> = sqlx::query_as(
            "WITH waiting AS (
                 SELECT m.id, EXISTS (
                     SELECT FROM delivery.attempt a
                     WHERE a.message_id = m.id AND a.outcome = 'unknown') AS doubt
                 FROM delivery.message m WHERE m.group_id = $1 AND m.status IN ('listed', 'queued')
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

    /// Where a group's messages have got to. All zero for a group with no list.
    ///
    /// It counts live messages and the totals kept from deleted ones together, in one
    /// statement, so a message is never in both or in neither.
    pub async fn group_counts(
        &self,
        conn: &mut PgConnection,
        group: Uuid,
    ) -> DeliveryResult<GroupCounts> {
        let mut counts = self.group_counts_for(conn, &[group]).await?;
        Ok(counts.remove(&group).expect("asked for it"))
    }

    /// [`group_counts`](Self::group_counts) for several groups with one query, such as a
    /// page of campaigns. Every group asked for is in the answer, all zero if it has no
    /// list. Pass a page, not every group there is.
    pub async fn group_counts_for(
        &self,
        conn: &mut PgConnection,
        groups: &[Uuid],
    ) -> DeliveryResult<BTreeMap<Uuid, GroupCounts>> {
        let rows: Vec<(Uuid, String, Option<String>, i64, i64, i64)> = sqlx::query_as(
            "SELECT group_id, status, nullif(reason, ''), sum(count)::bigint,
                    sum(clicked)::bigint, sum(read)::bigint
             FROM (
                 SELECT group_id, status, coalesce(reason, '') AS reason, count(*) AS count,
                        count(*) FILTER (WHERE clicked) AS clicked,
                        count(*) FILTER (WHERE read_at IS NOT NULL) AS read
                 FROM delivery.message WHERE group_id = ANY($1)
                 GROUP BY group_id, status, reason
                 UNION ALL
                 SELECT group_id, status, reason, count, clicked, read
                 FROM delivery.group_total WHERE group_id = ANY($1)
             ) AS parts
             GROUP BY group_id, status, reason",
        )
        .bind(groups)
        .fetch_all(conn)
        .await?;
        let mut all: BTreeMap<Uuid, GroupCounts> = groups
            .iter()
            .map(|group| {
                let none = GroupCounts {
                    counts: Vec::new(),
                    clicked: 0,
                    read: 0,
                };
                (*group, none)
            })
            .collect();
        for (group, status, reason, count, clicked, read) in rows {
            let totals = all.get_mut(&group).expect("asked for it");
            totals.counts.push((status, reason, count));
            totals.clicked += clicked;
            totals.read += read;
        }
        // The same answer whatever order Postgres grouped the rows in.
        all.values_mut()
            .for_each(|totals| totals.counts.sort_unstable());
        Ok(all)
    }

    /// Who will not get a group's message, and who may not have: `Skipped`, `Cancelled`,
    /// `Expired`, `Failed` and `Unknown`. At most 200, in order of ID. Pass the last ID as
    /// `after` for the next. Read it once nothing is `Listed`, `Queued` or `Sending`, or
    /// some may be added behind you.
    ///
    /// It lists people, so it returns fewer once [clean-up](crate::SendSettings::history_days)
    /// has deleted old messages, and nobody after an erasure. The counts in
    /// [`group_counts`](Self::group_counts) keep the totals; this list does not.
    pub async fn group_left_out(
        &self,
        conn: &mut PgConnection,
        group: Uuid,
        after: Option<Uuid>,
    ) -> DeliveryResult<Vec<LeftOut>> {
        type Row = (Uuid, Option<Uuid>, Option<String>, String, Option<String>);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, CASE WHEN erasure_id IS NULL THEN person_id END,
                 CASE WHEN erasure_id IS NULL THEN address END, status, reason
             FROM delivery.message
             WHERE group_id = $1 AND ($2::uuid IS NULL OR id > $2)
                 AND status IN ('skipped', 'cancelled', 'expired', 'failed', 'unknown')
             ORDER BY id LIMIT $3",
        )
        .bind(group)
        .bind(after)
        .bind(LEFT_OUT_ROWS)
        .fetch_all(conn)
        .await?;
        let mut all = Vec::with_capacity(rows.len());
        for (message_id, person_id, address, status, reason) in rows {
            let address = address.map(EmailAddress::new).transpose();
            all.push(LeftOut {
                message_id,
                person_id,
                address: address.map_err(|_| crate::AddressError)?,
                status: MessageStatus::parse(&status).unwrap_or(MessageStatus::Unknown),
                reason,
            });
        }
        Ok(all)
    }

    /// Queue the next part of a group's list, unless enough of it waits already, and end
    /// what can no longer go. Whether that changed anything.
    async fn queue_part(&self, group: Uuid) -> DeliveryResult<bool> {
        let mut tx = begin(&self.pool).await?;
        let conn = &mut *tx;
        // Nothing follows in this transaction, so its lock limit can stay.
        let _entered = enter(conn, Isolation::ReadCommitted).await?;
        // It keeps a restore release out.
        let keys = self.live_keys(conn).await?;
        if is_held(conn, MessageKind::Optional, self.settings.restore).await? {
            return Ok(false);
        }
        let enough: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT FROM delivery.message
                 WHERE group_id = $1 AND status = 'queued'
                     AND coalesce(not_before <= clock_timestamp(), TRUE)
                 OFFSET $2 - 1)",
        )
        .bind(group)
        .bind(SLICE_ROWS)
        .fetch_one(&mut *conn)
        .await?;
        if enough {
            return Ok(false);
        }
        // In no order, so that entries that cannot be ended do not keep out the rest. No
        // person's lock is needed: a deletion or a cancel waits for these rows, and ends
        // them whichever of the two states they are in.
        let part: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT id, expires_at <= clock_timestamp()
             FROM delivery.message
             WHERE id = ANY(ARRAY(
                 SELECT id FROM delivery.message
                 WHERE group_id = $1 AND status = 'listed' ORDER BY random() LIMIT $2))
                 AND status = 'listed'
             ORDER BY id FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(group)
        .bind(PART_ROWS)
        .fetch_all(&mut *conn)
        .await?;
        // Nobody is queued after asking to be deleted.
        let ids: Vec<_> = part.iter().map(|(id, _)| *id).collect();
        let gone = erased_contacts(conn, &keys, &ids).await?;
        let (mut go, mut over) = (Vec::new(), Vec::new());
        for (id, expired) in part {
            if gone.iter().any(|(entry, _)| *entry == id) {
                over.push((id, MessageStatus::Cancelled, Some(ERASED)));
            } else if expired {
                over.push((id, MessageStatus::Expired, None));
            } else {
                go.push(id);
            }
        }
        sqlx::query(
            "UPDATE delivery.message SET status = 'queued', status_at = clock_timestamp()
             WHERE id = ANY($1)",
        )
        .bind(&go)
        .execute(&mut *conn)
        .await?;
        tx.commit().await?;
        let mut changed = !go.is_empty();
        // One at a time, so that an error in the product keeps back only its own.
        for (id, status, reason) in over {
            if self.settings.shutdown.is_signaled() || send_is_due(&self.pool).await? {
                break;
            }
            match caught(self.end_entry(id, status, reason)).await {
                Ok(()) => changed = true,
                Err(error) => tracing::warn!(message_id = %id, %error, "an entry was not ended"),
            }
        }
        Ok(changed)
    }

    async fn end_entry(
        &self,
        id: Uuid,
        status: MessageStatus,
        reason: Option<&str>,
    ) -> DeliveryResult<()> {
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(&mut tx).await?;
        if is_held(&mut tx, MessageKind::Optional, self.settings.restore).await? {
            return Ok(());
        }
        let own: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message WHERE id = $1 AND status = 'listed'
             FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if own.is_none() {
            return Ok(());
        }
        join_erased(&mut tx, self.settings.delete_guard.as_deref(), &keys, &[id]).await?;
        if let Some(entry) = Stored::read(&mut tx, id).await? {
            self.end(&mut tx, &entry, status, reason).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Send some of a group's messages, then leave the rest to a new job, so that
    /// everything more urgent goes first.
    pub(crate) async fn send_group(&self, group: Uuid, job: Uuid) -> DeliveryResult<()> {
        let started = Instant::now();
        let mut queued = false;
        if !self.settings.shutdown.is_signaled() {
            queued = match caught(self.queue_part(group)).await {
                Ok(queued) => queued,
                Err(error) => {
                    // What is queued already can still go.
                    tracing::warn!(group_id = %group, %error, "a part of a list was not queued");
                    false
                }
            };
        }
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
            "SELECT EXISTS (
                 SELECT FROM delivery.message
                 WHERE id = ANY($2) AND NOT (status = 'queued'
                     AND coalesce(not_before <= clock_timestamp(), TRUE))),
             EXISTS (
                 SELECT FROM delivery.message
                 WHERE group_id = $1 AND (status = 'listed' OR (status = 'queued'
                     AND coalesce(not_before <= clock_timestamp(), TRUE))))",
        )
        .bind(group)
        .bind(&tried)
        .fetch_one(&self.pool)
        .await?;
        if (moved || queued) && left {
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

/// One message for each person in a group, however they are named.
fn key_of(
    group: Uuid,
    who: &Recipient,
    canonical: Option<&CanonicalAddress>,
) -> DeliveryResult<String> {
    let who = match (who.person, canonical, &who.address) {
        (Some(person), ..) => format!("person:{person}"),
        (None, Some(address), _) => {
            format!("contact:{}", String::from_utf8_lossy(address.as_bytes()))
        }
        (None, None, Some(unusable)) => format!("unusable:{}", unusable.email),
        (None, None, None) => return Err(DeliveryError::NoAddress),
    };
    Ok(format!("underlay:group:{group}:{who}"))
}

/// Clear the rows of everyone who is deleted, and put them in the erasure. The list lock
/// keeps new erasures out. `contacts` names the row for each hash in `every`.
async fn leave_out_erased(
    conn: &mut PgConnection,
    group: Uuid,
    started_at: DateTime<Utc>,
    contacts: &[Uuid],
    every: &Lookup,
) -> DeliveryResult<()> {
    // A contact who came back is somebody new, so for them only an erasure from after the
    // start of the campaign counts.
    sqlx::query(
        "WITH erased AS (
             SELECT m.id, e.id AS erasure
             FROM delivery.message m JOIN delivery.erasure e ON e.person_id = m.person_id
             WHERE m.group_id = $1
             UNION ALL
             (SELECT DISTINCT ON (g.id) g.id, e.id
             FROM unnest($4::uuid[], $5::text[], $6::bytea[]) AS g (id, key, hash)
             JOIN delivery.erasure_address a
                 ON a.address_key_id = g.key AND a.address_hash = g.hash
             JOIN delivery.erasure e ON e.id = a.erasure_id AND e.started_at >= $3
             ORDER BY g.id, e.started_at DESC, e.id)
         )
         UPDATE delivery.message m
         SET status = 'cancelled', reason = $2, status_at = clock_timestamp(),
             erasure_id = erased.erasure, forgotten_at = clock_timestamp(), person_id = NULL,
             address = NULL, inputs = NULL
         FROM erased WHERE m.id = erased.id",
    )
    .bind(group)
    .bind(ERASED)
    .bind(started_at)
    .bind(contacts)
    .bind(&every.keys)
    .bind(&every.hashes)
    .execute(conn)
    .await?;
    Ok(())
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
