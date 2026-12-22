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
use crate::shutdown::{drain_deadline, ShutdownReceiver};
use crate::store::{
    JobCompletionOutcome, JobFailureRecordOutcome, JobInterruptionOutcome, JobStore,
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
    /// The job store failed while fetching, recording a result, or interrupting.
    Store(E),
    /// An unfinished claimed job could not be restored because the store does
    /// not implement durable interruption disposition.
    InterruptionUnsupported { job_id: JobId },
    /// The global shutdown deadline expired before the interruption disposition
    /// could be recorded.
    InterruptionTimedOut { job_id: JobId },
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
                "global shutdown deadline expired before interrupted job {job_id} was preserved for retry"
            ),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for JobRunnerShutdownError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::InterruptionUnsupported { .. } | Self::InterruptionTimedOut { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimedShutdownOutcome {
    Completed,
    Interrupted,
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
        let Some(handler) = self.registry.handler(&job.job_type) else {
            warn!(
                job_type = %job.job_type,
                job_id = %job.id,
                "No handler registered for job type; failing claimed job"
            );
            let err = JobHandlerError::permanent(format!(
                "no handler registered for job type `{}`",
                job.job_type
            ));
            self.record_failure(job, err, &JobConfig::default()).await?;
            return Ok(());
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

        let handle_result = match panic::catch_unwind(AssertUnwindSafe(|| {
            handler.handle(job.clone())
        })) {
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

        match handle_result {
            Ok(()) => {
                match self.store.mark_success(job).await? {
                    JobCompletionOutcome::Succeeded => {
                        let duration = job
                            .started_at
                            .or(job.claimed_at)
                            .and_then(|started_at| (chrono::Utc::now() - started_at).to_std().ok());
                        self.events.emit(JobEvent::Completed {
                            job_id: job.id,
                            job_type: job.job_type.clone(),
                            attempt: job.attempts,
                            duration,
                        });
                        info!(
                            job_type = %job.job_type,
                            job_id = %job.id,
                            "Job completed successfully"
                        );
                    }
                    JobCompletionOutcome::LostOwnership => {
                        warn!(
                            job_type = %job.job_type,
                            job_id = %job.id,
                            attempt = job.attempts,
                            "Job completion ignored because attempt no longer owns the running claim"
                        );
                    }
                }
                Ok(())
            }
            Err(err) => {
                let is_permanent = err.is_permanent;
                if self.record_failure(job, err, &handler_config).await? {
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
                Ok(())
            }
        }
    }

    async fn record_failure(
        &self,
        job: &Job,
        error: JobHandlerError,
        config: &JobConfig,
    ) -> Result<bool, S::Error> {
        let message = error.message.clone();
        let outcome = match self.store.mark_failure_fenced(job, error, config).await? {
            JobFailureRecordOutcome::Recorded(outcome) => outcome,
            JobFailureRecordOutcome::LostOwnership => {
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
    /// single deadline at `signal_time + shutdown_timeout`. A job already in
    /// flight may finish normally before the drain deadline, reserving part of
    /// the window to persist an interruption disposition if it does not.
    /// Unfinished claimed jobs are returned to the store via
    /// [`JobStore::interrupt_claimed`] with their claim attempt restored, so
    /// the shutdown itself neither loses nor double-runs the job.
    ///
    /// Repeated shutdown signals are ignored. A job that panics or returns a
    /// failure while draining records its normal failure outcome instead of an
    /// interruption disposition.
    ///
    /// # Errors
    ///
    /// Returns [`JobRunnerShutdownError::Store`] for store failures,
    /// [`JobRunnerShutdownError::InterruptionUnsupported`] when the store has
    /// no durable interruption disposition, or
    /// [`JobRunnerShutdownError::InterruptionTimedOut`] when the disposition
    /// cannot be recorded before the deadline.
    pub async fn run_until_shutdown_with_timeout(
        &self,
        shutdown: &ShutdownReceiver,
        shutdown_timeout: Duration,
    ) -> Result<(), JobRunnerShutdownError<S::Error>> {
        info!(
            poll_interval_ms = self.config.poll_interval().as_millis(),
            timeout_secs = shutdown_timeout.as_secs(),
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

            let mut fetch_wait = shutdown.clone();
            let fetch = self.fetch_next_claimable();
            tokio::pin!(fetch);
            let fetched = tokio::select! {
                biased;
                result = &mut fetch => result.map_err(JobRunnerShutdownError::Store)?,
                _ = fetch_wait.wait_deadline(shutdown_timeout) => return Ok(()),
            };

            let Some(job) = fetched else {
                if shutdown.is_signaled() {
                    return Ok(());
                }
                should_sleep = true;
                processed_in_batch = 0;
                continue;
            };

            if let Some(signal_at) = shutdown.signal_time() {
                let global_deadline = signal_at + shutdown_timeout;
                self.interrupt_claimed_job_at_deadline(
                    &job,
                    "worker shutdown observed after claim: handler was not started; preserved for retry",
                    global_deadline,
                )
                .await?;
                return Ok(());
            }

            match self
                .process_claimed_job_until_shutdown(&job, shutdown, shutdown_timeout)
                .await?
            {
                ClaimedShutdownOutcome::Interrupted => return Ok(()),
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

    pub(crate) async fn process_claimed_job_until_shutdown(
        &self,
        job: &Job,
        shutdown: &ShutdownReceiver,
        shutdown_timeout: Duration,
    ) -> Result<ClaimedShutdownOutcome, JobRunnerShutdownError<S::Error>> {
        let mut receiver = shutdown.clone();
        let drain = async move {
            let signal_at = receiver.wait().await;
            let global_deadline = signal_at + shutdown_timeout;
            let drain_at = drain_deadline(global_deadline);
            tokio::time::sleep_until(drain_at).await;
            global_deadline
        };

        enum WaitOutcome<E> {
            Completed(Result<(), E>),
            Interrupted(Instant),
        }

        let outcome = {
            let execution = self.execute_claimed_job(job);
            tokio::pin!(execution);
            tokio::pin!(drain);
            tokio::select! {
                biased;
                result = &mut execution => WaitOutcome::Completed(result),
                global_deadline = &mut drain => WaitOutcome::Interrupted(global_deadline),
            }
        };

        match outcome {
            WaitOutcome::Completed(result) => {
                result.map_err(JobRunnerShutdownError::Store)?;
                Ok(ClaimedShutdownOutcome::Completed)
            }
            WaitOutcome::Interrupted(global_deadline) => {
                self.interrupt_claimed_job_at_deadline(
                    job,
                    "worker shutdown deadline exceeded: interrupted during graceful drain; preserved for retry",
                    global_deadline,
                )
                .await?;
                Ok(ClaimedShutdownOutcome::Interrupted)
            }
        }
    }

    pub(crate) async fn interrupt_claimed_job_at_deadline(
        &self,
        job: &Job,
        reason: &str,
        global_deadline: Instant,
    ) -> Result<(), JobRunnerShutdownError<S::Error>> {
        let write = self.store.interrupt_claimed(job, reason);
        tokio::pin!(write);
        let outcome = tokio::select! {
            biased;
            result = &mut write => result.map_err(JobRunnerShutdownError::Store)?,
            _ = tokio::time::sleep_until(global_deadline) => {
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
