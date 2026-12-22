//! Abstract job store trait.
//!
//! This trait defines the interface for job persistence. Concrete storage
//! adapters live in backend-specific modules such as `underlay_jobs::postgres`.

use std::time::Duration;

use async_trait::async_trait;

use crate::types::{Job, JobConfig, JobFailureOutcome, JobHandlerError};

/// Result of attempting to mark a claimed job as completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobCompletionOutcome {
    /// The claimed attempt still owned the running job and marked it succeeded.
    Succeeded,
    /// Another worker reclaimed or finalized the job before this attempt finished.
    LostOwnership,
}

/// Result of attempting to record a claimed job's failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobFailureRecordOutcome {
    /// The claimed attempt still owned the running job and recorded the failure.
    Recorded(JobFailureOutcome),
    /// Another worker reclaimed or finalized the job before this attempt failed.
    LostOwnership,
}

/// Completed handler outcome that may need durable resolution when the normal
/// settlement write fails or stalls after shutdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobOutcomeResolution {
    /// The handler completed successfully.
    Succeeded,
    /// The handler returned a failure with its retry configuration.
    Failed {
        error: String,
        is_permanent: bool,
        max_attempts: u32,
        retry_delay: Duration,
    },
}

/// Result of returning an unfinished claimed job to the queue for retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobInterruptionOutcome {
    /// The claim still owned the running row and was restored to pending.
    Interrupted,
    /// Another worker reclaimed or finalized the job before this attempt could
    /// record its interruption.
    LostOwnership,
    /// The store does not implement durable interruption disposition.
    Unsupported,
}

