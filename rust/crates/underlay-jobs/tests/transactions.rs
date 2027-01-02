use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use underlay_core::Uuid;
use underlay_jobs::events::{NewDomainEvent, DOMAIN_EVENTS_SQL};
use underlay_jobs::postgres::{
    outbox::{append_event_in_tx, DOMAIN_EVENT_NOTIFY_SQL},
    JobRepository, PgDeadLetterRepository, RepoError, JOB_DEAD_LETTERS_SQL, JOB_NOTIFY_SQL,
    JOB_SCHEDULED_TASK_SQL, JOB_TABLES_SQL, SHUTDOWN_RESOLUTION_SQL,
};
use underlay_jobs::{Job, JobConfig, JobEvent, JobEventSink, JobStatus, JobStore};
use underlay_testing::TestDb;

#[derive(Default)]
struct Enqueues(Mutex<Vec<Uuid>>);

impl JobEventSink for Enqueues {
    fn on_event(&self, event: JobEvent) {
        if let JobEvent::Enqueued { job_id, .. } = event {
            self.0.lock().unwrap().push(job_id);
        }
    }
}

async fn running_job(repo: &JobRepository, job_type: &str, config: &JobConfig) -> Job {
    let id = repo.create(job_type, json!({}), config).await.unwrap();
    let job = repo
        .fetch_next(&[job_type.to_owned()])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job.id, id);
    job
}

async fn job_status(repo: &JobRepository, id: Uuid) -> JobStatus {
    repo.get(id).await.unwrap().unwrap().status
}

