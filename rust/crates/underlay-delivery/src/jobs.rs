//! The jobs for one message and for a group, and the sweep that finds what was left
//! behind.

use std::future::{poll_fn, Future};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use underlay_email::{DeliveryOutcome, MessageKind, OutcomeReason};
use underlay_jobs::postgres::JobRepository;
use underlay_jobs::{
    Job, JobConfig, JobHandler, JobHandlerError, JobRegistry, ScheduledTaskDefinition,
};
use uuid::Uuid;

use crate::delivery::{begin, Delivery};
use crate::error::{DeliveryError, DeliveryResult};
use crate::events::message_kind;
use crate::groups::wake_group;
use crate::restore::is_held;
use crate::send::{is_paused, Answer, Next};
use crate::words::Channel;

const SEND: &str = "delivery.send";
const GROUP: &str = "delivery.group";
const SWEEP: &str = "delivery.sweep";

/// The longest one job may run, in seconds. A killed job starts again after twice as long,
/// so a slow worker is not taken for a dead one. If it is, the row locks still keep a
/// message from going twice.
const TIMEOUT: u32 = 150;
const STALLED_AFTER: i64 = 2 * TIMEOUT as i64;

/// The most rows of each sort that one sweep handles.
const SWEEP_ROWS: i64 = 500;
/// Below everything that keeps the usual priority, and a group below that.
const OPTIONAL_PRIORITY: i32 = -5;
const GROUP_PRIORITY: i32 = -10;

/// Write a job for a message. It holds nothing but the ID. An optional one lets every
/// service message go first.
pub(crate) async fn enqueue(
    conn: &mut PgConnection,
    message: Uuid,
    kind: MessageKind,
    at: Option<DateTime<Utc>>,
) -> DeliveryResult<()> {
    let config = match kind {
        MessageKind::Service => JobConfig::default(),
        MessageKind::Optional => JobConfig::default().with_priority(OPTIONAL_PRIORITY),
    };
    let payload = json!({ "message_id": message });
    JobRepository::enqueue_in_tx(conn, SEND, &payload, &config, at).await?;
    Ok(())
}

/// Write a job for a group. It holds nothing but the ID.
pub(crate) async fn enqueue_group(
    conn: &mut PgConnection,
    group: Uuid,
    wait: Duration,
) -> DeliveryResult<()> {
    let at: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT clock_timestamp() + make_interval(secs => $1) WHERE $1 > 0")
            .bind(wait.as_secs_f64())
            .fetch_optional(&mut *conn)
            .await?;
    let config = JobConfig::default().with_priority(GROUP_PRIORITY);
    let payload = json!({ "group_id": group });
    JobRepository::enqueue_in_tx(conn, GROUP, &payload, &config, at).await?;
    Ok(())
}

/// Whether a job other than `this` will go on with the group. None waits for a minute, or
/// runs for as long as a stalled one, so an older one was lost.
pub(crate) async fn is_group_live(
    conn: &mut PgConnection,
    group: Uuid,
    this: Option<Uuid>,
) -> DeliveryResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM platform.job
             WHERE job_type = $1 AND payload ->> 'group_id' = $2::text
                 AND id IS DISTINCT FROM $3
                 AND CASE status
                     WHEN 'pending' THEN coalesce(
                         scheduled_for <= clock_timestamp() + interval '1 minute', TRUE)
                     WHEN 'claimed' THEN claimed_at > clock_timestamp() - make_interval(secs => $4)
                     WHEN 'running' THEN claimed_at > clock_timestamp() - make_interval(secs => $4)
                     ELSE FALSE END)",
    )
    .bind(GROUP)
    .bind(group)
    .bind(this)
    .bind(STALLED_AFTER as f64)
    .fetch_one(conn)
    .await?)
}

/// Whether a message of its own job is waiting for a worker.
pub(crate) async fn send_is_due(pool: &PgPool) -> DeliveryResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM platform.job WHERE job_type = $1 AND status = 'pending'
                 AND coalesce(scheduled_for <= clock_timestamp(), TRUE))",
    )
    .bind(SEND)
    .fetch_one(pool)
    .await?)
}

/// The runner reads the time limit from the handler. Our own sweep makes a new job for what
/// is left, so the queue never tries one again.
fn limited() -> JobConfig {
    JobConfig::default().with_timeout(TIMEOUT)
}

struct Send(Delivery);

