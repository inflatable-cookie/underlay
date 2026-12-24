//! Deleting old events and (once Q-012 is settled) old payments. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#personal-data-and-deleting-a-person).
//!
//! Each batch asks first whether a legal hold keeps the rows. It asks about
//! everyone, so one person's hold pauses all of it. An event can name nobody, and
//! might be theirs.
//!
//! Batches lock rows in contract order (events, subscriptions, payments) with
//! `SKIP LOCKED`, so live events never wait for clean-up and two runs at once
//! do not block each other.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use underlay_db::{ask_before_delete, DeleteRefused};
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::people::LINK;
use crate::start::BEGIN;
use crate::{jobs, locks, rows, Payments};

/// Audit actions that also tell catch-up what has been removed.
pub(crate) const EVENTS_CLEANED: &str = "payments.events_cleaned";
pub(crate) const PAYMENTS_REMOVED: &str = "payments.old_payments_removed";

/// Rows examined in one transaction before committing and yielding.
pub(crate) const CLEAN_UP_BATCH: i64 = 500;

/// What [`Payments::remove_old_payments`] deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Removed {
    pub payments: u64,
    #[cfg(feature = "subscriptions")]
    pub subscriptions: u64,
}

/// Progress of an event clean-up run across batches.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CleanUpJob {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<(DateTime<Utc>, Uuid)>,
}

