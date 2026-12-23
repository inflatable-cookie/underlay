//! The job for one message, and the sweep that finds what was left behind.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::PgConnection;
use underlay_email::{DeliveryOutcome, MessageKind, OutcomeReason};
use underlay_jobs::postgres::JobRepository;
use underlay_jobs::{
    Job, JobConfig, JobHandler, JobHandlerError, JobRegistry, ScheduledTaskDefinition,
};
use uuid::Uuid;

use crate::delivery::{begin, Delivery};
use crate::error::DeliveryResult;
use crate::restore::is_held;
use crate::send::{is_paused, Answer, Next, Stored};
use crate::words::MessageStatus;

const SEND: &str = "delivery.send";
const SWEEP: &str = "delivery.sweep";

/// The most rows of each sort that one sweep handles.
const SWEEP_ROWS: i64 = 500;

/// Write a job for a message. It holds nothing but the ID.
pub(crate) async fn enqueue(
    conn: &mut PgConnection,
    message: Uuid,
    at: Option<DateTime<Utc>>,
) -> DeliveryResult<()> {
    let payload = json!({ "message_id": message });
    JobRepository::enqueue_in_tx(conn, SEND, &payload, &JobConfig::default(), at).await?;
    Ok(())
}

struct Send(Delivery);

#[async_trait]
impl JobHandler for Send {
    fn job_type(&self) -> &'static str {
        SEND
    }

    async fn handle(&self, job: Job) -> Result<(), JobHandlerError> {
        let id = job.payload["message_id"].as_str().map(Uuid::parse_str);
        let Some(Ok(id)) = id else {
            return Err(JobHandlerError::permanent("the job names no message"));
        };
        // The message stays queued after an error, and the sweep makes a new job.
        self.0.send_queued(id).await.map_err(failed)
    }
}

struct Sweep(Delivery);

#[async_trait]
impl JobHandler for Sweep {
    fn job_type(&self) -> &'static str {
        SWEEP
    }

    async fn handle(&self, _: Job) -> Result<(), JobHandlerError> {
        self.0.sweep().await.map_err(failed)
    }
}

fn failed(error: crate::DeliveryError) -> JobHandlerError {
    JobHandlerError::new(error.to_string())
}

impl Delivery {
    /// Add the handlers that send queued messages. Every worker needs them.
    pub fn register_jobs(&self, registry: &mut JobRegistry) {
        registry.register(Send(self.clone()));
        registry.register(Sweep(self.clone()));
    }

    /// Register this with the scheduler. Without it a message whose job was lost is
    /// never sent, and a crashed attempt is never closed.
    pub fn sweep_task() -> ScheduledTaskDefinition {
        ScheduledTaskDefinition {
            name: SWEEP,
            job_type: SWEEP,
            schedule: "0 * * * * *",
            payload: json!({}),
            config: JobConfig::default(),
        }
    }

    /// Close what a crash left open, and make a job for each queued message that
    /// has none. Sends nothing itself.
    pub(crate) async fn sweep(&self) -> DeliveryResult<()> {
        let open: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT id, message_id FROM delivery.attempt
             WHERE outcome IS NULL AND lease_until < clock_timestamp()
             ORDER BY lease_until LIMIT $1",
        )
        .bind(SWEEP_ROWS)
        .fetch_all(&self.pool)
        .await?;
        for (attempt, message) in open {
            let outcome = self.look_up(message).await;
            let answer = Answer {
                outcome: outcome.unwrap_or(DeliveryOutcome::Unknown {
                    reason: OutcomeReason::TimedOut,
                }),
                heard: false,
            };
            if let Err(error) = self.finish_attempt(attempt, &answer, Next::Fail).await {
                // One message must not keep the others from being closed.
                tracing::warn!(message_id = %message, %error, "an attempt was not closed");
            }
        }
        self.close_late().await?;
        self.enqueue_lost().await
    }

    /// A code whose process is gone, and a message nobody took over.
    async fn close_late(&self) -> DeliveryResult<()> {
        let mut tx = begin(&self.pool).await?;
        let late: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message m
             WHERE expires_at <= clock_timestamp() AND (status = 'takeover'
                 OR (status = 'sending' AND is_code AND NOT EXISTS (
                     SELECT FROM delivery.attempt a
                     WHERE a.message_id = m.id AND a.outcome IS NULL)))
             ORDER BY id LIMIT $1 FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(SWEEP_ROWS)
        .fetch_all(&mut *tx)
        .await?;
        for id in late {
            let Some(message) = Stored::read(&mut tx, id).await? else {
                continue;
            };
            let status = if message.status == MessageStatus::Takeover.as_str() {
                MessageStatus::Expired
            } else {
                MessageStatus::Failed
            };
            self.end(&mut tx, &message, status, None).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn enqueue_lost(&self) -> DeliveryResult<()> {
        let kind = MessageKind::Service;
        let mut tx = begin(&self.pool).await?;
        if is_held(&mut tx, kind, self.settings.restore).await? {
            return Ok(());
        }
        let paused = match self.streams.names(kind) {
            Some((provider, stream)) => is_paused(&mut tx, provider, &stream).await?,
            None => true,
        };
        // A paused stream gets one message at a time, and not the same one each
        // minute: that one may have a fault of its own.
        let lost: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message m
             WHERE status = 'queued' AND kind = $1
                 AND coalesce(not_before, created_at + interval '1 minute') <= clock_timestamp()
                 AND NOT EXISTS (
                     SELECT FROM platform.job j
                     WHERE j.job_type = $2 AND j.status IN ('pending', 'claimed', 'running')
                         AND j.payload ->> 'message_id' = m.id::text)
                 AND NOT ($4 AND EXISTS (
                     SELECT FROM platform.job j
                     WHERE j.job_type = $2 AND (j.status IN ('claimed', 'running')
                         OR (j.status = 'pending' AND coalesce(j.scheduled_for <= clock_timestamp(), true)))))
             ORDER BY CASE WHEN $4 THEN random() END, created_at, id LIMIT $3",
        )
        .bind(kind.as_str())
        .bind(SEND)
        .bind(if paused { 1 } else { SWEEP_ROWS })
        .bind(paused)
        .fetch_all(&mut *tx)
        .await?;
        for id in lost {
            enqueue(&mut tx, id, None).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