/// Abstract storage backend for jobs.
///
/// Implement this trait to provide custom storage for the job queue.
/// Enable the `postgres` feature for the built-in PostgreSQL adapter.
#[async_trait]
pub trait JobStore: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Fetch the next available job that matches one of the allowed types.
    async fn fetch_next(&self, allowed_types: &[String]) -> Result<Option<Job>, Self::Error>;

    /// Fetch the next job using a caller-supplied unique claim id.
    ///
    /// Timed graceful shutdown uses this together with
    /// [`reconcile_claim`](Self::reconcile_claim) so cancelling an in-flight
    /// fetch cannot strand a committed claim when the response is lost. The
    /// default delegates to [`fetch_next`](Self::fetch_next) for existing
    /// stores that do not opt into cancellation-safe claims.
    async fn fetch_next_with_claim_id(
        &self,
        allowed_types: &[String],
        claim_id: &str,
    ) -> Result<Option<Job>, Self::Error> {
        let _ = claim_id;
        self.fetch_next(allowed_types).await
    }

    /// Fetch with a claim id and record the settlement fence duration that
    /// recovery must honor before a replacement may claim the recovered row.
    async fn fetch_next_with_claim_id_timed(
        &self,
        allowed_types: &[String],
        claim_id: &str,
        fence_timeout: Duration,
    ) -> Result<Option<Job>, Self::Error> {
        let _ = fence_timeout;
        self.fetch_next_with_claim_id(allowed_types, claim_id).await
    }

    /// Whether this store implements cancellation-safe claims through
    /// [`fetch_next_with_claim_id`](Self::fetch_next_with_claim_id) and
    /// [`reconcile_claim`](Self::reconcile_claim).
    ///
    /// Timed shutdown only cancels an in-flight fetch when this returns true.
    /// Stores that leave the default `false` finish the fetch first so a
    /// cancelled UPDATE RETURNING cannot strand a claim.
    fn supports_claim_reconciliation(&self) -> bool {
        false
    }

    /// Mark a claimed job as successfully completed, fencing on its attempt count.
    ///
    /// Returns [`JobCompletionOutcome::LostOwnership`] when the claimed attempt
    /// no longer owns the running row (for example after stall recovery), so the
    /// runner can log and continue without emitting a duplicate completion event
    /// or terminating its loop.
    async fn mark_success(&self, job: &Job) -> Result<JobCompletionOutcome, Self::Error>;

    /// Mark a job as failed with the given error.
    async fn mark_failure(
        &self,
        job: &Job,
        error: JobHandlerError,
        config: &JobConfig,
    ) -> Result<JobFailureOutcome, Self::Error>;

    /// Mark a claimed job as failed with the given error, fencing on its attempt count.
    ///
    /// Returns [`JobFailureRecordOutcome::LostOwnership`] when the claimed attempt
    /// no longer owns the running row (for example after stall recovery), so the
    /// runner can log and continue without emitting a duplicate failure event
    /// or terminating its loop.
    ///
    /// The default implementation delegates to [`JobStore::mark_failure`] and
    /// wraps the result in [`JobFailureRecordOutcome::Recorded`] to preserve
    /// backwards compatibility for existing store implementations.
    async fn mark_failure_fenced(
        &self,
        job: &Job,
        error: JobHandlerError,
        config: &JobConfig,
    ) -> Result<JobFailureRecordOutcome, Self::Error> {
        self.mark_failure(job, error, config)
            .await
            .map(JobFailureRecordOutcome::Recorded)
    }

    /// Restore an unfinished claimed job to pending for retry.
    ///
    /// The transition must fence on the supplied claim (attempt count and
    /// running state), restore the attempt increment taken when the job was
    /// claimed, clear active claim fields, and record `reason` without
    /// dead-lettering the job or inflating its attempt count.
    ///
    /// Implement this for stores that support timed graceful shutdown. The
    /// default reports [`JobInterruptionOutcome::Unsupported`] so existing
    /// stores remain source-compatible and timed shutdown fails loudly instead
    /// of silently dropping a claimed job.
    async fn interrupt_claimed(
        &self,
        job: &Job,
        reason: &str,
    ) -> Result<JobInterruptionOutcome, Self::Error> {
        let _ = (job, reason);
        Ok(JobInterruptionOutcome::Unsupported)
    }

    /// Refresh the lease/heartbeat for an actively running claim.
    ///
    /// Returns `false` when the claim no longer owns the running row. The
    /// default is a no-op returning `true` for stores without lease tracking.
    async fn heartbeat_claimed(&self, job: &Job) -> Result<bool, Self::Error> {
        let _ = job;
        Ok(true)
    }

    /// Whether this store atomically releases a draining claim to a fenced
    /// pending row while keeping the active handler eligible to finish.
    fn supports_shutdown_pre_release(&self) -> bool {
        false
    }

    /// Atomically persist shutdown evidence, restore the unfinished claim to a
    /// fenced pending row, and preserve its identity so a handler that finishes
    /// during the drain can still apply its outcome. The claim fence lasts for
    /// `fence_timeout`.
    ///
    /// Returns `true` when the active claim was released; `false` when this
    /// store does not support pre-release or ownership was already lost.
    async fn begin_shutdown_drain(
        &self,
        job: &Job,
        fence_timeout: Duration,
    ) -> Result<bool, Self::Error> {
        let _ = (job, fence_timeout);
        Ok(false)
    }

    /// Persist a durable marker that shutdown was observed while this claimed
    /// job was in flight, allowing recovery to grant a separate shutdown crash
    /// grace even after an ordinary crash used the ordinary grace.
    async fn mark_shutdown_requested(&self, job: &Job) -> Result<bool, Self::Error> {
        let _ = job;
        Ok(false)
    }

    /// Persist a completed outcome to a separate durable resolution record
    /// when the normal settlement write fails or misses its shutdown deadline.
    ///
    /// Recovery must apply this resolution before resetting a stalled job so
    /// completed work is not rerun or dead-lettered. The default reports `false`
    /// (unsupported), causing timed shutdown to surface an explicit unresolved
    /// outcome error rather than claiming durability it does not have.
    async fn record_outcome_resolution(
        &self,
        job: &Job,
        resolution: &JobOutcomeResolution,
    ) -> Result<bool, Self::Error> {
        let _ = (job, resolution);
        Ok(false)
    }

    /// Reconcile a claim made under `claim_id` whose fetch future was
    /// cancelled before its response was observed.
    ///
    /// Implementations must serialize with the original claim so they can
    /// distinguish an in-flight claim from one that committed or rolled back,
    /// then restore any committed running row to `pending` with its attempt
    /// restored and clear claim fields. Return
    /// [`JobInterruptionOutcome::LostOwnership`] when no running row owned by
    /// `claim_id` exists after the original claim settles.
    ///
    /// The default reports [`JobInterruptionOutcome::Unsupported`].
    async fn reconcile_claim(
        &self,
        claim_id: &str,
        reason: &str,
    ) -> Result<JobInterruptionOutcome, Self::Error> {
        let _ = (claim_id, reason);
        Ok(JobInterruptionOutcome::Unsupported)
    }
}
