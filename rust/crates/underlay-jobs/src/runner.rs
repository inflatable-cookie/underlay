//! Job runner for processing queued jobs.
//!
//! The runner fetches jobs from a store and dispatches them to registered handlers.
//! It supports polling mode directly. Adapter crates can add notification mode
//! for storage backends that support it.
//!
//! # Example: Polling Mode
//!
//! ```ignore
//! use underlay_jobs::{JobRunner, JobRunnerConfig};
//! use std::time::Duration;
//!
//! let runner = JobRunner::new(store, registry)
//!     .with_config(JobRunnerConfig::default().with_poll_interval(Duration::from_secs(30)));
//!
//! runner.run_forever().await?;
//! ```

use std::any::Any;
use std::future::{self, Future};
use std::panic::{self, AssertUnwindSafe};
use std::pin::{pin, Pin};
use std::task::{Context, Poll};
use std::time::Duration;

use tracing::{debug, error, info, warn};

use crate::job_events::{JobEvent, JobEventHub, JobEventSink};
use crate::registry::JobRegistry;
use crate::shutdown::{ShutdownReceiver, ShutdownTiming};
use crate::store::{
    JobCompletionOutcome, JobFailureRecordOutcome, JobInterruptionOutcome, JobOutcomeResolution,
    JobStore,
};
use crate::types::{Job, JobConfig, JobHandlerError, JobId};
use tokio::time::Instant;

/// Configuration for the job runner.
#[derive(Debug, Clone)]
pub struct JobRunnerConfig {
    /// How often to poll for new jobs when idle (fallback interval).
    ///
    /// In notification mode, this is the maximum time between checks.
    /// In polling mode, this is the interval between each poll.
    ///
    /// Default: 30 seconds (suitable for notification mode).
    /// For polling mode without notifications, consider 250ms-1s.
    poll_interval: Duration,

    /// How many jobs to process before sleeping (0 = unlimited).
    batch_size: usize,
}

impl Default for JobRunnerConfig {
    fn default() -> Self {
        Self {
            // Default to 30 seconds - appropriate for notification mode
            // where this is just a fallback safety net
            poll_interval: Duration::from_secs(30),
            batch_size: 0,
        }
    }
}

impl JobRunnerConfig {
    pub fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    pub fn batch_size(&self) -> usize {
        self.batch_size
    }

    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }

    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = batch_size;
        self
    }
}

/// Failure while draining a runner under a timed graceful shutdown.
#[derive(Debug)]
pub enum JobRunnerShutdownError<E> {
    /// The job store failed while fetching, recording a result, interrupting,
    /// or reconciling a claim.
    Store(E),
    /// An unfinished claimed job could not be restored because the store does
    /// not implement durable interruption disposition.
    InterruptionUnsupported { job_id: JobId },
    /// The settlement deadline expired before the interruption disposition
    /// could be recorded.
    InterruptionTimedOut { job_id: JobId },
    /// Both the normal outcome write and durable outcome resolution fallback
    /// failed or missed the settlement deadline.
    OutcomeSettlementUnresolved { job_id: JobId },
    /// The durable shutdown marker could not be recorded for the active claim.
    ShutdownMarkerFailed { job_id: JobId },
    /// Cancelling an in-flight fetch required claim reconciliation, but the
    /// store does not implement it.
    ClaimReconciliationUnsupported { claim_id: String },
    /// The settlement deadline expired while reconciling an ambiguous claim
    /// after a cancelled fetch response.
    ClaimReconciliationTimedOut { claim_id: String },
}

