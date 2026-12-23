//! The jobs that read and apply. Each is on the product's own queue.

use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use underlay_jobs::postgres::{JobRepository, RepoError};
use underlay_jobs::{
    Job, JobConfig, JobHandler, JobHandlerError, JobRegistry, ScheduledTaskDefinition,
};
use uuid::Uuid;

use crate::alerts::PaymentProblem;
use crate::error::{PaymentError, PaymentResult};
use crate::picture;
use crate::picture::Seeds;
use crate::read::{Outcome, Reading, OF_SUBSCRIPTION};
use crate::receive::{kind_is_subscription, EventId, StoredEvent};
use crate::rows;
use crate::settings::AccountName;
use crate::start::BEGIN;
use crate::view::{PaymentId, SubscriptionId, Why};
use crate::words::{Attention, EventStatus};
use crate::{locks, subscriptions, Payments};

const EVENT: &str = "payments.event";
const PAYMENT: &str = "payments.payment";
const SWEEP: &str = "payments.sweep";

/// Tries before an event is stuck, if a day has also passed.
const TRIES: i32 = 12;
const LONGEST_WAIT_MINUTES: i32 = 240;
/// How long to leave Stripe alone when it did not answer.
const DOWN_WAIT_MINUTES: i32 = 5;
/// The most jobs one sweep adds, so a long list does not fill the queue.
const SWEEP_LIMIT: i64 = 1000;
const HAND_OVER_LIMIT: i64 = 50;

/// Notes left on an event before its last tries, in case one never returns.
const LAST_TRY: &str = "last_try";
const LAST_LOOK: &str = "last_look";

#[derive(Serialize, Deserialize)]
struct EventJob {
    event: Uuid,
}

#[derive(Serialize, Deserialize)]
struct PaymentJob {
    /// The payment, or the subscription.
    payment: Uuid,
    /// Read it again even if every read asked for was applied.
    read: bool,
    #[serde(default)]
    is_subscription: bool,
}

/// One call may ask Stripe many things, each within its own limit.
fn config() -> JobConfig {
    JobConfig::with_retries(5).with_timeout(300)
}

async fn queue(
    conn: &mut PgConnection,
    job: &str,
    payload: &impl Serialize,
    at: Option<DateTime<Utc>>,
) -> PaymentResult<()> {
    let payload = serde_json::to_value(payload)
        .map_err(|_| PaymentError::Invalid("a job could not be written down"))?;
    JobRepository::enqueue_in_tx(conn, job, &payload, &config(), at)
        .await
        .map_err(|error| match error {
            RepoError::Database(error) => error.into(),
            _ => PaymentError::Busy,
        })?;
    Ok(())
}

pub(crate) async fn queue_event(
    conn: &mut PgConnection,
    event: EventId,
    at: Option<DateTime<Utc>>,
) -> PaymentResult<()> {
    queue(conn, EVENT, &EventJob { event: event.0 }, at).await
}

pub(crate) async fn queue_read(conn: &mut PgConnection, payment: PaymentId) -> PaymentResult<()> {
    let job = PaymentJob {
        payment: payment.0,
        read: true,
        is_subscription: false,
    };
    queue(conn, PAYMENT, &job, None).await
}

#[cfg(feature = "subscriptions")]
pub(crate) async fn queue_subscription(
    conn: &mut PgConnection,
    subscription: SubscriptionId,
) -> PaymentResult<()> {
    let job = PaymentJob {
        payment: subscription.0,
        read: true,
        is_subscription: true,
    };
    queue(conn, PAYMENT, &job, None).await
}

/// The schedule the product must run from [`Stage::Ready`](crate::Stage::Ready) on. It picks up
/// whatever a crash left without a job, and hands events back to old code.
pub fn sweep_task() -> ScheduledTaskDefinition {
    ScheduledTaskDefinition {
        name: SWEEP,
        job_type: SWEEP,
        schedule: "0 */5 * * * *",
        payload: json!({}),
        config: JobConfig::with_retries(1).with_timeout(300),
    }
}

