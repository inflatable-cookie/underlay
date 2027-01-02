use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use tracing::{debug, instrument};

use crate::postgres::postgres_rows::JobRow;
use crate::{Job, JobConfig, JobEvent};
use underlay_core::Uuid;

use super::{to_raw, JobRepository, Result};

impl JobRepository {
    /// Create a new job to run immediately.
    #[instrument(skip(self, payload), fields(job_type = %job_type))]
    pub async fn create(&self, job_type: &str, payload: Value, config: &JobConfig) -> Result<Uuid> {
        self.create_scheduled(job_type, payload, config, None).await
    }

    /// Create a job scheduled for a specific time.
    #[instrument(skip(self, payload), fields(job_type = %job_type))]
    pub async fn create_scheduled(
        &self,
        job_type: &str,
        payload: Value,
        config: &JobConfig,
        scheduled_for: Option<DateTime<Utc>>,
    ) -> Result<Uuid> {
        let mut tx = self.pool.begin().await?;
        let id = Self::enqueue_in_tx(&mut tx, job_type, &payload, config, scheduled_for).await?;
        tx.commit().await?;
        self.emit_enqueued(id, job_type, scheduled_for);
        Ok(id)
    }

    /// Enqueue a job within an existing transaction.
    ///
    /// Pass a connection from the caller's transaction. Row locks last until it ends.
    /// Call [`Self::emit_enqueued`] after committing to notify the in-process event sink.
    /// Postgres delivers the database trigger's notification on commit.
    ///
    /// # Errors
    ///
    /// Returns a database error if the insert fails.
    pub async fn enqueue_in_tx(
        conn: &mut PgConnection,
        job_type: &str,
        payload: &Value,
        config: &JobConfig,
        scheduled_for: Option<DateTime<Utc>>,
    ) -> Result<Uuid> {
        Self::insert_job(conn, job_type, payload, config, scheduled_for, None).await
    }

    /// Enqueue an immediate job whose success completes `scheduled_task_id`.
    pub(crate) async fn enqueue_for_scheduled_task_in_tx(
        conn: &mut PgConnection,
        job_type: &str,
        payload: &Value,
        config: &JobConfig,
        scheduled_task_id: Uuid,
    ) -> Result<Uuid> {
        Self::insert_job(
            conn,
            job_type,
            payload,
            config,
            None,
            Some(scheduled_task_id),
        )
        .await
    }

    async fn insert_job(
        conn: &mut PgConnection,
        job_type: &str,
        payload: &Value,
        config: &JobConfig,
        scheduled_for: Option<DateTime<Utc>>,
        scheduled_task_id: Option<Uuid>,
    ) -> Result<Uuid> {
        let id = Uuid::new_v7();

        sqlx::query(
            r#"
            INSERT INTO platform.job (
                id, job_type, payload, max_attempts, scheduled_for, priority, scheduled_task_id
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            "#,
        )
        .bind(to_raw(id))
        .bind(job_type)
        .bind(payload)
        .bind(config.max_attempts() as i32)
        .bind(scheduled_for)
        .bind(config.priority())
        .bind(scheduled_task_id.map(to_raw))
        .execute(conn)
        .await?;

        Ok(id)
    }

    /// Notify the repository's event sink after committing a job enqueue.
    ///
    /// Use the job ID, type, and schedule passed to or returned by
    /// [`Self::enqueue_in_tx`]. Pool-based creation emits this event automatically.
    pub fn emit_enqueued(&self, id: Uuid, job_type: &str, scheduled_for: Option<DateTime<Utc>>) {
        self.events.emit(JobEvent::Enqueued {
            job_id: id,
            job_type: job_type.to_string(),
            scheduled_for,
        });
        debug!(job_id = %id, "Created job");
    }

    /// Claim a batch of pending jobs for processing.
    ///
    /// Uses `FOR UPDATE SKIP LOCKED` for safe concurrent access. The database's
    /// clock says what is due.
    #[instrument(skip(self))]
    pub async fn claim_batch(&self, worker_id: &str, limit: usize) -> Result<Vec<Job>> {
        let rows = sqlx::query_as::<_, JobRow>(
            r#"
            WITH claimable AS (
                SELECT id
                FROM platform.job
                WHERE status = 'pending'
                  AND (scheduled_for IS NULL OR scheduled_for <= statement_timestamp())
                ORDER BY priority DESC, scheduled_for NULLS FIRST, created_at
                LIMIT $1
                FOR UPDATE SKIP LOCKED
            )
            UPDATE platform.job j
            SET status = 'claimed',
                claimed_at = statement_timestamp(),
                claimed_by = $2,
                attempts = attempts + 1
            FROM claimable c
            WHERE j.id = c.id
            RETURNING j.*
            "#,
        )
        .bind(limit as i64)
        .bind(worker_id)
        .fetch_all(&self.pool)
        .await?;

        let jobs: Vec<Job> = rows.into_iter().map(Job::from).collect();
        debug!(count = jobs.len(), "Claimed jobs");
        Ok(jobs)
    }
}
