//! Outbox pattern implementation for reliable domain event processing.
//!
//! The outbox pattern ensures reliable event delivery by:
//! 1. Writing events to a database table within the same transaction as business data
//! 2. Processing events asynchronously with guaranteed delivery
//! 3. Using PostgreSQL LISTEN/NOTIFY for efficient wake-up
//!
//! # Usage
//!
//! ```ignore
//! use underlay_jobs::postgres::outbox::{OutboxProcessor, OutboxNotifier, OutboxConfig};
//!
//! // Create processor with custom config
//! let config = OutboxConfig::default()
//!     .with_batch_size(50)
//!     .with_fallback_interval(Duration::from_secs(60));
//! let processor = OutboxProcessor::new(config);
//!
//! // Create notifier for LISTEN/NOTIFY
//! let mut notifier = OutboxNotifier::connect(&pool).await?;
//!
//! // Run with efficient wake-up
//! processor.run_with_notifier(&pool, &mut notifier, |event| async move {
//!     // Handle the event
//!     println!("Processing event: {}", event.event_type);
//!     Ok(())
//! }).await?;
//! ```

use std::any::Any;
use std::future::{self, Future};
use std::panic::{self, AssertUnwindSafe};
use std::pin::{pin, Pin};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::events::NewDomainEvent;
use crate::shutdown::{ShutdownReceiver, ShutdownTiming};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;
use sqlx::postgres::PgListener;
use sqlx::{PgConnection, PgPool, Row};
use tokio::time::Instant;
use tracing::{debug, error, info, warn};
use underlay_core::Uuid;

/// The PostgreSQL NOTIFY channel for domain event notifications.
pub const DOMAIN_EVENT_NOTIFY_CHANNEL: &str = "underlay_domain_event_notify";

/// SQL schema for the domain event notify trigger.
///
/// Apply the event schema before installing this trigger.
pub const DOMAIN_EVENT_NOTIFY_SQL: &str =
    include_str!("../../migrations/0003_add_domain_event_notify.sql");

/// SQL adding durable retry and failure columns to `platform.domain_events`.
///
/// Required by [`OutboxProcessor`] for a table created before
/// [`crate::events::DOMAIN_EVENTS_SQL`] included them.
pub const DOMAIN_EVENT_RETRIES_SQL: &str =
    include_str!("../../migrations/0007_add_domain_event_retries.sql");

/// Append an event to `platform.domain_events` within an existing transaction.
///
/// Apply [`crate::events::DOMAIN_EVENTS_SQL`] to create the table. Row locks
/// last until the caller's transaction ends. With [`DOMAIN_EVENT_NOTIFY_SQL`]
/// installed, Postgres delivers the wake-up notification on commit.
///
/// # Errors
///
/// Returns a database error if the event cannot be inserted.
pub async fn append_event_in_tx(
    conn: &mut PgConnection,
    event: &NewDomainEvent,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::new_v7();
    sqlx::query(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(id.into_inner())
    .bind(&event.event_type)
    .bind(&event.payload)
    .bind(event.occurred_at)
    .execute(conn)
    .await?;
    Ok(id)
}

/// Configuration for the outbox processor.
#[derive(Debug, Clone)]
pub struct OutboxConfig {
    /// Maximum number of events to process per batch.
    batch_size: usize,
    /// Fallback poll interval when using LISTEN/NOTIFY.
    /// The processor will wake up at least this often even without notifications.
    fallback_interval: Duration,
    /// Maximum time allowed for a handler while its event is claimed.
    handler_timeout: Duration,
    /// Initial per-event backoff after a handler failure so poison-pill events
    /// do not starve newer events.
    failure_backoff: Duration,
    /// Upper bound for exponential per-event failure backoff.
    max_failure_backoff: Duration,
    /// Failed attempts after which an event is marked failed.
    max_attempts: u32,
}

impl Default for OutboxConfig {
    fn default() -> Self {
        Self {
            batch_size: 100,
            fallback_interval: Duration::from_secs(30),
            handler_timeout: Duration::from_secs(30),
            failure_backoff: Duration::from_secs(5),
            max_failure_backoff: Duration::from_secs(300),
            max_attempts: 20,
        }
    }
}

impl OutboxConfig {
    pub fn batch_size(&self) -> usize {
        self.batch_size
    }

    pub fn fallback_interval(&self) -> Duration {
        self.fallback_interval
    }

    /// Return the per-event handler timeout.
    pub fn handler_timeout(&self) -> Duration {
        self.handler_timeout
    }

    /// Return the initial per-event failure backoff.
    pub fn failure_backoff(&self) -> Duration {
        self.failure_backoff
    }

    /// Return the maximum per-event failure backoff.
    pub fn max_failure_backoff(&self) -> Duration {
        self.max_failure_backoff
    }

    /// Return how many failed attempts an event gets before it is marked failed.
    pub fn max_attempts(&self) -> u32 {
        self.max_attempts
    }

    /// Create a new config with the specified batch size.
    pub fn with_batch_size(mut self, size: usize) -> Self {
        self.batch_size = size;
        self
    }

    /// Set the fallback poll interval.
    pub fn with_fallback_interval(mut self, interval: Duration) -> Self {
        self.fallback_interval = interval;
        self
    }

    /// Set the per-event handler timeout before the event becomes retryable.
    pub fn with_handler_timeout(mut self, timeout: Duration) -> Self {
        self.handler_timeout = timeout;
        self
    }

    /// Set the initial per-event failure backoff.
    pub fn with_failure_backoff(mut self, backoff: Duration) -> Self {
        self.failure_backoff = backoff;
        self
    }

    /// Set the maximum per-event failure backoff.
    pub fn with_max_failure_backoff(mut self, max_backoff: Duration) -> Self {
        self.max_failure_backoff = max_backoff;
        self
    }

    /// Set how many failed attempts an event gets before it is marked failed.
    ///
    /// The default of 20 spans a little over an hour with the default backoff.
    /// Zero counts as one.
    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts.max(1);
        self
    }

    /// The wait before the next attempt, or `None` once attempts have run out.
    fn retry_delay(&self, failed_attempts: u32) -> Option<Duration> {
        if failed_attempts >= self.max_attempts {
            return None;
        }
        let max_backoff = self.max_failure_backoff.max(self.failure_backoff);
        let shift = failed_attempts.saturating_sub(1).min(16);
        Some(
            self.failure_backoff
                .saturating_mul(1u32 << shift)
                .min(max_backoff),
        )
    }
}

