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
    JobHandlerError, JobInterruptionOutcome, JobOutcomeResolution, JobRegistry, JobRunner,
    JobRunnerConfig, JobStatus, JobStore, ScheduledTaskDefinition, ShutdownController,
    ShutdownTiming,
};
use underlay_testing::TestDb;

use crate::events::DOMAIN_EVENTS_SQL;
use crate::postgres::outbox::{OutboxConfig, OutboxProcessor, OutboxShutdownError};
use crate::postgres::{
    JobRepository, PgDeadLetterRepository, PgJobNotifier, PostgresJobRunnerShutdownExt, RepoError,
    ScheduledTaskRepository, Scheduler,
};

// 0003 (domain-event notify) and 0007 (domain-event retries) are intentionally
// omitted: they target an app-owned `platform.domain_events` table that this
// crate does not create and that the job lifecycle does not touch.
const MIGRATIONS: &[&str] = &[
    super::JOB_TABLES_SQL,
    super::JOB_NOTIFY_SQL,
    super::JOB_DEAD_LETTERS_SQL,
    super::SHUTDOWN_RESOLUTION_SQL,
    super::JOB_SCHEDULED_TASK_SQL,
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

async fn age_heartbeat(pool: &PgPool, job_id: crate::JobId) {
    sqlx::query("UPDATE platform.job SET heartbeat_at = NOW() - INTERVAL '2 hours' WHERE id = $1")
        .bind(job_id.into_inner())
        .execute(pool)
        .await
        .unwrap();
}

/// Wait until any recovered-claim fence for `job_id` has elapsed by Postgres' clock.
async fn wait_until_fence_elapsed(pool: &PgPool, job_id: crate::JobId) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let ready: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (
                 SELECT 1 FROM platform.job_claim_recovery
                 WHERE job_id = $1 AND claim_fence_until > NOW()
             )",
        )
        .bind(job_id.into_inner())
        .fetch_one(pool)
        .await
        .unwrap();
        if ready {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "claim fence for job {job_id:?} did not expire"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait until a session is blocked on the given two-int advisory lock.
async fn wait_for_advisory_waiter(pool: &PgPool, class_id: i32, obj_id: i32) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM pg_locks
                 WHERE locktype = 'advisory'
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
                   AND classid = $1::oid
                   AND objid = $2::oid
                   AND objsubid = 2
                   AND NOT granted
             )",
        )
        .bind(class_id)
        .bind(obj_id)
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session did not reach advisory lock ({class_id}, {obj_id})"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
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
    runner_completed_handler_delayed_outcome_write_does_not_reset(&pool).await;
    runner_failed_outcome_write_resolves_on_recovery(&pool).await;
    concurrent_recovery_and_completion_resolution_is_safe(&pool).await;
    recovery_forced_before_late_fallback_applies_completed_outcome(&pool).await;
    repeated_timed_claim_crashes_still_dead_letter(&pool).await;
    repeated_marked_shutdown_crashes_still_retry(&pool).await;
    active_timed_handler_beyond_fence_blocks_recovery(&pool).await;
    stalled_heartbeat_interrupts_live_handler_before_recovery(&pool).await;
    delayed_pre_release_response_resolves_completed_outcome(&pool).await;
    crash_during_pre_release_transaction_keeps_shutdown_marker(&pool).await;
    crash_while_shutdown_marker_delayed_still_retries(&pool).await;
    runner_cancelled_fetch_reconciles_ambiguous_claim(&pool).await;
    crash_during_shutdown_recovers_and_retries(&pool).await;
    scheduler_transactions(&pool, &repo).await;
    outbox_timeout_leaves_event_available(&pool).await;
    outbox_timed_shutdown_leaves_event_available(&pool).await;
    outbox_shutdown_stage_timeouts_report_unresolved(&pool).await;
    outbox_failed_commit_falls_back_to_resolution(&pool).await;
    competing_outbox_processors_do_not_redeliver_completed_event(&pool).await;
    stale_snapshot_claim_fresh_recheck_reconciles_completion(&pool).await;
    untimed_paths_work_without_resolution_migration(&pool).await;
}

/// A worker whose clock is ten minutes behind the database's, or ahead of it.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_databases_clock_says_what_is_due() {
    let server = underlay_testing::TestDbServer::new().await.expect("server");
    for (skew, wait, claimed) in [
        ("10 minutes", "0 minutes", true),
        ("10 minutes", "5 minutes", false),
        ("-10 minutes", "5 minutes", false),
        ("-10 minutes", "0 minutes", true),
    ] {
        let db = server
            .create_database(&sqlx::migrate::Migrator::DEFAULT)
            .await
            .expect("database");
        for migration in MIGRATIONS {
            db.pool()
                .execute(sqlx::raw_sql(*migration))
                .await
                .expect("migrate");
        }
        // This database's own clock, seen by every connection made from here on.
        let shim = format!(
            "CREATE SCHEMA skewed;
             CREATE FUNCTION skewed.clock_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE
                 AS $$ SELECT pg_catalog.clock_timestamp() + interval '{skew}' $$;
             CREATE FUNCTION skewed.statement_timestamp() RETURNS timestamptz LANGUAGE sql STABLE
                 AS $$ SELECT pg_catalog.statement_timestamp() + interval '{skew}' $$;
             ALTER DATABASE \"{}\" SET search_path = skewed, pg_catalog, public",
            db.database_name()
        );
        db.pool()
            .execute(sqlx::raw_sql(sqlx::AssertSqlSafe(shim)))
            .await
            .expect("skew the clock");
        let options = (*db.pool().connect_options()).clone();
        let pool = PgPool::connect_with(options).await.expect("connect");
        let repo = JobRepository::new(pool.clone());
        for batch in [false, true] {
            repo.create("due", json!({}), &JobConfig::new())
                .await
                .expect("create");
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE platform.job SET scheduled_for = clock_timestamp() + interval '{wait}'"
            )))
            .execute(&pool)
            .await
            .expect("schedule");
            let found = if batch {
                !repo.claim_batch("w", 1).await.expect("claim").is_empty()
            } else {
                let types = ["due".to_string()];
                repo.fetch_next(&types).await.expect("claim").is_some()
            };
            assert_eq!(
                found, claimed,
                "{skew} ahead, due in {wait}, batch: {batch}"
            );
            sqlx::query("DELETE FROM platform.job")
                .execute(&pool)
                .await
                .expect("clear");
        }
        if wait == "0 minutes" {
            retries_heartbeats_and_schedules_use_it(&pool, &repo, skew).await;
        }
        pool.close().await;
        db.cleanup().await.expect("drop");
    }
}

async fn retries_heartbeats_and_schedules_use_it(pool: &PgPool, repo: &JobRepository, skew: &str) {
    // A retry is due after its delay, and not before.
    let config = JobConfig::new().with_max_attempts(3).with_fixed_backoff(60);
    let id = repo
        .create("due", json!({}), &config)
        .await
        .expect("create");
    let types = ["due".to_string()];
    let job = repo.fetch_next(&types).await.expect("claim").expect("job");
    repo.mark_failed(&job, "no", &config, false)
        .await
        .expect("fail");
    let wait: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM scheduled_for - clock_timestamp())::float8 FROM platform.job",
    )
    .fetch_one(pool)
    .await
    .expect("wait");
    assert!((40.0..=80.0).contains(&wait), "{skew} ahead: {wait}");

    // Recovery leaves a worker that is alive, and frees the job of one that is not.
    for (age, status) in [("0 seconds", "running"), ("1 minute", "pending")] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE platform.job SET status = 'running', attempts = 1, claimed_by = 'w',
                 claimed_at = clock_timestamp(), last_error = $1,
                 heartbeat_at = clock_timestamp() - interval '{age}'"
        )))
        .bind("timed worker claim; recoverable if interrupted")
        .execute(pool)
        .await
        .expect("beat");
        repo.reset_stalled(id).await.expect("reset");
        let found: String = sqlx::query_scalar("SELECT status FROM platform.job")
            .fetch_one(pool)
            .await
            .expect("status");
        assert_eq!(found, status, "{skew} ahead, heartbeat {age} old");
    }

    // A task that has just been scheduled is not scheduled again, and one that is due is.
    let scheduler = Scheduler::new(
        JobRepository::new(pool.clone()),
        ScheduledTaskRepository::new(pool.clone()),
    );
    scheduler
        .register_tasks(&[ScheduledTaskDefinition {
            name: "often",
            job_type: "often",
            schedule: "0 0 0 * * *",
            payload: json!({}),
            config: JobConfig::new(),
        }])
        .await
        .expect("register");
    for (last, jobs) in [("6 minutes", 1_i64), ("0 minutes", 0)] {
        // Its only time each day is three minutes ago by the database's clock.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE platform.scheduled_task SET
                 schedule = to_char((clock_timestamp() - interval '3 minutes') AT TIME ZONE 'UTC',
                     'FMSS FMMI FMHH24') || ' * * *',
                 last_scheduled_at = clock_timestamp() - interval '{last}'"
        )))
        .execute(pool)
        .await
        .expect("due");
        sqlx::query("DELETE FROM platform.job")
            .execute(pool)
            .await
            .expect("clear");
        scheduler.tick().await.expect("tick");
        let made: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.job")
            .fetch_one(pool)
            .await
            .expect("count");
        assert_eq!(made, jobs, "{skew} ahead, last scheduled {last} ago");
    }
    sqlx::query("DELETE FROM platform.job")
        .execute(pool)
        .await
        .expect("clear");
}

