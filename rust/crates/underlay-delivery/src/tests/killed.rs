//! A worker is killed in the middle of each kind of job. Its row stays `running`, and
//! only our own sweep gives the work to another.

use std::time::{Duration, Instant};

use underlay_jobs::postgres::{JobRepository, ScheduledTaskRepository, Scheduler};
use underlay_jobs::{JobRegistry, JobRunner};

use super::consent::agreed;
use super::groups::{self, NEWS};
use super::product::{bench, Bench, ANN, BO};
use super::send::{not_ready, queue};
use crate::{Delivery, Recipient};

/// What each job of one kind says of itself, oldest first.
async fn jobs(bench: &Bench, kind: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT status FROM platform.job WHERE job_type = $1 ORDER BY id")
        .bind(kind)
        .fetch_all(bench.pool())
        .await
        .unwrap()
}

fn runner(bench: &Bench) -> JobRunner<JobRepository> {
    let mut registry = JobRegistry::new();
    bench.delivery.register_jobs(&mut registry);
    JobRunner::new(JobRepository::new(bench.pool().clone()), registry)
}

/// Have a worker take the next job, and kill it once this is true.
async fn kill_when(bench: &Bench, there: &'static str) {
    let runner = runner(bench);
    let worker = tokio::spawn(async move { runner.run_once().await });
    let give_up = Instant::now() + Duration::from_secs(10);
    while !sqlx::query_scalar::<_, bool>(there)
        .fetch_one(bench.pool())
        .await
        .unwrap()
    {
        assert!(Instant::now() < give_up, "the worker never got there");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
}

/// Kill a worker while the product decides, before anything is written.
async fn kill_in_check(bench: &Bench) {
    *bench.acme.slow.lock().unwrap() = Duration::from_secs(60);
    kill_when(
        bench,
        "SELECT EXISTS (SELECT FROM platform.job WHERE status = 'running')
             AND EXISTS (SELECT FROM pg_locks l JOIN pg_database d ON d.oid = l.database
             WHERE l.locktype = 'advisory' AND d.datname = current_database()
                 AND l.mode = 'ExclusiveLock' AND l.granted)",
    )
    .await;
    *bench.acme.slow.lock().unwrap() = Duration::ZERO;
}

/// Every job that is running was taken this long ago.
async fn taken(bench: &Bench, ago: &str) {
    sqlx::query(
        "UPDATE platform.job SET claimed_at = now() - $1::interval,
             started_at = now() - $1::interval, heartbeat_at = now() - $1::interval
         WHERE status IN ('claimed', 'running')",
    )
    .bind(ago)
    .execute(bench.pool())
    .await
    .unwrap();
}

async fn sweep(bench: &Bench) {
    bench.later().await;
    bench.delivery.sweep().await.unwrap();
    bench.work().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_receipt_whose_worker_was_killed_is_sent_by_another() {
    let bench = bench().await;
    let id = queue(&bench, "a").await;
    kill_in_check(&bench).await;
    assert_eq!(jobs(&bench, "delivery.send").await, ["running"]);
    // For all we know, a slow worker still has it.
    for ago in ["0 minutes", "4 minutes"] {
        taken(&bench, ago).await;
        sweep(&bench).await;
        assert_eq!(bench.status(id).await, "queued");
        assert_eq!(bench.count("platform.job").await, 1);
    }
    taken(&bench, "6 minutes").await;
    sweep(&bench).await;
    assert_eq!(bench.status(id).await, "sent");
    assert_eq!(bench.provider.sent(), 1);
    assert_eq!(jobs(&bench, "delivery.send").await, ["failed", "succeeded"]);
    bench.done().await;
}

/// The one message that tests a paused stream is the only way out of the pause.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_killed_test_of_a_paused_stream_does_not_pause_it_for_good() {
    let bench = bench().await;
    let first = queue(&bench, "a").await;
    bench.provider.will([not_ready()]);
    bench.work().await;
    let second = queue(&bench, "b").await;
    bench.run("DELETE FROM platform.job").await;
    bench.later().await;
    bench.delivery.sweep().await.unwrap();
    assert_eq!(jobs(&bench, "delivery.send").await, ["pending"]);
    kill_in_check(&bench).await;
    assert_eq!(jobs(&bench, "delivery.send").await, ["running"]);
    taken(&bench, "6 minutes").await;
    for _ in 0..3 {
        sweep(&bench).await;
    }
    for id in [first, second] {
        assert_eq!(bench.status(id).await, "sent");
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_group_whose_worker_was_killed_goes_on_and_repeats_nobody() {
    let bench = bench().await;
    for (person, to) in [(ANN, "ann@example.com"), (BO, "bo@example.com")] {
        agreed(&bench, Some(person), to, NEWS, None).await;
    }
    let both = [ANN, BO].map(|person| Recipient::person(person, None));
    groups::queue(&bench, &both).await;
    kill_in_check(&bench).await;
    assert_eq!(jobs(&bench, "delivery.group").await, ["running"]);
    taken(&bench, "4 minutes").await;
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 0);
    taken(&bench, "6 minutes").await;
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 2);
    assert_eq!(
        bench.count("delivery.message WHERE status = 'sent'").await,
        2
    );
    let running = "platform.job WHERE status IN ('claimed', 'running')";
    assert_eq!(bench.count(running).await, 0, "the lost job is closed");
    bench.done().await;
}

/// Nothing but a sweep recovers our jobs, so the scheduler must go on starting them.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_killed_sweep_does_not_stop_the_next() {
    let bench = bench().await;
    let jobs_table = JobRepository::new(bench.pool().clone());
    let scheduler = Scheduler::new(
        jobs_table,
        ScheduledTaskRepository::new(bench.pool().clone()),
    );
    let task = Delivery::sweep_task();
    scheduler.register_tasks(&[task]).await.unwrap();
    scheduler.tick().await.unwrap();
    // It waits for the messages, and is killed there.
    let mut other = bench.pool().begin().await.unwrap();
    sqlx::query("LOCK TABLE delivery.message IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *other)
        .await
        .unwrap();
    kill_when(
        &bench,
        "SELECT EXISTS (SELECT FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock')",
    )
    .await;
    other.rollback().await.unwrap();
    assert_eq!(jobs(&bench, "delivery.sweep").await, ["running"]);

    // The same crash lost a receipt's job.
    let id = queue(&bench, "a").await;
    bench
        .run("DELETE FROM platform.job WHERE job_type = 'delivery.send'")
        .await;
    bench.later().await;
    taken(&bench, "6 minutes").await;
    bench
        .run(
            "UPDATE platform.scheduled_task
             SET last_scheduled_at = now() - interval '6 minutes'",
        )
        .await;
    scheduler.tick().await.unwrap();
    bench.work().await;
    assert_eq!(
        jobs(&bench, "delivery.sweep").await,
        ["failed", "succeeded"]
    );
    assert_eq!(bench.status(id).await, "sent");
    bench.done().await;
}

/// It was not dead, only slow. Another worker has done its job by the time it goes on.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_worker_that_comes_back_sends_nothing_twice() {
    let bench = bench().await;
    let id = queue(&bench, "a").await;
    *bench.acme.slow.lock().unwrap() = Duration::from_millis(1500);
    let slow = tokio::spawn({
        let runner = runner(&bench);
        async move { runner.run_once().await }
    });
    while jobs(&bench, "delivery.send").await != ["running"] {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    taken(&bench, "6 minutes").await;
    bench.later().await;
    // Two sweeps at once, as after a long one.
    let (one, two) = tokio::join!(bench.delivery.sweep(), bench.delivery.sweep());
    one.and(two).unwrap();
    bench.work().await;
    slow.await.unwrap().unwrap();
    bench.work().await;
    assert_eq!(bench.status(id).await, "sent");
    assert_eq!(bench.provider.sent(), 1);
    bench.done().await;
}
