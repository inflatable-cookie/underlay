//! Integration test for the Postgres job repository against a real Postgres.
//!
//! `#[ignore]`d by default (needs a database). Run with:
//!
//! ```bash
//! UNDERLAY_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres \
//!   effigy rust:test:db -- -p underlay-jobs
//! ```
//!
//! This adapter hardcodes the `platform` schema, so per-test schema isolation
//! does not apply. The whole job lifecycle is exercised in a single test that
//! rebuilds the `platform` schema from the crate's own migrations, avoiding any
//! cross-test contention on `platform.job`.
//!
//! **WARNING — destructive:** this test runs `DROP SCHEMA platform CASCADE`
//! against whatever database `UNDERLAY_TEST_DATABASE_URL` points at. Only ever
//! point it at a **throwaway** database (the CI service container, a local
//! scratch container) — never at a database whose `platform` schema you care
//! about.

use std::{future, time::Duration};

use async_trait::async_trait;
use serde_json::json;
use sqlx::{Executor, PgPool};

use crate::{
    DeadLetterFilters, Job, JobCompletionOutcome, JobConfig, JobFilters, JobHandler,
    JobHandlerError, JobInterruptionOutcome, JobRegistry, JobRunner, JobRunnerConfig, JobStatus,
    JobStore, ScheduledTaskDefinition, ShutdownController,
};
use underlay_testing::TestDb;

use crate::postgres::outbox::{OutboxConfig, OutboxProcessor};
use crate::postgres::{
    JobRepository, PgDeadLetterRepository, PgJobNotifier, PostgresJobRunnerShutdownExt, RepoError,
    ScheduledTaskRepository, Scheduler,
};

// 0003 (domain-event notify) is intentionally omitted: it targets an app-owned
// `platform.domain_events` table that this crate does not create and that the
// job lifecycle does not touch.
const MIGRATIONS: &[&str] = &[
    super::JOB_TABLES_SQL,
    super::JOB_NOTIFY_SQL,
    super::JOB_DEAD_LETTERS_SQL,
];

