//! Workers that race, stop or fail while they read a subscription.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::club::{expected, flags, Member, PRICE};
use super::objects::refund;
use super::shop::{staff, At, Shop, FAILS, WORKS};
use crate::{PaymentError, SubscriptionStatus};

/// A refund of a month.
fn refund_of(member: &Member, month: i64) -> Value {
    let id = format!("re_{}", member.name);
    refund(&id, &member.intent_id(month), PRICE, "succeeded")
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_paused_worker_cannot_write_old_news() {
    let shop = Shop::open_at(At::Switch).await;
    let ann = shop.join("ann").await;
    ann.pays(&shop, 1);
    // One worker is told that it is active, and stops there.
    for path in ["/v1/subscriptions/sub_ann", "/v1/refunds"] {
        let let_go = shop.stripe.hold(path);
        shop.send("customer.subscription.updated", ann.plan("active", 1))
            .await;
        let slow = shop.runner();
        let slow = tokio::spawn(async move { slow.run_once().await.unwrap() });
        shop.stripe.until_held().await;

        // Meanwhile it is refunded and cancelled.
        shop.happen("refund.created", refund_of(&ann, 1)).await;
        shop.happen("customer.subscription.deleted", ann.plan("canceled", 1))
            .await;
        shop.run_jobs().await;
        let_go.notify_one();
        slow.await.unwrap();
        shop.run_later().await;
        let view = shop.member(&ann).await;
        assert_eq!(view.status, SubscriptionStatus::Canceled);
        assert!(!view.is_paid_up() && !shop.plan("ann").await.0);
        shop.assert_settled().await;
        if path == "/v1/refunds" {
            assert_eq!(flags(&view), [""; 0]);
        }
    }
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_worker_that_stops_anywhere_loses_nothing() {
    let shop = Shop::open_at(At::Switch).await;
    let ann = shop.join("ann").await;
    shop.hook.takes_ms.store(3, Ordering::Relaxed);
    for round in 1..40_i64 {
        // Paid one month, and not the next.
        let is_paid = round % 2 == 0;
        ann.pays(&shop, round);
        let (kind, bill) = if is_paid {
            ("invoice.paid", ann.bill("paid", round))
        } else {
            shop.stripe.put(ann.money("requires_payment_method", round));
            shop.stripe.put(ann.applied("open", round));
            ("invoice.payment_failed", ann.bill("open", round))
        };
        shop.happen(kind, bill).await;
        let runner = shop.runner();
        let worker = tokio::spawn(async move { runner.run_once().await });
        tokio::time::sleep(Duration::from_millis(round.unsigned_abs())).await;
        worker.abort();
        drop(worker.await);
        // The queue is lost too. A sweep finds what is left.
        shop.sql("DELETE FROM platform.job").await;
        shop.sql(
            "UPDATE payment.provider_event SET next_attempt_at = now()
                  WHERE next_attempt_at IS NOT NULL",
        )
        .await;
        shop.sweep().await;
        assert_eq!(
            shop.plan("ann").await.0,
            is_paid,
            "stopped after {round} ms"
        );
    }
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hook_that_always_fails_does_not_hide_a_cancellation() {
    let shop = Shop::open_at(At::Switch).await;
    let ann = shop.join("ann").await;
    shop.hook.does.store(FAILS, Ordering::Relaxed);
    shop.happen("customer.subscription.deleted", ann.plan("canceled", 0))
        .await;
    shop.run_later().await;
    // Neither side has it yet.
    assert_eq!(shop.member(&ann).await.status, SubscriptionStatus::Active);
    shop.sql("UPDATE payment.provider_event SET received_at = now() - interval '25 hours'")
        .await;
    for _ in 0..13 {
        shop.run_later().await;
        shop.sweep().await;
    }
    let view = shop.member(&ann).await;
    assert_eq!(view.status, SubscriptionStatus::Canceled);
    assert_eq!(flags(&view), ["not_told"]);
    let mut alerts = shop.alerts.take();
    alerts.sort_unstable();
    assert_eq!(alerts, ["payments.event_stuck", "payments.not_told"]);
    assert!(shop.plan("ann").await.0);

    shop.hook.does.store(WORKS, Ordering::Relaxed);
    shop.payments
        .tell_subscription_again(view.id, staff(), "the hook is mended")
        .await
        .unwrap();
    assert!(flags(&shop.member(&ann).await).is_empty());
    assert!(!shop.plan("ann").await.0);
    shop.assert_settled().await;
    shop.close().await;
}

/// Workers, staff, product flows and new members want the same rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn nothing_locks_anything_else_out() {
    let shop = Arc::new(Shop::open_at(At::Switch).await);
    let mut members = Vec::new();
    for name in ["ann", "bob", "cat"] {
        members.push(shop.join(name).await);
    }
    let is_over = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for _ in 0..4 {
        let (shop, is_over) = (shop.clone(), is_over.clone());
        workers.push(tokio::spawn(async move {
            let runner = shop.runner();
            while !is_over.load(Ordering::Relaxed) {
                if !runner.run_once().await.unwrap() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        }));
    }
    let mut flows = Vec::new();
    for member in members.clone() {
        let shop = shop.clone();
        flows.push(tokio::spawn(async move {
            for month in 1..12 {
                member.pays(&shop, month);
                for (kind, object) in [
                    (
                        "customer.subscription.updated",
                        member.plan("active", month),
                    ),
                    ("invoice.paid", member.bill("paid", month)),
                    ("refund.created", refund_of(&member, month)),
                ] {
                    assert_eq!(shop.happen(kind, object).await, 200);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }));
    }
    // The product looks at all of them and their payments, in either order.
    for turn in 0..2 {
        let (shop, mut members) = (shop.clone(), members.clone());
        members.rotate_left(turn);
        flows.push(tokio::spawn(async move {
            for _ in 0..30 {
                let ids: Vec<_> = members.iter().map(|member| member.id.unwrap()).collect();
                let mut tx = shop.pool().begin().await.unwrap();
                let views = shop.payments.lock_subscriptions(&mut tx, &ids).await;
                let views = match views {
                    Ok(views) => views,
                    Err(PaymentError::Busy) => continue,
                    Err(error) => panic!("{error}"),
                };
                drop(tx);
                let paid = views.iter().filter_map(|view| view.latest_payment.as_ref());
                let paid: Vec<_> = paid.map(|payment| payment.id).collect();
                let mut tx = shop.pool().begin().await.unwrap();
                let locked = shop.payments.lock_payments(&mut tx, &paid).await;
                assert!(matches!(locked, Ok(_) | Err(PaymentError::Busy)));
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
        }));
    }
    for member in members.clone() {
        let shop = shop.clone();
        flows.push(tokio::spawn(async move {
            for _ in 0..10 {
                let id = member.id.unwrap();
                let read = shop
                    .payments
                    .refresh_subscription(id, staff(), "a look")
                    .await;
                assert!(matches!(read, Ok(_) | Err(PaymentError::Busy)));
                let another = shop.sign_up(expected(&member.name, None)).await;
                assert!(matches!(
                    another,
                    Err(PaymentError::AlreadySubscribed | PaymentError::Busy)
                ));
            }
        }));
    }
    let finish = |task| async { tokio::time::timeout(Duration::from_secs(60), task).await };
    for flow in flows {
        finish(flow).await.unwrap().unwrap();
    }
    is_over.store(true, Ordering::Relaxed);
    for worker in workers {
        finish(worker).await.unwrap().unwrap();
    }
    shop.run_later().await;
    shop.sweep().await;
    shop.assert_settled().await;
    for member in &members {
        let view = shop.member(member).await;
        assert!(!view.is_paid_up() && !shop.plan(&member.name).await.0);
        assert_eq!(
            view.items[0].period_start.timestamp(),
            super::club::starts(11)
        );
    }
    assert_eq!(shop.all().await.len(), 36);
    // Postgres counts a deadlock a moment late.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let deadlocks: i64 = sqlx::query_scalar(
        "SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert_eq!(deadlocks, 0);
}