/// A domain event from the outbox.
#[derive(Debug, Clone)]
pub struct OutboxEvent {
    /// Unique event ID.
    pub id: uuid::Uuid,
    /// Event type (e.g., "user.created", "order.placed").
    pub event_type: String,
    /// Event payload as JSON.
    pub payload: Value,
    /// When the event occurred.
    pub occurred_at: chrono::DateTime<Utc>,
}

/// Listens for domain event notifications via PostgreSQL LISTEN/NOTIFY.
///
/// Needs a session-mode connection, so transaction-pooled deployments run
/// without it and rely on [`OutboxProcessor::run_polling`].
pub struct OutboxNotifier {
    listener: PgListener,
}

impl OutboxNotifier {
    /// Connect and start listening for domain event notifications.
    pub async fn connect(pool: &PgPool) -> Result<Self, sqlx::Error> {
        let mut listener = PgListener::connect_with(pool).await?;
        listener.listen(DOMAIN_EVENT_NOTIFY_CHANNEL).await?;
        debug!(
            channel = DOMAIN_EVENT_NOTIFY_CHANNEL,
            "Outbox notifier listening"
        );
        Ok(Self { listener })
    }

    /// Wait for a notification or timeout.
    ///
    /// Returns `Some(event_type)` if a notification was received,
    /// or `None` if the timeout elapsed.
    pub async fn wait(&mut self, timeout: Duration) -> Result<Option<String>, sqlx::Error> {
        match tokio::time::timeout(timeout, self.listener.recv()).await {
            Ok(Ok(notification)) => {
                debug!(
                    channel = %notification.channel(),
                    payload = %notification.payload(),
                    "Received domain event notification"
                );
                Ok(Some(notification.payload().to_string()))
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Ok(None), // Timeout
        }
    }
}

struct BatchReport {
    processed: usize,
    exhausted: bool,
    shutdown_requested: bool,
}

#[derive(Debug, Clone, Copy)]
struct DrainCursor {
    occurred_at: chrono::DateTime<Utc>,
    id: uuid::Uuid,
}

enum ProcessOneOutcome {
    Empty,
    Succeeded,
    Failed {
        event_id: uuid::Uuid,
        event_type: String,
        occurred_at: chrono::DateTime<Utc>,
        error: String,
        attempts: u32,
        /// `None` once the event has run out of attempts.
        retry_delay: Option<Duration>,
    },
    Interrupted,
}

/// Failure while running a timed outbox shutdown.
#[derive(Debug)]
pub enum OutboxShutdownError {
    /// A database operation failed.
    Database(sqlx::Error),
    /// A shutdown-bounded stage did not resolve before its deadline, so the
    /// event disposition is unresolved and must be reported to the caller.
    UnresolvedDisposition { stage: &'static str },
}

impl std::fmt::Display for OutboxShutdownError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database(error) => write!(f, "{error}"),
            Self::UnresolvedDisposition { stage } => write!(
                f,
                "shutdown deadline expired with unresolved outbox disposition during {stage}"
            ),
        }
    }
}

impl std::error::Error for OutboxShutdownError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            Self::UnresolvedDisposition { .. } => None,
        }
    }
}

