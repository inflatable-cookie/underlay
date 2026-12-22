use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;

use crate::types::{
    Job, JobConfig, JobFailureOutcome, JobHandler, JobHandlerError, JobId, JobStatus,
};
use crate::{
    JobCompletionOutcome, JobEvent, JobEventSink, JobFailureRecordOutcome, JobInterruptionOutcome,
    JobOutcomeResolution, JobRegistry, JobRunner, JobRunnerConfig, JobStore,
};

mod batch;
mod dispatch;
mod failures;
mod shutdown;

#[derive(Debug, Clone, PartialEq, Eq)]
struct InterruptionCall {
    job_id: JobId,
    reason: String,
}

#[derive(Debug, Default)]
struct MemStore {
    queue: Mutex<Vec<Job>>,
    ignore_allowed_types: bool,
    stale_completion_ids: Mutex<Vec<JobId>>,
    stale_failure_ids: Mutex<Vec<JobId>>,
    stale_interrupt_ids: Mutex<Vec<JobId>>,
    interrupt_unsupported: Mutex<bool>,
    interrupt_errors: Mutex<bool>,
    interruptions: Mutex<Vec<InterruptionCall>>,
    mark_success_delay: Mutex<Option<Duration>>,
    unsupported_claim_fetch: bool,
    hang_fetch: bool,
    marker_fails: bool,
    marker_delay: Mutex<Option<Duration>>,
    heartbeat_stalled: bool,
    heartbeat_lost: bool,
    heartbeat_errors: bool,
    reconcile_calls: Mutex<Vec<String>>,
    outcome_resolutions: Mutex<Vec<(JobId, JobOutcomeResolution)>>,
    successes: Mutex<Vec<JobId>>,
    failures: Mutex<Vec<JobId>>,
    failure_calls: Mutex<Vec<FailureCall>>,
    dead_letters: Mutex<Vec<JobId>>,
}

#[derive(Debug, Clone)]
struct FailureCall {
    job_id: JobId,
    is_permanent: bool,
    max_attempts: u32,
    retry_delay_secs: u64,
}

#[derive(Debug)]
struct MemError;

impl std::fmt::Display for MemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "mem error")
    }
}

impl std::error::Error for MemError {}

#[async_trait]
impl JobStore for Arc<MemStore> {
    type Error = MemError;

    async fn fetch_next(&self, allowed_types: &[String]) -> Result<Option<Job>, Self::Error> {
        let mut q = self.queue.lock().unwrap();
        let idx = q
            .iter()
            .position(|j| self.ignore_allowed_types || allowed_types.contains(&j.job_type));
        Ok(idx.map(|i| q.remove(i)))
    }

    async fn fetch_next_with_claim_id(
        &self,
        allowed_types: &[String],
        _claim_id: &str,
    ) -> Result<Option<Job>, Self::Error> {
        if self.hang_fetch {
            std::future::pending::<()>().await;
        }
        self.fetch_next(allowed_types).await
    }

    fn supports_claim_reconciliation(&self) -> bool {
        !self.unsupported_claim_fetch
    }

    async fn heartbeat_claimed(&self, _job: &Job) -> Result<bool, Self::Error> {
        if self.heartbeat_stalled {
            std::future::pending::<()>().await;
        }
        if self.heartbeat_errors {
            return Err(MemError);
        }
        Ok(!self.heartbeat_lost)
    }

    async fn mark_shutdown_requested(&self, _job: &Job) -> Result<bool, Self::Error> {
        let delay = *self.marker_delay.lock().unwrap();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        Ok(!self.marker_fails)
    }

    async fn record_outcome_resolution(
        &self,
        job: &Job,
        resolution: &JobOutcomeResolution,
    ) -> Result<bool, Self::Error> {
        self.outcome_resolutions
            .lock()
            .unwrap()
            .push((job.id, resolution.clone()));
        Ok(true)
    }