/// When a stage starts, every event it owns that our rows do not include is
/// read, whoever finished it. In [`Stage::Switch`](crate::Stage::Switch), so is every event nobody
/// finished.
///
/// What belongs to a subscription, and was left to old code, is read once we take
/// subscriptions.
pub(crate) async fn take_over(payments: &Payments) -> PaymentResult<()> {
    let mut tx = payments.inner.pool.begin_with(BEGIN).await?;
    let owned = payments.owned();
    if payments.switched().is_some() {
        // Our rows include it, and old code gave up on it. It is ours to finish,
        // or going back would give old code old news.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE payment.provider_event SET status = 'received', updated_at = now()
             WHERE id IN (SELECT id FROM payment.provider_event
                 WHERE {owned} AND status = 'stuck' AND settled_at IS NOT NULL
                     AND coalesce(reason, '') <> 'hook_failed'
                     AND NOT ($1 AND {OF_SUBSCRIPTION})
                 FOR NO KEY UPDATE SKIP LOCKED)"
        )))
        .bind(payments.has_old_subscriptions())
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE payment.provider_event
         SET next_attempt_at = now(), attempts = 0, updated_at = now()
         WHERE id IN (SELECT id FROM payment.provider_event
             WHERE {owned} AND status <> 'ignored'
                 AND ((settled_at IS NULL AND coalesce(reason, '') <> 'accepted'
                         AND ($2 OR NOT starts_with(coalesce(reason, ''), 'old_code')))
                     OR ($1 AND status = 'received'))
             FOR NO KEY UPDATE SKIP LOCKED)"
    )))
    .bind(payments.switched().is_some())
    .bind(payments.takes_subscriptions())
    .execute(&mut *tx)
    .await?;
    // Where old code decides again, nobody waits for the hook.
    for (table, is_left) in [
        (
            "subscription",
            payments.takes_subscriptions() && payments.has_old_subscriptions(),
        ),
        (
            "payment",
            payments.switched().is_none() || payments.has_old_subscriptions(),
        ),
    ] {
        if is_left {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE payment.{table} SET attention = array_remove(attention, 'not_told')
                 WHERE id IN (SELECT id FROM payment.{table} WHERE 'not_told' = ANY(attention)
                     {} ORDER BY id FOR NO KEY UPDATE SKIP LOCKED)",
                if table == "payment" && payments.switched().is_some() {
                    "AND purpose = 'subscription'"
                } else {
                    ""
                }
            )))
            .execute(&mut *tx)
            .await?;
        }
    }
    queue(&mut tx, SWEEP, &json!({}), None).await?;
    tx.commit().await?;
    Ok(())
}

/// A try at one event.
struct Try {
    account: Uuid,
    event_id: String,
    kind: String,
    object_id: String,
    /// Our rows include it, and old code has yet to finish it.
    is_read: bool,
    next: Next,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Try again later if this fails.
    Again(DateTime<Utc>),
    /// Give up if this fails. If the hook is what fails, save the read first.
    Last,
    /// An earlier last try never returned. Save the read without the hook.
    WithoutHook,
}

impl Payments {
    /// Add the handlers for this crate's jobs. The product's worker must run
    /// them, and its scheduler must run [`sweep_task`].
    pub fn register_jobs(&self, registry: &mut JobRegistry) {
        for job in [EVENT, PAYMENT, SWEEP] {
            registry.register(Handler {
                job,
                payments: self.clone(),
            });
        }
    }

    pub(crate) async fn run_event(&self, id: EventId) -> PaymentResult<()> {
        self.product()?;
        let Some(this) = self.begin_try(id).await? else {
            return Ok(());
        };
        let mut result = self
            .apply_event(id, &this, this.next == Next::WithoutHook)
            .await;
        if this.next == Next::Last && matches!(result, Err(PaymentError::Hook(_))) {
            result = self.apply_event(id, &this, true).await;
        }
        match result {
            Ok(()) => self.say_if_stuck(id).await,
            Err(error) => self.end_try(id, &this, &error).await,
        }
    }