async fn outbox_timeout_leaves_event_available(pool: &PgPool) {
    pool.execute(sqlx::raw_sql(DOMAIN_EVENTS_SQL))
        .await
        .unwrap();
    pool.execute(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'test.event', '{}', now())",
    )
    .await
    .unwrap();

    let processor = OutboxProcessor::new(
        OutboxConfig::default()
            .with_handler_timeout(Duration::from_millis(25))
            .with_failure_backoff(Duration::ZERO),
    );
    let timed_out = tokio::time::timeout(
        Duration::from_secs(10),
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

async fn runner_completed_handler_delayed_outcome_write_does_not_reset(pool: &PgPool) {
    struct WaitsForLock {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        lock_held: tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
        finished: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for WaitsForLock {
        fn job_type(&self) -> &'static str {
            "runner.delayed_outcome"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let lock_held = self.lock_held.lock().await.take();
            if let Some(lock_held) = lock_held {
                let _ = lock_held.await;
            }
            if let Some(tx) = self.finished.lock().unwrap().take() {
                let _ = tx.send(());
            }
            Ok(())
        }
    }

    let repo = JobRepository::new(pool.clone());
    let job_type = "runner.delayed_outcome";
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(3))
        .await
        .unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (lock_held_tx, lock_held_rx) = tokio::sync::oneshot::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(WaitsForLock {
        started: std::sync::Mutex::new(Some(started_tx)),
        lock_held: tokio::sync::Mutex::new(Some(lock_held_rx)),
        finished: std::sync::Mutex::new(Some(finished_tx)),
    });
    let runner = JobRunner::new(JobRepository::new(pool.clone()), registry)
        .with_config(JobRunnerConfig::default().with_poll_interval(Duration::from_millis(25)));
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let runner_task = tokio::spawn(async move {
        runner
            .run_until_shutdown_with_timing(
                &receiver,
                ShutdownTiming::new(Duration::from_millis(100))
                    .with_settlement_timeout(Duration::from_secs(1)),
            )
            .await
    });

    started_rx.await.expect("handler should start");
    let mut lock_tx = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM platform.job WHERE id = $1 FOR UPDATE")
        .bind(job_id.into_inner())
        .fetch_one(&mut *lock_tx)
        .await
        .unwrap();
    let _ = lock_held_tx.send(());
    finished_rx.await.expect("handler should finish");
    controller.signal();
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(lock_tx);

    runner_task
        .await
        .expect("runner task join")
        .expect("completed outcome write must persist past the nominal settlement deadline");
    // Simulate stalled-job recovery running only after the nominal settlement
    // deadline passed: the durably succeeded row must not be reset or retried.
    repo.reset_stalled(job_id).await.unwrap();
    let job = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Succeeded);
    assert_eq!(job.attempts, 1);
    assert!(job.last_error.is_none());
}

async fn runner_failed_outcome_write_resolves_on_recovery(pool: &PgPool) {
    struct Finishes {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for Finishes {
        fn job_type(&self) -> &'static str {
            "runner.failed_outcome"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started.lock().unwrap().take() {
                let _ = tx.send(());
            }
            Ok(())
        }
    }

    let repo = JobRepository::new(pool.clone());
    let job_type = "runner.failed_outcome";
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(3))
        .await
        .unwrap();
    pool.execute(sqlx::raw_sql(
        r#"
        CREATE OR REPLACE FUNCTION platform.test_fail_outcome_update()
        RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.status = 'succeeded' AND NEW.job_type = 'runner.failed_outcome' THEN
                RAISE EXCEPTION 'forced outcome update failure';
            END IF;
            RETURN NEW;
        END;
        $$;
        CREATE TRIGGER test_fail_outcome_update
            BEFORE UPDATE ON platform.job
            FOR EACH ROW EXECUTE FUNCTION platform.test_fail_outcome_update();
        "#,
    ))
    .await
    .unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(Finishes {
        started: std::sync::Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(JobRepository::new(pool.clone()), registry)
        .with_config(JobRunnerConfig::default().with_poll_interval(Duration::from_millis(25)));
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let signal_task = tokio::spawn(async move {
        started_rx.await.unwrap();
        signal.signal();
    });
    runner
        .run_until_shutdown_with_timing(
            &receiver,
            ShutdownTiming::new(Duration::from_millis(100))
                .with_settlement_timeout(Duration::from_millis(500)),
        )
        .await
        .expect("failed outcome write must fall back to durable resolution");
    signal_task.await.unwrap();
    pool.execute(sqlx::raw_sql(
        "DROP TRIGGER test_fail_outcome_update ON platform.job; DROP FUNCTION platform.test_fail_outcome_update();",
    ))
    .await
    .unwrap();
    let running = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(running.status, JobStatus::Running);
    repo.reset_stalled(job_id).await.unwrap();
    let job = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Succeeded);
    assert_eq!(job.attempts, 1);
    assert!(job.last_error.is_none());
}

