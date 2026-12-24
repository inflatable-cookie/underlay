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
use crate::catch_up::{CatchUpJob, Run, SLICE};
use crate::cleanup::{CleanUpJob, CLEAN_UP_BATCH};
use crate::error::{PaymentError, PaymentResult};
use crate::picture;
use crate::picture::Seeds;
use crate::read::Reading;
use crate::receive::{kind_is_subscription, EventId};
use crate::rows;
use crate::start::BEGIN;
use crate::view::{PaymentId, SubscriptionId, Why};
use crate::words::{Attention, EventSource, EventStatus};
use crate::{locks, subscriptions, Payments};

const EVENT: &str = "payments.event";
const PAYMENT: &str = "payments.payment";
const SWEEP: &str = "payments.sweep";
pub(crate) const CATCH_UP: &str = "payments.catch_up";
pub(crate) const CLEAN_UP: &str = "payments.clean_up";

/// Tries before an event is stuck, if a day has also passed.
const TRIES: i32 = 12;
const LONGEST_WAIT_MINUTES: i32 = 240;
/// How long to leave Stripe alone when it did not answer.
const DOWN_WAIT_MINUTES: i32 = 5;
/// The most jobs one sweep adds, so a long list does not fill the queue.
const SWEEP_LIMIT: i64 = 1000;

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

/// A worker stops any of our jobs after this many seconds.
const TIMEOUT: u32 = 300;
/// After twice that, whoever had the job is gone.
const STALLED_AFTER: i64 = 2 * TIMEOUT as i64;

/// One call may ask Stripe many things, each within its own limit.
fn config() -> JobConfig {
    JobConfig::with_retries(5).with_timeout(TIMEOUT)
}

async fn queue(
    conn: &mut PgConnection,
    job: &str,
    payload: &impl Serialize,
    at: Option<DateTime<Utc>>,
) -> PaymentResult<()> {
    // Catch-up and clean-up can take long. Everything else goes first.
    let config = config().with_priority(if matches!(job, CATCH_UP | CLEAN_UP) {
        -1
    } else {
        0
    });
    let payload = serde_json::to_value(payload)
        .map_err(|_| PaymentError::Invalid("a job could not be written down"))?;
    JobRepository::enqueue_in_tx(conn, job, &payload, &config, at)
        .await
        .map_err(from_queue)?;
    Ok(())
}