impl From<sqlx::Error> for OutboxShutdownError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Debug)]
enum OutboxProcessError<E> {
    Backend(E),
    UnresolvedDisposition { stage: &'static str },
}

fn map_shutdown_error(error: OutboxProcessError<sqlx::Error>) -> OutboxShutdownError {
    match error {
        OutboxProcessError::Backend(error) => OutboxShutdownError::Database(error),
        OutboxProcessError::UnresolvedDisposition { stage } => {
            OutboxShutdownError::UnresolvedDisposition { stage }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum StageDeadline {
    Drain,
    Settlement,
}

async fn await_stage<F, T, E>(
    future: F,
    drain: Option<(&ShutdownReceiver, ShutdownTiming)>,
    phase: StageDeadline,
    stage: &'static str,
) -> Result<T, OutboxProcessError<E>>
where
    F: Future<Output = Result<T, E>>,
{
    match drain {
        None => future.await.map_err(OutboxProcessError::Backend),
        Some((shutdown, timing)) => {
            let mut receiver = shutdown.clone();
            let deadline = async move {
                let signal_at = receiver.wait().await;
                let deadline = match phase {
                    StageDeadline::Drain => timing.drain_deadline(signal_at),
                    StageDeadline::Settlement => timing.settlement_deadline(signal_at),
                };
                tokio::time::sleep_until(deadline).await;
            };
            tokio::pin!(future);
            tokio::pin!(deadline);
            tokio::select! {
                biased;
                result = &mut future => result.map_err(OutboxProcessError::Backend),
                () = &mut deadline => Err(OutboxProcessError::UnresolvedDisposition { stage }),
            }
        }
    }
}

trait OutboxBackend: Sync {
    type Error;

    fn process_next<'a, F, Fut>(
        &'a self,
        config: &'a OutboxConfig,
        after: Option<DrainCursor>,
        drain: Option<(&'a ShutdownReceiver, ShutdownTiming)>,
        handler: &'a F,
    ) -> impl Future<Output = Result<ProcessOneOutcome, OutboxProcessError<Self::Error>>> + Send + 'a
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send + 'a;
}

impl OutboxBackend for PgPool {
    type Error = sqlx::Error;

    async fn process_next<'a, F, Fut>(
        &'a self,
        config: &'a OutboxConfig,
        after: Option<DrainCursor>,
        drain: Option<(&'a ShutdownReceiver, ShutdownTiming)>,
        handler: &'a F,
    ) -> Result<ProcessOneOutcome, OutboxProcessError<Self::Error>>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send + 'a,
    {
        if drain.is_some_and(|(shutdown, _)| shutdown.is_signaled()) {
            return Ok(ProcessOneOutcome::Interrupted);
        }

        let mut tx = await_stage(
            self.begin(),
            drain,
            StageDeadline::Drain,
            "acquire claim connection",
        )
        .await?;

        // Reconcile completion rows and claim in the same transaction. The
        // reconciliation statement consumes only rows visible to its snapshot
        // and applies them while deleting the same rows; concurrent completion
        // inserts are neither deleted unseen nor claimable because the claim
        // below also excludes any event with a completion row. A processor
        // records its completion row while it still owns the event row lock,
        // so another processor cannot claim the event between rollback and
        // completion recording.
        let has_completion_table: bool = await_stage(
            sqlx::query_scalar(
                "SELECT to_regclass('platform.domain_event_completion') IS NOT NULL",
            )
            .fetch_one(&mut *tx),
            drain,
            StageDeadline::Drain,
            "check completion resolution table",
        )
        .await?;
        let has_resolution = if has_completion_table {
            let has_rows: bool = await_stage(
                sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM platform.domain_event_completion)",
                )
                .fetch_one(&mut *tx),
                drain,
                StageDeadline::Drain,
                "check completed event resolution",
            )
            .await?;
            if has_rows {
                let applied: Option<i64> = await_stage(
                    sqlx::query_scalar(
                        r#"
                        WITH consumed AS (
                            DELETE FROM platform.domain_event_completion
                            RETURNING event_id, completed_at
                        ), applied AS (
                            UPDATE platform.domain_events e
                            SET processed_at = COALESCE(e.processed_at, c.completed_at),
                                next_attempt_at = NULL,
                                last_error = NULL,
                                failed_at = NULL
                            FROM consumed c
                            WHERE e.id = c.event_id
                            RETURNING 1
                        )
                        SELECT count(*) FROM applied
                        "#,
                    )
                    .fetch_one(&mut *tx),
                    drain,
                    StageDeadline::Drain,
                    "reconcile completed event resolution",
                )
                .await?;
                applied.is_some_and(|count| count > 0)
            } else {
                false
            }
        } else {
            false
        };

        // Claim the next unprocessed event that has not run out of attempts, is
        // not backed off by the database's clock, and lies strictly after the
        // current drain-pass cursor.
        let after_occurred_at = after.map(|cursor| cursor.occurred_at);
        let after_id = after.map(|cursor| cursor.id);
        let claim_sql = if has_completion_table {
            r#"
            SELECT id, event_type, payload, occurred_at, attempts
            FROM platform.domain_events e
            WHERE processed_at IS NULL
              AND failed_at IS NULL
              AND (next_attempt_at IS NULL OR next_attempt_at <= statement_timestamp())
              AND ($1::timestamptz IS NULL OR (occurred_at, id) > ($1, $2))
              AND NOT EXISTS (
                  SELECT 1 FROM platform.domain_event_completion c
                  WHERE c.event_id = e.id
              )
            ORDER BY occurred_at ASC, id ASC
            LIMIT 1
            FOR UPDATE SKIP LOCKED
            "#
        } else {
            r#"
            SELECT id, event_type, payload, occurred_at, attempts
            FROM platform.domain_events
            WHERE processed_at IS NULL
              AND failed_at IS NULL
              AND (next_attempt_at IS NULL OR next_attempt_at <= statement_timestamp())
              AND ($1::timestamptz IS NULL OR (occurred_at, id) > ($1, $2))
            ORDER BY occurred_at ASC, id ASC
            LIMIT 1
            FOR UPDATE SKIP LOCKED
            "#
        };
        let row = await_stage(
            sqlx::query(claim_sql)
                .bind(after_occurred_at)
                .bind(after_id)
                .fetch_optional(&mut *tx),
            drain,
            StageDeadline::Drain,
            "claim outbox event",
        )
        .await?;

        let Some(row) = row else {
            if has_resolution || has_completion_table {
                await_stage(
                    tx.commit(),
                    drain,
                    StageDeadline::Settlement,
                    "commit reconciled event resolutions",
                )
                .await?;
            } else {
                await_stage(
                    tx.rollback(),
                    drain,
                    StageDeadline::Settlement,
                    "rollback empty claim",
                )
                .await?;
            }
            return Ok(ProcessOneOutcome::Empty);
        };

        // Recheck completion with a fresh statement snapshot after acquiring
        // the row lock. A concurrent claim statement can have taken an older
        // snapshot before the completion insert committed and still reach this
        // row after the prior owner released its lock; this fresh check fences
        // that ordering and applies the completion without delivering the event.
        if has_completion_table {
            let row_id: uuid::Uuid = row.get("id");
            let completed = await_stage(
                reconcile_locked_completion(&mut tx, row_id),
                drain,
                StageDeadline::Settlement,
                "apply locked completed event resolution",
            )
            .await?;
            if completed {
                await_stage(
                    tx.commit(),
                    drain,
                    StageDeadline::Settlement,
                    "commit locked completed event resolution",
                )
                .await?;
                return Ok(ProcessOneOutcome::Empty);
            }
        }

        if drain.is_some_and(|(shutdown, _)| shutdown.is_signaled()) {
            await_stage(
                tx.rollback(),
                drain,
                StageDeadline::Settlement,
                "rollback interrupted claim",
            )
            .await?;
            return Ok(ProcessOneOutcome::Interrupted);
        }

        let prior_attempts: i32 = row.get("attempts");
        let event = OutboxEvent {
            id: row.get("id"),
            event_type: row.get("event_type"),
            payload: row.get("payload"),
            occurred_at: row.get("occurred_at"),
        };

        debug!(
            event_id = %event.id,
            event_type = %event.event_type,
            "Processing outbox event"
        );

        let event_id = event.id;
        let event_type = event.event_type.clone();
        let occurred_at = event.occurred_at;
        match invoke_handler_with_shutdown(config.handler_timeout(), drain, handler, event).await {
            HandlerCallOutcome::Completed(Ok(())) => {
                // Once the handler has completed its side effect, the normal
                // processed update+commit is bounded by the primary settlement
                // deadline. Keep the transaction (and its event-row lock) alive
                // until any durable completion resolution has committed, so a
                // competing processor cannot claim the event in between.
                let mut persistence = Box::pin(async {
                    sqlx::query(
                        r#"
                        UPDATE platform.domain_events
                        SET processed_at = $1, next_attempt_at = NULL, last_error = NULL
                        WHERE id = $2
                        "#,
                    )
                    .bind(Utc::now())
                    .bind(event_id)
                    .execute(&mut *tx)
                    .await?;
                    // Raw COMMIT lets this future borrow `tx`; the transaction
                    // remains alive until persistence is dropped so the row lock
                    // is held while saving a fallback completion resolution.
                    sqlx::query("COMMIT").execute(&mut *tx).await?;
                    Ok::<(), sqlx::Error>(())
                });

                enum PersistWait {
                    Finished(Result<(), sqlx::Error>),
                    PrimaryDeadline(Instant),
                }

                let mut primary_deadline = Box::pin(async {
                    match drain {
                        Some((shutdown, timing)) => {
                            let mut receiver = shutdown.clone();
                            let signal_at = receiver.wait().await;
                            tokio::time::sleep_until(timing.primary_settlement_deadline(signal_at))
                                .await;
                            signal_at
                        }
                        None => future::pending().await,
                    }
                });

                let wait = tokio::select! {
                    biased;
                    result = &mut persistence => PersistWait::Finished(result),
                    signal_at = &mut primary_deadline => PersistWait::PrimaryDeadline(signal_at),
                };

                match wait {
                    PersistWait::Finished(Ok(())) => {
                        drop(persistence);
                        info!(
                            %event_id,
                            %event_type,
                            "Outbox event processed successfully"
                        );
                        Ok(ProcessOneOutcome::Succeeded)
                    }
                    PersistWait::Finished(Err(error)) => {
                        if let Some((shutdown, timing)) = drain {
                            let signal_at = shutdown.signal_time();
                            let deadline = signal_at.map(|at| timing.settlement_deadline(at));
                            if record_event_completion_resolution(self, event_id, deadline).await {
                                drop(persistence);
                                info!(
                                    %event_id,
                                    %event_type,
                                    "Recorded outbox completion resolution after outcome write error"
                                );
                                Ok(ProcessOneOutcome::Succeeded)
                            } else if signal_at.is_some() {
                                drop(persistence);
                                Err(OutboxProcessError::UnresolvedDisposition {
                                    stage: "persist completed event resolution",
                                })
                            } else {
                                drop(persistence);
                                Err(OutboxProcessError::Backend(error))
                            }
                        } else {
                            drop(persistence);
                            Err(OutboxProcessError::Backend(error))
                        }
                    }
                    PersistWait::PrimaryDeadline(signal_at) => {
                        let (_, timing) = drain.expect("deadline requires shutdown timing");
                        let deadline = timing.settlement_deadline(signal_at);
                        let recorded =
                            record_event_completion_resolution(self, event_id, Some(deadline))
                                .await;
                        // Drop the stalled persistence/transaction only after the
                        // completion row has committed or failed.
                        drop(persistence);
                        if recorded {
                            info!(
                                %event_id,
                                %event_type,
                                "Recorded outbox completion resolution at settlement cutoff"
                            );
                            Ok(ProcessOneOutcome::Succeeded)
                        } else {
                            Err(OutboxProcessError::UnresolvedDisposition {
                                stage: "persist completed event resolution",
                            })
                        }
                    }
                }
            }
            HandlerCallOutcome::Completed(Err(error)) => {
                let attempts = prior_attempts.saturating_add(1);
                let failed_attempts = u32::try_from(attempts).unwrap_or(1);
                let retry_delay = config.retry_delay(failed_attempts);
                // The claim transaction still holds the row lock, so the
                // attempt is recorded before another processor can claim.
                await_stage(
                    record_event_failure(&mut tx, event_id, attempts, &error, retry_delay),
                    drain,
                    StageDeadline::Settlement,
                    "record failed event",
                )
                .await?;
                await_stage(
                    tx.commit(),
                    drain,
                    StageDeadline::Settlement,
                    "commit failed event",
                )
                .await?;
                Ok(ProcessOneOutcome::Failed {
                    event_id,
                    event_type,
                    occurred_at,
                    error,
                    attempts: failed_attempts,
                    retry_delay,
                })
            }
            HandlerCallOutcome::Interrupted(_signal_at) => {
                await_stage(
                    tx.rollback(),
                    drain,
                    StageDeadline::Settlement,
                    "rollback interrupted event",
                )
                .await?;
                Ok(ProcessOneOutcome::Interrupted)
            }
        }
    }
}

#[async_trait]
trait OutboxWakeup: Send {
    type Error: std::fmt::Display;

    async fn wait_notification(&mut self, timeout: Duration)
        -> Result<Option<String>, Self::Error>;
}

#[async_trait]
impl OutboxWakeup for OutboxNotifier {
    type Error = sqlx::Error;

    async fn wait_notification(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<String>, Self::Error> {
        self.wait(timeout).await
    }
}

/// Processes domain events from the outbox table.
///
/// The processor claims events using `FOR UPDATE SKIP LOCKED` for
/// safe concurrent processing, and marks them as processed after
/// the handler completes successfully.
///
/// Needs the retry columns from [`DOMAIN_EVENT_RETRIES_SQL`]. The outbox schema
/// has no persistent claim fields. Each in-flight event
/// holds one row lock and pool connection through its handler, with a
/// 30-second default handler deadline. Reserve other pool connections if
/// handlers also use the pool. Handlers must yield to Tokio for the deadline
/// to take effect and be idempotent because a retry may repeat a side effect.
///
/// A failed attempt is saved on the event row with its error and next retry
/// time, so backoff holds across restarts and replicas and a poison-pill event
/// cannot starve newer ones. An event that fails
/// [`OutboxConfig::max_attempts`] times gets `failed_at` and is not claimed
/// again until that is cleared. An attempt cut short by shutdown, or by the
/// process dying, is not counted.
#[derive(Debug, Clone, Default)]
pub struct OutboxProcessor {
    config: OutboxConfig,
}

impl OutboxProcessor {
    /// Create a new processor with the given configuration.
    pub fn new(config: OutboxConfig) -> Self {
        Self { config }
    }

    /// Process all pending events, then wait for notifications.
    ///
    /// This is the recommended way to run the outbox processor in production.
    /// Uses LISTEN/NOTIFY for efficient wake-up with a fallback poll.
    ///
    /// The handler function is called for each event. If it returns `Ok(())`,
    /// the event is marked as processed. If it returns an error, the event
    /// remains unprocessed, is backed off so newer events are not starved,
    /// and is retried after its backoff elapses until its attempts run out. A
    /// timed-out handler future is dropped and counts as a failed attempt.
    pub async fn run_with_notifier<F, Fut>(
        &self,
        pool: &PgPool,
        notifier: &mut OutboxNotifier,
        handler: F,
    ) -> Result<(), sqlx::Error>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        self.run_with_notifier_until_shutdown(pool, notifier, handler, future::pending())
            .await
    }

    /// Process pending events using LISTEN/NOTIFY until the supplied shutdown
    /// future resolves.
    ///
    /// A shutdown wakes an idle processor immediately. If a batch is in
    /// progress, the processor settles the current event before shutting down.
    /// For a bounded drain that also cancels an unfinished handler at the
    /// deadline, use [`Self::run_with_notifier_until_shutdown_with_timeout`].
    pub async fn run_with_notifier_until_shutdown<F, Fut>(
        &self,
        pool: &PgPool,
        notifier: &mut OutboxNotifier,
        handler: F,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), sqlx::Error>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        self.run_with_notifier_backend_until_shutdown(pool, notifier, handler, shutdown)
            .await
    }

    /// Process pending events using LISTEN/NOTIFY with a bounded graceful drain.
    ///
    /// The first shutdown signal stops new claims immediately and anchors a
    /// single drain deadline at `signal_time + drain_timeout`. An in-flight
    /// event handler may finish and commit before the drain deadline; otherwise
    /// its handler future is cancelled and the claim transaction is rolled back
    /// under the separate settlement window without marking the event
    /// processed. Repeated signals are ignored.
    pub async fn run_with_notifier_until_shutdown_with_timeout<F, Fut>(
        &self,
        pool: &PgPool,
        notifier: &mut OutboxNotifier,
        handler: F,
        shutdown: &ShutdownReceiver,
        shutdown_timeout: Duration,
    ) -> Result<(), OutboxShutdownError>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        self.run_with_notifier_until_shutdown_with_timing(
            pool,
            notifier,
            handler,
            shutdown,
            ShutdownTiming::new(shutdown_timeout),
        )
        .await
    }

