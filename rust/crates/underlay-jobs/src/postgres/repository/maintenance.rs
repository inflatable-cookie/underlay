use serde_json::Value;
use tracing::instrument;

use crate::postgres::postgres_rows::JobRow;
use crate::postgres::PgDeadLetterRepository;
use crate::{Job, JobErrorRecord};
use underlay_core::Uuid;

use super::status::SHUTDOWN_DRAIN_MARKER;
use super::{to_raw, JobRepository, Result};

#[derive(sqlx::FromRow)]
struct RecoveredClaimRow {
    recovered_attempts: Option<i32>,
    recovered_claimed_by: Option<String>,
    recovered_claimed_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(sqlx::FromRow)]
struct OutcomeResolutionRow {
    attempts: i32,
    claimed_by: Option<String>,
    claimed_at: Option<chrono::DateTime<chrono::Utc>>,
    outcome: String,
    error: Option<String>,
    is_permanent: bool,
    max_attempts: i32,
    retry_delay_ms: i64,
    recorded_at: chrono::DateTime<chrono::Utc>,
}

impl JobRepository {
    /// Find stalled jobs (no heartbeat within timeout).
    #[instrument(skip(self))]
    pub async fn find_stalled(&self, timeout_seconds: i64) -> Result<Vec<Job>> {
        let rows = sqlx::query_as::<_, JobRow>(
            r#"
            SELECT *
            FROM platform.job
            WHERE status IN ('claimed', 'running')
              AND COALESCE(heartbeat_at, claimed_at, started_at, created_at)
                  < NOW() - ($1 || ' seconds')::interval
            "#,
        )
        .bind(timeout_seconds)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(Job::from).collect())
    }

    /// Reset a stalled job back to pending for retry, or mark it failed when
    /// it has already reached `max_attempts`. Failed jobs are dead-lettered
    /// in the same transaction as the status change.
    ///
    /// If a durable completed-outcome resolution exists for the same claim, it
    /// is applied instead of resetting the claim. A timed-shutdown marker on
    /// the final permitted attempt gets one durable grace retry; ordinary
    /// repeated crashes still consume attempts and eventually dead-letter.
    ///
    /// It does not check that the job has stalled. Use [`Self::reset_if_stalled`]
    /// when time has passed since [`Self::find_stalled`] found it.
    #[instrument(skip(self))]
    pub async fn reset_stalled(&self, job_id: Uuid) -> Result<()> {
        self.reset(job_id, None).await
    }

    /// Do what [`Self::reset_stalled`] does, but only if the job still has had
    /// no heartbeat for `timeout_seconds`.
    ///
    /// It looks again with the row locked. So a job that was recovered and
    /// claimed again since [`Self::find_stalled`] is left with its new worker.
    ///
    /// # Errors
    ///
    /// Returns a database error if the job cannot be read or changed.
    #[instrument(skip(self))]
    pub async fn reset_if_stalled(&self, job_id: Uuid, timeout_seconds: i64) -> Result<()> {
        self.reset(job_id, Some(timeout_seconds)).await
    }

    async fn reset(&self, job_id: Uuid, timeout_seconds: Option<i64>) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        // Serialize recovery with outcome-resolution fallback inserts for this
        // job so recovery and a concurrent completed-outcome resolution cannot
        // interleave.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(job_id.to_string())
            .execute(&mut *tx)
            .await?;

        let has_resolution_table: bool =
            sqlx::query_scalar("SELECT to_regclass('platform.job_outcome_resolution') IS NOT NULL")
                .fetch_one(&mut *tx)
                .await?;
        let has_recovery_table: bool =
            sqlx::query_scalar("SELECT to_regclass('platform.job_claim_recovery') IS NOT NULL")
                .fetch_one(&mut *tx)
                .await?;
        let has_marker_table: bool =
            sqlx::query_scalar("SELECT to_regclass('platform.job_shutdown_marker') IS NOT NULL")
                .fetch_one(&mut *tx)
                .await?;

        if has_resolution_table {
            let resolution = sqlx::query_as::<_, OutcomeResolutionRow>(
                r#"
                SELECT attempts, claimed_by, claimed_at, outcome, error,
                       is_permanent, max_attempts, retry_delay_ms, recorded_at
                FROM platform.job_outcome_resolution
                WHERE job_id = $1
                FOR UPDATE
                "#,
            )
            .bind(to_raw(job_id))
            .fetch_optional(&mut *tx)
            .await?;

            if let Some(resolution) = resolution {
                let row = sqlx::query_as::<_, JobRow>(
                    r#"
                    SELECT *
                    FROM platform.job
                    WHERE id = $1
                    FOR UPDATE
                    "#,
                )
                .bind(to_raw(job_id))
                .fetch_optional(&mut *tx)
                .await?;

                let matches_claim = row.as_ref().is_some_and(|row| {
                    (row.status == "running" || row.status == "claimed")
                        && row.attempts == resolution.attempts
                        && row.claimed_by == resolution.claimed_by
                        && row.claimed_at == resolution.claimed_at
                });
                let applies_to_pending = if row.as_ref().is_some_and(|row| row.status == "pending")
                    && has_recovery_table
                {
                    let recovered = sqlx::query_as::<_, RecoveredClaimRow>(
                        "SELECT recovered_attempts, recovered_claimed_by, recovered_claimed_at FROM platform.job_claim_recovery WHERE job_id = $1",
                    )
                    .bind(to_raw(job_id))
                    .fetch_optional(&mut *tx)
                    .await?;
                    recovered.is_some_and(|row| {
                        row.recovered_attempts == Some(resolution.attempts)
                            && row.recovered_claimed_by == resolution.claimed_by
                            && row.recovered_claimed_at == resolution.claimed_at
                    })
                } else {
                    false
                };

                if matches_claim || applies_to_pending {
                    let mut row = row.expect("matches_claim/applies_to_pending checked Some");
                    let effective_attempts = resolution.attempts;
                    row.attempts = effective_attempts;
                    let error_history: Value =
                        sqlx::query_scalar("SELECT error_history FROM platform.job WHERE id = $1")
                            .bind(to_raw(job_id))
                            .fetch_one(&mut *tx)
                            .await?;

                    if resolution.outcome == "succeeded" {
                        sqlx::query(
                            r#"
                            UPDATE platform.job
                            SET status = 'succeeded',
                                finished_at = $2,
                                attempts = $3,
                                last_error = NULL,
                                updated_at = NOW()
                            WHERE id = $1
                            "#,
                        )
                        .bind(to_raw(job_id))
                        .bind(resolution.recorded_at)
                        .bind(effective_attempts)
                        .execute(&mut *tx)
                        .await?;
                        // Mirror `mark_succeeded_attempt_in_tx`: stamp only the
                        // task that created this job (NULL for ad-hoc jobs
                        // matches no task), at the same recorded instant as
                        // `finished_at` above. `GREATEST` keeps an older
                        // recovered completion from moving the stamp
                        // backwards when overlapping runs of the same task
                        // finish out of order; it ignores NULL, so a first
                        // completion still stamps.
                        sqlx::query(
                            r#"
                            UPDATE platform.scheduled_task
                            SET last_completed_at = GREATEST(last_completed_at, $2)
                            WHERE id = (
                                SELECT scheduled_task_id
                                FROM platform.job
                                WHERE id = $1
                            )
                            "#,
                        )
                        .bind(to_raw(job_id))
                        .bind(resolution.recorded_at)
                        .execute(&mut *tx)
                        .await?;
                    } else {
                        let error_message = resolution.error.unwrap_or_default();
                        let mut history = error_history;
                        if let Value::Array(ref mut entries) = history {
                            entries.push(serde_json::to_value(JobErrorRecord {
                                attempt: effective_attempts,
                                error: error_message.clone(),
                                at: resolution.recorded_at,
                            })?);
                        }
                        let should_retry = !resolution.is_permanent
                            && effective_attempts < resolution.max_attempts;
                        if should_retry {
                            let retry_at = resolution.recorded_at
                                + chrono::Duration::milliseconds(resolution.retry_delay_ms);
                            sqlx::query(
                                r#"
                                UPDATE platform.job
                                SET status = 'pending',
                                    last_error = $2,
                                    error_history = $3,
                                    scheduled_for = $4,
                                    claimed_at = NULL,
                                    claimed_by = NULL,
                                    started_at = NULL,
                                    heartbeat_at = NULL,
                                    updated_at = NOW()
                                WHERE id = $1
                                "#,
                            )
                            .bind(to_raw(job_id))
                            .bind(&error_message)
                            .bind(&history)
                            .bind(retry_at)
                            .execute(&mut *tx)
                            .await?;
                        } else {
                            let job = Job::from(row);
                            PgDeadLetterRepository::insert_dead_letter_in_tx(
                                &mut tx,
                                &job,
                                &error_message,
                                &history,
                            )
                            .await?;
                            sqlx::query(
                                r#"
                                UPDATE platform.job
                                SET status = 'failed',
                                    finished_at = $2,
                                    last_error = $3,
                                    error_history = $4,
                                    updated_at = NOW()
                                WHERE id = $1
                                "#,
                            )
                            .bind(to_raw(job_id))
                            .bind(resolution.recorded_at)
                            .bind(&error_message)
                            .bind(&history)
                            .execute(&mut *tx)
                            .await?;
                        }
                    }

                    sqlx::query("DELETE FROM platform.job_outcome_resolution WHERE job_id = $1")
                        .bind(to_raw(job_id))
                        .execute(&mut *tx)
                        .await?;
                    tx.commit().await?;
                    return Ok(());
                }

                // The resolution belongs to an older claim that no longer owns
                // the job row; discard it before ordinary recovery.
                sqlx::query("DELETE FROM platform.job_outcome_resolution WHERE job_id = $1")
                    .bind(to_raw(job_id))
                    .execute(&mut *tx)
                    .await?;
            }
        }

        let row = sqlx::query_as::<_, JobRow>(
            r#"
            SELECT *
            FROM platform.job
            WHERE id = $1
            FOR UPDATE
            "#,
        )
        .bind(to_raw(job_id))
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(());
        };
        if row.status != "claimed" && row.status != "running" {
            tx.commit().await?;
            return Ok(());
        }

        if let Some(timeout_seconds) = timeout_seconds {
            let has_stalled: bool = sqlx::query_scalar(
                r#"
                SELECT COALESCE(heartbeat_at, claimed_at, started_at, created_at)
                    < clock_timestamp() - make_interval(secs => $2::double precision)
                FROM platform.job WHERE id = $1
                "#,
            )
            .bind(to_raw(job_id))
            .bind(timeout_seconds)
            .fetch_one(&mut *tx)
            .await?;
            if !has_stalled {
                tx.commit().await?;
                return Ok(());
            }
        }

        let is_timed_marker = row.last_error.as_deref() == Some(SHUTDOWN_DRAIN_MARKER);
        if is_timed_marker {
            let fresh_heartbeat: bool = sqlx::query_scalar(
                "SELECT coalesce($1 > clock_timestamp() - interval '5 seconds', FALSE)",
            )
            .bind(row.heartbeat_at)
            .fetch_one(&mut *tx)
            .await?;
            if fresh_heartbeat {
                // The original timed worker is still actively heartbeating;
                // recovery must not release its claim to a replacement.
                tx.commit().await?;
                return Ok(());
            }
        }
        let final_attempt = row.attempts >= row.max_attempts;
        let mut marker_consumed = false;
        if is_timed_marker && final_attempt && has_recovery_table {
            sqlx::query(
                r#"
                INSERT INTO platform.job_claim_recovery (
                    job_id, ordinary_used, updated_at
                )
                VALUES ($1, FALSE, NOW())
                ON CONFLICT (job_id) DO NOTHING
                "#,
            )
            .bind(to_raw(job_id))
            .execute(&mut *tx)
            .await?;
            let (ordinary_used, _fence_timeout_ms): (bool, i64) = sqlx::query_as(
                "SELECT ordinary_used, fence_timeout_ms FROM platform.job_claim_recovery WHERE job_id = $1 FOR UPDATE",
            )
            .bind(to_raw(job_id))
            .fetch_one(&mut *tx)
            .await?;

            let shutdown_marker_matches = if has_marker_table {
                sqlx::query_scalar(
                    r#"
                    SELECT EXISTS (
                        SELECT 1 FROM platform.job_shutdown_marker
                        WHERE job_id = $1
                          AND attempts = $2
                          AND claimed_by IS NOT DISTINCT FROM $3
                          AND claimed_at IS NOT DISTINCT FROM $4
                    )
                    "#,
                )
                .bind(to_raw(job_id))
                .bind(row.attempts)
                .bind(&row.claimed_by)
                .bind(row.claimed_at)
                .fetch_one(&mut *tx)
                .await?
            } else {
                false
            };

            // A committed shutdown marker for the active claim is durable
            // shutdown evidence and always preserves retry. Unmarked ordinary
            // crashes keep their one-shot grace so repeated ordinary crashes
            // still dead-letter.
            let use_shutdown_grace = shutdown_marker_matches;
            let use_ordinary_grace = !shutdown_marker_matches && !ordinary_used;
            if use_shutdown_grace || use_ordinary_grace {
                if !use_shutdown_grace {
                    sqlx::query(
                        "UPDATE platform.job_claim_recovery SET ordinary_used = TRUE, updated_at = NOW() WHERE job_id = $1",
                    )
                    .bind(to_raw(job_id))
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query(
                    r#"
                    UPDATE platform.job_claim_recovery
                    SET claim_fence_until = NOW()
                            + (GREATEST(fence_timeout_ms, 1000) || ' milliseconds')::interval,
                        recovered_attempts = $2,
                        recovered_claimed_by = $3,
                        recovered_claimed_at = $4,
                        updated_at = NOW()
                    WHERE job_id = $1
                    "#,
                )
                .bind(to_raw(job_id))
                .bind(row.attempts)
                .bind(&row.claimed_by)
                .bind(row.claimed_at)
                .execute(&mut *tx)
                .await?;
                if has_marker_table {
                    sqlx::query("DELETE FROM platform.job_shutdown_marker WHERE job_id = $1")
                        .bind(to_raw(job_id))
                        .execute(&mut *tx)
                        .await?;
                }
                sqlx::query(
                    r#"
                    UPDATE platform.job
                    SET status = 'pending',
                        attempts = GREATEST(0, attempts - 1),
                        claimed_at = NULL,
                        claimed_by = NULL,
                        started_at = NULL,
                        heartbeat_at = NULL,
                        last_error = 'Job interrupted by worker shutdown and recovered after stall',
                        updated_at = NOW()
                    WHERE id = $1
                    "#,
                )
                .bind(to_raw(job_id))
                .execute(&mut *tx)
                .await?;
                marker_consumed = true;
            }
        }
        if marker_consumed {
            tx.commit().await?;
            return Ok(());
        }
        if has_marker_table {
            sqlx::query("DELETE FROM platform.job_shutdown_marker WHERE job_id = $1")
                .bind(to_raw(job_id))
                .execute(&mut *tx)
                .await?;
        }

        sqlx::query(
            r#"
            WITH reset AS (
                UPDATE platform.job
                SET status = CASE WHEN attempts < max_attempts THEN 'pending' ELSE 'failed' END,
                    claimed_at = NULL,
                    claimed_by = NULL,
                    started_at = NULL,
                    heartbeat_at = NULL,
                    finished_at = CASE WHEN attempts < max_attempts THEN NULL ELSE NOW() END,
                    last_error = CASE
                        WHEN attempts < max_attempts THEN 'Job stalled and was reset'
                        ELSE 'Job stalled and exceeded max_attempts'
                    END
                WHERE id = $1 AND status IN ('claimed', 'running')
                RETURNING *
            )
            INSERT INTO platform.job_dead_letter (
                id, original_job_id, job_type, payload, attempts, max_attempts,
                priority, last_error, error_history, failed_at
            )
            SELECT gen_random_uuid(), id, job_type, payload, attempts, max_attempts,
                   priority, last_error, error_history, finished_at
            FROM reset
            WHERE status = 'failed'
            "#,
        )
        .bind(to_raw(job_id))
        .execute(&mut *tx)
        .await?;
        if is_timed_marker && has_recovery_table && row.attempts < row.max_attempts {
            let fence_timeout_ms: Option<i64> = sqlx::query_scalar(
                "SELECT fence_timeout_ms FROM platform.job_claim_recovery WHERE job_id = $1",
            )
            .bind(to_raw(job_id))
            .fetch_optional(&mut *tx)
            .await?;
            let fence_timeout_ms = fence_timeout_ms.unwrap_or(1000).max(1000);
            sqlx::query(
                r#"
                INSERT INTO platform.job_claim_recovery (
                    job_id, ordinary_used,
                    fence_timeout_ms, claim_fence_until,
                    recovered_attempts, recovered_claimed_by, recovered_claimed_at,
                    updated_at
                )
                VALUES (
                    $1, FALSE, $2,
                    NOW() + ($2 || ' milliseconds')::interval,
                    $3, $4, $5, NOW()
                )
                ON CONFLICT (job_id) DO UPDATE SET
                    fence_timeout_ms = EXCLUDED.fence_timeout_ms,
                    claim_fence_until = EXCLUDED.claim_fence_until,
                    recovered_attempts = EXCLUDED.recovered_attempts,
                    recovered_claimed_by = EXCLUDED.recovered_claimed_by,
                    recovered_claimed_at = EXCLUDED.recovered_claimed_at,
                    updated_at = NOW()
                "#,
            )
            .bind(to_raw(job_id))
            .bind(fence_timeout_ms)
            .bind(row.attempts)
            .bind(&row.claimed_by)
            .bind(row.claimed_at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        Ok(())
    }

    /// Archive completed jobs older than the specified interval.
    #[instrument(skip(self))]
    pub async fn archive_completed(&self, older_than_days: i32) -> Result<u64> {
        let result = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT platform.archive_completed_jobs(($1 || ' days')::interval)
            "#,
        )
        .bind(older_than_days)
        .fetch_one(&self.pool)
        .await?;

        Ok(result as u64)
    }

    /// Purge old job history.
    #[instrument(skip(self))]
    pub async fn purge_history(&self, older_than_days: i32) -> Result<u64> {
        let result = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT platform.purge_job_history(($1 || ' days')::interval)
            "#,
        )
        .bind(older_than_days)
        .fetch_one(&self.pool)
        .await?;

        Ok(result as u64)
    }
}
