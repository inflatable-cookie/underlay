use serde_json::Value;
use tracing::instrument;

use crate::postgres::postgres_rows::JobRow;
use crate::postgres::PgDeadLetterRepository;
use crate::{Job, JobErrorRecord};
use underlay_core::Uuid;

use super::status::SHUTDOWN_DRAIN_MARKER;
use super::{to_raw, JobRepository, Result};

#[derive(sqlx::FromRow)]
struct OutcomeResolutionRow {
    attempts: i32,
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
    /// If a durable completed-outcome resolution exists for the job, it is
    /// applied instead of resetting the claim. This preserves a handler that
    /// completed before shutdown even when its normal outcome write missed the
    /// settlement deadline.
    #[instrument(skip(self))]
    pub async fn reset_stalled(&self, job_id: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let resolution = sqlx::query_as::<_, OutcomeResolutionRow>(
            r#"
            SELECT attempts, outcome, error, is_permanent, max_attempts,
                   retry_delay_ms, recorded_at
            FROM platform.job_outcome_resolution
            WHERE job_id = $1
            FOR UPDATE
            "#,
        )
        .bind(to_raw(job_id))
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(OutcomeResolutionRow {
            attempts: resolution_attempts,
            outcome,
            error,
            is_permanent,
            max_attempts,
            retry_delay_ms,
            recorded_at,
        }) = resolution
        {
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

            if let Some(row) = row {
                if (row.status == "running" || row.status == "claimed")
                    && row.attempts == resolution_attempts
                {
                    let error_history: Value =
                        sqlx::query_scalar("SELECT error_history FROM platform.job WHERE id = $1")
                            .bind(to_raw(job_id))
                            .fetch_one(&mut *tx)
                            .await?;

                    if outcome == "succeeded" {
                        sqlx::query(
                            r#"
                            UPDATE platform.job
                            SET status = 'succeeded',
                                finished_at = $2,
                                last_error = NULL,
                                updated_at = NOW()
                            WHERE id = $1
                            "#,
                        )
                        .bind(to_raw(job_id))
                        .bind(recorded_at)
                        .execute(&mut *tx)
                        .await?;
                    } else {
                        let error_message = error.unwrap_or_default();
                        let mut history = error_history;
                        if let Value::Array(ref mut entries) = history {
                            entries.push(serde_json::to_value(JobErrorRecord {
                                attempt: row.attempts,
                                error: error_message.clone(),
                                at: recorded_at,
                            })?);
                        }
                        let should_retry = !is_permanent && row.attempts < max_attempts;
                        if should_retry {
                            let retry_at =
                                recorded_at + chrono::Duration::milliseconds(retry_delay_ms);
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
                            .bind(recorded_at)
                            .bind(&error_message)
                            .bind(&history)
                            .execute(&mut *tx)
                            .await?;
                        }
                    }
                }
            }

            sqlx::query("DELETE FROM platform.job_outcome_resolution WHERE job_id = $1")
                .bind(to_raw(job_id))
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(());
        }

        sqlx::query(
            r#"
            WITH reset AS (
                UPDATE platform.job
                SET status = CASE
                        WHEN attempts < max_attempts OR last_error = $2 THEN 'pending'
                        ELSE 'failed'
                    END,
                    attempts = CASE
                        WHEN last_error = $2 THEN GREATEST(0, attempts - 1)
                        ELSE attempts
                    END,
                    claimed_at = NULL,
                    claimed_by = NULL,
                    started_at = NULL,
                    heartbeat_at = NULL,
                    finished_at = CASE
                        WHEN attempts < max_attempts OR last_error = $2 THEN NULL
                        ELSE NOW()
                    END,
                    last_error = CASE
                        WHEN last_error = $2 THEN 'Job interrupted by worker shutdown and recovered after stall'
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
        .bind(SHUTDOWN_DRAIN_MARKER)
        .execute(&mut *tx)
        .await?;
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
