//! A worker is killed in the middle of each kind of job. Its row stays
//! `running`, and only our own sweep gives it back.

use std::sync::Arc;
use std::time::{Duration, Instant};

use underlay_jobs::postgres::{JobRepository, ScheduledTaskRepository, Scheduler};

use super::objects::{intent, refund, session};
use super::review::{pause, PAUSE};
use super::shop::{paid_session, Shop};
use crate::{sweep_task, ObjectKind};

/// What each job of one kind says of itself, oldest first.
async fn jobs(shop: &Shop, kind: &str) -> Vec<(String, i32)> {
    sqlx::query_as("SELECT status, attempts FROM platform.job WHERE job_type = $1 ORDER BY id")
        .bind(kind)
        .fetch_all(shop.pool())
        .await
        .unwrap()
}

fn is(status: &str, attempts: i32) -> (String, i32) {
    (status.to_owned(), attempts)
}

/// Have a worker take the next job, and kill it while it waits for Stripe.
async fn kill_at(shop: &Shop, path: &str) {
    let _never = shop.stripe.hold(path);
    let runner = shop.runner();
    let worker = tokio::spawn(async move { runner.run_once().await });
    shop.stripe.until_held().await;
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
}

/// Every job that is running was taken this long ago.
async fn taken(shop: &Shop, ago: &str) {
    sqlx::query(
        "UPDATE platform.job SET claimed_at = now() - $1::interval,
             started_at = now() - $1::interval, heartbeat_at = now() - $1::interval
         WHERE status = 'running'",
    )
    .bind(ago)
    .execute(shop.pool())
    .await
    .unwrap();
}

async fn events_are_due(shop: &Shop) {
    shop.sql(
        "UPDATE payment.provider_event SET next_attempt_at = now()
         WHERE next_attempt_at IS NOT NULL",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_event_whose_worker_was_killed_is_read_by_another() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    let paid = paid_session("cs_1", &id, "pi_1");
    shop.happen("checkout.session.completed", paid).await;
    kill_at(&shop, "/v1/").await;
    events_are_due(&shop).await;
    // For all we know, a slow worker still has it.
    for ago in ["0 minutes", "9 minutes"] {
        taken(&shop, ago).await;
        shop.sweep().await;
        assert_eq!(jobs(&shop, "payments.event").await, [is("running", 1)]);
        assert_eq!(shop.order("o1").await, (false, 0));
    }
    taken(&shop, "11 minutes").await;
    shop.sweep().await;
    assert_eq!(jobs(&shop, "payments.event").await, [is("succeeded", 2)]);
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.assert_settled().await;
}

/// It was paid before we linked it and no event came, so the job is all that
/// knows it must be read.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_read_whose_worker_was_killed_is_done_by_another() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    shop.stripe.put(session("cs_1", Some(&id.to_string())));
    shop.attach(id, ObjectKind::CheckoutSession, "cs_1")
        .await
        .unwrap();
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.stripe.put(paid_session("cs_1", &id, "pi_1"));
    kill_at(&shop, "/v1/").await;
    shop.sweep().await;
    assert_eq!(jobs(&shop, "payments.payment").await, [is("running", 1)]);
    taken(&shop, "11 minutes").await;
    shop.sweep().await;
    assert_eq!(jobs(&shop, "payments.payment").await, [is("succeeded", 2)]);
    assert_eq!(shop.order("o1").await, (true, 1));
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn catch_up_goes_on_after_its_worker_was_killed() {
    // With tries left it goes on from where it was. With none, a new run starts.
    for (attempts, expected) in [
        (1, vec![is("succeeded", 2)]),
        (5, vec![is("failed", 5), is("succeeded", 1)]),
    ] {
        let shop = Shop::open_long().await;
        let id = shop.checkout("o1", "cs_1").await;
        shop.sql("DELETE FROM platform.job").await;
        shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '3 hours'")
            .await;
        let marker = shop.marker().await;
        shop.miss_payment(id, "1", 5400);
        shop.payments.sweep().await.unwrap();
        kill_at(&shop, "/v1/events").await;
        sqlx::query("UPDATE platform.job SET attempts = $1")
            .bind(attempts)
            .execute(shop.pool())
            .await
            .unwrap();
        shop.sweep().await;
        assert!(shop.is_held().await && shop.marker().await == marker);

        taken(&shop, "11 minutes").await;
        shop.sweep().await;
        let mut done = jobs(&shop, "payments.catch_up").await;
        // What it found may need another run before the hold lifts.
        done.truncate(expected.len());
        assert_eq!(done, expected);
        assert!(!shop.is_held().await && shop.marker().await > marker);
        assert_eq!(shop.order("o1").await, (true, 1));
        shop.close().await;
    }
}

/// Nothing but a sweep recovers our jobs, so the product's scheduler must go on
/// starting them.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_killed_sweep_does_not_stop_the_next() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.sql("DELETE FROM platform.job").await;
    let scheduler = Scheduler::new(
        JobRepository::new(shop.pool().clone()),
        ScheduledTaskRepository::new(shop.pool().clone()),
    );
    scheduler.register_tasks(&[sweep_task()]).await.unwrap();
    scheduler.tick().await.unwrap();

    // The sweep waits for the account's row, and is killed there.
    let mut other = shop.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM payment.account FOR UPDATE")
        .execute(&mut *other)
        .await
        .unwrap();
    let runner = shop.runner();
    let worker = tokio::spawn(async move { runner.run_once().await });
    let give_up = Instant::now() + PAUSE * 20;
    let waits = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
        WHERE datname = current_database() AND wait_event_type = 'Lock')";
    while !sqlx::query_scalar::<_, bool>(waits)
        .fetch_one(shop.pool())
        .await
        .unwrap()
    {
        assert!(Instant::now() < give_up, "the sweep never waited");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    other.rollback().await.unwrap();
    assert_eq!(jobs(&shop, "payments.sweep").await, [is("running", 1)]);

    // The same crash took an event's worker.
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    let paid = paid_session("cs_1", &id, "pi_1");
    shop.happen("checkout.session.completed", paid).await;
    kill_at(&shop, "/v1/").await;
    events_are_due(&shop).await;
    taken(&shop, "11 minutes").await;

    shop.sql(
        "UPDATE platform.scheduled_task SET last_scheduled_at = now() - interval '11 minutes'",
    )
    .await;
    scheduler.tick().await.unwrap();
    shop.run_jobs().await;
    let sweeps = jobs(&shop, "payments.sweep").await;
    assert_eq!(sweeps, [is("failed", 1), is("succeeded", 1)]);
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.assert_settled().await;
}