    /// Process pending events using LISTEN/NOTIFY with explicit drain and
    /// settlement timing budgets.
    pub async fn run_with_notifier_until_shutdown_with_timing<F, Fut>(
        &self,
        pool: &PgPool,
        notifier: &mut OutboxNotifier,
        handler: F,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
    ) -> Result<(), OutboxShutdownError>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        self.run_with_notifier_backend_until_shutdown_with_timing(
            pool, notifier, handler, shutdown, timing,
        )
        .await
        .map_err(map_shutdown_error)
    }

    async fn run_with_notifier_backend_until_shutdown_with_timing<B, N, F, Fut>(
        &self,
        backend: &B,
        notifier: &mut N,
        handler: F,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
    ) -> Result<(), OutboxProcessError<B::Error>>
    where
        B: OutboxBackend,
        N: OutboxWakeup,
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        info!(
            fallback_interval_secs = self.config.fallback_interval().as_secs(),
            drain_timeout_secs = timing.drain_timeout().as_secs(),
            settlement_timeout_ms = timing.settlement_timeout().as_millis(),
            batch_size = self.config.batch_size(),
            "Starting outbox processor with LISTEN/NOTIFY and timed graceful shutdown"
        );

        let mut shutdown_wait = shutdown.clone();
        let mut should_wait = false;
        let mut drain_cursor: Option<DrainCursor> = None;
        let mut pending_shutdown = pin!(future::pending::<()>());

        while !shutdown.is_signaled() {
            if should_wait {
                tokio::select! {
                    biased;
                    _ = shutdown_wait.wait() => return Ok(()),
                    wait_res = notifier.wait_notification(self.config.fallback_interval()) => {
                        match wait_res {
                            Ok(Some(event_type)) => {
                                debug!(event_type = %event_type, "Woke up from domain event notification");
                            }
                            Ok(None) => {
                                debug!("Outbox processor woke up from fallback timeout");
                            }
                            Err(e) => {
                                error!(error = %e, "Outbox notifier error, will retry");
                                let mut retry_wait = shutdown.clone();
                                tokio::select! {
                                    biased;
                                    _ = retry_wait.wait() => return Ok(()),
                                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                                }
                            }
                        }
                    }
                }
            }

            if shutdown.is_signaled() {
                return Ok(());
            }

            let report = self
                .process_batch_with_drain(
                    backend,
                    &handler,
                    pending_shutdown.as_mut(),
                    Some((shutdown, timing)),
                    &mut drain_cursor,
                )
                .await?;
            if report.shutdown_requested {
                return Ok(());
            }
            if report.exhausted {
                drain_cursor = None;
            }
            should_wait = report.exhausted;
        }

        Ok(())
    }

    async fn run_with_notifier_backend_until_shutdown<B, N, F, Fut>(
        &self,
        backend: &B,
        notifier: &mut N,
        handler: F,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), B::Error>
    where
        B: OutboxBackend,
        N: OutboxWakeup,
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        info!(
            fallback_interval_secs = self.config.fallback_interval().as_secs(),
            batch_size = self.config.batch_size(),
            "Starting outbox processor with LISTEN/NOTIFY"
        );

        let mut shutdown = pin!(shutdown);
        let mut should_wait = false;
        let mut drain_cursor: Option<DrainCursor> = None;

        loop {
            if should_wait {
                tokio::select! {
                    biased;
                    () = &mut shutdown => return Ok(()),
                    wait_res = notifier.wait_notification(self.config.fallback_interval()) => {
                        match wait_res {
                            Ok(Some(event_type)) => {
                                debug!(event_type = %event_type, "Woke up from domain event notification");
                            }
                            Ok(None) => {
                                debug!("Outbox processor woke up from fallback timeout");
                            }
                            Err(e) => {
                                error!(error = %e, "Outbox notifier error, will retry");
                                tokio::select! {
                                    biased;
                                    () = &mut shutdown => return Ok(()),
                                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                                }
                            }
                        }
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    () = &mut shutdown => return Ok(()),
                    () = future::ready(()) => {}
                }
            }

            let report = self
                .process_batch_with(backend, &handler, shutdown.as_mut(), &mut drain_cursor)
                .await?;
            if report.shutdown_requested {
                return Ok(());
            }
            if report.exhausted {
                drain_cursor = None;
            }
            should_wait = report.exhausted;
        }
    }

    /// Process a batch of events.
    ///
    /// Returns the number of events processed successfully. Failing events are
    /// skipped for the remainder of the batch and backed off so newer events
    /// continue to make progress.
    pub async fn process_batch<F, Fut>(
        &self,
        pool: &PgPool,
        handler: &F,
    ) -> Result<usize, sqlx::Error>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        let shutdown = pin!(future::pending::<()>());
        let mut drain_cursor = None;
        let report = self
            .process_batch_with(pool, handler, shutdown, &mut drain_cursor)
            .await?;
        Ok(report.processed)
    }

    async fn process_batch_with<B, F, Fut, S>(
        &self,
        backend: &B,
        handler: &F,
        shutdown: Pin<&mut S>,
        drain_cursor: &mut Option<DrainCursor>,
    ) -> Result<BatchReport, B::Error>
    where
        B: OutboxBackend,
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
        S: Future<Output = ()>,
    {
        self.process_batch_with_drain(backend, handler, shutdown, None, drain_cursor)
            .await
            .map_err(|error| match error {
                OutboxProcessError::Backend(error) => error,
                OutboxProcessError::UnresolvedDisposition { .. } => {
                    unreachable!(
                        "untimed outbox batch cannot report a shutdown disposition timeout"
                    )
                }
            })
    }

    async fn process_batch_with_drain<B, F, Fut, S>(
        &self,
        backend: &B,
        handler: &F,
        mut shutdown: Pin<&mut S>,
        drain: Option<(&ShutdownReceiver, ShutdownTiming)>,
        drain_cursor: &mut Option<DrainCursor>,
    ) -> Result<BatchReport, OutboxProcessError<B::Error>>
    where
        B: OutboxBackend,
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
        S: Future<Output = ()>,
    {
        let batch_limit = self.config.batch_size();
        if batch_limit == 0 {
            return Ok(BatchReport {
                processed: 0,
                exhausted: true,
                shutdown_requested: false,
            });
        }

        let mut processed = 0usize;
        let mut attempted = 0usize;
        let mut exhausted = false;

        while attempted < batch_limit {
            if drain.is_some_and(|(shutdown, _)| shutdown.is_signaled()) {
                return Ok(BatchReport {
                    processed,
                    exhausted: false,
                    shutdown_requested: true,
                });
            }

            tokio::select! {
                biased;
                () = shutdown.as_mut() => {
                    return Ok(BatchReport {
                        processed,
                        exhausted: false,
                        shutdown_requested: true,
                    });
                }
                () = future::ready(()) => {}
            }

            let outcome = backend
                .process_next(&self.config, *drain_cursor, drain, handler)
                .await?;

            match outcome {
                ProcessOneOutcome::Empty => {
                    exhausted = true;
                    break;
                }
                ProcessOneOutcome::Interrupted => {
                    return Ok(BatchReport {
                        processed,
                        exhausted: false,
                        shutdown_requested: true,
                    });
                }
                ProcessOneOutcome::Succeeded => {
                    processed += 1;
                    attempted += 1;
                }
                ProcessOneOutcome::Failed {
                    event_id,
                    event_type,
                    occurred_at,
                    error,
                    attempts,
                    retry_delay,
                } => {
                    if let Some(delay) = retry_delay {
                        warn!(
                            %event_id,
                            %event_type,
                            attempts,
                            retry_backoff_ms = delay.as_millis(),
                            error = %error,
                            "Outbox event handler failed, backing off and continuing batch"
                        );
                    } else {
                        error!(
                            %event_id,
                            %event_type,
                            attempts,
                            error = %error,
                            "Outbox event ran out of attempts and was marked failed"
                        );
                    }
                    *drain_cursor = Some(DrainCursor {
                        occurred_at,
                        id: event_id,
                    });
                    attempted += 1;
                }
            }
        }

        Ok(BatchReport {
            processed,
            exhausted,
            shutdown_requested: false,
        })
    }

    /// Run the processor in polling mode (without LISTEN/NOTIFY).
    ///
    /// This is useful for environments where LISTEN/NOTIFY isn't available.
    /// The processor will poll at the configured `fallback_interval`.
    pub async fn run_polling<F, Fut>(&self, pool: &PgPool, handler: F) -> Result<(), sqlx::Error>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        self.run_polling_until_shutdown(pool, handler, future::pending())
            .await
    }

    /// Run the processor in polling mode until the supplied shutdown future resolves.
    ///
    /// A shutdown wakes an idle processor immediately. If an event is in
    /// progress, the processor settles the current event before shutting down.
    /// For a bounded drain that also cancels an unfinished handler at the
    /// deadline, use [`Self::run_polling_until_shutdown_with_timeout`].
    pub async fn run_polling_until_shutdown<F, Fut>(
        &self,
        pool: &PgPool,
        handler: F,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), sqlx::Error>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        self.run_polling_backend_until_shutdown(pool, handler, shutdown)
            .await
    }

    /// Run the processor in polling mode with a bounded graceful drain.
    ///
    /// The first shutdown signal stops new claims immediately and anchors a
    /// single drain deadline at `signal_time + drain_timeout`. An in-flight
    /// event handler may finish and commit before the drain deadline; otherwise
    /// its handler future is cancelled and the claim transaction is rolled back
    /// under the separate settlement window without marking the event
    /// processed. Repeated signals are ignored.
    pub async fn run_polling_until_shutdown_with_timeout<F, Fut>(
        &self,
        pool: &PgPool,
        handler: F,
        shutdown: &ShutdownReceiver,
        shutdown_timeout: Duration,
    ) -> Result<(), OutboxShutdownError>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        self.run_polling_until_shutdown_with_timing(
            pool,
            handler,
            shutdown,
            ShutdownTiming::new(shutdown_timeout),
        )
        .await
    }

    /// Run the processor in polling mode with explicit drain and settlement
    /// timing budgets.
    pub async fn run_polling_until_shutdown_with_timing<F, Fut>(
        &self,
        pool: &PgPool,
        handler: F,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
    ) -> Result<(), OutboxShutdownError>
    where
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        self.run_polling_backend_until_shutdown_with_timing(pool, handler, shutdown, timing)
            .await
            .map_err(map_shutdown_error)
    }

    async fn run_polling_backend_until_shutdown_with_timing<B, F, Fut>(
        &self,
        backend: &B,
        handler: F,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
    ) -> Result<(), OutboxProcessError<B::Error>>
    where
        B: OutboxBackend,
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        info!(
            poll_interval_secs = self.config.fallback_interval().as_secs(),
            drain_timeout_secs = timing.drain_timeout().as_secs(),
            settlement_timeout_ms = timing.settlement_timeout().as_millis(),
            batch_size = self.config.batch_size(),
            "Starting outbox processor in polling mode with timed graceful shutdown"
        );

        let mut shutdown_wait = shutdown.clone();
        let mut should_sleep = false;
        let mut drain_cursor: Option<DrainCursor> = None;
        let mut pending_shutdown = pin!(future::pending::<()>());

        while !shutdown.is_signaled() {
            if should_sleep {
                tokio::select! {
                    biased;
                    _ = shutdown_wait.wait() => return Ok(()),
                    () = tokio::time::sleep(self.config.fallback_interval()) => {}
                }
                if shutdown.is_signaled() {
                    return Ok(());
                }
            }

            let report = self
                .process_batch_with_drain(
                    backend,
                    &handler,
                    pending_shutdown.as_mut(),
                    Some((shutdown, timing)),
                    &mut drain_cursor,
                )
                .await?;
            if report.shutdown_requested {
                return Ok(());
            }
            if report.exhausted {
                drain_cursor = None;
            }
            should_sleep = report.exhausted;
        }

        Ok(())
    }

    async fn run_polling_backend_until_shutdown<B, F, Fut>(
        &self,
        backend: &B,
        handler: F,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), B::Error>
    where
        B: OutboxBackend,
        F: Fn(OutboxEvent) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
    {
        info!(
            poll_interval_secs = self.config.fallback_interval().as_secs(),
            batch_size = self.config.batch_size(),
            "Starting outbox processor in polling mode"
        );

        let mut shutdown = pin!(shutdown);
        let mut should_sleep = false;
        let mut drain_cursor: Option<DrainCursor> = None;

        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                () = async {
                    if should_sleep {
                        tokio::time::sleep(self.config.fallback_interval()).await;
                    }
                } => {}
            }

            let report = self
                .process_batch_with(backend, &handler, shutdown.as_mut(), &mut drain_cursor)
                .await?;
            if report.shutdown_requested {
                return Ok(());
            }
            if report.exhausted {
                drain_cursor = None;
            }
            should_sleep = report.exhausted;
        }
    }
}