async fn completion_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM platform.scheduled_task WHERE last_completed_at IS NOT NULL",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a throwaway Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn job_writes_in_tx_share_commit_and_rollback_with_caller_writes() {
    let db = TestDb::new().await;
    let pool = db.pool();
    // Like the job lifecycle integration test, reset the hard-coded platform
    // schema. Use only a throwaway database with UNDERLAY_TEST_DATABASE_URL.
    for sql in [
        "DROP SCHEMA IF EXISTS platform CASCADE",
        "CREATE EXTENSION IF NOT EXISTS pgcrypto",
        JOB_TABLES_SQL,
        JOB_NOTIFY_SQL,
        JOB_DEAD_LETTERS_SQL,
        SHUTDOWN_RESOLUTION_SQL,
        JOB_SCHEDULED_TASK_SQL,
        DOMAIN_EVENTS_SQL,
        DOMAIN_EVENT_NOTIFY_SQL,
        "CREATE TABLE app_job_log (
            job_id uuid REFERENCES platform.job(id),
            event_id uuid REFERENCES platform.domain_events(id),
            dead_letter_id uuid REFERENCES platform.job_dead_letter(id)
        )",
    ] {
        db.load_fixture(sql).await.unwrap();
    }
    let repo = JobRepository::new(pool.clone());
    let enqueues = Arc::new(Enqueues::default());
    let with_events = JobRepository::new(pool.clone()).with_event_sink(enqueues.clone());
    let dead_letters = PgDeadLetterRepository::new(pool.clone()).with_event_sink(enqueues.clone());
    let config = JobConfig::new().with_max_attempts(2);
    let scheduled_for = Some(Utc::now() + Duration::hours(1));
    let pool_enqueued = with_events
        .create_scheduled(
            "pool-enqueue",
            json!({"kind": "example"}),
            &config,
            scheduled_for,
        )
        .await
        .unwrap();
    assert_eq!(*enqueues.0.lock().unwrap(), [pool_enqueued]);

    for commit in [false, true] {
        let succeeded = running_job(&repo, "succeed", &config).await;
        let succeeded_attempt = running_job(&repo, "succeed-attempt", &config).await;
        let permanently_failed = running_job(&repo, "terminal", &config).await;
        let failed_with_retry = running_job(&repo, "backoff", &config).await;
        let cancelled = repo.create("cancel", json!({}), &config).await.unwrap();
        let event = NewDomainEvent::now("job.transition", json!({"job_id": permanently_failed.id}));
        let mut tx = pool.begin().await.unwrap();

        sqlx::query(
            "INSERT INTO platform.scheduled_task (name, job_type, schedule)
             VALUES ('first', 'succeed', '* * * * *'), ('second', 'succeed-attempt', '* * * * *')",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE platform.job j SET scheduled_task_id = t.id
             FROM platform.scheduled_task t
             WHERE t.job_type = j.job_type AND j.status = 'running'",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        let enqueued = JobRepository::enqueue_in_tx(
            &mut tx,
            "tx-enqueue",
            &json!({"kind": "example"}),
            &config,
            scheduled_for,
        )
        .await
        .unwrap();
        JobRepository::mark_succeeded_in_tx(&mut tx, &succeeded)
            .await
            .unwrap();
        let stale = JobRepository::mark_succeeded_attempt_in_tx(
            &mut tx,
            succeeded_attempt.id,
            succeeded_attempt.attempts + 1,
        )
        .await;
        assert!(matches!(stale, Err(RepoError::Conflict(_))));
        JobRepository::mark_succeeded_attempt_in_tx(
            &mut tx,
            succeeded_attempt.id,
            succeeded_attempt.attempts,
        )
        .await
        .unwrap();
        let failure = JobRepository::mark_failed_in_tx(
            &mut tx,
            &permanently_failed,
            "terminal error",
            &config,
            true,
        )
        .await
        .unwrap();
        assert!(!failure.will_retry);
        let terminal_dead_letter = failure.dead_letter_id.unwrap();
        let failure = JobRepository::mark_failed_in_tx(
            &mut tx,
            &failed_with_retry,
            "temporary error",
            &config,
            false,
        )
        .await
        .unwrap();
        assert!(failure.will_retry);
        assert!(failure.retry_delay.is_some());
        assert!(failure.dead_letter_id.is_none());
        JobRepository::cancel_in_tx(&mut tx, cancelled)
            .await
            .unwrap();

        let direct_dead_letter = PgDeadLetterRepository::insert_dead_letter_in_tx(
            &mut tx,
            &succeeded,
            "recorded directly",
            &json!([]),
        )
        .await
        .unwrap();
        let (retried_job, job_type) =
            PgDeadLetterRepository::retry_in_tx(&mut tx, terminal_dead_letter)
                .await
                .unwrap();
        assert_eq!(job_type, permanently_failed.job_type);
        let event_id = append_event_in_tx(&mut tx, &event).await.unwrap();

        for (job, dead_letter) in [
            (enqueued, direct_dead_letter),
            (retried_job, terminal_dead_letter),
        ] {
            sqlx::query("INSERT INTO app_job_log VALUES ($1, $2, $3)")
                .bind(job.into_inner())
                .bind(event_id.into_inner())
                .bind(dead_letter.into_inner())
                .execute(&mut *tx)
                .await
                .expect("caller can reference the new job, event and dead letter before commit");
        }
        assert!(repo.get(enqueued).await.unwrap().is_none());
        assert_eq!(*enqueues.0.lock().unwrap(), [pool_enqueued]);

        if commit {
            tx.commit().await.unwrap();
            assert_eq!(*enqueues.0.lock().unwrap(), [pool_enqueued]);
            with_events.emit_enqueued(enqueued, "tx-enqueue", scheduled_for);
            with_events.emit_enqueued(retried_job, &job_type, None);
            assert_eq!(
                *enqueues.0.lock().unwrap(),
                [pool_enqueued, enqueued, retried_job]
            );
        } else {
            tx.rollback().await.unwrap();
            assert_eq!(*enqueues.0.lock().unwrap(), [pool_enqueued]);
        }

        for (job, committed_status) in [
            (&succeeded, JobStatus::Succeeded),
            (&succeeded_attempt, JobStatus::Succeeded),
            (&permanently_failed, JobStatus::Failed),
            (&failed_with_retry, JobStatus::Pending),
        ] {
            let expected = if commit {
                committed_status
            } else {
                JobStatus::Running
            };
            assert_eq!(
                job_status(&repo, job.id).await,
                expected,
                "{}",
                job.job_type
            );
        }
        let cancel_status = if commit {
            JobStatus::Cancelled
        } else {
            JobStatus::Pending
        };
        assert_eq!(job_status(&repo, cancelled).await, cancel_status);
        assert_eq!(completion_count(pool).await, if commit { 2 } else { 0 });

        let enqueued_row = repo.get(enqueued).await.unwrap();
        let retried_row = repo.get(retried_job).await.unwrap();
        let direct_row = dead_letters.get(direct_dead_letter).await.unwrap();
        let terminal_row = dead_letters.get(terminal_dead_letter).await.unwrap();
        let event_row: Option<(String, Value)> =
            sqlx::query_as("SELECT event_type, payload FROM platform.domain_events WHERE id = $1")
                .bind(event_id.into_inner())
                .fetch_optional(pool)
                .await
                .unwrap();
        let log_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app_job_log WHERE event_id = $1")
                .bind(event_id.into_inner())
                .fetch_one(pool)
                .await
                .unwrap();
        if commit {
            let enqueued_row = enqueued_row.unwrap();
            let baseline = repo.get(pool_enqueued).await.unwrap().unwrap();
            assert_eq!(enqueued_row.status, baseline.status);
            assert_eq!(enqueued_row.payload, baseline.payload);
            assert_eq!(enqueued_row.scheduled_for, baseline.scheduled_for);
            let retried_row = retried_row.unwrap();
            assert_eq!(retried_row.status, JobStatus::Pending);
            assert_eq!(retried_row.payload, permanently_failed.payload);
            assert_eq!(direct_row.unwrap().last_error, "recorded directly");
            let terminal_row = terminal_row.unwrap();
            assert_eq!(terminal_row.original_job_id, permanently_failed.id);
            assert_eq!(terminal_row.retried_job_id, Some(retried_job));
            assert_eq!(event_row, Some((event.event_type, event.payload)));
            assert_eq!(log_count, 2);

            let pool_retried = dead_letters.retry(direct_dead_letter).await.unwrap();
            assert_eq!(job_status(&repo, pool_retried).await, retried_row.status);
            assert_eq!(
                *enqueues.0.lock().unwrap(),
                [pool_enqueued, enqueued, retried_job, pool_retried]
            );
        } else {
            assert!(enqueued_row.is_none());
            assert!(retried_row.is_none());
            assert!(direct_row.is_none());
            assert!(terminal_row.is_none());
            assert!(event_row.is_none());
            assert_eq!(log_count, 0);
        }
    }
    db.cleanup().await.unwrap();
}