/// It was not dead, only paused for longer than a job may take. Another worker
/// has done its job by the time it comes back with what it read before.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_worker_that_comes_back_changes_nothing() {
    let shop = Arc::new(Shop::open().await);
    let id = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    let paid = paid_session("cs_1", &id, "pi_1");
    shop.happen("checkout.session.completed", paid).await;
    let (let_go, slow) = pause(&shop, "/v1/checkout/sessions/cs_1").await;
    taken(&shop, "11 minutes").await;
    events_are_due(&shop).await;
    shop.sweep().await;
    assert_eq!(shop.order("o1").await, (true, 1));
    // The money goes back before the old worker returns.
    shop.happen("refund.created", refund("re_1", "pi_1", 5000, "succeeded"))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.order("o1").await, (false, 1));
    let told = shop.told().await.len();
    let_go.notify_one();
    slow.await.unwrap();
    assert_eq!(shop.order("o1").await, (false, 1));
    assert_eq!(shop.told().await.len(), told);
    let all = jobs(&shop, "payments.event").await;
    assert_eq!(all, [is("succeeded", 2), is("succeeded", 1)]);
    shop.assert_settled().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn sweeps_that_overlap_start_one_run() {
    let shop = Shop::open_long().await;
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '90 minutes'")
        .await;
    // Both look before either can add its run.
    let mut other = shop.pool().begin().await.unwrap();
    sqlx::query("LOCK TABLE platform.job IN SHARE MODE")
        .execute(&mut *other)
        .await
        .unwrap();
    let sweeps = (0..2).map(|_| {
        let payments = shop.payments.clone();
        tokio::spawn(async move { payments.sweep().await })
    });
    let sweeps: Vec<_> = sweeps.collect();
    tokio::time::sleep(PAUSE).await;
    other.rollback().await.unwrap();
    for sweep in sweeps {
        sweep.await.unwrap().unwrap();
    }
    assert_eq!(jobs(&shop, "payments.catch_up").await, [is("pending", 0)]);
}