enum HandlerCallOutcome {
    Completed(Result<(), String>),
    Interrupted(Instant),
}

async fn invoke_handler_with_shutdown<F, Fut>(
    timeout: Duration,
    drain: Option<(&ShutdownReceiver, ShutdownTiming)>,
    handler: &F,
    event: OutboxEvent,
) -> HandlerCallOutcome
where
    F: Fn(OutboxEvent) -> Fut + Send + Sync,
    Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
{
    let Some((shutdown, timing)) = drain else {
        return HandlerCallOutcome::Completed(
            invoke_handler_guarded(timeout, handler, event).await,
        );
    };
    if let Some(signal_at) = shutdown.signal_time() {
        return HandlerCallOutcome::Interrupted(signal_at);
    }

    let mut shutdown_wait = shutdown.clone();
    let interrupted = async move {
        let signal_at = shutdown_wait.wait().await;
        tokio::time::sleep_until(timing.drain_deadline(signal_at)).await;
        signal_at
    };
    let guarded = invoke_handler_guarded(timeout, handler, event);
    tokio::pin!(interrupted);
    tokio::pin!(guarded);

    tokio::select! {
        biased;
        result = &mut guarded => HandlerCallOutcome::Completed(result),
        signal_at = &mut interrupted => HandlerCallOutcome::Interrupted(signal_at),
    }
}

