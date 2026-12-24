use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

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
    fence_timeout: Option<Duration>,
) -> Result<Option<Job>> {
    if allowed_types.is_empty() {
        return Ok(None);
    }

    let mut tx = pool.begin().await?;
    // Serialize this claim with reconciliation for the same claim id. If the
    // client loses the response mid-commit, the transaction still holds this
    // advisory lock until PostgreSQL finishes commit/rollback, so a later
    // reconciliation observes the final row state.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(claim_id)
        .execute(&mut *tx)
        .await?;
    // The database's clock says what is due. Workers' clocks differ from it and
    // from each other, and a slow one would leave a due job waiting.
    let (now, has_resolution_table, has_recovery_table): (DateTime<Utc>, bool, bool) =
        sqlx::query_as(
            "SELECT clock_timestamp(),
                    to_regclass('platform.job_outcome_resolution') IS NOT NULL,
                    to_regclass('platform.job_claim_recovery') IS NOT NULL",
        )
        .fetch_one(&mut *tx)
        .await?;
    let resolution_guard = if has_resolution_table {
        "AND NOT EXISTS (SELECT 1 FROM platform.job_outcome_resolution r WHERE r.job_id = j.id)"
    } else {
        ""
    };
    let fence_guard = if has_recovery_table {
        "AND NOT EXISTS (SELECT 1 FROM platform.job_claim_recovery r WHERE r.job_id = j.id AND r.claim_fence_until > NOW())"
    } else {
        ""
    };
    let marker_assignment = if recoverable_marker.is_some() {
        ", last_error = $4"
    } else {
        ""
    };
    let query = format!(
        r#"
        WITH claimable AS (
            SELECT j.id
            FROM platform.job j
            WHERE j.status = 'pending'
              AND j.job_type = ANY($1)
              AND (j.scheduled_for IS NULL OR j.scheduled_for <= $2)
              {resolution_guard}
              {fence_guard}
            ORDER BY j.priority DESC, j.scheduled_for NULLS FIRST, j.created_at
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
            {marker_assignment}
        FROM claimable c
        WHERE j.id = c.id
        RETURNING j.*
        "#
    );
    if recoverable_marker.is_some() && !has_recovery_table {
        return Err(RepoError::Conflict(
            "timed shutdown claims require SHUTDOWN_RESOLUTION_SQL migration".to_string(),
        ));
    }
    let mut request = sqlx::query_as::<_, JobRow>(sqlx::AssertSqlSafe(query))
        .bind(allowed_types)
        .bind(now)
        .bind(claim_id);
    if let Some(marker) = recoverable_marker {
        request = request.bind(marker);
    }
    let row = request.fetch_optional(&mut *tx).await?;

    if let Some(row) = &row {
        if has_recovery_table {
            let fence_ms = fence_timeout
                .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
                .unwrap_or(0);
            sqlx::query(
                r#"
                INSERT INTO platform.job_claim_recovery (
                    job_id, fence_timeout_ms, recovered_attempts,
                    recovered_claimed_by, recovered_claimed_at, updated_at
                )
                VALUES ($1, $2, NULL, NULL, NULL, NOW())
                ON CONFLICT (job_id) DO UPDATE SET
                    fence_timeout_ms = EXCLUDED.fence_timeout_ms,
                    recovered_attempts = NULL,
                    recovered_claimed_by = NULL,
                    recovered_claimed_at = NULL,
                    updated_at = NOW()
                "#,
            )
            .bind(row.id)
            .bind(fence_ms)
            .execute(&mut *tx)
            .await?;
        }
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
        claim_next(&self.pool, allowed_types, &claim_id, None, None).await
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
            Some(Duration::from_secs(1)),
        )
        .await
    }

    async fn fetch_next_with_claim_id_timed(
        &self,
        allowed_types: &[String],
        claim_id: &str,
        fence_timeout: Duration,
    ) -> Result<Option<Job>> {
        claim_next(
            &self.pool,
            allowed_types,
            claim_id,
            Some(SHUTDOWN_DRAIN_MARKER),
            Some(fence_timeout),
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

    async fn heartbeat_claimed(&self, job: &Job) -> Result<bool> {
        JobRepository::heartbeat_claimed(self, job).await
    }

    fn supports_shutdown_pre_release(&self) -> bool {
        true
    }

    async fn begin_shutdown_drain(
        &self,
        job: &Job,
        fence_timeout: std::time::Duration,
    ) -> Result<bool> {
        JobRepository::begin_shutdown_drain(self, job, fence_timeout).await
    }

    async fn mark_shutdown_requested(&self, job: &Job) -> Result<bool> {
        JobRepository::mark_shutdown_requested(self, job).await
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