#[async_trait]
impl JobHandler for Send {
    fn job_type(&self) -> &'static str {
        SEND
    }

    fn config(&self) -> JobConfig {
        limited()
    }

    async fn handle(&self, job: Job) -> Result<(), JobHandlerError> {
        let id = job.payload["message_id"].as_str().map(Uuid::parse_str);
        let Some(Ok(id)) = id else {
            return Err(JobHandlerError::permanent("the job names no message"));
        };
        // The message stays queued after an error, and the sweep makes a new job.
        let sent = caught(self.0.send_queued(id)).await;
        sent.map(drop).map_err(failed)
    }
}

struct Group(Delivery);

#[async_trait]
impl JobHandler for Group {
    fn job_type(&self) -> &'static str {
        GROUP
    }

    fn config(&self) -> JobConfig {
        limited()
    }

    async fn handle(&self, job: Job) -> Result<(), JobHandlerError> {
        let id = job.payload["group_id"].as_str().map(Uuid::parse_str);
        let Some(Ok(id)) = id else {
            return Err(JobHandlerError::permanent("the job names no group"));
        };
        let sent = self.0.send_group(id, job.id.into_inner()).await;
        sent.map_err(failed)
    }
}

struct Sweep(Delivery);

#[async_trait]
impl JobHandler for Sweep {
    fn job_type(&self) -> &'static str {
        SWEEP
    }

    fn config(&self) -> JobConfig {
        limited()
    }

    async fn handle(&self, _: Job) -> Result<(), JobHandlerError> {
        caught(self.0.sweep()).await.map_err(failed)
    }
}

/// Turn a panic in the product's code into an error. Otherwise one message would end
/// the whole sweep, and the runner would store words that may name somebody.
pub(crate) async fn caught<T>(work: impl Future<Output = DeliveryResult<T>>) -> DeliveryResult<T> {
    let mut work = pin!(work);
    poll_fn(|cx| {
        catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx)))
            .unwrap_or_else(|_| Poll::Ready(Err(DeliveryError::product("it panicked"))))
    })
    .await
}

fn failed(error: DeliveryError) -> JobHandlerError {
    JobHandlerError::new(error.to_string())
}

impl Delivery {
    /// Add the handlers that send queued messages. Every worker needs them.
    pub fn register_jobs(&self, registry: &mut JobRegistry) {
        registry.register(Send(self.clone()));
        registry.register(Group(self.clone()));
        registry.register(Sweep(self.clone()));
    }

    /// Register this with the scheduler. Without it a message whose job was lost is
    /// never sent, and a crashed attempt is never closed. It also gives back the jobs of
    /// killed workers, its own included, so it may overlap one that was killed.
    pub fn sweep_task() -> ScheduledTaskDefinition {
        ScheduledTaskDefinition {
            name: SWEEP,
            job_type: SWEEP,
            schedule: "0 * * * * *",
            payload: json!({}),
            config: limited().allow_overlap(),
        }
    }