fn from_queue(error: RepoError) -> PaymentError {
    match error {
        RepoError::Database(error) => error.into(),
        _ => PaymentError::Busy,
    }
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

pub(crate) async fn queue_catch_up(
    conn: &mut PgConnection,
    account: Uuid,
    run: Option<Run>,
) -> PaymentResult<()> {
    queue(conn, CATCH_UP, &CatchUpJob { account, run }, None).await
}

pub(crate) async fn queue_clean_up(conn: &mut PgConnection, job: CleanUpJob) -> PaymentResult<()> {
    queue(conn, CLEAN_UP, &job, None).await
}

/// The schedule that picks up whatever a crash left, and starts the hourly
/// catch-up. Without it, nobody can be asked to pay for long.
///
/// It may overlap itself. Otherwise a sweep whose worker was killed would stop
/// every later one, and only a sweep recovers our jobs.
pub fn sweep_task() -> ScheduledTaskDefinition {
    ScheduledTaskDefinition {
        name: SWEEP,
        job_type: SWEEP,
        schedule: "0 */5 * * * *",
        payload: json!({}),
        config: JobConfig::with_retries(1)
            .with_timeout(TIMEOUT)
            .allow_overlap(),
    }
}

/// A try at one event.
struct Try {
    account: Uuid,
    kind: String,
    object_id: String,
    why: Why,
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
        for job in [EVENT, PAYMENT, SWEEP, CATCH_UP, CLEAN_UP] {
            registry.register(Handler {
                job,
                payments: self.clone(),
            });
        }
    }

    pub(crate) async fn run_event(&self, id: EventId) -> PaymentResult<()> {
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
            Ok(()) => {
                self.say_if_stuck(id).await?;
                self.catch_up_if_clear(this.account).await
            }
            Err(error) => self.end_try(id, &this, &error).await,
        }
    }

    /// Count the try before it is made, so one that kills its worker counts too.
    async fn begin_try(&self, id: EventId) -> PaymentResult<Option<Try>> {
        #[derive(sqlx::FromRow)]
        struct Event {
            account_id: Uuid,
            kind: String,
            object_id: Option<String>,
            source: String,
            status: String,
            reason: Option<String>,
            attempts: i32,
            is_due: bool,
            is_old: bool,
        }
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let event: Option<Event> = sqlx::query_as(
            "SELECT account_id, kind, object_id, source, status, reason, attempts,
                    coalesce(next_attempt_at <= now() + interval '1 second', FALSE) AS is_due,
                    received_at <= now() - interval '24 hours' AS is_old
             FROM payment.provider_event WHERE id = $1 FOR NO KEY UPDATE",
        )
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
        if kind_is_subscription(&event.kind) && !rows::HAS_SUBSCRIPTIONS {
            // A deployment may disable subscriptions while work is queued.
            return Ok(None);
        }
        if event.status != EventStatus::Received.as_str() {
            return Ok(None);
        }

        let attempts = event.attempts.saturating_add(1);
        let reason = event.reason.as_deref();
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
        let at: DateTime<Utc> = sqlx::query_scalar(
            "UPDATE payment.provider_event
             SET attempts = $2, next_attempt_at = now() + make_interval(mins => $3),
                 reason = coalesce($4, reason), updated_at = now()
             WHERE id = $1 RETURNING next_attempt_at",
        )
        .bind(id)
        .bind(attempts)
        .bind(wait)
        .bind(note)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(Try {
            account: event.account_id,
            kind: event.kind,
            object_id,
            why: match EventSource::parse(&event.source) {
                // Its receipt may have gone out, even if staff have lifted the hold.
                Some(EventSource::Restore) => Why::Restore,
                Some(EventSource::CatchUp) => Why::CatchUp,
                _ => Why::Event,
            },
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
            why: this.why,
            skip_hook,
        };
        self.read(&reading).await.map(drop)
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
                sqlx::query_scalar(
                    "UPDATE payment.provider_event
                     SET attempts = greatest(attempts - 1, 0), reason = $2, updated_at = now(),
                         next_attempt_at = now() + make_interval(mins => $3)
                     WHERE id = $1 AND next_attempt_at IS NOT NULL
                     RETURNING next_attempt_at",
                )
                .bind(id)
                .bind(code)
                .bind(DOWN_WAIT_MINUTES)
                .fetch_optional(&mut *tx)
                .await?
            }
            Next::Again(at) => {
                sqlx::query(
                    "UPDATE payment.provider_event SET reason = $2, updated_at = now()
                     WHERE id = $1 AND next_attempt_at IS NOT NULL",
                )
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

    async fn give_up(&self, conn: &mut PgConnection, id: EventId, code: &str) -> PaymentResult<()> {
        sqlx::query(
            "UPDATE payment.provider_event
             SET reason = $2, next_attempt_at = NULL, updated_at = now(),
                 status = 'stuck'
             WHERE id = $1 AND status = 'received' AND next_attempt_at IS NOT NULL",
        )
        .bind(id)
        .bind(code)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Tell staff if we have just given up on this event.
    async fn say_if_stuck(&self, id: EventId) -> PaymentResult<()> {
        let stuck: Option<(Uuid, String, String)> = sqlx::query_as(
            "SELECT account_id, event_id, reason FROM payment.provider_event
             WHERE id = $1 AND next_attempt_at IS NULL AND reason IS NOT NULL
                 AND status = 'stuck'",
        )
        .bind(id)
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
        if !rows::HAS_SUBSCRIPTIONS {
            // A deployment may disable subscriptions while work is queued.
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
        if again {
            // One behind, so the hook runs. Nothing else sees it.
            row.told_version = row.told_version.min(row.version - 1);
        }
        let why = if again { Why::Support } else { Why::Event };
        let latest = rows::load(&mut tx, row.latest, rows::Lock::No).await?;
        let latest = latest.values().next();
        self.tell_subscription(&mut tx, live, &mut row, latest, why)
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
        if again {
            // One behind, so the hook runs. Nothing else sees it.
            row.told_version = row.told_version.min(row.version - 1);
        }
        let why = if again { Why::Support } else { Why::Event };
        self.tell(&mut tx, live, &mut row, why).await?;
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

    /// Recover jobs whose worker is gone, then queue whatever is due and has none.
    pub(crate) async fn sweep(&self) -> PaymentResult<()> {
        // A job that cannot be recovered does not stop the rest.
        let recovered = self.recover_stalled().await;
        for live in self.inner.accounts.values() {
            self.sweep_events(live.id).await?;
            self.sweep_behind(live.id).await?;
            self.sweep_nobodys(live.id).await?;
            self.sweep_catch_up(live.id).await?;
        }
        self.sweep_clean_up().await?;
        recovered
    }

    /// Give back each of our jobs that has outlived its timeout, as when its
    /// worker was killed. Until then it counts as running, so nothing replaces it.
    ///
    /// A worker that was only paused may still come back. It no longer owns the
    /// job, and what it read is thrown away if anything newer has been applied.
    async fn recover_stalled(&self) -> PaymentResult<()> {
        let jobs = JobRepository::new(self.inner.pool.clone());
        let stalled = jobs.find_stalled(STALLED_AFTER).await.map_err(from_queue)?;
        let mut result = Ok(());
        for job in stalled {
            if ![EVENT, PAYMENT, SWEEP, CATCH_UP, CLEAN_UP].contains(&job.job_type.as_str()) {
                continue;
            }
            // It looks again, so a job that has a new worker keeps it.
            let reset = jobs.reset_if_stalled(job.id, STALLED_AFTER).await;
            result = result.and(reset.map_err(from_queue));
        }
        result
    }

    async fn sweep_events(&self, account: Uuid) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        let due: Vec<EventId> = sqlx::query_scalar(
            "SELECT id FROM payment.provider_event e
             WHERE account_id = $1 AND next_attempt_at <= now()
                 AND status = 'received'
                 AND ($2 OR kind NOT LIKE 'customer.subscription.%')
                 AND id::text <> ALL (SELECT payload->>'event' FROM platform.job
                     WHERE job_type = $3 AND status IN ('pending', 'claimed', 'running'))
             ORDER BY received_at LIMIT $4",
        )
        .bind(account)
        .bind(rows::HAS_SUBSCRIPTIONS)
        .bind(EVENT)
        .bind(SWEEP_LIMIT)
        .fetch_all(&mut *tx)
        .await?;
        for event in due {
            queue_event(&mut tx, event, None).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Read each subscription that can still charge and that nobody knows, once
    /// after each start. An older build may have stored it without the person of
    /// the one it names, and a deletion would not see it.
    async fn sweep_nobodys(&self, account: Uuid) -> PaymentResult<()> {
        if !rows::HAS_SUBSCRIPTIONS {
            return Ok(());
        }
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM payment.subscription
             WHERE account_id = $1 AND status NOT IN ('canceled', 'incomplete_expired', 'never_started')
                 AND record_kind IS NULL AND person_id IS NULL AND erasure_id IS NULL
                 AND provider_subscription_id IS NOT NULL AND applied_read_at < $2
                 AND (read_ticket = applied_ticket OR updated_at < now() - interval '1 hour')
                 AND id::text <> ALL (SELECT payload->>'payment' FROM platform.job
                     WHERE job_type = $3 AND status IN ('pending', 'claimed', 'running'))
             ORDER BY id LIMIT $4",
        )
        .bind(account)
        .bind(self.inner.started)
        .bind(PAYMENT)
        .bind(SWEEP_LIMIT)
        .fetch_all(&mut *tx)
        .await?;
        for payment in due {
            let job = PaymentJob {
                payment,
                read: true,
                is_subscription: true,
            };
            queue(&mut tx, PAYMENT, &job, None).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Payments and subscriptions that the product, or our own rows, are behind on.
    async fn sweep_behind(&self, account: Uuid) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        for is_subscription in [false, true] {
            if is_subscription && !rows::HAS_SUBSCRIPTIONS {
                continue;
            }
            let table = if is_subscription {
                "subscription"
            } else {
                "payment"
            };
            let due: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT id FROM payment.{table}
                 WHERE account_id = $1
                     AND ((told_version < version AND 'not_told' <> ALL (attention))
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
            CATCH_UP => {
                let job: CatchUpJob = serde_json::from_value(job.payload).map_err(bad)?;
                self.payments.run_catch_up(job, SLICE).await
            }
            CLEAN_UP => {
                let job: CleanUpJob = serde_json::from_value(job.payload).map_err(bad)?;
                self.payments
                    .run_clean_up(job, CLEAN_UP_BATCH)
                    .await
                    .map(drop)
            }
            _ => self.payments.sweep().await,
        };
        // No error of ours holds anything about a customer.
        result.map_err(|error| JobHandlerError::new(error.to_string()))
    }
}