/// Cutoffs before which catch-up must not re-insert removed items.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RemovedBefore {
    pub applied_events: DateTime<Utc>,
    pub ignored_events: DateTime<Utc>,
    pub payments: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct CandidateEvent {
    id: Uuid,
    account_id: Uuid,
    status: String,
    payment_id: Option<Uuid>,
    subscription_id: Option<Uuid>,
    received_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct AccountState {
    id: Uuid,
    held: bool,
    restore_number: i32,
    retired: bool,
    caught_up_to: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct RowState {
    id: Uuid,
    ok: bool,
    applied_read_at: Option<DateTime<Utc>>,
}

fn days_ago(now: DateTime<Utc>, days: u32) -> DateTime<Utc> {
    now - Duration::days(i64::from(days))
}

impl Payments {
    /// Ask before this transaction locks a row. A hold placed after it waits for the
    /// transaction to end.
    async fn ask_for_everyone(&self, conn: &mut PgConnection) -> PaymentResult<()> {
        let guard = self.inner.delete_guard.as_deref();
        Ok(ask_before_delete(guard, conn, LINK, None).await?)
    }

    /// Delete payments older than [`KeepSettings::payments_days`](crate::KeepSettings::payments_days),
    /// with everything that belongs to them, and final subscriptions that are
    /// that old and have no payment left. Works in batches.
    ///
    /// Stays off until Q-012 is settled. Nothing schedules this call.
    ///
    /// # Errors
    ///
    /// [`PaymentError::NotNow`] while a hold keeps any payment link, or nobody can
    /// say whether one does. Batches that finished before it stay deleted.
    ///
    /// [`PaymentError::CleanupDisabled`] while
    /// [`KeepSettings::remove_old_payments`](crate::KeepSettings::remove_old_payments)
    /// is `false`.
    pub async fn remove_old_payments(&self) -> PaymentResult<Removed> {
        self.remove_old_payments_batched(CLEAN_UP_BATCH).await
    }

    pub(crate) async fn remove_old_payments_batched(&self, batch: i64) -> PaymentResult<Removed> {
        if !self.inner.keep.remove_old_payments {
            return Err(PaymentError::CleanupDisabled);
        }
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&self.inner.pool)
            .await?;
        let cutoff = days_ago(now, self.inner.keep.payments_days);
        let mut removed = Removed::default();

        let mut after = Uuid::nil();
        loop {
            let (count, next) = self.remove_payment_batch(after, cutoff, batch).await?;
            removed.payments += count;
            let Some(next) = next else { break };
            after = next;
            tokio::task::yield_now().await;
        }

        #[cfg(feature = "subscriptions")]
        {
            let mut after = Uuid::nil();
            loop {
                let (count, next) = self.remove_subscription_batch(after, cutoff, batch).await?;
                removed.subscriptions += count;
                let Some(next) = next else { break };
                after = next;
                tokio::task::yield_now().await;
            }
        }
        Ok(removed)
    }

    async fn remove_payment_batch(
        &self,
        after: Uuid,
        cutoff: DateTime<Utc>,
        batch: i64,
    ) -> PaymentResult<(u64, Option<Uuid>)> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        self.ask_for_everyone(&mut tx).await?;
        let has_subscriptions = rows::has_subscription_table(&mut tx).await?;

        let candidates: Vec<Uuid> = sqlx::query_scalar(
            "SELECT p.id FROM payment.payment p
             WHERE p.id > $1 AND p.status IN ('paid', 'ended')
                 AND GREATEST(
                     COALESCE(p.paid_at, p.created_at),
                     COALESCE((SELECT max(r.requested_at) FROM payment.refund r
                               WHERE r.payment_id = p.id), '-infinity'::timestamptz),
                     COALESCE((SELECT max(d.opened_at) FROM payment.dispute d
                               WHERE d.payment_id = p.id), '-infinity'::timestamptz)
                 ) < $2
             ORDER BY p.id LIMIT $3",
        )
        .bind(after)
        .bind(cutoff)
        .bind(batch)
        .fetch_all(&mut *tx)
        .await?;
        if candidates.is_empty() {
            return Ok((0, None));
        }
        let next = (i64::try_from(candidates.len()).ok() == Some(batch))
            .then(|| *candidates.last().unwrap());

        // Include merged_into children so we lock them before deciding on their parent.
        let mut scope: Vec<Uuid> = sqlx::query_scalar(
            "WITH RECURSIVE tree(id) AS (
                 SELECT unnest($1::uuid[])
                 UNION
                 SELECT p.id FROM payment.payment p JOIN tree t ON p.merged_into = t.id
             )
             SELECT id FROM tree ORDER BY id",
        )
        .bind(&candidates)
        .fetch_all(&mut *tx)
        .await?;

        // Lock order 1: events. Skip any payment with an event held by another worker.
        let locked_events: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM payment.provider_event
             WHERE payment_id = ANY($1) ORDER BY id FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(&scope)
        .fetch_all(&mut *tx)
        .await?;
        let busy_events: HashSet<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT payment_id FROM payment.provider_event
             WHERE payment_id = ANY($1) AND id <> ALL($2)",
        )
        .bind(&scope)
        .bind(&locked_events)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();
        scope.retain(|id| !busy_events.contains(id));

        // Lock order 5: subscriptions linked to these payments.
        if has_subscriptions && !scope.is_empty() {
            let locked_subs: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM payment.subscription
                 WHERE id IN (
                     SELECT subscription_id FROM payment.subscription_payment
                     WHERE payment_id = ANY($1)
                     UNION
                     SELECT id FROM payment.subscription WHERE latest_payment_id = ANY($1)
                 )
                 ORDER BY id FOR NO KEY UPDATE SKIP LOCKED",
            )
            .bind(&scope)
            .fetch_all(&mut *tx)
            .await?;
            let busy_subs: HashSet<Uuid> = sqlx::query_scalar(
                "SELECT DISTINCT sp.payment_id FROM payment.subscription_payment sp
                 WHERE sp.payment_id = ANY($1) AND sp.subscription_id <> ALL($2)
                 UNION
                 SELECT DISTINCT s.latest_payment_id FROM payment.subscription s
                 WHERE s.latest_payment_id = ANY($1) AND s.id <> ALL($2)",
            )
            .bind(&scope)
            .bind(&locked_subs)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
            scope.retain(|id| !busy_subs.contains(id));
        }

        if scope.is_empty() {
            return Ok((0, next));
        }

        // Lock order 6: payments.
        let locked: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM payment.payment
             WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(&scope)
        .fetch_all(&mut *tx)
        .await?;
        if locked.is_empty() {
            return Ok((0, next));
        }

        // Look again under lock: only finalized payments past cutoff with nothing open.
        let mut eligible: Vec<(Uuid, Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT p.id, p.account_id, p.merged_into FROM payment.payment p
             WHERE p.id = ANY($1)
                 AND p.status IN ('paid', 'ended')
                 AND GREATEST(
                     COALESCE(p.paid_at, p.created_at),
                     COALESCE((SELECT max(r.requested_at) FROM payment.refund r
                               WHERE r.payment_id = p.id), '-infinity'::timestamptz),
                     COALESCE((SELECT max(d.opened_at) FROM payment.dispute d
                               WHERE d.payment_id = p.id), '-infinity'::timestamptz)
                 ) < $2
                 AND NOT EXISTS (
                     SELECT 1 FROM payment.refund r
                     WHERE r.payment_id = p.id
                         AND r.status NOT IN ('succeeded', 'failed', 'cancelled')
                 )
                 AND NOT EXISTS (
                     SELECT 1 FROM payment.dispute d
                     WHERE d.payment_id = p.id
                         AND d.status NOT IN ('won', 'lost', 'closed')
                 )",
        )
        .bind(&locked)
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await?;

        // Drop any payment that still has a merged_into child not in the eligible set.
        let mut eligible_ids: HashSet<Uuid> = eligible.iter().map(|(id, ..)| *id).collect();
        loop {
            let blocked: HashSet<Uuid> = sqlx::query_scalar(
                "SELECT DISTINCT merged_into FROM payment.payment
                 WHERE merged_into = ANY($1) AND id <> ALL($1)",
            )
            .bind(eligible_ids.iter().copied().collect::<Vec<_>>())
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
            if blocked.is_empty() {
                break;
            }
            for id in blocked {
                eligible_ids.remove(&id);
            }
        }
        eligible.retain(|(id, ..)| eligible_ids.contains(id));

        // Delete leaves before parents so merged_into cascades never distort counts.
        // Record any recently-occurred events that will cascade-delete so catch-up
        // never brings them back.
        let mut counts: BTreeMap<Uuid, (u64, Vec<String>)> = BTreeMap::new();
        let mut total = 0u64;
        while !eligible.is_empty() {
            let parents: HashSet<Uuid> = eligible
                .iter()
                .filter_map(|(_, _, parent)| *parent)
                .collect();
            let leaves: Vec<Uuid> = eligible
                .iter()
                .filter(|(id, ..)| !parents.contains(id))
                .map(|(id, ..)| *id)
                .collect();
            if leaves.is_empty() {
                break;
            }
            let gone_events: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT account_id, event_id FROM payment.provider_event
                 WHERE payment_id = ANY($1) AND occurred_at >= $2",
            )
            .bind(&leaves)
            .bind(cutoff)
            .fetch_all(&mut *tx)
            .await?;
            for (account, event_id) in gone_events {
                counts.entry(account).or_default().1.push(event_id);
            }
            let deleted: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "DELETE FROM payment.payment WHERE id = ANY($1) RETURNING id, account_id",
            )
            .bind(&leaves)
            .fetch_all(&mut *tx)
            .await?;
            let gone: HashSet<Uuid> = deleted.iter().map(|(id, _)| *id).collect();
            for (_, account) in deleted {
                counts.entry(account).or_default().0 += 1;
                total += 1;
            }
            eligible.retain(|(id, ..)| !gone.contains(id));
        }

        for (account, (count, event_ids)) in counts {
            if count == 0 {
                continue;
            }
            let mut details = json!({ "before": cutoff, "payments": count });
            if !event_ids.is_empty() {
                details["event_ids"] = json!(event_ids);
            }
            self.audit(
                &mut tx,
                (crate::start::ACCOUNT, account),
                crate::Actor::System,
                PAYMENTS_REMOVED,
                details,
            )
            .await?;
        }
        tx.commit().await?;
        Ok((total, next))
    }

    #[cfg(feature = "subscriptions")]
    async fn remove_subscription_batch(
        &self,
        after: Uuid,
        cutoff: DateTime<Utc>,
        batch: i64,
    ) -> PaymentResult<(u64, Option<Uuid>)> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        self.ask_for_everyone(&mut tx).await?;
        if !rows::has_subscription_table(&mut tx).await? {
            return Ok((0, None));
        }
        let mut candidates: Vec<Uuid> = sqlx::query_scalar(
            "SELECT s.id FROM payment.subscription s
             WHERE s.id > $1
                 AND s.status IN ('canceled', 'incomplete_expired', 'never_started')
                 AND COALESCE(s.ended_at, s.created_at) < $2
                 AND s.latest_payment_id IS NULL
                 AND NOT EXISTS (
                     SELECT 1 FROM payment.subscription_payment sp WHERE sp.subscription_id = s.id
                 )
             ORDER BY s.id LIMIT $3",
        )
        .bind(after)
        .bind(cutoff)
        .bind(batch)
        .fetch_all(&mut *tx)
        .await?;
        if candidates.is_empty() {
            return Ok((0, None));
        }
        let next = (i64::try_from(candidates.len()).ok() == Some(batch))
            .then(|| *candidates.last().unwrap());

        // Lock order 1: events linked to these subscriptions.
        let locked_events: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM payment.provider_event
             WHERE subscription_id = ANY($1) ORDER BY id FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(&candidates)
        .fetch_all(&mut *tx)
        .await?;
        let busy_events: HashSet<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT subscription_id FROM payment.provider_event
             WHERE subscription_id = ANY($1) AND id <> ALL($2)",
        )
        .bind(&candidates)
        .bind(&locked_events)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();
        candidates.retain(|id| !busy_events.contains(id));
        if candidates.is_empty() {
            return Ok((0, next));
        }

        // Lock order 5: subscriptions, then look again before deleting.
        let deletable: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM payment.subscription
             WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(&candidates)
        .fetch_all(&mut *tx)
        .await?;
        let mut counts: BTreeMap<Uuid, (u64, Vec<String>)> = BTreeMap::new();
        let gone_events: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT e.account_id, e.event_id FROM payment.provider_event e
             JOIN payment.subscription s ON s.id = e.subscription_id
             WHERE s.id = ANY($1)
                 AND s.status IN ('canceled', 'incomplete_expired', 'never_started')
                 AND COALESCE(s.ended_at, s.created_at) < $2
                 AND s.latest_payment_id IS NULL
                 AND NOT EXISTS (
                     SELECT 1 FROM payment.subscription_payment sp WHERE sp.subscription_id = s.id
                 )
                 AND e.occurred_at >= $2",
        )
        .bind(&deletable)
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await?;
        for (account, event_id) in gone_events {
            counts.entry(account).or_default().1.push(event_id);
        }
        let deleted: Vec<Uuid> = sqlx::query_scalar(
            "DELETE FROM payment.subscription s
             WHERE s.id = ANY($1)
                 AND s.status IN ('canceled', 'incomplete_expired', 'never_started')
                 AND COALESCE(s.ended_at, s.created_at) < $2
                 AND s.latest_payment_id IS NULL
                 AND NOT EXISTS (
                     SELECT 1 FROM payment.subscription_payment sp WHERE sp.subscription_id = s.id
                 )
             RETURNING s.account_id",
        )
        .bind(&deletable)
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await?;

        for account in &deleted {
            counts.entry(*account).or_default().0 += 1;
        }
        for (account, (count, event_ids)) in counts {
            if count == 0 {
                continue;
            }
            let mut details = json!({ "before": cutoff, "subscriptions": count });
            if !event_ids.is_empty() {
                details["event_ids"] = json!(event_ids);
            }
            self.audit(
                &mut tx,
                (crate::start::ACCOUNT, account),
                crate::Actor::System,
                PAYMENTS_REMOVED,
                details,
            )
            .await?;
        }
        tx.commit().await?;
        Ok((deleted.len() as u64, next))
    }

    /// Delete one batch of old applied and ignored events, and queue the next
    /// batch if this one was full.
    ///
    /// While a hold is on, the door is shut or the outside log is unread, it deletes
    /// nothing and queues nothing. The next day's run starts again from the oldest.
    pub(crate) async fn run_clean_up(&self, job: CleanUpJob, batch: i64) -> PaymentResult<u64> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        match self.ask_for_everyone(&mut tx).await {
            Err(PaymentError::NotNow(
                DeleteRefused::Held | DeleteRefused::Restoring | DeleteRefused::LogUnread,
            )) => return Ok(0),
            asked => asked?,
        }
        let has_subscriptions = rows::has_subscription_table(&mut tx).await?;
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *tx)
            .await?;
        let applied_cutoff = days_ago(now, self.inner.keep.applied_events_days);
        let ignored_cutoff = days_ago(now, self.inner.keep.ignored_events_days);
        let (after_at, after_id) = job.after.unzip();
        let subscription_col = if has_subscriptions {
            "subscription_id"
        } else {
            "NULL::uuid AS subscription_id"
        };

        // Lock order 1: candidate events.
        let candidates: Vec<CandidateEvent> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT id, account_id, status, payment_id, {subscription_col}, received_at
             FROM payment.provider_event
             WHERE ((status = 'applied' AND settled_at IS NOT NULL AND received_at < $1)
                 OR (status = 'ignored' AND received_at < $2))
                 AND ($3::timestamptz IS NULL OR (received_at, id) > ($3, $4))
             ORDER BY received_at, id LIMIT $5
             FOR NO KEY UPDATE SKIP LOCKED"
        )))
        .bind(applied_cutoff)
        .bind(ignored_cutoff)
        .bind(after_at)
        .bind(after_id)
        .bind(batch)
        .fetch_all(&mut *tx)
        .await?;
        if candidates.is_empty() {
            return Ok(0);
        }
        let next = (i64::try_from(candidates.len()).ok() == Some(batch))
            .then(|| candidates.last().map(|e| (e.received_at, e.id)))
            .flatten();

        // Unlocked read of accounts (never lock an account after an event).
        let account_ids: Vec<Uuid> = candidates.iter().map(|e| e.account_id).collect();
        let accounts: BTreeMap<Uuid, AccountState> = sqlx::query_as(
            "SELECT id, held_since IS NOT NULL AS held, restore_number,
                    retired_at IS NOT NULL AS retired, caught_up_to
             FROM payment.account WHERE id = ANY($1)",
        )
        .bind(&account_ids)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|state: AccountState| (state.id, state))
        .collect();

        // Lock order 5: subscriptions referenced by candidate events.
        let sub_states = if has_subscriptions {
            let sub_ids: Vec<Uuid> = candidates
                .iter()
                .filter_map(|e| e.subscription_id)
                .collect();
            lock_row_states(
                &mut tx,
                &sub_ids,
                "SELECT id, (status IN ('canceled', 'incomplete_expired', 'never_started')
                    AND attention = '{}' AND told_version = version
                    AND read_ticket = applied_ticket) AS ok, applied_read_at
                 FROM payment.subscription
                 WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE SKIP LOCKED",
            )
            .await?
        } else {
            BTreeMap::new()
        };

        // Lock order 6: payments referenced by candidate events.
        let pay_ids: Vec<Uuid> = candidates.iter().filter_map(|e| e.payment_id).collect();
        let pay_states = lock_row_states(
            &mut tx,
            &pay_ids,
            "SELECT p.id, (p.status IN ('paid', 'ended')
                AND p.attention = '{}'
                AND p.told_version = p.version
                AND p.read_ticket = p.applied_ticket
                AND NOT EXISTS (SELECT 1 FROM payment.refund r
                    WHERE r.payment_id = p.id
                        AND r.status NOT IN ('succeeded', 'failed', 'cancelled'))
                AND NOT EXISTS (SELECT 1 FROM payment.dispute d
                    WHERE d.payment_id = p.id
                        AND d.status NOT IN ('won', 'lost', 'closed'))) AS ok,
                p.applied_read_at
             FROM payment.payment p
             WHERE p.id = ANY($1) ORDER BY p.id FOR NO KEY UPDATE SKIP LOCKED",
        )
        .await?;

        let row_allows = |map: &BTreeMap<Uuid, RowState>, id: Option<Uuid>, at: DateTime<Utc>| {
            id.is_none_or(|id| {
                map.get(&id).is_some_and(|state| {
                    state.ok && state.applied_read_at.is_some_and(|read| at <= read)
                })
            })
        };

        let mut to_delete = Vec::new();
        let mut by_account: BTreeMap<Uuid, (bool, bool, u64)> = BTreeMap::new();
        for event in &candidates {
            let Some(account) = accounts.get(&event.account_id) else {
                continue;
            };
            if account.held
                || !self
                    .inner
                    .restore_number
                    .is_released(account.restore_number)
                || (!account.retired && event.received_at >= account.caught_up_to)
            {
                continue;
            }
            if !row_allows(&sub_states, event.subscription_id, event.received_at)
                || !row_allows(&pay_states, event.payment_id, event.received_at)
            {
                continue;
            }
            to_delete.push(event.id);
            let entry = by_account.entry(event.account_id).or_default();
            if event.status == "applied" {
                entry.0 = true;
            } else {
                entry.1 = true;
            }
            entry.2 += 1;
        }

        let deleted = if to_delete.is_empty() {
            0
        } else {
            sqlx::query("DELETE FROM payment.provider_event WHERE id = ANY($1)")
                .bind(&to_delete)
                .execute(&mut *tx)
                .await?
                .rows_affected()
        };
        for (account, (did_applied, did_ignored, count)) in by_account {
            let mut details = json!({ "deleted": count });
            if did_applied {
                details["applied_before"] = json!(applied_cutoff);
            }
            if did_ignored {
                details["ignored_before"] = json!(ignored_cutoff);
            }
            self.audit(
                &mut tx,
                (crate::start::ACCOUNT, account),
                crate::Actor::System,
                EVENTS_CLEANED,
                details,
            )
            .await?;
        }
        if let Some(after) = next {
            jobs::queue_clean_up(&mut tx, CleanUpJob { after: Some(after) }).await?;
        }
        tx.commit().await?;
        Ok(deleted)
    }

    /// Queue event clean-up once a day if none is waiting or running.
    /// Never schedules `remove_old_payments`.
    pub(crate) async fn sweep_clean_up(&self) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let got: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(jobs::CLEAN_UP)
                .fetch_one(&mut *tx)
                .await?;
        if !got {
            return Ok(());
        }
        let due: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (
                 SELECT 1 FROM platform.job
                 WHERE job_type = $1
                     AND (status IN ('pending', 'claimed', 'running')
                         OR finished_at > now() - interval '1 day')
             )",
        )
        .bind(jobs::CLEAN_UP)
        .fetch_one(&mut *tx)
        .await?;
        if due {
            jobs::queue_clean_up(&mut tx, CleanUpJob::default()).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Cutoffs for catch-up so removed events and payments are not brought back.
    pub(crate) async fn removed_before(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        until: DateTime<Utc>,
    ) -> PaymentResult<RemovedBefore> {
        type AuditCutoffs = (
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
        );
        let (applied_audit, ignored_audit, payments_audit): AuditCutoffs =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT
                 max((details->>'applied_before')::timestamptz) FILTER (WHERE action = $1),
                 max((details->>'ignored_before')::timestamptz) FILTER (WHERE action = $1),
                 max((details->>'before')::timestamptz) FILTER (WHERE action = $2)
             FROM {} WHERE resource_id = $3 AND action IN ($1, $2)",
                self.inner.audit.quoted()
            )))
            .bind(EVENTS_CLEANED)
            .bind(PAYMENTS_REMOVED)
            .bind(account)
            .fetch_one(conn)
            .await?;
        let payments = self
            .inner
            .keep
            .remove_old_payments
            .then(|| days_ago(until, self.inner.keep.payments_days))
            .max(payments_audit);
        let applied_events = days_ago(until, self.inner.keep.applied_events_days)
            .max(applied_audit.unwrap_or(DateTime::<Utc>::MIN_UTC))
            .max(payments.unwrap_or(DateTime::<Utc>::MIN_UTC));
        let ignored_events = days_ago(until, self.inner.keep.ignored_events_days)
            .max(ignored_audit.unwrap_or(DateTime::<Utc>::MIN_UTC));
        Ok(RemovedBefore {
            applied_events,
            ignored_events,
            payments,
        })
    }

    /// Which of `event_ids` were cascade-deleted when an old payment or
    /// subscription was removed, even if they occurred recently.
    pub(crate) async fn removed_event_ids(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        event_ids: &[String],
    ) -> PaymentResult<HashSet<String>> {
        if event_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let ids: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT DISTINCT event_id
             FROM {}, jsonb_array_elements_text(details->'event_ids') AS event_id
             WHERE resource_id = $1 AND action = $2
                 AND jsonb_typeof(details->'event_ids') = 'array'
                 AND event_id = ANY($3)",
            self.inner.audit.quoted()
        )))
        .bind(account)
        .bind(PAYMENTS_REMOVED)
        .bind(event_ids)
        .fetch_all(conn)
        .await?;
        Ok(ids.into_iter().collect())
    }
}

async fn lock_row_states(
    conn: &mut PgConnection,
    ids: &[Uuid],
    sql: &'static str,
) -> PaymentResult<BTreeMap<Uuid, RowState>> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<RowState> = sqlx::query_as(sql).bind(ids).fetch_all(conn).await?;
    Ok(rows.into_iter().map(|state| (state.id, state)).collect())
}