    /// Count the try before it is made, so one that kills its worker counts too.
    async fn begin_try(&self, id: EventId) -> PaymentResult<Option<Try>> {
        #[derive(sqlx::FromRow)]
        struct Event {
            account_id: Uuid,
            event_id: String,
            kind: String,
            object_id: Option<String>,
            status: String,
            is_settled: bool,
            reason: Option<String>,
            attempts: i32,
            of_subscription: bool,
            is_due: bool,
            is_old: bool,
        }
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let event: Option<Event> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT account_id, event_id, kind, object_id, status, reason, attempts,
                    settled_at IS NOT NULL AS is_settled, {OF_SUBSCRIPTION} AS of_subscription,
                    coalesce(next_attempt_at <= now() + interval '1 second', FALSE) AS is_due,
                    received_at <= now() - interval '24 hours' AS is_old
             FROM payment.provider_event WHERE id = $1 FOR NO KEY UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        // Not due means that it is done, given up on, or that another job has it.
        let Some(event) = event.filter(|event| event.is_due) else {
            return Ok(None);
        };
        let Some(object_id) = event.object_id else {
            return Ok(None);
        };
        if kind_is_subscription(&event.kind) && !self.takes_subscriptions() {
            // Queued by a later build. It is old code's again.
            return Ok(None);
        }
        let is_received = event.status == EventStatus::Received.as_str();
        if self.switched().is_some() && is_received {
            // New ones wait while an older one is unread. A sweep comes back.
            let hooks = self.hooks(&mut tx, event.account_id).await?;
            let waits = event.of_subscription
                && hooks.subscriptions.is_none()
                && !self.has_old_subscriptions();
            if hooks.payments.is_none() || waits {
                return Ok(None);
            }
        } else if event.is_settled {
            return Ok(None);
        }

        let attempts = event.attempts.saturating_add(1);
        // One found to be a subscription's keeps saying so.
        let old = |reason: &str| reason.strip_prefix("old_code:").map(str::to_owned);
        let reason = event.reason.map(|reason| old(&reason).unwrap_or(reason));
        let reason = reason.as_deref();
        if reason == Some(LAST_LOOK) {
            self.give_up(&mut tx, id, "unfinished").await?;
            tx.commit().await?;
            return self.say_if_stuck(id).await.map(|()| None);
        }
        let is_last = attempts >= TRIES && event.is_old;
        let note = if reason == Some(LAST_TRY) {
            Some(LAST_LOOK)
        } else {
            is_last.then_some(LAST_TRY)
        };
        let shift = u32::try_from(attempts - 1).unwrap_or(0).min(16);
        let wait = 1_i32
            .checked_shl(shift)
            .unwrap_or(LONGEST_WAIT_MINUTES)
            .min(LONGEST_WAIT_MINUTES);
        let at: DateTime<Utc> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "UPDATE payment.provider_event
             SET attempts = $2, next_attempt_at = now() + make_interval(mins => $3),
                 reason = CASE WHEN $4::text IS NULL THEN reason ELSE {} END, updated_at = now()
             WHERE id = $1 RETURNING next_attempt_at",
            reason_of("$4")
        )))
        .bind(id)
        .bind(attempts)
        .bind(wait)
        .bind(note)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(Try {
            account: event.account_id,
            event_id: event.event_id,
            kind: event.kind,
            object_id,
            is_read: event.is_settled && event.of_subscription,
            next: match note {
                Some(LAST_LOOK) => Next::WithoutHook,
                Some(_) => Next::Last,
                None => Next::Again(at),
            },
        }))
    }

    async fn apply_event(&self, id: EventId, this: &Try, skip_hook: bool) -> PaymentResult<()> {
        let (account, live) = self.account_by_id(this.account)?;
        self.confirm(live).await?;
        if this.is_read && self.hands_over_subscriptions() {
            return self.hand_over(this.stored(id, account)).await;
        }
        let is_live = live.mode == crate::Mode::Live;
        let mut seeds = Seeds::default();
        if kind_is_subscription(&this.kind) {
            seeds.subscriptions.push(this.object_id.clone());
        } else {
            let seed = picture::seed(&live.stripe, is_live, &this.kind, &this.object_id).await?;
            seeds.objects.extend(seed);
        }
        let reading = Reading {
            account,
            payment: None,
            subscription: None,
            seeds,
            event: Some((id, this.object_id.clone())),
            why: Why::Event,
            skip_hook,
        };
        let outcome = match self.read(&reading).await {
            Ok(outcome) => outcome,
            Err(error) => {
                // Old code still decides, so it must hear even of what we cannot
                // read. We try again.
                let is_theirs = self.hands_over_subscriptions()
                    && matches!(self.is_for_old_code(&reading).await, Ok(true));
                if is_theirs {
                    self.leave_to_old_code(id, account, this, false).await?;
                }
                return Err(error);
            }
        };
        if matches!(outcome, Outcome::OldCode) {
            return self.leave_to_old_code(id, account, this, true).await;
        }
        if self.hands_over_subscriptions() {
            // Read for ourselves. The old handler still decides, whatever kind
            // of event it is.
            let is_left: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT status IN ('received', 'stuck') AND {OF_SUBSCRIPTION}
                 FROM payment.provider_event WHERE id = $1"
            )))
            .bind(id)
            .fetch_one(&self.inner.pool)
            .await?;
            if is_left {
                return self.hand_over(this.stored(id, account)).await;
            }
        }
        Ok(())
    }

    /// The event is about a subscription, and led to nothing of ours. Say so, and
    /// in Switch run the old handler for it, because nothing else will. If it is
    /// not `is_read`, our own read of it is still to come.
    async fn leave_to_old_code(
        &self,
        id: EventId,
        account: &AccountName,
        this: &Try,
        is_read: bool,
    ) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let status: String = sqlx::query_scalar(
            "UPDATE payment.provider_event
             SET reason = CASE WHEN $4 THEN 'old_code' ELSE 'old_code:unread' END,
                 settled_at = CASE WHEN $3 THEN coalesce(settled_at, now()) ELSE settled_at END,
                 next_attempt_at = CASE WHEN NOT $4 OR ($2 AND status = 'received')
                     THEN next_attempt_at END,
                 updated_at = now()
             WHERE id = $1 RETURNING status",
        )
        .bind(id)
        .bind(self.switched().is_some())
        .bind(is_read && self.takes_subscriptions())
        .bind(is_read)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        if self.switched().is_none() || status == EventStatus::Applied.as_str() {
            return Ok(());
        }
        self.hand_over(this.stored(id, account)).await
    }

    /// Fetch an event from Stripe and give it to the product's old handler, as
    /// if Stripe had just sent it.
    async fn hand_over(&self, event: StoredEvent) -> PaymentResult<()> {
        let live = self.account(&event.account)?;
        let (facts, body) = live.stripe.event_body(&event.event_id).await.found()?;
        let is_same = facts.id == event.event_id
            && facts.kind == event.kind
            && facts.object_id == event.object_id;
        if !is_same {
            return Err(PaymentError::NotOurs);
        }
        self.finish_with(&event, &body, self.product()?.old_handler.as_ref())
            .await
    }

    async fn end_try(&self, id: EventId, this: &Try, error: &PaymentError) -> PaymentResult<()> {
        // Nobody's fault but Stripe's, or our key's, so it does not count.
        let is_down = matches!(
            error,
            PaymentError::StripeUnclear | PaymentError::KeyRefused | PaymentError::AccountUnchecked
        );
        if matches!(error, PaymentError::KeyRefused) {
            let (account, live) = self.account_by_id(this.account)?;
            if live.watch().read_refused(Instant::now()) {
                self.alert(account, PaymentProblem::ReadRefused);
            }
        }
        let code = error.code().trim_start_matches("payments.");
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let again = match this.next {
            _ if is_down => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "UPDATE payment.provider_event
                     SET attempts = greatest(attempts - 1, 0), reason = {}, updated_at = now(),
                         next_attempt_at = now() + make_interval(mins => $3)
                     WHERE id = $1 AND next_attempt_at IS NOT NULL
                     RETURNING next_attempt_at",
                    reason_of("$2")
                )))
                .bind(id)
                .bind(code)
                .bind(DOWN_WAIT_MINUTES)
                .fetch_optional(&mut *tx)
                .await?
            }
            Next::Again(at) => {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE payment.provider_event SET reason = {}, updated_at = now()
                     WHERE id = $1 AND next_attempt_at IS NOT NULL",
                    reason_of("$2")
                )))
                .bind(id)
                .bind(code)
                .execute(&mut *tx)
                .await?;
                Some(at)
            }
            Next::Last | Next::WithoutHook => {
                self.give_up(&mut tx, id, code).await?;
                None
            }
        };
        if let Some(at) = again {
            queue_event(&mut tx, id, Some(at)).await?;
        }
        tx.commit().await?;
        self.say_if_stuck(id).await
    }

    /// Stop trying. An event that old code finished, or still may, keeps its
    /// status: that we could not read it is a matter for [`Payments::moving`].
    async fn give_up(&self, conn: &mut PgConnection, id: EventId, code: &str) -> PaymentResult<()> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE payment.provider_event
             SET reason = {}, next_attempt_at = NULL, updated_at = now(),
                 status = CASE WHEN $3 AND status = 'received' THEN 'stuck' ELSE status END
             WHERE id = $1 AND next_attempt_at IS NOT NULL",
            reason_of("$2")
        )))
        .bind(id)
        .bind(code)
        .bind(self.switched().is_some())
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Tell staff if we have just given up on this event.
    async fn say_if_stuck(&self, id: EventId) -> PaymentResult<()> {
        let stuck: Option<(Uuid, String, String)> = sqlx::query_as(
            "SELECT account_id, event_id, reason FROM payment.provider_event
             WHERE id = $1 AND next_attempt_at IS NULL AND reason IS NOT NULL
                 AND (settled_at IS NULL OR ($2 AND status = 'stuck'))
                 AND reason NOT IN ('old_code', 'accepted', 'no_payment')",
        )
        .bind(id)
        .bind(self.switched().is_some())
        .fetch_optional(&self.inner.pool)
        .await?;
        if let Some((account, event_id, reason)) = stuck {
            let (account, _) = self.account_by_id(account)?;
            self.alert(account, PaymentProblem::EventStuck { event_id, reason });
        }
        Ok(())
    }

    /// Bring one payment up to date: read it if a read was asked for and never
    /// applied, or just tell the product what it has not been told.
    async fn run_payment(&self, job: &PaymentJob, is_last: bool) -> PaymentResult<()> {
        self.product()?;
        if job.is_subscription {
            return self.run_subscription(job, is_last).await;
        }
        let id = PaymentId(job.payment);
        let mut conn = self.inner.pool.acquire().await?;
        let row = match rows::find(&mut conn, id).await {
            Ok(row) => row,
            Err(PaymentError::PaymentUnknown) => return Ok(()),
            Err(error) => return Err(error),
        };
        drop(conn);
        if !job.read && row.read_ticket == row.applied_ticket {
            let result = self.tell_now(id, false).await;
            return match result {
                Err(PaymentError::Hook(_)) if is_last => self.flag_not_told(id).await,
                result => result,
            };
        }
        let mut reading = Reading {
            account: &row.view.account,
            payment: Some(job.payment),
            subscription: None,
            seeds: Seeds::default(),
            event: None,
            why: Why::Event,
            skip_hook: false,
        };
        self.read_or_flag(&mut reading, is_last).await
    }

    /// Read, and if the hook still fails at the last try, save what was read
    /// without it.
    async fn read_or_flag(&self, reading: &mut Reading<'_>, is_last: bool) -> PaymentResult<()> {
        let result = self.read(reading).await;
        if is_last && matches!(result, Err(PaymentError::Hook(_))) {
            reading.skip_hook = true;
            return self.read(reading).await.map(drop);
        }
        result.map(drop)
    }

    async fn run_subscription(&self, job: &PaymentJob, is_last: bool) -> PaymentResult<()> {
        if !self.takes_subscriptions() {
            // Queued by a later build. A sweep brings it back in the next.
            return Ok(());
        }
        let mut conn = self.inner.pool.acquire().await?;
        let mut rows = subscriptions::load(&mut conn, [job.payment], rows::Lock::No).await?;
        drop(conn);
        let Some(row) = rows.remove(&job.payment) else {
            return Ok(());
        };
        if !job.read && row.read_ticket == row.applied_ticket {
            let id = row.view.id;
            let result = self.tell_subscription_now(id, false).await;
            return match result {
                Err(PaymentError::Hook(_)) if is_last => self.flag_subscription_not_told(id).await,
                result => result,
            };
        }
        let mut reading = Reading {
            account: &row.view.account,
            payment: None,
            subscription: Some(job.payment),
            seeds: Seeds::default(),
            event: None,
            why: Why::Event,
            skip_hook: false,
        };
        self.read_or_flag(&mut reading, is_last).await
    }

    /// Tell the product about a subscription it has not been told of. `again`
    /// tells it even so, for support.
    pub(crate) async fn tell_subscription_now(
        &self,
        id: SubscriptionId,
        again: bool,
    ) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let mut row = subscriptions::lock_one(&mut tx, id).await?;
        let (_, live) = self.account_by_id(row.account_id)?;
        let Some(product) = self.hooks(&mut tx, row.account_id).await?.subscriptions else {
            return if again {
                Err(PaymentError::HookOff)
            } else {
                Ok(())
            };
        };
        if again {
            // One behind, so the hook runs. Nothing else sees it.
            row.told_version = row.told_version.min(row.version - 1);
        }
        let why = if again { Why::Support } else { Why::Takeover };
        let latest = rows::load(&mut tx, row.latest, rows::Lock::No).await?;
        let latest = latest.values().next();
        self.tell_subscription(&mut tx, live, product, &mut row, latest, why)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn flag_subscription_not_told(&self, id: SubscriptionId) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let row = subscriptions::lock_one(&mut tx, id).await?;
        let before = subscriptions::SubscriptionRows::from([(id.0, row.clone())]);
        let mut now = before.clone();
        for row in now
            .values_mut()
            .filter(|row| row.told_version < row.version)
        {
            row.set_flag(Attention::NotTold, true);
            subscriptions::save(&mut tx, row).await?;
        }
        tx.commit().await?;
        self.alert_subscriptions(&before, &now);
        Ok(())
    }

    /// Tell the product about a payment it has not been told of. `again` tells
    /// it even so, for support.
    pub(crate) async fn tell_now(&self, id: PaymentId, again: bool) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let (account, mut row) = self.lock_one(&mut tx, id).await?;
        let (_, live) = self.account_by_id(account)?;
        let Some(product) = self.hooks(&mut tx, account).await?.of(&row) else {
            return if again {
                Err(PaymentError::HookOff)
            } else {
                Ok(())
            };
        };
        if again {
            // One behind, so the hook runs. Nothing else sees it.
            row.told_version = row.told_version.min(row.version - 1);
        }
        let why = if again { Why::Support } else { Why::Takeover };
        self.tell(&mut tx, live, product, &mut row, why).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn flag_not_told(&self, id: PaymentId) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let (_, row) = self.lock_one(&mut tx, id).await?;
        let before = rows::Rows::from([(id.0, row.clone())]);
        let mut now = before.clone();
        for row in now
            .values_mut()
            .filter(|row| row.told_version < row.version)
        {
            row.set_flag(Attention::NotTold, true);
            rows::save(&mut tx, row).await?;
        }
        tx.commit().await?;
        self.alert_new_flags(&before, &now);
        Ok(())
    }

    /// Queue whatever is due and has no job, and in Ready give old code the
    /// events it has not finished.
    pub(crate) async fn sweep(&self) -> PaymentResult<()> {
        self.product()?;
        for (name, live) in &self.inner.accounts {
            let mut conn = self.inner.pool.acquire().await?;
            let hooks = self.hooks(&mut conn, live.id).await?;
            let is_on = hooks.payments.is_some();
            let subscriptions_on = hooks.subscriptions.is_some();
            drop(conn);
            self.sweep_events(live.id, is_on, subscriptions_on).await?;
            self.sweep_behind(live.id, is_on, subscriptions_on).await?;
            if self.switched().is_none() || self.hands_over_subscriptions() {
                self.hand_back(name, live.id).await?;
            }
        }
        Ok(())
    }

    async fn sweep_events(
        &self,
        account: Uuid,
        hook_on: bool,
        subscriptions_on: bool,
    ) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        let owned = self.owned();
        // An older build, still stopping when this one started, finishes events
        // without asking for a read.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE payment.provider_event SET next_attempt_at = now(), updated_at = now()
             WHERE id IN (SELECT id FROM payment.provider_event
                 WHERE account_id = $1 AND {owned} AND status = 'applied' AND settled_at IS NULL
                     AND next_attempt_at IS NULL
                     AND ((attempts = 0 AND reason IS NULL) OR ($2 AND reason = 'old_code'))
                 FOR NO KEY UPDATE SKIP LOCKED)"
        )))
        .bind(account)
        .bind(self.takes_subscriptions())
        .execute(&mut *tx)
        .await?;
        let waits_for_gate = self.switched().is_some() && !hook_on;
        let subscriptions_wait =
            self.switched().is_some() && !subscriptions_on && !self.has_old_subscriptions();
        let due: Vec<EventId> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM payment.provider_event e
             WHERE account_id = $1 AND next_attempt_at <= now()
                 AND (settled_at IS NULL OR ($2 AND status = 'received'))
                 AND NOT (status = 'received' AND ($3 OR ($6 AND {OF_SUBSCRIPTION})))
                 AND id::text <> ALL (SELECT payload->>'event' FROM platform.job
                     WHERE job_type = $4 AND status IN ('pending', 'claimed', 'running'))
             ORDER BY received_at LIMIT $5"
        )))
        .bind(account)
        .bind(hook_on)
        .bind(waits_for_gate)
        .bind(EVENT)
        .bind(SWEEP_LIMIT)
        .bind(subscriptions_wait)
        .fetch_all(&mut *tx)
        .await?;
        for event in due {
            queue_event(&mut tx, event, None).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Payments and subscriptions that the product, or our own rows, are behind on.
    async fn sweep_behind(
        &self,
        account: Uuid,
        hook_on: bool,
        subscriptions_on: bool,
    ) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        for is_subscription in [false, true] {
            if is_subscription && !self.takes_subscriptions() {
                continue;
            }
            let (table, is_told) = if is_subscription {
                ("subscription", subscriptions_on.to_string())
            } else {
                let either = "CASE WHEN purpose = 'subscription'";
                let is_told = format!("{either} THEN {subscriptions_on} ELSE {hook_on} END");
                ("payment", is_told)
            };
            let due: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT id FROM payment.{table}
                 WHERE account_id = $1
                     AND ((told_version < version AND 'not_told' <> ALL (attention) AND {is_told})
                         OR (read_ticket > applied_ticket
                             AND updated_at < now() - interval '1 hour'))
                     AND id::text <> ALL (SELECT payload->>'payment' FROM platform.job
                         WHERE job_type = $2 AND status IN ('pending', 'claimed', 'running'))
                 ORDER BY id LIMIT $3"
            )))
            .bind(account)
            .bind(PAYMENT)
            .bind(SWEEP_LIMIT)
            .fetch_all(&mut *tx)
            .await?;
            for payment in due {
                let job = PaymentJob {
                    payment,
                    read: false,
                    is_subscription,
                };
                queue(&mut tx, PAYMENT, &job, None).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Events that Switch left unfinished, or that Stripe stopped sending. A
    /// few minutes' grace, because Stripe's own delivery is usually under way.
    /// While only subscriptions are left to old code, only theirs.
    async fn hand_back(&self, account: &AccountName, id: Uuid) -> PaymentResult<()> {
        let (owned, theirs) = match self.switched() {
            Some(_) => (
                self.owned(),
                format!("({OF_SUBSCRIPTION} OR starts_with(coalesce(reason, ''), 'old_code'))"),
            ),
            None => (self.owned(), "TRUE".to_owned()),
        };
        let left: Vec<(EventId, String, String, Option<String>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT id, event_id, kind, object_id FROM payment.provider_event
                 WHERE account_id = $1 AND {owned} AND {theirs}
                     AND status IN ('received', 'stuck')
                     AND received_at < now() - interval '10 minutes'
                 ORDER BY updated_at LIMIT $2"
            )))
            .bind(id)
            .bind(HAND_OVER_LIMIT)
            .fetch_all(&self.inner.pool)
            .await?;
        for (id, event_id, kind, object_id) in left {
            let event = StoredEvent {
                id,
                account: account.clone(),
                event_id,
                kind,
                object_id,
            };
            if self.hand_over(event).await.is_err() {
                // To the back of the line, so one that always fails blocks none.
                sqlx::query("UPDATE payment.provider_event SET updated_at = now() WHERE id = $1")
                    .bind(id)
                    .execute(&self.inner.pool)
                    .await?;
            }
        }
        Ok(())
    }
}