async fn concurrent_recovery_and_completion_resolution_is_safe(pool: &PgPool) {
    let repo = JobRepository::new(pool.clone());
    let types = ["concurrent.resolution".to_string()];
    let config = JobConfig::new().with_max_attempts(1);
    let job_id = repo.create(&types[0], json!({}), &config).await.unwrap();
    let first = repo
        .fetch_next_with_claim_id(&types, "worker-concurrent-first")
        .await
        .unwrap()
        .unwrap();

    age_heartbeat(pool, job_id).await;
    // Hold the per-job serialization lock so both operations start and then
    // race for the lock in either order once released.
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(job_id.to_string())
        .execute(&mut *gate)
        .await
        .unwrap();
    let reset_task = {
        let pool = pool.clone();
        tokio::spawn(async move { JobRepository::new(pool).reset_stalled(job_id).await })
    };
    let resolution_task = {
        let pool = pool.clone();
        let job = first.clone();
        tokio::spawn(async move {
            JobRepository::new(pool)
                .record_outcome_resolution(&job, &JobOutcomeResolution::Succeeded)
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.commit().await.unwrap();
    reset_task.await.unwrap().unwrap();
    resolution_task.await.unwrap().unwrap();

    // Recovery may win the lock first, resetting to pending, then the late
    // fallback must apply to that pending row and win over any replacement
    // claim (claim fence + resolution exclusion). Either ordering ends with
    // the completed outcome durably applied, never a rerun.
    let after_race = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(after_race.status, JobStatus::Succeeded);
    assert_eq!(after_race.attempts, 1);
    assert!(repo.fetch_next(&types).await.unwrap().is_none());
}

async fn recovery_forced_before_late_fallback_applies_completed_outcome(pool: &PgPool) {
    let repo = JobRepository::new(pool.clone());
    let types = ["recovery.forced_before_fallback".to_string()];
    let config = JobConfig::new().with_max_attempts(1);
    let job_id = repo.create(&types[0], json!({}), &config).await.unwrap();
    let claimed = repo
        .fetch_next_with_claim_id_timed(&types, "worker-forced-order", Duration::from_secs(5))
        .await
        .unwrap()
        .unwrap();

    // Recovery wins the race before the fallback insert.
    age_heartbeat(pool, job_id).await;
    repo.reset_stalled(job_id).await.unwrap();
    let recovered = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(recovered.status, JobStatus::Pending);
    assert_eq!(recovered.attempts, 0);
    // The claim fence uses the configured settlement window, so it still holds
    // after the old fixed one-second fence would have expired.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        repo.fetch_next(&types).await.unwrap().is_none(),
        "recovered claim must stay fenced for the full configured settlement window"
    );

    // Late fallback arrives after the old fixed fence would have expired and
    // must apply to the pending row, not be discarded for a replacement rerun.
    assert!(repo
        .record_outcome_resolution(&claimed, &JobOutcomeResolution::Succeeded)
        .await
        .unwrap());
    let final_job = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(final_job.status, JobStatus::Succeeded);
    assert_eq!(final_job.attempts, 1);
    assert!(repo.fetch_next(&types).await.unwrap().is_none());
}

async fn repeated_timed_claim_crashes_still_dead_letter(pool: &PgPool) {
    let repo = JobRepository::new(pool.clone());
    let types = ["crash.repeated".to_string()];
    let config = JobConfig::new().with_max_attempts(1);
    let job_id = repo.create(&types[0], json!({}), &config).await.unwrap();

    let first = repo
        .fetch_next_with_claim_id(&types, "worker-repeat-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.attempts, 1);
    // First crash on final attempt consumes the one-shot timed-shutdown grace.
    age_heartbeat(pool, job_id).await;
    repo.reset_stalled(job_id).await.unwrap();
    let recovered = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(recovered.status, JobStatus::Pending);
    assert_eq!(recovered.attempts, 0);
    // Respect the recovered-claim fence before replacement claim.
    wait_until_fence_elapsed(pool, job_id).await;

    let second = repo
        .fetch_next_with_claim_id(&types, "worker-repeat-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.attempts, 1);
    // Repeated crash without shutdown must dead-letter rather than retry
    // forever; there is no extra unmarked crash window to exhaust.
    age_heartbeat(pool, job_id).await;
    repo.reset_stalled(job_id).await.unwrap();
    let failed = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(failed.status, JobStatus::Failed);
    assert_eq!(failed.attempts, 1);
    let dead_letters = PgDeadLetterRepository::new(pool.clone())
        .list(DeadLetterFilters {
            job_type: Some(types[0].clone()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(dead_letters.len(), 1);
}

async fn repeated_marked_shutdown_crashes_still_retry(pool: &PgPool) {
    let repo = JobRepository::new(pool.clone());
    let types = ["crash.marked.repeated".to_string()];
    let job_id = repo
        .create(&types[0], json!({}), &JobConfig::new().with_max_attempts(1))
        .await
        .unwrap();

    // Spend the ordinary final-attempt grace first.
    let ordinary = repo
        .fetch_next_with_claim_id(&types, "worker-marked-ordinary")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ordinary.attempts, 1);
    age_heartbeat(pool, job_id).await;
    repo.reset_stalled(job_id).await.unwrap();
    assert_eq!(
        repo.get(job_id).await.unwrap().unwrap().status,
        JobStatus::Pending
    );
    wait_until_fence_elapsed(pool, job_id).await;

    // Two consecutive marked shutdown crashes before pre-release must each
    // preserve retry; the second must not be dead-lettered by a spent boolean.
    for (claim_id, worker) in [
        ("worker-marked-crash-1", "worker-marked-shutdown-1"),
        ("worker-marked-crash-2", "worker-marked-shutdown-2"),
    ] {
        let claimed = repo
            .fetch_next_with_claim_id(&types, worker)
            .await
            .unwrap()
            .expect("committed shutdown evidence must keep the job retryable");
        assert_eq!(claimed.id, job_id);
        assert_eq!(claimed.attempts, 1);
        assert!(repo.mark_shutdown_requested(&claimed).await.unwrap());
        age_heartbeat(pool, job_id).await;
        repo.reset_stalled(job_id).await.unwrap();
        let pending = repo.get(job_id).await.unwrap().unwrap();
        assert_eq!(
            pending.status,
            JobStatus::Pending,
            "marked shutdown crash {claim_id} must retry"
        );
        assert_eq!(pending.attempts, 0);
        wait_until_fence_elapsed(pool, job_id).await;
    }

    let dead_letters = PgDeadLetterRepository::new(pool.clone())
        .list(DeadLetterFilters {
            job_type: Some(types[0].clone()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(dead_letters.is_empty());
}

async fn active_timed_handler_beyond_fence_blocks_recovery(pool: &PgPool) {
    struct LongHandler {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        finished: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for LongHandler {
        fn job_type(&self) -> &'static str {
            "recovery.active.handler"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started.lock().unwrap().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_millis(2500)).await;
            if let Some(tx) = self.finished.lock().unwrap().take() {
                let _ = tx.send(());
            }
            Ok(())
        }
    }

    let repo = JobRepository::new(pool.clone());
    let job_type = "recovery.active.handler";
    let types = [job_type.to_string()];
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(1))
        .await
        .unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(LongHandler {
        started: std::sync::Mutex::new(Some(started_tx)),
        finished: std::sync::Mutex::new(Some(finished_tx)),
    });
    let runner = JobRunner::new(JobRepository::new(pool.clone()), registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let runner_task = tokio::spawn(async move {
        runner
            .run_until_shutdown_with_timing(
                &receiver,
                ShutdownTiming::new(Duration::from_secs(5))
                    .with_settlement_timeout(Duration::from_secs(1)),
            )
            .await
    });

    started_rx.await.expect("handler should start");
    // Recovery runs after the configured fence would have elapsed, while the
    // original handler is still alive and before any shutdown signal.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    repo.reset_stalled(job_id).await.unwrap();
    let active = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(active.status, JobStatus::Running);
    assert_eq!(active.attempts, 1);
    assert!(
        repo.fetch_next(&types).await.unwrap().is_none(),
        "recovery must not release an actively heartbeating timed handler"
    );

    finished_rx.await.expect("handler should finish");
    controller.signal();
    runner_task.await.unwrap().unwrap();
    let completed = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(completed.status, JobStatus::Succeeded);
    assert_eq!(completed.attempts, 1);
}

async fn delayed_pre_release_response_resolves_completed_outcome(pool: &PgPool) {
    struct FinishesWhileReleaseResponseDelayed {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for FinishesWhileReleaseResponseDelayed {
        fn job_type(&self) -> &'static str {
            "pre.release.delayed.response"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            if let Some(tx) = self.started.lock().unwrap().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
            Ok(())
        }
    }

    let repo = JobRepository::new(pool.clone());
    let job_type = "pre.release.delayed.response";
    let types = [job_type.to_string()];
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(1))
        .await
        .unwrap();
    repo.set_shutdown_release_response_delay(Some(Duration::from_millis(1000)));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(FinishesWhileReleaseResponseDelayed {
        started: std::sync::Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(repo, registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let runner_task = tokio::spawn(async move {
        runner
            .run_until_shutdown_with_timing(
                &receiver,
                ShutdownTiming::new(Duration::from_secs(5))
                    .with_settlement_timeout(Duration::from_secs(1)),
            )
            .await
    });

    started_rx.await.expect("handler should start");
    controller.signal();
    tokio::time::timeout(Duration::from_secs(3), runner_task)
        .await
        .expect("delayed release response must not hang settlement")
        .unwrap()
        .unwrap();

    let verify = JobRepository::new(pool.clone());
    let completed = verify.get(job_id).await.unwrap().unwrap();
    assert_eq!(completed.status, JobStatus::Succeeded);
    assert_eq!(completed.attempts, 1);
    let pending_resolutions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM platform.job_outcome_resolution WHERE job_id = $1",
    )
    .bind(job_id.into_inner())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(pending_resolutions, 0);
    assert!(verify.fetch_next(&types).await.unwrap().is_none());
    let dead_letters = PgDeadLetterRepository::new(pool.clone())
        .list(DeadLetterFilters {
            job_type: Some(job_type.to_string()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(dead_letters.is_empty());
}

async fn crash_during_pre_release_transaction_keeps_shutdown_marker(pool: &PgPool) {
    struct Hangs {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for Hangs {
        fn job_type(&self) -> &'static str {
            "pre.release.crash"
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
    let job_type = "pre.release.crash";
    let types = [job_type.to_string()];
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(1))
        .await
        .unwrap();

    // Spend the ordinary final-attempt grace first.
    let first_claim = repo
        .fetch_next_with_claim_id(&types, "worker-ordinary-first")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_claim.attempts, 1);
    age_heartbeat(pool, job_id).await;
    repo.reset_stalled(job_id).await.unwrap();
    let pending_after_ordinary = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(pending_after_ordinary.status, JobStatus::Pending);
    assert_eq!(pending_after_ordinary.attempts, 0);
    wait_until_fence_elapsed(pool, job_id).await;

    // Hold the pre-release transaction open after the separate shutdown
    // marker commits, then simulate a crash by aborting the runner task.
    repo.set_shutdown_pre_release_commit_delay(Some(Duration::from_secs(2)));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(Hangs {
        started: std::sync::Mutex::new(Some(started_tx)),
    });
    // The marker/pre-release test delay is per repository; use the same repo
    // for the runner so the in-flight transaction is observable.
    let runner = JobRunner::new(repo, registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let runner_task = tokio::spawn(async move {
        runner
            .run_until_shutdown_with_timeout(&receiver, Duration::from_millis(500))
            .await
    });
    started_rx.await.expect("handler should start");
    controller.signal();
    let marker_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let marked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM platform.job_shutdown_marker WHERE job_id = $1)",
        )
        .bind(job_id.into_inner())
        .fetch_one(pool)
        .await
        .unwrap();
        if marked {
            break;
        }
        assert!(tokio::time::Instant::now() < marker_deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    runner_task.abort();
    assert!(runner_task.await.unwrap_err().is_cancelled());

    let reset_repo = JobRepository::new(pool.clone());
    let crashed = reset_repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(crashed.status, JobStatus::Running);
    assert_eq!(crashed.attempts, 1);
    age_heartbeat(pool, job_id).await;
    reset_repo.reset_stalled(job_id).await.unwrap();
    let recovered = reset_repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(recovered.status, JobStatus::Pending);
    assert_eq!(recovered.attempts, 0);
    let dead_letters = PgDeadLetterRepository::new(pool.clone())
        .list(DeadLetterFilters {
            job_type: Some(job_type.to_string()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(dead_letters.is_empty());
}

async fn crash_while_shutdown_marker_delayed_still_retries(pool: &PgPool) {
    struct Hangs {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for Hangs {
        fn job_type(&self) -> &'static str {
            "marker.delayed.crash"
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
    let job_type = "marker.delayed.crash";
    let types = [job_type.to_string()];
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(1))
        .await
        .unwrap();

    // Spend the ordinary final-attempt grace first.
    let first_claim = repo
        .fetch_next_with_claim_id(&types, "worker-marker-delay-first")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_claim.attempts, 1);
    age_heartbeat(pool, job_id).await;
    repo.reset_stalled(job_id).await.unwrap();
    wait_until_fence_elapsed(pool, job_id).await;

    // Delay only the shutdown marker write; the concurrent pre-release still
    // makes pending work durable before a crash while the marker is pending.
    repo.set_shutdown_marker_commit_delay(Some(Duration::from_secs(2)));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(Hangs {
        started: std::sync::Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(repo, registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let runner_task = tokio::spawn(async move {
        runner
            .run_until_shutdown_with_timeout(&receiver, Duration::from_millis(500))
            .await
    });
    started_rx.await.expect("handler should start");
    controller.signal();
    let verify = JobRepository::new(pool.clone());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let current = verify.get(job_id).await.unwrap().unwrap();
        if current.status == JobStatus::Pending {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "pre-release must durably preserve pending work while marker write is delayed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    runner_task.abort();
    assert!(runner_task.await.unwrap_err().is_cancelled());

    let pending = verify.get(job_id).await.unwrap().unwrap();
    assert_eq!(pending.status, JobStatus::Pending);
    assert_eq!(pending.attempts, 0);
    let dead_letters = PgDeadLetterRepository::new(pool.clone())
        .list(DeadLetterFilters {
            job_type: Some(job_type.to_string()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(dead_letters.is_empty());
}

async fn stalled_heartbeat_interrupts_live_handler_before_recovery(pool: &PgPool) {
    struct DropGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for DropGuard {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    struct Hangs {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl JobHandler for Hangs {
        fn job_type(&self) -> &'static str {
            "heartbeat.stalled.live"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            let _guard = DropGuard(self.cancelled.clone());
            if let Some(tx) = self.started.lock().unwrap().take() {
                let _ = tx.send(());
            }
            future::pending::<()>().await;
            Ok(())
        }
    }

    let repo = JobRepository::new(pool.clone());
    let job_type = "heartbeat.stalled.live";
    let types = [job_type.to_string()];
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(1))
        .await
        .unwrap();
    repo.set_heartbeat_call_delay(Some(Duration::from_secs(10)));
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(Hangs {
        started: std::sync::Mutex::new(Some(started_tx)),
        cancelled: cancelled.clone(),
    });
    let runner = JobRunner::new(repo, registry);
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let runner_task = tokio::spawn(async move {
        runner
            .run_until_shutdown_with_timing(&receiver, ShutdownTiming::new(Duration::from_secs(10)))
            .await
    });
    started_rx.await.expect("handler should start");
    tokio::time::timeout(Duration::from_secs(8), runner_task)
        .await
        .expect("stalled heartbeat must interrupt within the freshness budget")
        .unwrap()
        .unwrap();
    assert!(
        cancelled.load(std::sync::atomic::Ordering::SeqCst),
        "live handler must be dropped when heartbeat ownership cannot be maintained"
    );
    let verify = JobRepository::new(pool.clone());
    let pending = verify.get(job_id).await.unwrap().unwrap();
    assert_eq!(pending.status, JobStatus::Pending);
    assert_eq!(pending.attempts, 0);
    assert!(pending
        .last_error
        .as_deref()
        .is_some_and(|error| error.contains("heartbeat")));
    let claimed = verify
        .fetch_next(&types)
        .await
        .unwrap()
        .expect("recovered pending job should be claimable after the old handler stopped");
    assert_eq!(claimed.id, job_id);
    assert_eq!(claimed.attempts, 1);
    assert_eq!(
        verify.mark_success(&claimed).await.unwrap(),
        JobCompletionOutcome::Succeeded
    );
}

async fn competing_outbox_processors_do_not_redeliver_completed_event(pool: &PgPool) {
    sqlx::query("DELETE FROM platform.domain_events")
        .execute(pool)
        .await
        .unwrap();
    // Clean any completion rows from prior cases.
    sqlx::query("DELETE FROM platform.domain_event_completion")
        .execute(pool)
        .await
        .unwrap();
    let event_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'test.competing', '{}', now()) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    pool.execute(sqlx::raw_sql(
        r#"
        CREATE OR REPLACE FUNCTION platform.test_delay_competing_commit()
        RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.processed_at IS NOT NULL THEN
                PERFORM pg_advisory_xact_lock(9910, 1);
            END IF;
            RETURN NEW;
        END;
        $$;
        CREATE CONSTRAINT TRIGGER test_delay_competing_commit
            AFTER UPDATE ON platform.domain_events
            DEFERRABLE INITIALLY DEFERRED
            FOR EACH ROW EXECUTE FUNCTION platform.test_delay_competing_commit();
        "#,
    ))
    .await
    .unwrap();
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(9910, 1)")
        .execute(&mut *gate)
        .await
        .unwrap();
    let processor_a = OutboxProcessor::new(
        OutboxConfig::default()
            .with_fallback_interval(Duration::from_millis(25))
            .with_handler_timeout(Duration::from_secs(30)),
    );
    let processor_b = OutboxProcessor::new(
        OutboxConfig::default()
            .with_fallback_interval(Duration::from_millis(25))
            .with_handler_timeout(Duration::from_secs(30)),
    );
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_a = calls.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let started_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(started_tx)));
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let signal_task = tokio::spawn(async move {
        let _ = started_rx.await;
        signal.signal();
    });
    let timed_future = processor_a.run_polling_until_shutdown_with_timing(
        pool,
        move |_| {
            let calls = calls_a.clone();
            let started_tx = started_tx.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(tx) = started_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                Ok(())
            }
        },
        &receiver,
        ShutdownTiming::new(Duration::from_millis(200))
            .with_settlement_timeout(Duration::from_secs(5)),
    );
    let calls_b = calls.clone();
    let compete_future = async {
        // Wait until processor_a is blocked inside the deferred commit trigger
        // (holding the row lock with processed_at set), then compete directly.
        wait_for_advisory_waiter(pool, 9910, 1).await;
        let competed = processor_b
            .process_batch(pool, &move |_| {
                let calls = calls_b.clone();
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                }
            })
            .await
            .unwrap();
        gate.commit().await.unwrap();
        competed
    };
    let (timed_result, competed) = tokio::join!(timed_future, compete_future);
    timed_result.unwrap();
    assert_eq!(
        competed, 0,
        "competing processor must not claim owned event"
    );
    signal_task.await.unwrap();
    pool.execute(sqlx::raw_sql(
        "DROP TRIGGER test_delay_competing_commit ON platform.domain_events; DROP FUNCTION platform.test_delay_competing_commit();",
    ))
    .await
    .unwrap();
    let calls_after = calls.clone();
    let finalized = processor_b
        .process_batch(pool, &move |_| {
            let calls = calls_after.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap();
    assert_eq!(finalized, 0);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let processed_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT processed_at FROM platform.domain_events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(processed_at.is_some());
}

async fn stale_snapshot_claim_fresh_recheck_reconciles_completion(pool: &PgPool) {
    sqlx::query("DELETE FROM platform.domain_events")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM platform.domain_event_completion")
        .execute(pool)
        .await
        .unwrap();
    let event_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'test.stale_snapshot', '{}', now()) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM platform.domain_events WHERE id = $1 FOR UPDATE")
        .bind(event_id)
        .fetch_one(&mut *holder)
        .await
        .unwrap();

    // Competing claim takes its statement snapshot while the holder owns the
    // row, then sleeps before evaluating the row lock. The holder inserts a
    // completion row and commits/releases while that older snapshot is in use.
    let competitor_pool = pool.clone();
    let competitor = tokio::spawn(async move {
        let mut tx = competitor_pool.begin().await.unwrap();
        let locked_row: Option<uuid::Uuid> = sqlx::query_scalar(
            r#"
            SELECT id
            FROM platform.domain_events
            WHERE id = $1
              AND (SELECT 1 FROM pg_sleep(0.3) LIMIT 1) = 1
              AND NOT EXISTS (
                  SELECT 1 FROM platform.domain_event_completion c WHERE c.event_id = $1
              )
            FOR UPDATE SKIP LOCKED
            "#,
        )
        .bind(event_id)
        .fetch_optional(&mut *tx)
        .await
        .unwrap();
        // The old snapshot sees no completion row yet still obtains the row
        // after the holder releases it; fresh recheck must reconcile it.
        assert_eq!(locked_row, Some(event_id));
        let reconciled = super::outbox::reconcile_locked_completion(&mut tx, event_id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        reconciled
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    sqlx::query(
        "INSERT INTO platform.domain_event_completion (event_id, completed_at) VALUES ($1, NOW())",
    )
    .bind(event_id)
    .execute(&mut *holder)
    .await
    .unwrap();
    holder.commit().await.unwrap();

    assert!(competitor.await.unwrap());
    let processed_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT processed_at FROM platform.domain_events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(processed_at.is_some());
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM platform.domain_event_completion")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0);
}

async fn untimed_paths_work_without_resolution_migration(pool: &PgPool) {
    pool.execute(sqlx::raw_sql(
        "DROP TABLE IF EXISTS platform.domain_event_completion;
         DROP TABLE IF EXISTS platform.job_outcome_resolution;
         DROP TABLE IF EXISTS platform.job_claim_recovery;
         DROP TABLE IF EXISTS platform.job_shutdown_marker;",
    ))
    .await
    .unwrap();

    let repo = JobRepository::new(pool.clone());
    let types = ["compat.untimed".to_string()];
    let job_id = repo
        .create(&types[0], json!({}), &JobConfig::new())
        .await
        .unwrap();
    let _claimed = repo.fetch_next(&types).await.unwrap().unwrap();
    repo.reset_stalled(job_id).await.unwrap();
    let job = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Failed);

    let event_type = "compat.untimed.event";
    let event_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), $1, '{}', now()) RETURNING id",
    )
    .bind(event_type)
    .fetch_one(pool)
    .await
    .unwrap();
    let processor = OutboxProcessor::default();
    let processed = processor
        .process_batch(pool, &|event| async move {
            assert_eq!(event.event_type, event_type);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(processed, 1);
    let processed_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT processed_at FROM platform.domain_events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(processed_at.is_some());
}

async fn runner_cancelled_fetch_reconciles_ambiguous_claim(pool: &PgPool) {
    struct ShouldNotRun(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait]
    impl JobHandler for ShouldNotRun {
        fn job_type(&self) -> &'static str {
            "runner.cancelled_claim"
        }

        async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    let repo = JobRepository::new(pool.clone());
    let job_type = "runner.cancelled_claim";
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(3))
        .await
        .unwrap();
    pool.execute(sqlx::raw_sql(
        r#"
        CREATE OR REPLACE FUNCTION platform.test_delay_claim_commit()
        RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.status = 'running' AND NEW.claimed_by LIKE 'worker-%' THEN
                PERFORM pg_advisory_xact_lock(9910, 2);
            END IF;
            RETURN NEW;
        END;
        $$;
        CREATE CONSTRAINT TRIGGER test_delay_claim_commit
            AFTER UPDATE ON platform.job
            DEFERRABLE INITIALLY DEFERRED
            FOR EACH ROW EXECUTE FUNCTION platform.test_delay_claim_commit();
        "#,
    ))
    .await
    .unwrap();
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(9910, 2)")
        .execute(&mut *gate)
        .await
        .unwrap();

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut registry = JobRegistry::new();
    registry.register(ShouldNotRun(calls.clone()));
    let runner = JobRunner::new(JobRepository::new(pool.clone()), registry)
        .with_config(JobRunnerConfig::default().with_poll_interval(Duration::from_millis(25)));
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let wait_pool = pool.clone();
    let signal_task = tokio::spawn(async move {
        wait_for_advisory_waiter(&wait_pool, 9910, 2).await;
        signal.signal();
        tokio::time::sleep(Duration::from_millis(250)).await;
        gate.commit().await.unwrap();
    });

    runner
        .run_until_shutdown_with_timing(
            &receiver,
            ShutdownTiming::new(Duration::from_millis(100))
                .with_settlement_timeout(Duration::from_secs(5)),
        )
        .await
        .expect("cancelled fetch should reconcile any committed claim");
    signal_task.await.unwrap();

    pool.execute(sqlx::raw_sql(
        "DROP TRIGGER test_delay_claim_commit ON platform.job; DROP FUNCTION platform.test_delay_claim_commit();",
    ))
    .await
    .unwrap();

    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    let job = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Pending);
    assert_eq!(job.attempts, 0);
    assert!(job.claimed_at.is_none());
    assert!(job.claimed_by.is_none());
    assert!(job
        .last_error
        .unwrap_or_default()
        .contains("ambiguous claim preserved for retry"));
}

async fn crash_during_shutdown_recovers_and_retries(pool: &PgPool) {
    struct HangsDuringShutdown {
        started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait]
    impl JobHandler for HangsDuringShutdown {
        fn job_type(&self) -> &'static str {
            "crash.shutdown"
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
    let job_type = "crash.shutdown";
    let types = [job_type.to_string()];
    // Prior ordinary crash consumes the ordinary grace on the final attempt.
    let job_id = repo
        .create(job_type, json!({}), &JobConfig::new().with_max_attempts(1))
        .await
        .unwrap();
    let first_claim = repo
        .fetch_next_with_claim_id(&types, "worker-ordinary-crash")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_claim.attempts, 1);
    age_heartbeat(pool, job_id).await;
    repo.reset_stalled(job_id).await.unwrap();
    let recovered = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(recovered.status, JobStatus::Pending);
    assert_eq!(recovered.attempts, 0);
    let dead_letters = PgDeadLetterRepository::new(pool.clone())
        .list(DeadLetterFilters {
            job_type: Some(job_type.to_string()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(dead_letters.is_empty());
    wait_until_fence_elapsed(pool, job_id).await;

    // Find another claim in the runner and interrupt it during an actual
    // shutdown. The drain transition and shutdown marker are one durable
    // transaction, so a crash before handler completion leaves pending work.
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let mut registry = JobRegistry::new();
    registry.register(HangsDuringShutdown {
        started: std::sync::Mutex::new(Some(started_tx)),
    });
    let runner = JobRunner::new(JobRepository::new(pool.clone()), registry)
        .with_config(JobRunnerConfig::default().with_poll_interval(Duration::from_millis(25)));
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let runner_task = tokio::spawn(async move {
        runner
            .run_until_shutdown_with_timeout(&receiver, Duration::from_millis(500))
            .await
    });

    started_rx.await.expect("handler should start");
    controller.signal();
    let marker_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let marked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM platform.job_shutdown_marker WHERE job_id = $1)",
        )
        .bind(job_id.into_inner())
        .fetch_one(pool)
        .await
        .unwrap();
        if marked {
            break;
        }
        assert!(
            tokio::time::Instant::now() < marker_deadline,
            "runner must persist durable shutdown marker before drain deadline"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    runner_task.abort();
    match runner_task.await {
        Err(err) => assert!(err.is_cancelled(), "unexpected join error: {err}"),
        Ok(result) => assert!(
            result.is_ok(),
            "runner failed before abort landed: {result:?}"
        ),
    }

    let crashed = repo.get(job_id).await.unwrap().unwrap();
    assert!(
        matches!(crashed.status, JobStatus::Running | JobStatus::Pending),
        "shutdown marker and pre-release must leave a recoverable claim, got {:?}",
        crashed.status
    );
    if crashed.status == JobStatus::Running {
        assert_eq!(crashed.attempts, 1);
        age_heartbeat(pool, job_id).await;
    } else {
        assert_eq!(crashed.attempts, 0);
        assert!(crashed.claimed_by.is_none());
    }
    repo.reset_stalled(job_id).await.unwrap();

    let pending = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(
        pending.status,
        JobStatus::Pending,
        "shutdown drain release must retry the final attempt even after a prior ordinary crash"
    );
    assert_eq!(pending.attempts, 0);
    let dead_letters = PgDeadLetterRepository::new(pool.clone())
        .list(DeadLetterFilters {
            job_type: Some(job_type.to_string()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(dead_letters.is_empty());
    wait_until_fence_elapsed(pool, job_id).await;

    let replacement = repo
        .fetch_next(&types)
        .await
        .unwrap()
        .expect("recovered final-attempt job should be claimable");
    assert_eq!(replacement.id, job_id);
    assert_eq!(replacement.attempts, 1);
    assert_eq!(
        repo.mark_success(&replacement).await.unwrap(),
        JobCompletionOutcome::Succeeded
    );
    let recovered = repo.get(job_id).await.unwrap().unwrap();
    assert_eq!(recovered.status, JobStatus::Succeeded);
    assert_eq!(recovered.attempts, 1);
}

async fn outbox_shutdown_stage_timeouts_report_unresolved(pool: &PgPool) {
    sqlx::query("DELETE FROM platform.domain_events")
        .execute(pool)
        .await
        .unwrap();
    let event_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'test.stage_timeout', '{}', now()) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let processor = OutboxProcessor::new(
        OutboxConfig::default()
            .with_fallback_interval(Duration::from_millis(25))
            .with_handler_timeout(Duration::from_secs(30)),
    );

    // Transaction acquisition stalls while the pool is exhausted.
    let max_connections = pool.options().get_max_connections();
    let mut held = Vec::new();
    for _ in 0..max_connections {
        held.push(pool.acquire().await.unwrap());
    }
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let signal_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        signal.signal();
    });
    let result = processor
        .run_polling_until_shutdown_with_timing(
            pool,
            |_| async { Ok(()) },
            &receiver,
            ShutdownTiming::new(Duration::from_millis(100))
                .with_settlement_timeout(Duration::from_millis(100)),
        )
        .await;
    signal_task.await.unwrap();
    drop(held);
    assert!(
        matches!(
            result,
            Err(OutboxShutdownError::UnresolvedDisposition {
                stage: "acquire claim connection"
            })
        ),
        "exhausted pool must report unresolved transaction acquisition, got {result:?}"
    );
    let processed_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT processed_at FROM platform.domain_events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(processed_at.is_none());

    // The claim query stalls behind a conflicting table lock.
    let mut table_lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE platform.domain_events IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *table_lock)
        .await
        .unwrap();
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let signal_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        signal.signal();
    });
    let result = processor
        .run_polling_until_shutdown_with_timing(
            pool,
            |_| async { Ok(()) },
            &receiver,
            ShutdownTiming::new(Duration::from_millis(100))
                .with_settlement_timeout(Duration::from_millis(100)),
        )
        .await;
    signal_task.await.unwrap();
    drop(table_lock);
    assert!(
        matches!(
            result,
            Err(OutboxShutdownError::UnresolvedDisposition {
                stage: "claim outbox event"
            })
        ),
        "locked event table must report unresolved claim query, got {result:?}"
    );
    sqlx::query("DELETE FROM platform.domain_events WHERE id = $1")
        .bind(event_id)
        .execute(pool)
        .await
        .unwrap();

    // A deferred commit trigger delays commit past the settlement window;
    // completed work must persist so another processor does not redeliver it.
    let commit_event_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'test.delayed_commit', '{}', now()) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    pool.execute(sqlx::raw_sql(
        r#"
        CREATE OR REPLACE FUNCTION platform.test_delay_outbox_commit()
        RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.processed_at IS NOT NULL THEN
                PERFORM pg_advisory_xact_lock(9910, 3);
            END IF;
            RETURN NEW;
        END;
        $$;
        CREATE CONSTRAINT TRIGGER test_delay_outbox_commit
            AFTER UPDATE ON platform.domain_events
            DEFERRABLE INITIALLY DEFERRED
            FOR EACH ROW EXECUTE FUNCTION platform.test_delay_outbox_commit();
        "#,
    ))
    .await
    .unwrap();
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(9910, 3)")
        .execute(&mut *gate)
        .await
        .unwrap();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let started_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(started_tx)));
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let wait_pool = pool.clone();
    let signal_task = tokio::spawn(async move {
        let _ = started_rx.await;
        signal.signal();
        wait_for_advisory_waiter(&wait_pool, 9910, 3).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        gate.commit().await.unwrap();
    });
    processor
        .run_polling_until_shutdown_with_timing(
            pool,
            move |_| {
                let calls = handler_calls.clone();
                let started_tx = started_tx.clone();
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if let Some(tx) = started_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    Ok(())
                }
            },
            &receiver,
            ShutdownTiming::new(Duration::from_millis(100))
                .with_settlement_timeout(Duration::from_secs(5)),
        )
        .await
        .expect("completed event commit must persist past settlement deadline");
    signal_task.await.unwrap();
    pool.execute(sqlx::raw_sql(
        "DROP TRIGGER test_delay_outbox_commit ON platform.domain_events; DROP FUNCTION platform.test_delay_outbox_commit();",
    ))
    .await
    .unwrap();
    let redelivery_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let redelivery_counter = redelivery_calls.clone();
    let redelivered = processor
        .process_batch(pool, &move |_| {
            let counter = redelivery_counter.clone();
            async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap();
    assert_eq!(redelivered, 0);
    assert_eq!(
        redelivery_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let processed_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT processed_at FROM platform.domain_events WHERE id = $1")
            .bind(commit_event_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(processed_at.is_some());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // A BEFORE UPDATE trigger also stalls the processed mark itself past the
    // settlement window; the event must become durably processed once.
    let update_event_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'test.delayed_update', '{}', now()) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    pool.execute(sqlx::raw_sql(
        r#"
        CREATE OR REPLACE FUNCTION platform.test_delay_outbox_update()
        RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.processed_at IS NOT NULL THEN
                PERFORM pg_advisory_xact_lock(9910, 4);
            END IF;
            RETURN NEW;
        END;
        $$;
        CREATE TRIGGER test_delay_outbox_update
            BEFORE UPDATE ON platform.domain_events
            FOR EACH ROW EXECUTE FUNCTION platform.test_delay_outbox_update();
        "#,
    ))
    .await
    .unwrap();
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(9910, 4)")
        .execute(&mut *gate)
        .await
        .unwrap();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let started_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(started_tx)));
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    let wait_pool = pool.clone();
    let signal_task = tokio::spawn(async move {
        let _ = started_rx.await;
        signal.signal();
        wait_for_advisory_waiter(&wait_pool, 9910, 4).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        gate.commit().await.unwrap();
    });
    processor
        .run_polling_until_shutdown_with_timing(
            pool,
            move |_| {
                let calls = handler_calls.clone();
                let started_tx = started_tx.clone();
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if let Some(tx) = started_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    Ok(())
                }
            },
            &receiver,
            ShutdownTiming::new(Duration::from_millis(100))
                .with_settlement_timeout(Duration::from_secs(5)),
        )
        .await
        .expect("completed event processed update must persist past settlement deadline");
    signal_task.await.unwrap();
    pool.execute(sqlx::raw_sql(
        "DROP TRIGGER test_delay_outbox_update ON platform.domain_events; DROP FUNCTION platform.test_delay_outbox_update();",
    ))
    .await
    .unwrap();
    let redelivery_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let redelivery_counter = redelivery_calls.clone();
    let redelivered = processor
        .process_batch(pool, &move |_| {
            let counter = redelivery_counter.clone();
            async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap();
    assert_eq!(redelivered, 0);
    assert_eq!(
        redelivery_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let processed_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT processed_at FROM platform.domain_events WHERE id = $1")
            .bind(update_event_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(processed_at.is_some());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

async fn outbox_failed_commit_falls_back_to_resolution(pool: &PgPool) {
    sqlx::query("DELETE FROM platform.domain_events")
        .execute(pool)
        .await
        .unwrap();
    let event_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'test.failed_commit', '{}', now()) RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    pool.execute(sqlx::raw_sql(
        r#"
        CREATE OR REPLACE FUNCTION platform.test_fail_outbox_commit()
        RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.processed_at IS NOT NULL THEN
                RAISE EXCEPTION 'forced outbox commit failure';
            END IF;
            RETURN NEW;
        END;
        $$;
        CREATE CONSTRAINT TRIGGER test_fail_outbox_commit
            AFTER UPDATE ON platform.domain_events
            DEFERRABLE INITIALLY DEFERRED
            FOR EACH ROW EXECUTE FUNCTION platform.test_fail_outbox_commit();
        "#,
    ))
    .await
    .unwrap();
    let processor = OutboxProcessor::new(
        OutboxConfig::default()
            .with_fallback_interval(Duration::from_millis(25))
            .with_handler_timeout(Duration::from_secs(30)),
    );
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let controller = ShutdownController::new();
    let receiver = controller.receiver();
    let signal = controller.clone();
    processor
        .run_polling_until_shutdown_with_timing(
            pool,
            move |_| {
                let calls = handler_calls.clone();
                let signal = signal.clone();
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    // Signal while the handler is still in flight so the failed
                    // commit takes the timed settlement path deterministically.
                    signal.signal();
                    Ok(())
                }
            },
            &receiver,
            ShutdownTiming::new(Duration::from_millis(100))
                .with_settlement_timeout(Duration::from_millis(500)),
        )
        .await
        .expect("failed event commit must fall back to durable completion resolution");
    pool.execute(sqlx::raw_sql(
        "DROP TRIGGER test_fail_outbox_commit ON platform.domain_events; DROP FUNCTION platform.test_fail_outbox_commit();",
    ))
    .await
    .unwrap();
    let redelivery_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let redelivery_counter = redelivery_calls.clone();
    let redelivered = processor
        .process_batch(pool, &move |_| {
            let counter = redelivery_counter.clone();
            async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap();
    assert_eq!(redelivered, 0);
    assert_eq!(
        redelivery_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let processed_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT processed_at FROM platform.domain_events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(processed_at.is_some());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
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
        .run_with_notifier_until_shutdown_with_timing(
            &mut notifier,
            &receiver,
            ShutdownTiming::new(Duration::from_millis(400))
                .with_settlement_timeout(Duration::from_secs(5)),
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

    // One found it long ago, and it has had a new worker since. That one keeps it.
    repo.reset_if_stalled(id, 600).await.unwrap();
    let kept = repo.get(id).await.unwrap().unwrap();
    assert_eq!(kept.status, JobStatus::Running);
    let other = repo
        .create("stalled.other", json!({}), &JobConfig::with_retries(2))
        .await
        .unwrap();
    let types = ["stalled.other".to_string()];
    repo.fetch_next(&types).await.unwrap().unwrap();
    age_heartbeat(pool, other).await;
    repo.reset_if_stalled(other, 600).await.unwrap();
    let given_back = repo.get(other).await.unwrap().unwrap();
    assert_eq!(given_back.status, JobStatus::Pending);
    repo.fetch_next(&types).await.unwrap().unwrap();
    repo.reset_if_stalled(other, 600).await.unwrap();
    let kept = repo.get(other).await.unwrap().unwrap();
    assert_eq!((kept.status, kept.attempts), (JobStatus::Running, 2));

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

fn daily(name: &'static str, job_type: &'static str) -> ScheduledTaskDefinition {
    ScheduledTaskDefinition {
        name,
        job_type,
        schedule: "0 0 0 * * *",
        payload: json!({}),
        config: JobConfig::new().with_allow_overlap(true),
    }
}

async fn is_enabled(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("SELECT enabled FROM platform.scheduled_task WHERE name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn registering_tasks_keeps_the_state_staff_chose() {
    let (_db, pool) = setup().await;
    let scheduler = Scheduler::new(
        JobRepository::new(pool.clone()),
        ScheduledTaskRepository::new(pool.clone()),
    );
    let both = [daily("staff", "a"), daily("other", "b")];
    scheduler.register_tasks(&both).await.unwrap();
    assert!(is_enabled(&pool, "staff").await);

    pool.execute("UPDATE platform.scheduled_task SET enabled = FALSE WHERE name = 'staff'")
        .await
        .unwrap();
    scheduler.register_tasks(&both).await.unwrap();
    assert!(!is_enabled(&pool, "staff").await);
    assert!(is_enabled(&pool, "other").await);

    // A release without either task, then one that has them again.
    scheduler.register_tasks(&[]).await.unwrap();
    assert!(!is_enabled(&pool, "other").await);
    scheduler.register_tasks(&both).await.unwrap();
    assert!(!is_enabled(&pool, "staff").await, "staff disabled it");
    assert!(is_enabled(&pool, "other").await, "only the code retired it");
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_finished_job_completes_only_the_task_that_created_it() {
    async fn completed(pool: &PgPool) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT name FROM platform.scheduled_task
             WHERE last_completed_at IS NOT NULL ORDER BY name",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }
    async fn task_job(pool: &PgPool, name: &str) -> uuid::Uuid {
        sqlx::query_scalar(
            "SELECT j.id FROM platform.job j
             JOIN platform.scheduled_task t ON t.id = j.scheduled_task_id
             WHERE t.name = $1 AND j.status = 'pending'",
        )
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    let (_db, pool) = setup().await;
    let repo = JobRepository::new(pool.clone());
    let scheduler = Scheduler::new(
        JobRepository::new(pool.clone()),
        ScheduledTaskRepository::new(pool.clone()),
    );
    let types = ["shared".to_string()];

    // An ad-hoc job of the same type stamps neither task.
    scheduler
        .register_tasks(&[daily("first", "shared"), daily("second", "shared")])
        .await
        .unwrap();
    repo.create("shared", json!({}), &JobConfig::new())
        .await
        .unwrap();
    let ad_hoc = repo.fetch_next(&types).await.unwrap().unwrap();
    repo.mark_succeeded(&ad_hoc).await.unwrap();
    assert!(completed(&pool).await.is_empty());

    scheduler.tick().await.unwrap();
    let first = task_job(&pool, "first").await;
    let second = task_job(&pool, "second").await;

    // `second` fails and `first` succeeds.
    for _ in 0..2 {
        let job = repo.fetch_next(&types).await.unwrap().unwrap();
        if job.id.into_inner() == first {
            repo.mark_succeeded(&job).await.unwrap();
        } else {
            assert_eq!(job.id.into_inner(), second);
            repo.mark_failed(&job, "no", &JobConfig::new(), true)
                .await
                .unwrap();
        }
    }
    assert_eq!(completed(&pool).await, ["first"]);

    // Retrying the dead letter is still the task's work.
    let dead_letters = PgDeadLetterRepository::new(pool.clone());
    let dead = dead_letters
        .list(DeadLetterFilters {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(dead.len(), 1);
    dead_letters.retry(dead[0].id).await.unwrap();
    let retried = repo.fetch_next(&types).await.unwrap().unwrap();
    repo.mark_succeeded(&retried).await.unwrap();
    assert_eq!(completed(&pool).await, ["first", "second"]);

    // Deleting a task keeps its jobs.
    pool.execute("DELETE FROM platform.scheduled_task WHERE name = 'first'")
        .await
        .unwrap();
    assert!(repo.get(crate::JobId::from(first)).await.unwrap().is_some());
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn stalled_scheduled_job_recovered_as_succeeded_stamps_only_its_owning_task() {
    async fn completed(pool: &PgPool) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT name FROM platform.scheduled_task
             WHERE last_completed_at IS NOT NULL ORDER BY name",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }
    async fn task_job(pool: &PgPool, name: &str) -> uuid::Uuid {
        sqlx::query_scalar(
            "SELECT j.id FROM platform.job j
             JOIN platform.scheduled_task t ON t.id = j.scheduled_task_id
             WHERE t.name = $1 AND j.status = 'pending'",
        )
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    let (_db, pool) = setup().await;
    let repo = JobRepository::new(pool.clone());
    let scheduler = Scheduler::new(
        JobRepository::new(pool.clone()),
        ScheduledTaskRepository::new(pool.clone()),
    );
    let types = ["shared".to_string()];

    scheduler
        .register_tasks(&[daily("first", "shared"), daily("second", "shared")])
        .await
        .unwrap();
    scheduler.tick().await.unwrap();
    let first = task_job(&pool, "first").await;

    // Claim both scheduled jobs, keeping each task's job apart.
    let mut claimed_first = None;
    let mut claimed_second = None;
    for _ in 0..2 {
        let job = repo
            .fetch_next_with_claim_id(&types, "worker-recovery-stamp")
            .await
            .unwrap()
            .unwrap();
        if job.id.into_inner() == first {
            claimed_first = Some(job);
        } else {
            claimed_second = Some(job);
        }
    }
    let claimed_first = claimed_first.expect("first's job was claimed");
    let claimed_second = claimed_second.expect("second's job was claimed");

    // The worker completed the job but only its durable outcome resolution
    // survived; recovery applies it to the stalled claim.
    assert!(repo
        .record_outcome_resolution(&claimed_first, &JobOutcomeResolution::Succeeded)
        .await
        .unwrap());
    age_heartbeat(&pool, claimed_first.id).await;
    repo.reset_stalled(claimed_first.id).await.unwrap();

    let recovered = repo.get(claimed_first.id).await.unwrap().unwrap();
    assert_eq!(recovered.status, JobStatus::Succeeded);
    assert_eq!(completed(&pool).await, ["first"]);

    // The stamp is the recorded completion instant, matching `finished_at`.
    let (completed_at, finished_at): (
        Option<chrono::DateTime<chrono::Utc>>,
        Option<chrono::DateTime<chrono::Utc>>,
    ) = sqlx::query_as(
        "SELECT t.last_completed_at, j.finished_at
         FROM platform.scheduled_task t
         JOIN platform.job j ON j.scheduled_task_id = t.id
         WHERE j.id = $1",
    )
    .bind(first)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(completed_at, finished_at);
    assert!(completed_at.is_some());

    // A recovered failure for the sibling leaves its stamp unset: the
    // resolution applies as a retry, not a completion.
    assert!(repo
        .record_outcome_resolution(
            &claimed_second,
            &JobOutcomeResolution::Failed {
                error: "no".to_string(),
                is_permanent: false,
                max_attempts: 3,
                retry_delay: Duration::from_millis(10),
            },
        )
        .await
        .unwrap());
    age_heartbeat(&pool, claimed_second.id).await;
    repo.reset_stalled(claimed_second.id).await.unwrap();
    let recovered_second = repo.get(claimed_second.id).await.unwrap().unwrap();
    assert_eq!(recovered_second.status, JobStatus::Pending);
    assert_eq!(completed(&pool).await, ["first"]);
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn recovered_older_success_does_not_move_last_completed_at_backwards() {
    async fn stamp(pool: &PgPool, name: &str) -> Option<chrono::DateTime<chrono::Utc>> {
        sqlx::query_scalar("SELECT last_completed_at FROM platform.scheduled_task WHERE name = $1")
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    let (_db, pool) = setup().await;
    let repo = JobRepository::new(pool.clone());
    let scheduler = Scheduler::new(
        JobRepository::new(pool.clone()),
        ScheduledTaskRepository::new(pool.clone()),
    );
    let types = ["shared".to_string()];

    // `daily` allows overlap, so a second run can complete while the first
    // run's saved outcome is still waiting for recovery.
    scheduler
        .register_tasks(&[daily("overlap", "shared")])
        .await
        .unwrap();
    scheduler.tick().await.unwrap();

    // Job A completes in its worker, but only the durable resolution
    // survives; backdate it as a long-delayed recovery would see it.
    let claimed_a = repo
        .fetch_next_with_claim_id(&types, "worker-overlap-a")
        .await
        .unwrap()
        .unwrap();
    assert!(repo
        .record_outcome_resolution(&claimed_a, &JobOutcomeResolution::Succeeded)
        .await
        .unwrap());
    sqlx::query(
        "UPDATE platform.job_outcome_resolution
         SET recorded_at = NOW() - INTERVAL '1 hour' WHERE job_id = $1",
    )
    .bind(claimed_a.id.into_inner())
    .execute(&pool)
    .await
    .unwrap();

    // Job B for the same task is enqueued and completes normally meanwhile.
    let job_b_id = repo
        .create("shared", json!({}), &JobConfig::new())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE platform.job
         SET scheduled_task_id = (SELECT id FROM platform.scheduled_task WHERE name = 'overlap')
         WHERE id = $1",
    )
    .bind(job_b_id.into_inner())
    .execute(&pool)
    .await
    .unwrap();
    let claimed_b = repo
        .fetch_next_with_claim_id(&types, "worker-overlap-b")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed_b.id, job_b_id);
    repo.mark_succeeded(&claimed_b).await.unwrap();
    let stamp_b = stamp(&pool, "overlap").await.expect("B stamped the task");

    // Recovering A now must not move the stamp back to A's older recorded
    // completion.
    age_heartbeat(&pool, claimed_a.id).await;
    repo.reset_stalled(claimed_a.id).await.unwrap();
    let recovered_a = repo.get(claimed_a.id).await.unwrap().unwrap();
    assert_eq!(recovered_a.status, JobStatus::Succeeded);
    assert_eq!(stamp(&pool, "overlap").await, Some(stamp_b));
}

#[derive(Debug, sqlx::FromRow)]
struct EventState {
    attempts: i32,
    last_error: Option<String>,
    /// Seconds until the next attempt.
    wait: Option<f64>,
    failed: bool,
    processed: bool,
}

async fn event_state(pool: &PgPool) -> EventState {
    sqlx::query_as(
        "SELECT attempts, last_error,
                extract(epoch FROM next_attempt_at - clock_timestamp())::float8 AS wait,
                failed_at IS NOT NULL AS failed, processed_at IS NOT NULL AS processed
         FROM platform.domain_events",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn outbox_retries_survive_restarts_and_end_in_failure() {
    const ADD_EVENT: &str =
        "INSERT INTO platform.domain_events (id, event_type, payload, occurred_at)
         VALUES (gen_random_uuid(), 'retry.event', '{}', now())";
    const RETRY_NOW: &str = "UPDATE platform.domain_events SET next_attempt_at = clock_timestamp()";

    // A new processor each time, as after a restart.
    async fn run(pool: &PgPool, result: Result<(), &'static str>) -> (usize, usize) {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let processor = OutboxProcessor::new(
            OutboxConfig::default()
                .with_failure_backoff(Duration::from_secs(60))
                .with_max_attempts(3),
        );
        let processed = processor
            .process_batch(pool, &|_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move { result.map_err(Into::into) }
            })
            .await
            .unwrap();
        (processed, calls.into_inner())
    }

    let (_db, pool) = setup().await;
    // The table as it was before the retry columns, with an event waiting. The
    // migration can also follow the current template.
    pool.execute(sqlx::raw_sql(
        "CREATE TABLE platform.domain_events (
             id uuid PRIMARY KEY,
             event_type text NOT NULL,
             payload jsonb NOT NULL,
             occurred_at timestamptz NOT NULL,
             processed_at timestamptz NULL
         )",
    ))
    .await
    .unwrap();
    pool.execute(ADD_EVENT).await.unwrap();
    for _ in 0..2 {
        pool.execute(sqlx::raw_sql(super::DOMAIN_EVENT_RETRIES_SQL))
            .await
            .unwrap();
    }

    // Postgres text cannot hold the NUL.
    assert_eq!(run(&pool, Err("down\0")).await, (0, 1));
    let state = event_state(&pool).await;
    assert_eq!(state.attempts, 1);
    assert_eq!(state.last_error.as_deref(), Some("down\u{fffd}"));
    assert!(state.wait.is_some_and(|wait| (30.0..=60.0).contains(&wait)));
    assert!(!state.failed && !state.processed);

    assert_eq!(run(&pool, Ok(())).await, (0, 0), "still backed off");

    pool.execute(RETRY_NOW).await.unwrap();
    assert_eq!(run(&pool, Err("down again")).await, (0, 1));
    let state = event_state(&pool).await;
    assert_eq!(state.attempts, 2);
    assert!(state
        .wait
        .is_some_and(|wait| (90.0..=120.0).contains(&wait)));

    // The last attempt is terminal, and later processors leave the event alone.
    pool.execute(RETRY_NOW).await.unwrap();
    assert_eq!(run(&pool, Err("gave up")).await, (0, 1));
    let state = event_state(&pool).await;
    assert_eq!(state.attempts, 3);
    assert_eq!(state.last_error.as_deref(), Some("gave up"));
    assert!(state.failed && !state.processed && state.wait.is_none());
    assert_eq!(run(&pool, Ok(())).await, (0, 0), "failed for good");

    // Staff requeue it, and it succeeds after one more failure.
    pool.execute("UPDATE platform.domain_events SET failed_at = NULL, attempts = 0")
        .await
        .unwrap();
    assert_eq!(run(&pool, Err("once more")).await, (0, 1));
    pool.execute(RETRY_NOW).await.unwrap();
    assert_eq!(run(&pool, Ok(())).await, (1, 1));
    let state = event_state(&pool).await;
    assert_eq!(state.attempts, 1);
    assert!(state.processed && !state.failed);
    assert!(state.last_error.is_none() && state.wait.is_none());
    assert_eq!(run(&pool, Ok(())).await, (0, 0));
}