    async fn reconcile_claim(
        &self,
        claim_id: &str,
        reason: &str,
    ) -> Result<JobInterruptionOutcome, Self::Error> {
        self.reconcile_calls
            .lock()
            .unwrap()
            .push(format!("{claim_id}:{reason}"));
        Ok(JobInterruptionOutcome::LostOwnership)
    }

    async fn mark_success(&self, job: &Job) -> Result<JobCompletionOutcome, Self::Error> {
        let delay = *self.mark_success_delay.lock().unwrap();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        if self.stale_completion_ids.lock().unwrap().contains(&job.id) {
            return Ok(JobCompletionOutcome::LostOwnership);
        }
        self.successes.lock().unwrap().push(job.id);
        Ok(JobCompletionOutcome::Succeeded)
    }

    async fn mark_failure(
        &self,
        job: &Job,
        error: JobHandlerError,
        config: &crate::types::JobConfig,
    ) -> Result<JobFailureOutcome, Self::Error> {
        self.failures.lock().unwrap().push(job.id);
        let will_retry = !error.is_permanent && (job.attempts + 1) < config.max_attempts() as i32;
        let dead_letter_id = if will_retry {
            None
        } else {
            let dead_letter_id = underlay_core::Uuid::new_v7();
            self.dead_letters.lock().unwrap().push(dead_letter_id);
            Some(dead_letter_id)
        };
        self.failure_calls.lock().unwrap().push(FailureCall {
            job_id: job.id,
            is_permanent: error.is_permanent,
            max_attempts: config.max_attempts(),
            retry_delay_secs: config.backoff().delay_for_attempt(0).as_secs(),
        });
        Ok(JobFailureOutcome {
            will_retry,
            retry_delay: will_retry.then(|| config.backoff().delay_for_attempt(0)),
            dead_letter_id,
        })
    }

    async fn mark_failure_fenced(
        &self,
        job: &Job,
        error: JobHandlerError,
        config: &crate::types::JobConfig,
    ) -> Result<JobFailureRecordOutcome, Self::Error> {
        if self.stale_failure_ids.lock().unwrap().contains(&job.id) {
            return Ok(JobFailureRecordOutcome::LostOwnership);
        }
        self.mark_failure(job, error, config)
            .await
            .map(JobFailureRecordOutcome::Recorded)
    }

    async fn interrupt_claimed(
        &self,
        job: &Job,
        reason: &str,
    ) -> Result<JobInterruptionOutcome, Self::Error> {
        if *self.interrupt_unsupported.lock().unwrap() {
            return Ok(JobInterruptionOutcome::Unsupported);
        }
        if self.stale_interrupt_ids.lock().unwrap().contains(&job.id) {
            return Ok(JobInterruptionOutcome::LostOwnership);
        }
        if *self.interrupt_errors.lock().unwrap() {
            return Err(MemError);
        }
        self.interruptions.lock().unwrap().push(InterruptionCall {
            job_id: job.id,
            reason: reason.to_string(),
        });
        Ok(JobInterruptionOutcome::Interrupted)
    }
}

#[derive(Debug, Default)]
struct RecordingEventSink {
    events: Mutex<Vec<JobEvent>>,
}

impl RecordingEventSink {
    fn events(&self) -> Vec<JobEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl JobEventSink for RecordingEventSink {
    fn on_event(&self, event: JobEvent) {
        self.events.lock().unwrap().push(event);
    }
}

fn make_test_job(job_type: &str) -> Job {
    let now = Utc::now();
    Job {
        id: underlay_core::Uuid::new_v7(),
        job_type: job_type.to_string(),
        status: JobStatus::Pending,
        payload: json!({"ok": true}),
        attempts: 0,
        max_attempts: 1,
        scheduled_for: None,
        priority: 0,
        claimed_at: None,
        claimed_by: None,
        started_at: None,
        finished_at: None,
        heartbeat_at: None,
        progress: None,
        last_error: None,
        created_at: now,
        updated_at: now,
    }
}

#[derive(Debug)]
struct TestHandler;

#[async_trait]
impl JobHandler for TestHandler {
    fn job_type(&self) -> &'static str {
        "test"
    }

    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        Ok(())
    }
}
