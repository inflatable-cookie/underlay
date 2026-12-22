use chrono::Utc;
use sqlx::PgConnection;
use tracing::instrument;

use crate::{Job, JobInterruptionOutcome, JobOutcomeResolution, JobProgress};
use underlay_core::Uuid;

use super::{to_raw, JobRepository, RepoError, Result};

pub(super) const SHUTDOWN_DRAIN_MARKER: &str = "timed worker claim; recoverable if interrupted";

impl JobRepository {
    /// Mark a job as running (called when execution starts).
    #[instrument(skip(self))]
    pub async fn mark_running(&self, job_id: Uuid) -> Result<()> {
        let now = Utc::now();

        let result = sqlx::query(
            r#"
            UPDATE platform.job
            SET status = 'running',
                started_at = $2,
                heartbeat_at = $2
            WHERE id = $1 AND status = 'claimed'
            "#,
        )
        .bind(to_raw(job_id))
        .bind(now)
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(RepoError::NotFound(job_id));
        }

        Ok(())
    }

    /// Update job progress (for long-running jobs).
    #[instrument(skip(self, progress))]
    pub async fn update_progress(&self, job_id: Uuid, progress: JobProgress) -> Result<()> {
        let progress_json = serde_json::to_value(&progress)?;

        sqlx::query(
            r#"
            UPDATE platform.job
            SET progress = $2,
                heartbeat_at = NOW()
            WHERE id = $1 AND status = 'running'
            "#,
        )
        .bind(to_raw(job_id))
        .bind(progress_json)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Update heartbeat to prevent stall detection.
    #[instrument(skip(self))]
    pub async fn heartbeat(&self, job_id: Uuid) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE platform.job
            SET heartbeat_at = NOW()
            WHERE id = $1 AND status = 'running'
            "#,
        )
        .bind(to_raw(job_id))
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Mark a claimed job as succeeded, fencing on its claimed attempt count.
    ///
    /// Also updates `last_completed_at` on any scheduled task with a matching job_type.
    ///
    /// # Errors
    ///
    /// Returns [`RepoError::NotFound`] if the job does not exist or
    /// [`RepoError::Conflict`] if the supplied attempt no longer owns the running row.
    #[instrument(skip(self, job), fields(job_id = %job.id, attempts = job.attempts))]
    pub async fn mark_succeeded(&self, job: &Job) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::mark_succeeded_in_tx(&mut tx, job).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Mark the claimed attempt as succeeded within an existing transaction.
    ///
    /// Updates the matching scheduled task's completion time. Row locks last until
    /// the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::mark_succeeded_attempt_in_tx`].
    pub async fn mark_succeeded_in_tx(conn: &mut PgConnection, job: &Job) -> Result<()> {
        Self::mark_succeeded_attempt_in_tx(conn, job.id, job.attempts).await
    }

    /// Mark a job as succeeded only if it is currently running the expected attempt.
    ///
    /// Also updates `last_completed_at` on any scheduled task with a matching job_type.
    ///
    /// # Errors
    ///
    /// Returns [`RepoError::NotFound`] if the job does not exist or
    /// [`RepoError::Conflict`] if the supplied attempt no longer owns the running row.
    #[instrument(skip(self))]
    pub async fn mark_succeeded_attempt(&self, job_id: Uuid, expected_attempts: i32) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::mark_succeeded_attempt_in_tx(&mut tx, job_id, expected_attempts).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Mark the expected running attempt as succeeded within an existing transaction.
    ///
    /// Updates the matching scheduled task's completion time. Row locks last until
    /// the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns [`RepoError::NotFound`] for a missing job, [`RepoError::Conflict`]
    /// for a stale attempt, or a database error if the transition fails.
    pub async fn mark_succeeded_attempt_in_tx(
        conn: &mut PgConnection,
        job_id: Uuid,
        expected_attempts: i32,
    ) -> Result<()> {
        let row: Option<(i32, bool)> = sqlx::query_as(
            r#"
            SELECT attempts, status = 'running'
            FROM platform.job
            WHERE id = $1
            FOR UPDATE
            "#,
        )
        .bind(to_raw(job_id))
        .fetch_optional(&mut *conn)
        .await?;

        let Some((attempts, is_running)) = row else {
            return Err(RepoError::NotFound(job_id));
        };
        if !is_running || attempts != expected_attempts {
            return Err(RepoError::Conflict(format!(
                "job {job_id} is no longer running attempt {expected_attempts}"
            )));
        }

        let now = Utc::now();

        sqlx::query(
            r#"
            WITH updated_job AS (
                UPDATE platform.job
                SET status = 'succeeded',
                    finished_at = $2,
                    last_error = CASE WHEN last_error = $4 THEN NULL ELSE last_error END
                WHERE id = $1 AND status = 'running' AND attempts = $3
                RETURNING job_type
            )
            UPDATE platform.scheduled_task
            SET last_completed_at = $2
            WHERE job_type = (SELECT job_type FROM updated_job)
            "#,
        )
        .bind(to_raw(job_id))
        .bind(now)
        .bind(expected_attempts)
        .bind(SHUTDOWN_DRAIN_MARKER)
        .execute(conn)
        .await?;

        Ok(())
    }

    /// Restore an unfinished claimed job to pending for retry within an
    /// existing transaction.
    ///
    /// Fences on the running claim (attempt count, claiming worker, and claim
    /// timestamp), restores the attempt increment taken by the claim, clears
    /// active claim timestamps, and records `reason` in `last_error` without
    /// dead-lettering the job. Row locks last until the caller's transaction
    /// ends.
    ///
    /// # Errors
    ///
    /// Returns a database error if the update fails.
    pub async fn interrupt_claimed_in_tx(
        conn: &mut PgConnection,
        job: &Job,
        reason: &str,
    ) -> Result<JobInterruptionOutcome> {
        let result = sqlx::query(
            r#"
            UPDATE platform.job
            SET status = 'pending',
                attempts = GREATEST(0, attempts - 1),
                claimed_at = NULL,
                claimed_by = NULL,
                started_at = NULL,
                heartbeat_at = NULL,
                last_error = $2,
                updated_at = NOW()
            WHERE id = $1
              AND status = 'running'
              AND attempts = $3
              AND claimed_by IS NOT DISTINCT FROM $4
              AND claimed_at IS NOT DISTINCT FROM $5
            "#,
        )
        .bind(to_raw(job.id))
        .bind(reason)
        .bind(job.attempts)
        .bind(&job.claimed_by)
        .bind(job.claimed_at)
        .execute(conn)
        .await?;

        if result.rows_affected() == 1 {
            Ok(JobInterruptionOutcome::Interrupted)
        } else {
            Ok(JobInterruptionOutcome::LostOwnership)
        }
    }

    /// Restore an unfinished claimed job to pending for retry.
    ///
    /// Fences on the running claim (attempt count, claiming worker, and claim
    /// timestamp), restores the attempt increment taken by the claim, clears
    /// active claim timestamps, and records `reason` in `last_error` without
    /// dead-lettering the job.
    ///
    /// # Errors
    ///
    /// Returns a database error if the update fails.
    pub async fn interrupt_claimed(
        &self,
        job: &Job,
        reason: &str,
    ) -> Result<JobInterruptionOutcome> {
        let mut tx = self.pool.begin().await?;
        let outcome = Self::interrupt_claimed_in_tx(&mut tx, job, reason).await?;
        if outcome == JobInterruptionOutcome::Interrupted {
            tx.commit().await?;
            return Ok(outcome);
        }
        // A timed drain already durably moved the claim to a fenced pending
        // row. Record the final interruption reason against that same claim
        // without letting a stale claim touch a replacement.
        let has_recovery: bool =
            sqlx::query_scalar("SELECT to_regclass('platform.job_claim_recovery') IS NOT NULL")
                .fetch_one(&mut *tx)
                .await?;
        if has_recovery {
            let result = sqlx::query(
                r#"
                UPDATE platform.job j
                SET last_error = $2,
                    updated_at = NOW()
                FROM platform.job_claim_recovery r
                WHERE j.id = $1
                  AND r.job_id = j.id
                  AND j.status = 'pending'
                  AND r.recovered_attempts = $3
                  AND r.recovered_claimed_by IS NOT DISTINCT FROM $4
                  AND r.recovered_claimed_at IS NOT DISTINCT FROM $5
                "#,
            )
            .bind(to_raw(job.id))
            .bind(reason)
            .bind(job.attempts)
            .bind(&job.claimed_by)
            .bind(job.claimed_at)
            .execute(&mut *tx)
            .await?;
            if result.rows_affected() == 1 {
                tx.commit().await?;
                return Ok(JobInterruptionOutcome::Interrupted);
            }
        }
        tx.commit().await?;
        Ok(outcome)
    }

    /// Refresh `heartbeat_at` for this active claim, fencing on claim identity.
    pub async fn heartbeat_claimed(&self, job: &Job) -> Result<bool> {
        #[cfg(test)]
        {
            let delay = *self.heartbeat_call_delay.lock().unwrap();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
        }
        let result = sqlx::query(
            r#"
            UPDATE platform.job
            SET heartbeat_at = NOW(), updated_at = NOW()
            WHERE id = $1
              AND status = 'running'
              AND attempts = $2
              AND claimed_by IS NOT DISTINCT FROM $3
              AND claimed_at IS NOT DISTINCT FROM $4
            "#,
        )
        .bind(to_raw(job.id))
        .bind(job.attempts)
        .bind(&job.claimed_by)
        .bind(job.claimed_at)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Atomically release a running claim into a fenced pending row while the
    /// original handler keeps its drain window, and persist its shutdown marker.
    pub async fn begin_shutdown_drain(
        &self,
        job: &Job,
        fence_timeout: std::time::Duration,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(job.id.to_string())
            .execute(&mut *tx)
            .await?;
        #[cfg(test)]
        {
            let delay = *self.shutdown_pre_release_commit_delay.lock().unwrap();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
        }
        let result = sqlx::query(
            r#"
            UPDATE platform.job
            SET status = 'pending',
                attempts = GREATEST(0, attempts - 1),
                claimed_at = NULL,
                claimed_by = NULL,
                started_at = NULL,
                heartbeat_at = NULL,
                last_error = $2,
                updated_at = NOW()
            WHERE id = $1
              AND status = 'running'
              AND attempts = $3
              AND claimed_by IS NOT DISTINCT FROM $4
              AND claimed_at IS NOT DISTINCT FROM $5
            "#,
        )
        .bind(to_raw(job.id))
        .bind("worker shutdown drain in progress; preserved for retry")
        .bind(job.attempts)
        .bind(&job.claimed_by)
        .bind(job.claimed_at)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(false);
        }

        let fence_ms = i64::try_from(fence_timeout.as_millis())
            .unwrap_or(i64::MAX)
            .max(1000);
        sqlx::query(
            r#"
            INSERT INTO platform.job_claim_recovery (
                job_id, fence_timeout_ms, claim_fence_until,
                recovered_attempts, recovered_claimed_by, recovered_claimed_at, updated_at
            )
            VALUES (
                $1, $2, NOW() + ($2 || ' milliseconds')::interval,
                $3, $4, $5, NOW()
            )
            ON CONFLICT (job_id) DO UPDATE SET
                fence_timeout_ms = EXCLUDED.fence_timeout_ms,
                claim_fence_until = NOW() + (EXCLUDED.fence_timeout_ms || ' milliseconds')::interval,
                recovered_attempts = EXCLUDED.recovered_attempts,
                recovered_claimed_by = EXCLUDED.recovered_claimed_by,
                recovered_claimed_at = EXCLUDED.recovered_claimed_at,
                updated_at = NOW()
            "#,
        )
        .bind(to_raw(job.id))
        .bind(fence_ms)
        .bind(job.attempts)
        .bind(&job.claimed_by)
        .bind(job.claimed_at)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            INSERT INTO platform.job_shutdown_marker (
                job_id, attempts, claimed_by, claimed_at, marked_at
            )
            VALUES ($1, $2, $3, $4, NOW())
            ON CONFLICT (job_id) DO UPDATE SET
                attempts = EXCLUDED.attempts,
                claimed_by = EXCLUDED.claimed_by,
                claimed_at = EXCLUDED.claimed_at,
                marked_at = EXCLUDED.marked_at
            "#,
        )
        .bind(to_raw(job.id))
        .bind(job.attempts)
        .bind(&job.claimed_by)
        .bind(job.claimed_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        #[cfg(test)]
        {
            let delay = *self.shutdown_release_response_delay.lock().unwrap();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
        }
        Ok(true)
    }

    /// Record durable evidence that shutdown was observed for this active claim.
    ///
    /// Fenced to the running claim so a stale worker cannot mark a replacement.
    pub async fn mark_shutdown_requested(&self, job: &Job) -> Result<bool> {
        #[cfg(test)]
        {
            let delay = *self.shutdown_marker_commit_delay.lock().unwrap();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
        }
        let result = sqlx::query(
            r#"
            INSERT INTO platform.job_shutdown_marker (
                job_id, attempts, claimed_by, claimed_at, marked_at
            )
            SELECT $1, $2, $3, $4, NOW()
            WHERE EXISTS (
                SELECT 1 FROM platform.job
                WHERE id = $1
                  AND status = 'running'
                  AND attempts = $2
                  AND claimed_by IS NOT DISTINCT FROM $3
                  AND claimed_at IS NOT DISTINCT FROM $4
            )
            ON CONFLICT (job_id) DO UPDATE SET
                attempts = EXCLUDED.attempts,
                claimed_by = EXCLUDED.claimed_by,
                claimed_at = EXCLUDED.claimed_at,
                marked_at = EXCLUDED.marked_at
            "#,
        )
        .bind(to_raw(job.id))
        .bind(job.attempts)
        .bind(&job.claimed_by)
        .bind(job.claimed_at)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Persist a completed outcome resolution without touching the job row.
    ///
    /// Used as the bounded settlement fallback when the normal outcome write
    /// fails or stalls after shutdown. Recovery applies the resolution before
    /// resetting a stalled job so completed work is not rerun.
    ///
    /// # Errors
    ///
    /// Returns a database error if the resolution cannot be recorded.
    pub async fn record_outcome_resolution(
        &self,
        job: &Job,
        resolution: &JobOutcomeResolution,
    ) -> Result<bool> {
        let (outcome, error, is_permanent, max_attempts, retry_delay_ms) = match resolution {
            JobOutcomeResolution::Succeeded => ("succeeded", None, false, 0_i32, 0_i64),
            JobOutcomeResolution::Failed {
                error,
                is_permanent,
                max_attempts,
                retry_delay,
            } => (
                "failed",
                Some(error.as_str()),
                *is_permanent,
                *max_attempts as i32,
                retry_delay.as_millis() as i64,
            ),
        };
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(job.id.to_string())
            .execute(&mut *tx)
            .await?;
        type OutcomeJobRow = (
            String,
            i32,
            Option<String>,
            Option<chrono::DateTime<chrono::Utc>>,
        );
        type RecoveredIdentityRow = (
            Option<i32>,
            Option<String>,
            Option<chrono::DateTime<chrono::Utc>>,
        );
        let job_row: Option<OutcomeJobRow> = sqlx::query_as(
            "SELECT status, attempts, claimed_by, claimed_at FROM platform.job WHERE id = $1",
        )
        .bind(to_raw(job.id))
        .fetch_optional(&mut *tx)
        .await?;
        let matches_running_claim =
            job_row
                .as_ref()
                .is_some_and(|(status, attempts, claimed_by, claimed_at)| {
                    (*status == "running" || *status == "claimed")
                        && *attempts == job.attempts
                        && *claimed_by == job.claimed_by
                        && *claimed_at == job.claimed_at
                });
        let mut applies_to_pending = false;
        if job_row
            .as_ref()
            .is_some_and(|(status, _, _, _)| status == "pending")
        {
            let has_recovery: bool =
                sqlx::query_scalar("SELECT to_regclass('platform.job_claim_recovery') IS NOT NULL")
                    .fetch_one(&mut *tx)
                    .await?;
            if has_recovery {
                let recovered: Option<RecoveredIdentityRow> = sqlx::query_as(
                    "SELECT recovered_attempts, recovered_claimed_by, recovered_claimed_at FROM platform.job_claim_recovery WHERE job_id = $1",
                )
                .bind(to_raw(job.id))
                .fetch_optional(&mut *tx)
                .await?;
                applies_to_pending = recovered.is_some_and(|(attempts, claimed_by, claimed_at)| {
                    attempts == Some(job.attempts)
                        && claimed_by == job.claimed_by
                        && claimed_at == job.claimed_at
                });
            }
        }
        if !matches_running_claim && !applies_to_pending {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query(
            r#"
            INSERT INTO platform.job_outcome_resolution (
                job_id, attempts, claimed_by, claimed_at, outcome, error,
                is_permanent, max_attempts, retry_delay_ms, recorded_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NOW())
            ON CONFLICT (job_id) DO UPDATE SET
                attempts = EXCLUDED.attempts,
                claimed_by = EXCLUDED.claimed_by,
                claimed_at = EXCLUDED.claimed_at,
                outcome = EXCLUDED.outcome,
                error = EXCLUDED.error,
                is_permanent = EXCLUDED.is_permanent,
                max_attempts = EXCLUDED.max_attempts,
                retry_delay_ms = EXCLUDED.retry_delay_ms,
                recorded_at = EXCLUDED.recorded_at
            "#,
        )
        .bind(to_raw(job.id))
        .bind(job.attempts)
        .bind(&job.claimed_by)
        .bind(job.claimed_at)
        .bind(outcome)
        .bind(error)
        .bind(is_permanent)
        .bind(max_attempts)
        .bind(retry_delay_ms)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if applies_to_pending {
            // Recovery already returned this job to the queue before the
            // completed outcome arrived. Apply the resolution immediately while
            // the claim-exclusion fence keeps replacements from claiming it.
            self.reset_stalled(job.id).await?;
        }
        Ok(true)
    }

    /// Reconcile a claim identified by its unique claiming worker id after a
    /// cancelled fetch response.
    ///
    /// Acquires the same transaction-scoped advisory lock as the original
    /// claim, so it waits for an in-flight claim transaction to commit or roll
    /// back before inspecting the row. A committed running claim is restored to
    /// `pending` with its attempt increment undone and active claim fields
    /// cleared; no matching running claim returns `LostOwnership`.
    ///
    /// # Errors
    ///
    /// Returns a database error if the lock or update fails.
    pub async fn reconcile_claim(
        &self,
        claim_id: &str,
        reason: &str,
    ) -> Result<JobInterruptionOutcome> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(claim_id)
            .execute(&mut *tx)
            .await?;
        let result = sqlx::query(
            r#"
            UPDATE platform.job
            SET status = 'pending',
                attempts = GREATEST(0, attempts - 1),
                claimed_at = NULL,
                claimed_by = NULL,
                started_at = NULL,
                heartbeat_at = NULL,
                last_error = $2,
                updated_at = NOW()
            WHERE claimed_by = $1
              AND status = 'running'
            "#,
        )
        .bind(claim_id)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        if result.rows_affected() == 1 {
            Ok(JobInterruptionOutcome::Interrupted)
        } else {
            Ok(JobInterruptionOutcome::LostOwnership)
        }
    }

    /// Cancel a job.
    #[instrument(skip(self))]
    pub async fn cancel(&self, job_id: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::cancel_in_tx(&mut tx, job_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Cancel a pending or claimed job within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns [`RepoError::NotFound`] if the job is missing or cannot be cancelled,
    /// or a database error if the update fails.
    pub async fn cancel_in_tx(conn: &mut PgConnection, job_id: Uuid) -> Result<()> {
        let now = Utc::now();

        let result = sqlx::query(
            r#"
            UPDATE platform.job
            SET status = 'cancelled',
                finished_at = $2
            WHERE id = $1 AND status IN ('pending', 'claimed')
            "#,
        )
        .bind(to_raw(job_id))
        .bind(now)
        .execute(conn)
        .await?;

        if result.rows_affected() == 0 {
            return Err(RepoError::NotFound(job_id));
        }

        Ok(())
    }
}
