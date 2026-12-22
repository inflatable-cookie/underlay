use async_trait::async_trait;
use chrono::Utc;

use crate::postgres::postgres_rows::JobRow;
use crate::{
    Job, JobCompletionOutcome, JobConfig, JobFailureOutcome, JobFailureRecordOutcome,
    JobHandlerError, JobInterruptionOutcome, JobOutcomeResolution, JobStore,
};
use underlay_core::Uuid;

use super::status::SHUTDOWN_DRAIN_MARKER;
use super::{JobRepository, RepoError, Result};

async fn claim_next(
    pool: &sqlx::PgPool,
    allowed_types: &[String],
    claim_id: &str,
    recoverable_marker: Option<&str>,
) -> Result<Option<Job>> {
    if allowed_types.is_empty() {
        return Ok(None);
    }

    let now = Utc::now();
    let mut tx = pool.begin().await?;
    // Serialize this claim with reconciliation for the same claim id. If the
    // client loses the response mid-commit, the transaction still holds this
    // advisory lock until PostgreSQL finishes commit/rollback, so a later
    // reconciliation observes the final row state.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(claim_id)
        .execute(&mut *tx)
        .await?;
    let query = if recoverable_marker.is_some() {
        r#"
        WITH claimable AS (
            SELECT id
            FROM platform.job
            WHERE status = 'pending'
              AND job_type = ANY($1)
              AND (scheduled_for IS NULL OR scheduled_for <= $2)
            ORDER BY priority DESC, scheduled_for NULLS FIRST, created_at
            LIMIT 1
            FOR UPDATE SKIP LOCKED
        )
        UPDATE platform.job j
        SET status = 'running',
            claimed_at = $2,
            claimed_by = $3,
            started_at = $2,
            heartbeat_at = $2,
            last_error = $4,
            attempts = attempts + 1
        FROM claimable c
        WHERE j.id = c.id
        RETURNING j.*
        "#
    } else {
        r#"
        WITH claimable AS (
            SELECT id
            FROM platform.job
            WHERE status = 'pending'
              AND job_type = ANY($1)
              AND (scheduled_for IS NULL OR scheduled_for <= $2)
            ORDER BY priority DESC, scheduled_for NULLS FIRST, created_at
            LIMIT 1
            FOR UPDATE SKIP LOCKED
        )
        UPDATE platform.job j
        SET status = 'running',
            claimed_at = $2,
            claimed_by = $3,
            started_at = $2,
            heartbeat_at = $2,
            attempts = attempts + 1
        FROM claimable c
        WHERE j.id = c.id
        RETURNING j.*
        "#
    };
    let mut request = sqlx::query_as::<_, JobRow>(query)
        .bind(allowed_types)
        .bind(now)
        .bind(claim_id);
    if let Some(marker) = recoverable_marker {
        request = request.bind(marker);
    }
    let row = request.fetch_optional(&mut *tx).await?;

    if row.is_some() {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(row.map(Job::from))
}

/// Implement JobStore trait for JobRepository to allow use with JobRunner.
#[async_trait]
impl JobStore for JobRepository {
    type Error = RepoError;

    async fn fetch_next(&self, allowed_types: &[String]) -> Result<Option<Job>> {
        let claim_id = format!("worker-{}", Uuid::new_v7());
        claim_next(&self.pool, allowed_types, &claim_id, None).await
    }

    async fn fetch_next_with_claim_id(
        &self,
        allowed_types: &[String],
        claim_id: &str,
    ) -> Result<Option<Job>> {
        claim_next(
            &self.pool,
            allowed_types,
            claim_id,
            Some(SHUTDOWN_DRAIN_MARKER),
        )
        .await
    }

    fn supports_claim_reconciliation(&self) -> bool {
        true
    }

    async fn mark_success(&self, job: &Job) -> Result<JobCompletionOutcome> {
        match self.mark_succeeded(job).await {
            Ok(()) => Ok(JobCompletionOutcome::Succeeded),
            Err(RepoError::Conflict(_)) => Ok(JobCompletionOutcome::LostOwnership),
            Err(err) => Err(err),
        }
    }

    async fn mark_failure(
        &self,
        job: &Job,
        error: JobHandlerError,
        config: &JobConfig,
    ) -> Result<JobFailureOutcome> {
        self.mark_failed(job, &error.message, config, error.is_permanent)
            .await
    }

    async fn mark_failure_fenced(
        &self,
        job: &Job,
        error: JobHandlerError,
        config: &JobConfig,
    ) -> Result<JobFailureRecordOutcome> {
        match self
            .mark_failed(job, &error.message, config, error.is_permanent)
            .await
        {
            Ok(outcome) => Ok(JobFailureRecordOutcome::Recorded(outcome)),
            Err(RepoError::Conflict(_)) => Ok(JobFailureRecordOutcome::LostOwnership),
            Err(err) => Err(err),
        }
    }

    async fn interrupt_claimed(&self, job: &Job, reason: &str) -> Result<JobInterruptionOutcome> {
        JobRepository::interrupt_claimed(self, job, reason).await
    }

    async fn record_outcome_resolution(
        &self,
        job: &Job,
        resolution: &JobOutcomeResolution,
    ) -> Result<bool> {
        JobRepository::record_outcome_resolution(self, job, resolution).await
    }

    async fn reconcile_claim(
        &self,
        claim_id: &str,
        reason: &str,
    ) -> Result<JobInterruptionOutcome> {
        JobRepository::reconcile_claim(self, claim_id, reason).await
    }
}