async fn setup() -> (TestDb, PgPool) {
    let db = TestDb::new().await;
    let pool = db.pool().clone();

    // The migrations create (and hardcode) the `platform` schema; rebuild it
    // from scratch so the run is deterministic. `raw_sql` uses the simple
    // protocol, which the multi-statement + `$$` function bodies require.
    pool.execute(sqlx::raw_sql("DROP SCHEMA IF EXISTS platform CASCADE"))
        .await
        .expect("drop platform schema");
    for migration in MIGRATIONS {
        pool.execute(sqlx::raw_sql(*migration))
            .await
            .expect("run job migration");
    }

    // The caller must hold the TestDb: it owns the container, and dropping it
    // tears Postgres down even while cloned pools are still in use.
    (db, pool)
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn job_lifecycle_create_claim_succeed_fail_cancel() {
    let (_db, pool) = setup().await;
    let repo = JobRepository::new(pool.clone());
    let config = JobConfig::new();

    // --- create + get ---
    let id = repo
        .create("email.send", json!({ "to": "a@b.c" }), &config)
        .await
        .expect("create");

    let job = repo.get(id).await.expect("get").expect("job exists");
    assert_eq!(job.job_type, "email.send");
    assert_eq!(job.status, JobStatus::Pending);

    // --- claim (fetch_next) transitions to running + increments attempts ---
    let claimed = repo
        .fetch_next(&["email.send".to_string()])
        .await
        .expect("fetch_next")
        .expect("a claimable job");
    assert_eq!(claimed.id, id);
    assert_eq!(claimed.status, JobStatus::Running);

    let running = repo.get(id).await.expect("get").expect("job");
    assert_eq!(running.status, JobStatus::Running);
    assert_eq!(running.attempts, 1);

    // Nothing else is claimable now.
    assert!(repo
        .fetch_next(&["email.send".to_string()])
        .await
        .expect("fetch_next")
        .is_none());

    // --- mark success ---
    assert_eq!(
        repo.mark_success(&claimed).await.expect("mark_success"),
        JobCompletionOutcome::Succeeded
    );
    assert_eq!(
        repo.get(id).await.expect("get").expect("job").status,
        JobStatus::Succeeded
    );

    // --- a job that exhausts its single attempt ends terminal (failed) ---
    let fail_id = repo
        .create("email.send", json!({}), &config)
        .await
        .expect("create");
    let fail_job = repo
        .fetch_next(&["email.send".to_string()])
        .await
        .expect("fetch_next")
        .expect("claimable");
    repo.mark_failure(&fail_job, JobHandlerError::new("smtp down"), &config)
        .await
        .expect("mark_failure");
    let failed = repo.get(fail_id).await.expect("get").expect("job");
    assert!(
        matches!(failed.status, JobStatus::Failed),
        "expected Failed, got {:?}",
        failed.status
    );

    // --- cancel a pending job ---
    let cancel_id = repo
        .create("report.build", json!({}), &config)
        .await
        .expect("create");
    repo.cancel(cancel_id).await.expect("cancel");
    assert_eq!(
        repo.get(cancel_id).await.expect("get").expect("job").status,
        JobStatus::Cancelled
    );

    // --- list filters by type and status ---
    let emails = repo
        .list(JobFilters {
            job_type: Some("email.send".to_string()),
            limit: 50,
            ..Default::default()
        })
        .await
        .expect("list");
    assert_eq!(emails.len(), 2);

    let cancelled = repo
        .list(JobFilters {
            status: Some(JobStatus::Cancelled),
            limit: 50,
            ..Default::default()
        })
        .await
        .expect("list");
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0].id, cancel_id);

    stalled_job_dead_lettering(&pool, &repo).await;
    stale_failure_cannot_change_reclaimed_job(&repo).await;
    interrupted_claim_restores_retry_state(&repo).await;
    notification_runner_timed_shutdown_interrupts_job(&pool).await;
    scheduler_transactions(&pool, &repo).await;
    outbox_timeout_leaves_event_available(&pool).await;
    outbox_timed_shutdown_leaves_event_available(&pool).await;
}