impl<E: std::fmt::Display> std::fmt::Display for JobRunnerShutdownError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(error) => write!(f, "{error}"),
            Self::InterruptionUnsupported { job_id } => write!(
                f,
                "job store cannot record durable interruption disposition for job {job_id}"
            ),
            Self::InterruptionTimedOut { job_id } => write!(
                f,
                "shutdown settlement deadline expired before interrupted job {job_id} was preserved for retry"
            ),
            Self::OutcomeSettlementUnresolved { job_id } => write!(
                f,
                "completed job {job_id} outcome could not be durably resolved before the settlement deadline"
            ),
            Self::ShutdownMarkerFailed { job_id } => write!(
                f,
                "shutdown marker could not be recorded for active job {job_id}"
            ),
            Self::ClaimReconciliationUnsupported { claim_id } => write!(
                f,
                "job store cannot reconcile cancelled claim {claim_id}"
            ),
            Self::ClaimReconciliationTimedOut { claim_id } => write!(
                f,
                "shutdown settlement deadline expired before cancelled claim {claim_id} was reconciled"
            ),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for JobRunnerShutdownError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::InterruptionUnsupported { .. }
            | Self::InterruptionTimedOut { .. }
            | Self::OutcomeSettlementUnresolved { .. }
            | Self::ShutdownMarkerFailed { .. }
            | Self::ClaimReconciliationUnsupported { .. }
            | Self::ClaimReconciliationTimedOut { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimedShutdownOutcome {
    Completed,
    Interrupted,
    LostOwnership,
}

type ClaimWorkFuture<'a, E> =
    Pin<Box<dyn std::future::Future<Output = Result<bool, E>> + Send + 'a>>;

type HeartbeatFuture<'a> = Pin<Box<dyn std::future::Future<Output = HeartbeatStop> + Send + 'a>>;

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
const HEARTBEAT_CALL_TIMEOUT: Duration = Duration::from_secs(1);
/// Keep the heartbeat fresh for recovery (5s freshness in Postgres) with enough
/// margin to interrupt an orphaned handler before recovery can release it.
const HEARTBEAT_LOSS_BUDGET: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeartbeatStop {
    LostOwnership,
    Unavailable,
}

enum ClaimedHandlerOutcome {
    Unregistered {
        error: JobHandlerError,
    },
    Executed {
        result: Result<(), JobHandlerError>,
        config: JobConfig,
        /// Measured here, because the database's clock may differ from ours.
        took: Duration,
    },
}

/// Job runner that processes jobs from a store using registered handlers.
#[derive(Debug)]
pub struct JobRunner<S> {
    store: S,
    registry: JobRegistry,
    config: JobRunnerConfig,
    events: JobEventHub,
}

impl<S> JobRunner<S>
where
    S: JobStore,
{
    /// Create a new job runner with the given store and handler registry.
    pub fn new(store: S, registry: JobRegistry) -> Self {
        Self {
            store,
            registry,
            config: JobRunnerConfig::default(),
            events: JobEventHub::new(),
        }
    }

    /// Configure the runner.
    pub fn with_config(mut self, config: JobRunnerConfig) -> Self {
        self.config = config;
        self
    }

    pub fn with_event_sink(mut self, sink: std::sync::Arc<dyn JobEventSink>) -> Self {
        self.events = self.events.with_sink(sink);
        self
    }

    /// Return the runner configuration.
    pub fn config(&self) -> &JobRunnerConfig {
        &self.config
    }

    /// Process a single job if one is available.
    ///
    /// Returns `true` if a job was processed, `false` if no job was available.
    pub async fn run_once(&self) -> Result<bool, S::Error> {
        let Some(job) = self.fetch_next_claimable().await? else {
            return Ok(false);
        };
        self.execute_claimed_job(&job).await?;
        Ok(true)
    }

    pub(crate) async fn fetch_next_claimable(&self) -> Result<Option<Job>, S::Error> {
        let allowed = self.registry.job_types();
        self.store.fetch_next(&allowed).await
    }

    async fn execute_claimed_job(&self, job: &Job) -> Result<(), S::Error> {
        let outcome = self.dispatch_claimed_job(job).await;
        self.settle_claimed_job(job, outcome, false).await
    }

    async fn dispatch_claimed_job(&self, job: &Job) -> ClaimedHandlerOutcome {
        let Some(handler) = self.registry.handler(&job.job_type) else {
            warn!(
                job_type = %job.job_type,
                job_id = %job.id,
                "No handler registered for job type; failing claimed job"
            );
            return ClaimedHandlerOutcome::Unregistered {
                error: JobHandlerError::permanent(format!(
                    "no handler registered for job type `{}`",
                    job.job_type
                )),
            };
        };

        debug!(
            job_type = %job.job_type,
            job_id = %job.id,
            attempt = job.attempts,
            "Processing job"
        );

        self.events.emit(JobEvent::Claimed {
            job_id: job.id,
            job_type: job.job_type.clone(),
            worker_id: job.claimed_by.clone(),
            attempt: job.attempts,
        });
        self.events.emit(JobEvent::Started {
            job_id: job.id,
            job_type: job.job_type.clone(),
            attempt: job.attempts,
        });

        let handler_config = handler.config();
        let started = std::time::Instant::now();

        let result = match panic::catch_unwind(AssertUnwindSafe(|| handler.handle(job.clone()))) {
            Err(payload) => Err(JobHandlerError::new(format!(
                "job handler panicked: {}",
                panic_payload_to_string(payload)
            ))),
            Ok(fut) => {
                let guarded = CatchUnwindFuture(fut);
                let outcome = if let Some(timeout_secs) = handler_config.timeout_seconds() {
                    let timeout = std::time::Duration::from_secs(u64::from(timeout_secs.max(1)));
                    match tokio::time::timeout(timeout, guarded).await {
                        Ok(res) => res,
                        Err(_) => Ok(Err(JobHandlerError::new(format!(
                            "job timed out after {}s",
                            timeout.as_secs()
                        )))),
                    }
                } else {
                    guarded.await
                };
                match outcome {
                    Ok(res) => res,
                    Err(payload) => Err(JobHandlerError::new(format!(
                        "job handler panicked: {}",
                        panic_payload_to_string(payload)
                    ))),
                }
            }
        };

        ClaimedHandlerOutcome::Executed {
            result,
            config: handler_config,
            took: started.elapsed(),
        }
    }

    async fn settle_claimed_job(
        &self,
        job: &Job,
        outcome: ClaimedHandlerOutcome,
        pre_released: bool,
    ) -> Result<(), S::Error> {
        match outcome {
            ClaimedHandlerOutcome::Unregistered { error } => {
                self.record_failure(job, error, &JobConfig::default(), pre_released)
                    .await?;
            }
            ClaimedHandlerOutcome::Executed {
                result: Ok(()),
                config: _,
                took,
            } => match self.store.mark_success(job).await? {
                JobCompletionOutcome::Succeeded => {
                    self.events.emit(JobEvent::Completed {
                        job_id: job.id,
                        job_type: job.job_type.clone(),
                        attempt: job.attempts,
                        duration: Some(took),
                    });
                    info!(
                        job_type = %job.job_type,
                        job_id = %job.id,
                        "Job completed successfully"
                    );
                }
                JobCompletionOutcome::LostOwnership => {
                    if pre_released {
                        let resolution = JobOutcomeResolution::Succeeded;
                        if self
                            .store
                            .record_outcome_resolution(job, &resolution)
                            .await?
                        {
                            self.emit_fallback_outcome(job, &resolution, Some(took));
                            return Ok(());
                        }
                    }
                    warn!(
                        job_type = %job.job_type,
                        job_id = %job.id,
                        attempt = job.attempts,
                        "Job completion ignored because attempt no longer owns the running claim"
                    );
                }
            },
            ClaimedHandlerOutcome::Executed {
                result: Err(err),
                config,
                ..
            } => {
                let is_permanent = err.is_permanent;
                if self.record_failure(job, err, &config, pre_released).await? {
                    if is_permanent {
                        error!(
                            job_type = %job.job_type,
                            job_id = %job.id,
                            "Job failed permanently"
                        );
                    } else {
                        warn!(
                            job_type = %job.job_type,
                            job_id = %job.id,
                            "Job failed (may retry)"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    async fn record_failure(
        &self,
        job: &Job,
        error: JobHandlerError,
        config: &JobConfig,
        pre_released: bool,
    ) -> Result<bool, S::Error> {
        let message = error.message.clone();
        let error_is_permanent = error.is_permanent;
        let outcome = match self.store.mark_failure_fenced(job, error, config).await? {
            JobFailureRecordOutcome::Recorded(outcome) => outcome,
            JobFailureRecordOutcome::LostOwnership => {
                if pre_released {
                    let delay = config.backoff().delay_for_attempt_with_seed(
                        job.attempts.saturating_sub(1) as u32,
                        job.id.0.as_u128() as u64,
                    );
                    let resolution = JobOutcomeResolution::Failed {
                        error: message.clone(),
                        is_permanent: error_is_permanent,
                        max_attempts: config.max_attempts(),
                        retry_delay: delay,
                    };
                    if self
                        .store
                        .record_outcome_resolution(job, &resolution)
                        .await?
                    {
                        self.emit_fallback_outcome(job, &resolution, None);
                        return Ok(true);
                    }
                }
                warn!(
                    job_type = %job.job_type,
                    job_id = %job.id,
                    attempt = job.attempts,
                    "Job failure ignored because attempt no longer owns the running claim"
                );
                return Ok(false);
            }
        };
        self.events.emit(JobEvent::Failed {
            job_id: job.id,
            job_type: job.job_type.clone(),
            error: message,
            attempt: job.attempts,
            will_retry: outcome.will_retry,
            next_retry_delay: outcome.retry_delay,
        });
        if let Some(dead_letter_id) = outcome.dead_letter_id {
            self.events.emit(JobEvent::DeadLettered {
                job_id: job.id,
                job_type: job.job_type.clone(),
                dead_letter_id,
            });
        }
        Ok(true)
    }

    /// Run the job processing loop forever using polling.
    ///
    /// This will continuously poll for and process jobs, sleeping for
    /// `poll_interval` when no jobs are available.
    ///
    /// Adapter crates may expose notification-based loops for storage backends
    /// that support wake-up events.
    pub async fn run_forever(&self) -> Result<(), S::Error> {
        self.run_until_shutdown(future::pending()).await
    }

    /// Poll for jobs until the supplied shutdown future resolves.
    ///
    /// A shutdown wakes an idle runner immediately. If a fetch or handler is
    /// already in progress, the runner settles that job before shutting down.
    ///
    /// # Errors
    ///
    /// Returns the store error if fetching a job or recording its outcome fails.
    pub async fn run_until_shutdown(
        &self,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), S::Error> {
        info!(
            poll_interval_ms = self.config.poll_interval().as_millis(),
            "Starting job runner in polling mode"
        );

        let batch_size = self.config.batch_size();
        let mut shutdown = pin!(shutdown);
        let mut should_sleep = false;
        let mut processed_in_batch = 0usize;

        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                () = async {
                    if should_sleep {
                        tokio::time::sleep(self.config.poll_interval()).await;
                    }
                } => {}
            }

            let did_work = self.run_once().await?;
            if did_work && batch_size > 0 {
                processed_in_batch += 1;
            }
            should_sleep = !did_work || (batch_size > 0 && processed_in_batch >= batch_size);
            if should_sleep {
                processed_in_batch = 0;
            }
        }
    }

    /// Poll for jobs with a bounded graceful drain.
    ///
    /// The first shutdown signal stops new claims immediately and anchors a
    /// single drain deadline at `signal_time + drain_timeout`. A job already in
    /// flight gets the full drain window to finish; once its handler completes,
    /// its outcome write is awaited under the separate settlement window rather
    /// than cancelled and reset for a duplicate run. Unfinished claimed jobs are
    /// restored through [`JobStore::interrupt_claimed`], and an ambiguous
    /// cancelled fetch is reconciled through [`JobStore::reconcile_claim`].
    ///
    /// Repeated shutdown signals are ignored. A job that panics or returns a
    /// failure while draining records its normal failure outcome instead of an
    /// interruption disposition.
    ///
    /// # Errors
    ///
    /// Returns [`JobRunnerShutdownError`] when a store operation fails, the
    /// store cannot record a safe disposition/reconciliation, or the bounded
    /// settlement window expires before the outcome or claim is resolved.
    pub async fn run_until_shutdown_with_timeout(
        &self,
        shutdown: &ShutdownReceiver,
        shutdown_timeout: Duration,
    ) -> Result<(), JobRunnerShutdownError<S::Error>> {
        self.run_until_shutdown_with_timing(shutdown, ShutdownTiming::new(shutdown_timeout))
            .await
    }

    /// Poll for jobs with an explicit drain and settlement timing budget.
    pub async fn run_until_shutdown_with_timing(
        &self,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
    ) -> Result<(), JobRunnerShutdownError<S::Error>> {
        info!(
            poll_interval_ms = self.config.poll_interval().as_millis(),
            drain_timeout_secs = timing.drain_timeout().as_secs(),
            settlement_timeout_ms = timing.settlement_timeout().as_millis(),
            "Starting job runner with timed graceful shutdown"
        );

        let batch_size = self.config.batch_size();
        let poll_interval = self.config.poll_interval();
        let mut should_sleep = false;
        let mut processed_in_batch = 0usize;

        while !shutdown.is_signaled() {
            if should_sleep {
                let mut wait = shutdown.clone();
                tokio::select! {
                    biased;
                    _ = wait.wait() => return Ok(()),
                    () = tokio::time::sleep(poll_interval) => {}
                }
                if shutdown.is_signaled() {
                    return Ok(());
                }
            }

            let Some(job) = self.fetch_claim_until_shutdown(shutdown, timing).await? else {
                if shutdown.is_signaled() {
                    return Ok(());
                }
                should_sleep = true;
                processed_in_batch = 0;
                continue;
            };

            match self
                .process_claimed_job_until_shutdown(&job, shutdown, timing)
                .await?
            {
                ClaimedShutdownOutcome::Interrupted => return Ok(()),
                ClaimedShutdownOutcome::LostOwnership => {
                    if shutdown.is_signaled() {
                        return Ok(());
                    }
                    continue;
                }
                ClaimedShutdownOutcome::Completed => {
                    processed_in_batch += 1;
                    if batch_size > 0 && processed_in_batch >= batch_size {
                        should_sleep = true;
                        processed_in_batch = 0;
                    } else {
                        should_sleep = false;
                    }
                    if shutdown.is_signaled() {
                        return Ok(());
                    }
                }
            }
        }

        Ok(())
    }

    pub(crate) async fn fetch_claim_until_shutdown(
        &self,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
    ) -> Result<Option<Job>, JobRunnerShutdownError<S::Error>> {
        if shutdown.is_signaled() {
            return Ok(None);
        }

        let allowed = self.registry.job_types();
        let claim_id = format!("worker-{}", underlay_core::Uuid::new_v7());
        if !self.store.supports_claim_reconciliation() {
            return Err(JobRunnerShutdownError::ClaimReconciliationUnsupported { claim_id });
        }
        let fetched = {
            enum FetchOutcome<E> {
                Completed(Box<Result<Option<Job>, E>>),
                Deadline(Instant),
            }

            let outcome = {
                let fence_timeout = timing.settlement_timeout();
                let fetch =
                    self.store
                        .fetch_next_with_claim_id_timed(&allowed, &claim_id, fence_timeout);
                let mut receiver = shutdown.clone();
                let drain = async move {
                    let signal_at = receiver.wait().await;
                    tokio::time::sleep_until(timing.drain_deadline(signal_at)).await;
                    signal_at
                };
                tokio::pin!(fetch);
                tokio::pin!(drain);
                tokio::select! {
                    biased;
                    result = &mut fetch => FetchOutcome::Completed(Box::new(result)),
                    signal_at = &mut drain => FetchOutcome::Deadline(signal_at),
                }
            };

            match outcome {
                FetchOutcome::Completed(result) => result.map_err(JobRunnerShutdownError::Store)?,
                FetchOutcome::Deadline(signal_at) => {
                    let settlement_deadline = timing.settlement_deadline(signal_at);
                    self.reconcile_claim_at_deadline(
                        &claim_id,
                        "worker shutdown deadline exceeded while claiming: ambiguous claim preserved for retry",
                        settlement_deadline,
                    )
                    .await?;
                    return Ok(None);
                }
            }
        };

        let Some(job) = fetched else {
            return Ok(None);
        };

        if let Some(signal_at) = shutdown.signal_time() {
            let settlement_deadline = timing.settlement_deadline(signal_at);
            self.interrupt_claimed_job_at_deadline(
                &job,
                "worker shutdown observed after claim: handler was not started; preserved for retry",
                settlement_deadline,
            )
            .await?;
            return Ok(None);
        }

        Ok(Some(job))
    }

    pub(crate) async fn reconcile_claim_at_deadline(
        &self,
        claim_id: &str,
        reason: &str,
        settlement_deadline: Instant,
    ) -> Result<(), JobRunnerShutdownError<S::Error>> {
        let reconcile = self.store.reconcile_claim(claim_id, reason);
        tokio::pin!(reconcile);
        let outcome = tokio::select! {
            biased;
            result = &mut reconcile => result.map_err(JobRunnerShutdownError::Store)?,
            _ = tokio::time::sleep_until(settlement_deadline) => {
                return Err(JobRunnerShutdownError::ClaimReconciliationTimedOut {
                    claim_id: claim_id.to_string(),
                });
            }
        };

        match outcome {
            JobInterruptionOutcome::Interrupted => {
                info!(
                    claim_id,
                    error_message = reason,
                    "Reconciled ambiguous claim durably as pending for retry"
                );
            }
            JobInterruptionOutcome::LostOwnership => {
                info!(
                    claim_id,
                    "Pending claim reconciliation found no committed running claim"
                );
            }
            JobInterruptionOutcome::Unsupported => {
                return Err(JobRunnerShutdownError::ClaimReconciliationUnsupported {
                    claim_id: claim_id.to_string(),
                });
            }
        }
        Ok(())
    }

    async fn watch_claim_heartbeat(&self, job: &Job) -> HeartbeatStop {
        let mut last_success = Instant::now();
        loop {
            let remaining = HEARTBEAT_LOSS_BUDGET.saturating_sub(last_success.elapsed());
            if remaining.is_zero() {
                return HeartbeatStop::Unavailable;
            }
            tokio::time::sleep(HEARTBEAT_INTERVAL.min(remaining)).await;
            let remaining = HEARTBEAT_LOSS_BUDGET.saturating_sub(last_success.elapsed());
            if remaining.is_zero() {
                return HeartbeatStop::Unavailable;
            }
            let call_timeout = HEARTBEAT_CALL_TIMEOUT.min(remaining);
            match tokio::time::timeout(call_timeout, self.store.heartbeat_claimed(job)).await {
                Ok(Ok(true)) => last_success = Instant::now(),
                Ok(Ok(false)) => return HeartbeatStop::LostOwnership,
                Ok(Err(error)) => {
                    warn!(job_id = %job.id, %error, "Claim heartbeat call failed");
                }
                Err(_) => {
                    warn!(job_id = %job.id, "Claim heartbeat call timed out");
                }
            }
        }
    }

    pub(crate) async fn process_claimed_job_until_shutdown(
        &self,
        job: &Job,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
    ) -> Result<ClaimedShutdownOutcome, JobRunnerShutdownError<S::Error>> {
        if let Some(signal_at) = shutdown.signal_time() {
            let settlement_deadline = timing.settlement_deadline(signal_at);
            self.interrupt_claimed_job_at_deadline(
                job,
                "worker shutdown observed before handler start: preserved for retry",
                settlement_deadline,
            )
            .await?;
            return Ok(ClaimedShutdownOutcome::Interrupted);
        }

        let mut dispatch = Box::pin(self.dispatch_claimed_job(job));
        let mut receiver = shutdown.clone();
        let mut heartbeat: HeartbeatFuture<'_> = Box::pin(self.watch_claim_heartbeat(job));
        let signal_at = tokio::select! {
                biased;
                handler_outcome = &mut dispatch => {
                    drop(heartbeat);
                    self.settle_handled_job_until_deadline(
                        job,
                        handler_outcome,
                        shutdown,
                        timing,
                        false,
                    )
                    .await?;
                    return Ok(ClaimedShutdownOutcome::Completed);
                }
                heartbeat_result = &mut heartbeat => {
                    match heartbeat_result {
                        HeartbeatStop::LostOwnership => {
                            drop(dispatch);
                            return Ok(ClaimedShutdownOutcome::LostOwnership);
                        }
                        HeartbeatStop::Unavailable => {
                            drop(dispatch);
                            let settlement_deadline =
                                Instant::now() + timing.settlement_timeout();
                            self.interrupt_claimed_job_at_deadline(
                                job,
                                "claim heartbeat could not be maintained: interrupted before stale recovery; preserved for retry",
                                settlement_deadline,
                            )
                            .await?;
                            return Ok(ClaimedShutdownOutcome::Interrupted);
                        }
                    }
                }
                signal_at = receiver.wait() => signal_at,
        };
        let drain_deadline = timing.drain_deadline(signal_at);
        let fence_timeout = timing
            .drain_timeout()
            .saturating_add(timing.settlement_timeout());
        let release_pre_fenced = self.store.supports_shutdown_pre_release();
        // Start both durable shutdown paths immediately and concurrently: the
        // marker protects a crash while the pre-release transaction is in
        // flight, while the pre-release places pending work durably if the
        // marker response is delayed or lost.
        let mut marker = Box::pin(self.store.mark_shutdown_requested(job));
        let mut marker_done = false;
        let mut release: Option<ClaimWorkFuture<'_, S::Error>> = if release_pre_fenced {
            Some(Box::pin(
                self.store.begin_shutdown_drain(job, fence_timeout),
            ))
        } else {
            None
        };
        let mut release_done = false;
        let mut pre_released = false;

        enum WaitOutcome {
            HandlerCompleted(ClaimedHandlerOutcome, bool),
            DrainDeadline,
            MarkerFailed,
            HeartbeatUnavailable,
        }

        // Race heartbeat, pre-release, marker, handler progress, and the drain
        // deadline so stalled store calls never block a ready handler, the
        // deadline, or the other durable shutdown write.
        let outcome = loop {
            let drain = tokio::time::sleep_until(drain_deadline);
            tokio::pin!(drain);
            tokio::select! {
                biased;
                handler_outcome = &mut dispatch => {
                    let release_may_have_committed = pre_released
                        || release.as_ref().is_some_and(|_| !release_done);
                    break WaitOutcome::HandlerCompleted(
                        handler_outcome,
                        release_may_have_committed,
                    );
                }
                heartbeat_result = &mut heartbeat => {
                    match heartbeat_result {
                        HeartbeatStop::LostOwnership => {
                            if release.as_ref().is_some_and(|_| !release_done) {
                                // The tracked pre-release may have committed
                                // the pending row before its response arrived;
                                // its fence protects the drain until settlement.
                                warn!(
                                    job_id = %job.id,
                                    "Claim heartbeat no longer owns the running row while pre-release is in flight"
                                );
                                heartbeat = Box::pin(future::pending::<HeartbeatStop>());
                            } else {
                                break WaitOutcome::MarkerFailed;
                            }
                        }
                        HeartbeatStop::Unavailable => {
                            break WaitOutcome::HeartbeatUnavailable;
                        }
                    }
                }
                release_result = async {
                    release
                        .as_mut()
                        .expect("release future exists while not done")
                        .await
                }, if release.is_some() && !release_done => {
                    match release_result {
                        Ok(true) => {
                            pre_released = true;
                            release_done = true;
                            heartbeat = Box::pin(future::pending::<HeartbeatStop>());
                        }
                        Ok(false) => {
                            warn!(
                                job_id = %job.id,
                                "Shutdown pre-release no longer owned the active claim; interrupting immediately so the unfinished job is durable for retry"
                            );
                            break WaitOutcome::MarkerFailed;
                        }
                        Err(error) => {
                            warn!(
                                job_id = %job.id,
                                %error,
                                "Shutdown pre-release write failed; interrupting immediately so the unfinished job is durable for retry"
                            );
                            break WaitOutcome::MarkerFailed;
                        }
                    }
                }
                marker_result = &mut marker, if !marker_done => {
                    match marker_result {
                        Ok(true) => {
                            marker_done = true;
                        }
                        Ok(false) => {
                            marker_done = true;
                            if !pre_released
                                && !release.as_ref().is_some_and(|_| !release_done)
                            {
                                warn!(
                                    job_id = %job.id,
                                    "Shutdown marker was not recorded for the active claim; interrupting immediately so the unfinished job is durable for retry"
                                );
                                break WaitOutcome::MarkerFailed;
                            }
                        }
                        Err(error) => {
                            marker_done = true;
                            if !pre_released
                                && !release.as_ref().is_some_and(|_| !release_done)
                            {
                                warn!(
                                    job_id = %job.id,
                                    %error,
                                    "Shutdown marker write failed; interrupting immediately so the unfinished job is durable for retry"
                                );
                                break WaitOutcome::MarkerFailed;
                            }
                        }
                    }
                }
                () = &mut drain => break WaitOutcome::DrainDeadline,
            }
        };

        match outcome {
            WaitOutcome::HandlerCompleted(handler_outcome, release_may_have_committed) => {
                drop(release);
                drop(heartbeat);
                self.settle_handled_job_until_deadline(
                    job,
                    handler_outcome,
                    shutdown,
                    timing,
                    release_may_have_committed,
                )
                .await?;
                Ok(ClaimedShutdownOutcome::Completed)
            }
            WaitOutcome::DrainDeadline => {
                drop(release);
                drop(dispatch);
                let settlement_deadline = timing.settlement_deadline(signal_at);
                self.interrupt_claimed_job_at_deadline(
                    job,
                    "worker shutdown deadline exceeded: interrupted during graceful drain; preserved for retry",
                    settlement_deadline,
                )
                .await?;
                Ok(ClaimedShutdownOutcome::Interrupted)
            }
            WaitOutcome::MarkerFailed => {
                drop(release);
                drop(dispatch);
                let settlement_deadline = timing.settlement_deadline(signal_at);
                self.interrupt_claimed_job_at_deadline(
                    job,
                    "worker shutdown marker or release could not be persisted: interrupted during graceful drain; preserved for retry",
                    settlement_deadline,
                )
                .await?;
                Ok(ClaimedShutdownOutcome::Interrupted)
            }
            WaitOutcome::HeartbeatUnavailable => {
                drop(release);
                drop(dispatch);
                let settlement_deadline = timing.settlement_deadline(signal_at);
                self.interrupt_claimed_job_at_deadline(
                    job,
                    "claim heartbeat could not be maintained during shutdown drain: interrupted before stale recovery; preserved for retry",
                    settlement_deadline,
                )
                .await?;
                Ok(ClaimedShutdownOutcome::Interrupted)
            }
        }
    }

    async fn settle_handled_job_until_deadline(
        &self,
        job: &Job,
        handler_outcome: ClaimedHandlerOutcome,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
        pre_released: bool,
    ) -> Result<(), JobRunnerShutdownError<S::Error>> {
        let resolution = self.outcome_resolution(job, &handler_outcome);
        let took = match &handler_outcome {
            ClaimedHandlerOutcome::Executed { took, .. } => Some(*took),
            ClaimedHandlerOutcome::Unregistered { .. } => None,
        };
        enum SettleWait<E> {
            Finished(Result<(), E>),
            PrimaryDeadline(Instant),
        }

        let outcome = {
            let settle = self.settle_claimed_job(job, handler_outcome, pre_released);
            let mut receiver = shutdown.clone();
            let primary_deadline = async move {
                let signal_at = receiver.wait().await;
                let deadline = timing.primary_settlement_deadline(signal_at);
                tokio::time::sleep_until(deadline).await;
                signal_at
            };
            tokio::pin!(settle);
            tokio::pin!(primary_deadline);
            tokio::select! {
                biased;
                result = &mut settle => SettleWait::Finished(result),
                signal_at = &mut primary_deadline => SettleWait::PrimaryDeadline(signal_at),
            }
        };

        let signal_at = match outcome {
            SettleWait::Finished(Ok(())) => return Ok(()),
            SettleWait::Finished(Err(error)) => {
                warn!(
                    job_id = %job.id,
                    %error,
                    "Normal job outcome write failed; recording durable outcome resolution"
                );
                shutdown.signal_time()
            }
            SettleWait::PrimaryDeadline(signal_at) => Some(signal_at),
        };

        if self
            .record_outcome_resolution_bounded(job, &resolution, shutdown, timing, signal_at)
            .await
        {
            self.emit_fallback_outcome(job, &resolution, took);
            Ok(())
        } else {
            Err(JobRunnerShutdownError::OutcomeSettlementUnresolved { job_id: job.id })
        }
    }

    fn outcome_resolution(
        &self,
        job: &Job,
        outcome: &ClaimedHandlerOutcome,
    ) -> JobOutcomeResolution {
        match outcome {
            ClaimedHandlerOutcome::Unregistered { error } => JobOutcomeResolution::Failed {
                error: error.message.clone(),
                is_permanent: true,
                max_attempts: 1,
                retry_delay: Duration::ZERO,
            },
            ClaimedHandlerOutcome::Executed { result: Ok(()), .. } => {
                JobOutcomeResolution::Succeeded
            }
            ClaimedHandlerOutcome::Executed {
                result: Err(error),
                config,
                ..
            } => {
                let delay = config.backoff().delay_for_attempt_with_seed(
                    job.attempts.saturating_sub(1) as u32,
                    job.id.0.as_u128() as u64,
                );
                JobOutcomeResolution::Failed {
                    error: error.message.clone(),
                    is_permanent: error.is_permanent,
                    max_attempts: config.max_attempts(),
                    retry_delay: delay,
                }
            }
        }
    }

    async fn record_outcome_resolution_bounded(
        &self,
        job: &Job,
        resolution: &JobOutcomeResolution,
        shutdown: &ShutdownReceiver,
        timing: ShutdownTiming,
        signal_at: Option<Instant>,
    ) -> bool {
        enum ReserveWait {
            Resolved(bool),
            Deadline,
        }

        let write = self.store.record_outcome_resolution(job, resolution);
        let outcome = if let Some(signal_at) = signal_at {
            let deadline = timing.settlement_deadline(signal_at);
            tokio::pin!(write);
            tokio::select! {
                biased;
                result = &mut write => match result {
                    Ok(recorded) => ReserveWait::Resolved(recorded),
                    Err(error) => {
                        warn!(job_id = %job.id, %error, "Durable outcome resolution write failed");
                        ReserveWait::Resolved(false)
                    }
                },
                _ = tokio::time::sleep_until(deadline) => ReserveWait::Deadline,
            }
        } else {
            let mut receiver = shutdown.clone();
            let deadline = async move {
                let signal_at = receiver.wait().await;
                tokio::time::sleep_until(timing.settlement_deadline(signal_at)).await;
            };
            tokio::pin!(write);
            tokio::pin!(deadline);
            tokio::select! {
                biased;
                result = &mut write => match result {
                    Ok(recorded) => ReserveWait::Resolved(recorded),
                    Err(error) => {
                        warn!(job_id = %job.id, %error, "Durable outcome resolution write failed");
                        ReserveWait::Resolved(false)
                    }
                },
                () = &mut deadline => ReserveWait::Deadline,
            }
        };

        match outcome {
            ReserveWait::Resolved(true) => true,
            ReserveWait::Resolved(false) | ReserveWait::Deadline => false,
        }
    }

    fn emit_fallback_outcome(
        &self,
        job: &Job,
        resolution: &JobOutcomeResolution,
        took: Option<Duration>,
    ) {
        match resolution {
            JobOutcomeResolution::Succeeded => {
                self.events.emit(JobEvent::Completed {
                    job_id: job.id,
                    job_type: job.job_type.clone(),
                    attempt: job.attempts,
                    duration: took,
                });
                info!(
                    job_type = %job.job_type,
                    job_id = %job.id,
                    "Completed job outcome recorded durably for recovery to apply"
                );
            }
            JobOutcomeResolution::Failed {
                error,
                is_permanent,
                max_attempts,
                retry_delay,
            } => {
                let will_retry = !is_permanent && job.attempts < *max_attempts as i32;
                self.events.emit(JobEvent::Failed {
                    job_id: job.id,
                    job_type: job.job_type.clone(),
                    error: error.clone(),
                    attempt: job.attempts,
                    will_retry,
                    next_retry_delay: will_retry.then_some(*retry_delay),
                });
                warn!(
                    job_type = %job.job_type,
                    job_id = %job.id,
                    will_retry,
                    "Completed job failure recorded durably for recovery to apply"
                );
            }
        }
    }

    pub(crate) async fn interrupt_claimed_job_at_deadline(
        &self,
        job: &Job,
        reason: &str,
        settlement_deadline: Instant,
    ) -> Result<(), JobRunnerShutdownError<S::Error>> {
        let write = self.store.interrupt_claimed(job, reason);
        tokio::pin!(write);
        let outcome = tokio::select! {
            biased;
            result = &mut write => result.map_err(JobRunnerShutdownError::Store)?,
            _ = tokio::time::sleep_until(settlement_deadline) => {
                return Err(JobRunnerShutdownError::InterruptionTimedOut { job_id: job.id });
            }
        };

        match outcome {
            JobInterruptionOutcome::Interrupted => {
                self.events.emit(JobEvent::Failed {
                    job_id: job.id,
                    job_type: job.job_type.clone(),
                    error: reason.to_string(),
                    attempt: job.attempts,
                    will_retry: true,
                    next_retry_delay: None,
                });
                info!(
                    job_type = %job.job_type,
                    job_id = %job.id,
                    error_message = reason,
                    "Recorded interrupted job disposition durably as pending for retry"
                );
            }
            JobInterruptionOutcome::LostOwnership => {
                info!(
                    job_id = %job.id,
                    "Shutdown disposition skipped after job ownership changed"
                );
            }
            JobInterruptionOutcome::Unsupported => {
                return Err(JobRunnerShutdownError::InterruptionUnsupported { job_id: job.id });
            }
        }

        Ok(())
    }

    /// Run a batch of jobs.
    ///
    /// Processes up to `limit` jobs (or until the queue is empty).
    /// Returns the number of jobs processed.
    pub async fn run_batch(&self, limit: usize) -> Result<usize, S::Error> {
        let mut processed = 0;

        while processed < limit {
            let did_work = self.run_once().await?;
            if !did_work {
                break;
            }
            processed += 1;
        }

        Ok(processed)
    }
}

struct CatchUnwindFuture<F>(F);

impl<F> Future for CatchUnwindFuture<F>
where
    F: Future + Unpin,
{
    type Output = std::thread::Result<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match panic::catch_unwind(AssertUnwindSafe(|| Pin::new(&mut self.0).poll(cx))) {
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => Poll::Ready(Err(payload)),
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

#[cfg(test)]
#[path = "tests/runner_tests/mod.rs"]
mod tests;