pub(super) async fn reconcile_locked_completion(
    conn: &mut sqlx::PgConnection,
    event_id: uuid::Uuid,
) -> Result<bool, sqlx::Error> {
    let completed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM platform.domain_event_completion WHERE event_id = $1)",
    )
    .bind(event_id)
    .fetch_one(&mut *conn)
    .await?;
    if !completed {
        return Ok(false);
    }
    sqlx::query(
        r#"
        UPDATE platform.domain_events e
        SET processed_at = COALESCE(
                e.processed_at,
                (SELECT c.completed_at FROM platform.domain_event_completion c WHERE c.event_id = e.id)
            ),
            next_attempt_at = NULL,
            last_error = NULL,
            failed_at = NULL
        WHERE e.id = $1
        "#,
    )
    .bind(event_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM platform.domain_event_completion WHERE event_id = $1")
        .bind(event_id)
        .execute(&mut *conn)
        .await?;
    Ok(true)
}

/// Save a failed attempt. Without a `retry_delay`, the event is marked failed.
async fn record_event_failure(
    conn: &mut PgConnection,
    event_id: uuid::Uuid,
    attempts: i32,
    error: &str,
    retry_delay: Option<Duration>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE platform.domain_events
        SET attempts = $2,
            last_error = $3,
            next_attempt_at = clock_timestamp() + make_interval(secs => $4::double precision),
            failed_at = CASE WHEN $4 IS NULL THEN clock_timestamp() END
        WHERE id = $1
        "#,
    )
    .bind(event_id)
    .bind(attempts)
    // Postgres text cannot hold NUL, and a rejected write would stop the processor.
    .bind(error.replace('\0', "\u{fffd}"))
    .bind(retry_delay.map(|delay| delay.as_secs_f64()))
    .execute(conn)
    .await?;
    Ok(())
}

