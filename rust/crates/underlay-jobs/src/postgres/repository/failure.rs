use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use tracing::{debug, instrument};

use crate::postgres::postgres_dead_letters::PgDeadLetterRepository;
use crate::{Job, JobConfig, JobErrorRecord, JobFailureOutcome};

use super::{to_raw, JobRepository, RepoError, Result};

impl JobRepository {
    /// Mark a job as failed and potentially schedule for retry.
    ///
    /// # Errors
    ///
    /// Returns an error if the job is missing or the supplied attempt no
    /// longer owns the running row.
    #[instrument(skip(self, config))]
    pub async fn mark_failed(
        &self,
        job: &Job,
        error: &str,
        config: &JobConfig,
        is_permanent: bool,
    ) -> Result<JobFailureOutcome> {
        let mut tx = self.pool.begin().await?;
        let outcome = Self::mark_failed_in_tx(&mut tx, job, error, config, is_permanent).await?;
        tx.commit().await?;
        Ok(outcome)
    }

    /// Fail the running attempt within an existing transaction.
    ///
    /// Schedules a retry or writes the platform dead letter in the same transaction.
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns [`RepoError::NotFound`] for a missing job, [`RepoError::Conflict`]
    /// for a stale attempt, or a database or serialization error.
    pub async fn mark_failed_in_tx(
        conn: &mut PgConnection,
        job: &Job,
        error: &str,
        config: &JobConfig,
        is_permanent: bool,
    ) -> Result<JobFailureOutcome> {
        let job_id = job.id;
        let row: Option<(i32, i32, Value, bool)> = sqlx::query_as(
            r#"
            SELECT attempts, max_attempts, error_history, status = 'running'
            FROM platform.job
            WHERE id = $1
            FOR UPDATE
            "#,
        )
        .bind(to_raw(job_id))
        .fetch_optional(&mut *conn)
        .await?;

        let Some((attempts, max_attempts, mut error_history, is_running)) = row else {
            return Err(RepoError::NotFound(job_id));
        };
        if !is_running || attempts != job.attempts {
            return Err(RepoError::Conflict(format!(
                "job {job_id} is no longer running attempt {}",
                job.attempts
            )));
        }

        // A retry is due by the database's clock, which also decides when it is claimed.
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *conn)
            .await?;
        let job_error = JobErrorRecord {
            attempt: attempts,
            error: error.to_string(),
            at: now,
        };
        if let Value::Array(ref mut arr) = error_history {
            arr.push(serde_json::to_value(&job_error)?);
        }

        let should_retry = !is_permanent && attempts < max_attempts;

        if should_retry {
            let delay = config.backoff().delay_for_attempt_with_seed(
                attempts.saturating_sub(1) as u32,
                job_id.0.as_u128() as u64,
            );
            let retry_at = now + chrono::Duration::from_std(delay).unwrap_or_default();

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
                    heartbeat_at = NULL
                WHERE id = $1
                "#,
            )
            .bind(to_raw(job_id))
            .bind(error)
            .bind(&error_history)
            .bind(retry_at)
            .execute(conn)
            .await?;

            debug!(job_id = %job_id, retry_at = %retry_at, "Staged job retry");
            Ok(JobFailureOutcome {
                will_retry: true,
                retry_delay: Some(delay),
                dead_letter_id: None,
            })
        } else {
            let dead_letter_id =
                PgDeadLetterRepository::insert_dead_letter_in_tx(conn, job, error, &error_history)
                    .await?;

            sqlx::query(
                r#"
                UPDATE platform.job
                SET status = 'failed',
                    finished_at = $2,
                    last_error = $3,
                    error_history = $4
                WHERE id = $1
                "#,
            )
            .bind(to_raw(job_id))
            .bind(now)
            .bind(error)
            .bind(&error_history)
            .execute(conn)
            .await?;

            debug!(job_id = %job_id, "Staged permanent job failure");
            Ok(JobFailureOutcome {
                will_retry: false,
                retry_delay: None,
                dead_letter_id: Some(dead_letter_id),
            })
        }
    }
}