    /// Close what a crash left open, and make a job for each queued message that
    /// has none. Sends nothing itself.
    pub(crate) async fn sweep(&self) -> DeliveryResult<()> {
        // First, so that what a killed worker had is queued again below. An error here must
        // not keep back the rest.
        let recovered = self.recover_stalled().await;
        let open: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT a.id, a.message_id, m.kind
             FROM delivery.attempt a JOIN delivery.message m ON m.id = a.message_id
             WHERE outcome IS NULL AND lease_until < clock_timestamp()
             ORDER BY lease_until LIMIT $1",
        )
        .bind(SWEEP_ROWS)
        .fetch_all(&self.pool)
        .await?;
        for (attempt, message, kind) in open {
            // A lookup that panics found nothing.
            let kind = message_kind(&kind);
            let found = caught(async { Ok(self.look_up(kind, message).await) }).await;
            let answer = Answer {
                outcome: found.ok().flatten().unwrap_or(DeliveryOutcome::Unknown {
                    reason: OutcomeReason::TimedOut,
                }),
                heard: false,
            };
            if let Err(error) = caught(self.finish_attempt(attempt, &answer, Next::Fail)).await {
                // One message must not keep the others from being closed.
                tracing::warn!(message_id = %message, %error, "an attempt was not closed");
            }
        }
        self.close_late().await?;
        for kind in [MessageKind::Service, MessageKind::Optional] {
            for channel in [Channel::Email, Channel::InApp] {
                self.enqueue_lost(kind, channel).await?;
            }
        }
        self.wake_groups().await?;
        self.compact_erasures().await?;
        self.clear_late().await?;
        recovered
    }

    /// Close each job whose worker was killed. Nothing else does, unless the product
    /// recovers every kind of job itself. That is harmless too.
    async fn recover_stalled(&self) -> DeliveryResult<()> {
        let jobs = JobRepository::new(self.pool.clone());
        let mut result = Ok(());
        for job in jobs.find_stalled(STALLED_AFTER).await? {
            if [SEND, GROUP, SWEEP].contains(&job.job_type.as_str()) {
                // It looks again, so a job that has a new worker keeps it.
                let reset = jobs.reset_if_stalled(job.id, STALLED_AFTER).await;
                result = result.and(reset.map_err(DeliveryError::from));
            }
        }
        result
    }

    /// A code whose process is gone, a message nobody took over, and one that no
    /// process could render in time.
    async fn close_late(&self) -> DeliveryResult<()> {
        let late: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message m
             WHERE expires_at <= clock_timestamp()
                 AND (status = 'queued' OR (status = 'sending' AND is_code))
                 AND NOT EXISTS (
                     SELECT FROM delivery.attempt a
                     WHERE a.message_id = m.id AND a.outcome IS NULL)
             ORDER BY random() LIMIT $1",
        )
        .bind(SWEEP_ROWS)
        .fetch_all(&self.pool)
        .await?;
        for id in late {
            if let Err(error) = caught(self.close(id, None)).await {
                tracing::warn!(message_id = %id, %error, "a late message was not closed");
            }
        }
        Ok(())
    }

    /// Messages in a group have a job together, and are not looked for here.
    async fn enqueue_lost(&self, kind: MessageKind, channel: Channel) -> DeliveryResult<()> {
        let mut tx = begin(&self.pool).await?;
        let Some(paused) = self.may_send(&mut tx, kind).await? else {
            return Ok(());
        };
        // No provider can hold up what is only shown in the app.
        let paused = paused && channel == Channel::Email;
        // In no order, so that messages nobody can send do not keep out the rest. A
        // paused stream gets one at a time.
        let lost: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message m
             WHERE status = 'queued' AND kind = $1 AND channel = $5 AND group_id IS NULL
                 AND coalesce(not_before, created_at + interval '1 minute') <= clock_timestamp()
                 AND NOT EXISTS (
                     SELECT FROM platform.job j
                     WHERE j.job_type = $2 AND j.status IN ('pending', 'claimed', 'running')
                         AND j.payload ->> 'message_id' = m.id::text)
                 AND NOT ($4 AND EXISTS (
                     SELECT FROM platform.job j
                     JOIN delivery.message o ON o.id::text = j.payload ->> 'message_id'
                         AND o.kind = $1 AND o.channel = $5
                     WHERE j.job_type = $2 AND (j.status IN ('claimed', 'running')
                         OR (j.status = 'pending' AND coalesce(j.scheduled_for <= clock_timestamp(), true)))))
             ORDER BY random() LIMIT $3",
        )
        .bind(kind.as_str())
        .bind(SEND)
        .bind(if paused { 1 } else { SWEEP_ROWS })
        .bind(paused)
        .bind(channel.as_str())
        .fetch_all(&mut *tx)
        .await?;
        for id in lost {
            enqueue(&mut tx, id, kind, None).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Go on with each group that has something due or not queued yet, and no job.
    async fn wake_groups(&self) -> DeliveryResult<()> {
        let mut tx = begin(&self.pool).await?;
        let Some(paused) = self.may_send(&mut tx, MessageKind::Optional).await? else {
            return Ok(());
        };
        let groups: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message_group g
             WHERE EXISTS (
                 SELECT FROM delivery.message m
                 WHERE m.group_id = g.id AND (m.status = 'listed' OR (m.status = 'queued'
                     AND coalesce(m.not_before <= clock_timestamp(), TRUE))))
             ORDER BY random() LIMIT $1",
        )
        .bind(if paused { 1 } else { SWEEP_ROWS })
        .fetch_all(&mut *tx)
        .await?;
        for group in groups {
            wake_group(&mut tx, group, None, Duration::ZERO).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// `None` while this kind is held after a restore. Otherwise, whether its stream is
    /// paused.
    async fn may_send(
        &self,
        conn: &mut PgConnection,
        kind: MessageKind,
    ) -> DeliveryResult<Option<bool>> {
        if is_held(conn, kind, self.settings.restore).await? {
            return Ok(None);
        }
        Ok(Some(match self.streams.names(kind) {
            Some((provider, stream)) => is_paused(conn, provider, &stream).await?,
            None => true,
        }))
    }
}