async fn record_event_completion_resolution(
    pool: &PgPool,
    event_id: uuid::Uuid,
    deadline: Option<Instant>,
) -> bool {
    let write = sqlx::query(
        r#"
        INSERT INTO platform.domain_event_completion (event_id, completed_at)
        VALUES ($1, NOW())
        ON CONFLICT (event_id) DO UPDATE SET completed_at = EXCLUDED.completed_at
        "#,
    )
    .bind(event_id)
    .execute(pool);
    match deadline {
        Some(deadline) => match tokio::time::timeout_at(deadline, write).await {
            Ok(Ok(_)) => true,
            Ok(Err(error)) => {
                warn!(%event_id, %error, "Failed to record outbox completion resolution");
                false
            }
            Err(_) => {
                warn!(%event_id, "Outbox completion resolution missed settlement deadline");
                false
            }
        },
        None => match write.await {
            Ok(_) => true,
            Err(error) => {
                warn!(%event_id, %error, "Failed to record outbox completion resolution");
                false
            }
        },
    }
}

struct CatchUnwindFuture<F>(Option<Pin<Box<F>>>);

impl<F> CatchUnwindFuture<F> {
    fn new(fut: F) -> Self {
        Self(Some(Box::pin(fut)))
    }

    fn drop_guarded(&mut self) -> std::thread::Result<()> {
        if let Some(fut) = self.0.take() {
            panic::catch_unwind(AssertUnwindSafe(move || drop(fut)))
        } else {
            Ok(())
        }
    }
}