async fn outbox_timeout_leaves_event_available(pool: &PgPool) {
    pool.execute(sqlx::raw_sql(
        r#"
        CREATE TABLE platform.domain_events (
            id uuid PRIMARY KEY,
            event_type text NOT NULL,
            payload jsonb NOT NULL,
            occurred_at timestamptz NOT NULL,
            processed_at timestamptz
        );
        INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
        VALUES (gen_random_uuid(), 'test.event', '{}', now());
        "#,
    ))
    .await
    .unwrap();

    let processor = OutboxProcessor::new(
        OutboxConfig::default()
            .with_handler_timeout(Duration::from_millis(25))
            .with_failure_backoff(Duration::ZERO),
    );
    let timed_out = tokio::time::timeout(
        Duration::from_secs(2),
        processor.process_batch(pool, &|_| future::pending()),
    )
    .await
    .expect("outbox processing should stop after the handler times out")
    .unwrap();
    assert_eq!(timed_out, 0);

    let processed = processor
        .process_batch(pool, &|event| async move {
            assert_eq!(event.event_type, "test.event");
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(processed, 1);
}

async fn outbox_timed_shutdown_leaves_event_available(pool: &PgPool) {
    let event_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'test.timed_shutdown', '{}', now()) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    let processor = OutboxProcessor::new(
        OutboxConfig::default()
            .with_fallback_interval(Duration::from_millis(25))
            .with_handler_timeout(Duration::from_secs(30)),
    );
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let started_tx = std::sync::Mutex::new(Some(started_tx));
    let signal_task = tokio::spawn(async move {
        started_rx.await.expect("outbox handler should start");
        signal.signal();
    });

    processor
        .run_polling_until_shutdown_with_timeout(
            pool,
            move |_event| {
                let tx = started_tx.lock().unwrap().take();
                async move {
                    if let Some(tx) = tx {
                        let _ = tx.send(());
                    }
                    std::future::pending::<()>().await;
                    Ok(())
                }
            },
            &receiver,
            Duration::from_millis(200),
        )
        .await
        .unwrap();
    signal_task.await.unwrap();

    let processed_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT processed_at FROM platform.domain_events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(processed_at.is_none());
}

async fn notification_runner_timed_shutdown_interrupts_job(pool: &PgPool) {
    struct HangingHandler {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for HangingHandler {
        fn job_type(&self) -> &'static str {
            "runner.timed_shutdown"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started.lock().unwrap().take() {
                let _ = tx.send(());
            }
            future::pending::<()>().await;
            Ok(())
        }
    }

    let repo = JobRepository::new(pool.clone());
    let job_type = "runner.timed_shutdown";
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(3))
        .await
        .unwrap();

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(HangingHandler {
        started: std::sync::Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(JobRepository::new(pool.clone()), registry)
        .with_config(JobRunnerConfig::default().with_poll_interval(Duration::from_millis(25)));
    let mut notifier = PgJobNotifier::connect(pool).await.unwrap();

    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let signal_task = tokio::spawn(async move {
        started_rx.await.expect("handler should start");
        signal.signal();
    });

    runner
        .run_with_notifier_until_shutdown_with_timeout(
            &mut notifier,
            &receiver,
            Duration::from_millis(400),
        )
        .await
        .unwrap();
    signal_task.await.unwrap();

    let job = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Pending);
    assert_eq!(job.attempts, 0);
    assert!(job.claimed_at.is_none());
    assert!(job.claimed_by.is_none());
    assert!(job
        .last_error
        .unwrap_or_default()
        .contains("interrupted during graceful drain"));
}

async fn interrupted_claim_restores_retry_state(repo: &JobRepository) {
    let config = JobConfig::new().with_max_attempts(3);
    let types = ["interrupt.test".to_string()];
    let id = repo.create(&types[0], json!({}), &config).await.unwrap();
    let first = repo.fetch_next(&types).await.unwrap().unwrap();
    assert_eq!(first.attempts, 1);

    assert_eq!(
        repo.interrupt_claimed(&first, "shutdown drain interrupted")
            .await
            .unwrap(),
        JobInterruptionOutcome::Interrupted
    );
    let pending = repo.get(id).await.unwrap().unwrap();
    assert_eq!(pending.status, JobStatus::Pending);
    assert_eq!(pending.attempts, 0);
    assert!(pending.claimed_at.is_none());
    assert!(pending.claimed_by.is_none());
    assert!(pending.started_at.is_none());
    assert!(pending.heartbeat_at.is_none());
    assert_eq!(
        pending.last_error.as_deref(),
        Some("shutdown drain interrupted")
    );

    let second = repo.fetch_next(&types).await.unwrap().unwrap();
    assert_eq!(second.id, id);
    assert_eq!(second.attempts, 1);
    assert_eq!(
        repo.interrupt_claimed(&first, "stale shutdown disposition")
            .await
            .unwrap(),
        JobInterruptionOutcome::LostOwnership
    );
    let still_running = repo.get(id).await.unwrap().unwrap();
    assert_eq!(still_running.status, JobStatus::Running);
    assert_eq!(still_running.attempts, 1);

    assert_eq!(
        repo.interrupt_claimed(&second, "second interruption")
            .await
            .unwrap(),
        JobInterruptionOutcome::Interrupted
    );
    let pending_again = repo.get(id).await.unwrap().unwrap();
    assert_eq!(pending_again.status, JobStatus::Pending);
    assert_eq!(pending_again.attempts, 0);
    assert_eq!(
        pending_again.last_error.as_deref(),
        Some("second interruption")
    );
}

async fn stale_failure_cannot_change_reclaimed_job(repo: &JobRepository) {
    let config = JobConfig::new().with_max_attempts(3);
    let types = ["stale.test".to_string()];
    let id = repo.create(&types[0], json!({}), &config).await.unwrap();
    let first = repo.fetch_next(&types).await.unwrap().unwrap();
    repo.reset_stalled(id).await.unwrap();

    let pending = repo.mark_failed(&first, "old result", &config, true).await;
    assert!(matches!(pending, Err(RepoError::Conflict(_))));
    let second = repo.fetch_next(&types).await.unwrap().unwrap();
    assert_eq!(second.attempts, first.attempts + 1);

    let reclaimed = repo.mark_failed(&first, "old result", &config, true).await;
    assert!(matches!(reclaimed, Err(RepoError::Conflict(_))));
    let stale_success = repo.mark_succeeded(&first).await;
    assert!(matches!(stale_success, Err(RepoError::Conflict(_))));
    assert_eq!(
        repo.mark_success(&first).await.unwrap(),
        JobCompletionOutcome::LostOwnership
    );
    let outcome = repo
        .mark_failed(&second, "current result", &config, false)
        .await
        .unwrap();
    assert!(outcome.will_retry);
    let job = repo.get(id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Pending);
    assert_eq!(job.last_error.as_deref(), Some("current result"));
}

async fn stalled_job_dead_lettering(pool: &PgPool, repo: &JobRepository) {
    let job_type = "stalled.test";
    let id = repo
        .create(job_type, json!({}), &JobConfig::new())
        .await
        .unwrap();
    let claimed = repo
        .fetch_next(&[job_type.to_string()])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, id);

    // Competing maintenance workers both saw the same stalled job.
    let (first, second) = tokio::join!(repo.reset_stalled(id), repo.reset_stalled(id));
    first.unwrap();
    second.unwrap();

    let failed = repo.get(id).await.unwrap().unwrap();
    assert_eq!(failed.status, JobStatus::Failed);
    let dead_letters = PgDeadLetterRepository::new(pool.clone())
        .list(DeadLetterFilters {
            job_type: Some(job_type.to_string()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(dead_letters.len(), 1);
    assert_eq!(dead_letters[0].original_job_id, id);
    assert_eq!(
        Some(dead_letters[0].last_error.as_str()),
        failed.last_error.as_deref()
    );
}

async fn scheduler_transactions(pool: &PgPool, repo: &JobRepository) {
    let tasks = ScheduledTaskRepository::new(pool.clone());
    let first = Scheduler::new(
        JobRepository::new(pool.clone()),
        ScheduledTaskRepository::new(pool.clone()),
    );
    let second = Scheduler::new(
        JobRepository::new(pool.clone()),
        ScheduledTaskRepository::new(pool.clone()),
    );
    let config = JobConfig::new().with_allow_overlap(false);
    first
        .register_tasks(&[
            ScheduledTaskDefinition {
                name: "scheduler-a",
                job_type: "scheduled.test",
                schedule: "0 0 0 * * *",
                payload: json!({}),
                config: config.clone(),
            },
            ScheduledTaskDefinition {
                name: "scheduler-b",
                job_type: "scheduled.test",
                schedule: "0 0 0 * * *",
                payload: json!({}),
                config,
            },
        ])
        .await
        .unwrap();

    pool.execute(
        "ALTER TABLE platform.scheduled_task ADD CONSTRAINT test_no_schedule_stamp CHECK (last_scheduled_at IS NULL)",
    )
    .await
    .unwrap();
    first.tick().await.unwrap();
    assert!(
        repo.list(JobFilters {
            job_type: Some("scheduled.test".to_string()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty(),
        "job insert must roll back if the schedule stamp fails"
    );
    pool.execute("ALTER TABLE platform.scheduled_task DROP CONSTRAINT test_no_schedule_stamp")
        .await
        .unwrap();

    let (first_tick, second_tick) = tokio::join!(first.tick(), second.tick());
    first_tick.unwrap();
    second_tick.unwrap();
    let jobs = repo
        .list(JobFilters {
            job_type: Some("scheduled.test".to_string()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    let scheduled = tasks.get_enabled().await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        scheduled
            .iter()
            .filter(|task| task.last_scheduled_at.is_some())
            .count(),
        1
    );
}