impl Try {
    fn stored(&self, id: EventId, account: &AccountName) -> StoredEvent {
        StoredEvent {
            id,
            account: account.clone(),
            event_id: self.event_id.clone(),
            kind: self.kind.clone(),
            object_id: Some(self.object_id.clone()),
        }
    }
}

/// SQL for a new reason. An event found to be about a subscription, and never
/// read, still says so. Otherwise a failed read of one would keep the hook off
/// for payments that have nothing to do with it.
fn reason_of(new: &str) -> String {
    format!(
        "CASE WHEN settled_at IS NULL AND starts_with(coalesce(reason, ''), 'old_code')
             THEN 'old_code:' || {new} ELSE {new} END"
    )
}

struct Handler {
    job: &'static str,
    payments: Payments,
}

#[async_trait]
impl JobHandler for Handler {
    fn job_type(&self) -> &'static str {
        self.job
    }

    fn config(&self) -> JobConfig {
        config()
    }

    async fn handle(&self, job: Job) -> Result<(), JobHandlerError> {
        let bad = |_| JobHandlerError::permanent("payments.invalid: not one of our jobs");
        let is_last = job.attempts >= job.max_attempts;
        let result = match self.job {
            EVENT => {
                let job: EventJob = serde_json::from_value(job.payload).map_err(bad)?;
                self.payments.run_event(EventId(job.event)).await
            }
            PAYMENT => {
                let job: PaymentJob = serde_json::from_value(job.payload).map_err(bad)?;
                self.payments.run_payment(&job, is_last).await
            }
            _ => self.payments.sweep().await,
        };
        // No error of ours holds anything about a customer.
        result.map_err(|error| JobHandlerError::new(error.to_string()))
    }
}