impl<F> Drop for CatchUnwindFuture<F> {
    fn drop(&mut self) {
        let _ = self.drop_guarded();
    }
}

impl<F> Future for CatchUnwindFuture<F>
where
    F: Future,
{
    type Output = std::thread::Result<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let Some(inner) = self.0.as_mut() else {
            return Poll::Ready(Err(Box::new("outbox handler polled after completion")));
        };
        match panic::catch_unwind(AssertUnwindSafe(|| inner.as_mut().poll(cx))) {
            Ok(Poll::Ready(output)) => match self.drop_guarded() {
                Ok(()) => Poll::Ready(Ok(output)),
                Err(payload) => Poll::Ready(Err(payload)),
            },
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => {
                let _ = self.drop_guarded();
                Poll::Ready(Err(payload))
            }
        }
    }
}

fn panic_payload_to_string(payload: Box<dyn Any + Send>) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_string()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

async fn invoke_handler_guarded<F, Fut>(
    timeout: Duration,
    handler: &F,
    event: OutboxEvent,
) -> Result<(), String>
where
    F: Fn(OutboxEvent) -> Fut + Send + Sync,
    Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send,
{
    let fut = match panic::catch_unwind(AssertUnwindSafe(|| handler(event))) {
        Ok(fut) => fut,
        Err(payload) => {
            return Err(format!(
                "outbox handler panicked: {}",
                panic_payload_to_string(payload)
            ));
        }
    };

    match tokio::time::timeout(timeout, CatchUnwindFuture::new(fut)).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(error))) => Err(error.to_string()),
        Ok(Err(payload)) => Err(format!(
            "outbox handler panicked: {}",
            panic_payload_to_string(payload)
        )),
        Err(_) => Err(format!("handler timed out after {timeout:?}")),
    }
}

#[cfg(test)]
#[path = "tests/outbox_tests.rs"]
mod tests;
