//! Moving subscriptions over, and back, with events waiting at every stage, and
//! workers that race, stop or fail.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::club::{expected, flags, plan, Member, PRICE};
use super::main_account;
use super::moving::{most_handled, moving};
use super::objects::{refund, with};
use super::shop::{staff, At, Shop, FAILS, WORKS};
use crate::{EventFilter, ImportedSubscription, PaymentError, SubscriptionStatus};

async fn import(shop: &Shop, name: &str, status: SubscriptionStatus) {
    let row = ImportedSubscription {
        account: main_account(),
        provider_id: format!("sub_{name}"),
        record: Some(plan(name)),
        person: None,
        status,
        created_at: chrono::Utc::now(),
    };
    let mut tx = shop.pool().begin().await.unwrap();
    shop.payments
        .import_subscription(&mut tx, row)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// A refund of a month. The old code of this shop notes it, and no more.
fn refund_of(member: &Member, month: i64) -> Value {
    let id = format!("re_{}", member.name);
    let back = refund(&id, &member.intent_id(month), PRICE, "succeeded");
    with(back, json!({ "test_order": "none" }))
}

async fn handled(shop: &Shop) -> i64 {
    super::count(shop.pool(), "product.fulfilled").await
}

async fn wait_ten_minutes(shop: &Shop) {
    shop.sql(
        "UPDATE payment.provider_event SET received_at = received_at - interval '11 minutes',
             updated_at = updated_at - interval '11 minutes'",
    )
    .await;
}

async fn plans(shop: &Shop, expected: [(&str, (bool, i32)); 4]) {
    for (name, now) in expected {
        assert_eq!(shop.plan(name).await, now, "{name}");
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn there_and_back_twice_with_events_waiting() {
    let mut shop = Shop::open_at(At::Step2).await;
    let [ann, bob, cat, dan] = ["ann", "bob", "cat", "dan"].map(Member::stranger);
    ann.joined(&shop).await;
    bob.joined(&shop).await;
    dan.joined(&shop).await;
    shop.happen("customer.subscription.deleted", bob.plan("canceled", 0))
        .await;
    let order = shop.checkout("o1", "cs_1").await;
    shop.pay(order, "cs_1", "pi_1").await;
    shop.run_jobs().await;
    let now = |cat, dan| {
        [
            ("ann", (true, 1)),
            ("bob", (false, 1)),
            ("cat", cat),
            ("dan", dan),
        ]
    };
    plans(&shop, now((false, 0), (true, 1))).await;
    assert_eq!(moving(&shop).await, (0, 0));

    // Step 3's Ready reads what old code finished, and tells nobody.
    shop.restart(At::Switch).await;
    for (name, status) in [
        ("ann", SubscriptionStatus::Active),
        ("bob", SubscriptionStatus::Canceled),
        ("dan", SubscriptionStatus::Active),
    ] {
        import(&shop, name, status).await;
    }
    shop.run_jobs().await;
    assert_eq!(moving(&shop).await, (0, 0));
    let subs = shop.subs().await;
    assert_eq!(subs.len(), 3);
    for view in &subs {
        let is_bob = view.provider_id.as_deref() == Some("sub_bob");
        assert_eq!(view.status == SubscriptionStatus::Canceled, is_bob);
        assert!(view.is_paid_up() && view.flags.is_empty(), "{view:?}");
    }
    // Old code still decides, once, and each is recorded beside it.
    let before = handled(&shop).await;
    cat.joined(&shop).await;
    shop.happen("refund.created", refund_of(&dan, 0)).await;
    shop.run_jobs().await;
    assert_eq!(handled(&shop).await, before + 4);
    plans(&shop, now((true, 1), (true, 1))).await;
    import(&shop, "cat", SubscriptionStatus::Active).await;
    // Old code sold it with no ID of ours, so staff heard of it before that.
    assert_eq!(shop.alerts.take(), ["payments.unmatched"; 2]);
    // What step 2 moved stays moved: this refund is the hook's alone.
    shop.happen("refund.created", refund("re_1", "pi_1", 5000, "succeeded"))
        .await;
    shop.run_jobs().await;
    assert_eq!(handled(&shop).await, before + 4);
    assert_eq!(shop.order("o1").await, (false, 1));
    let told = shop.told().await;
    assert!(told
        .iter()
        .all(|(_, facts)| facts["subscription"].is_null()));
    assert!(shop.plan_told().await.is_empty());
    assert_eq!(moving(&shop).await, (0, 0));

    // Switch tells the product of each, once. The refund old code knew nothing
    // to do with counts now.
    shop.restart(At::All).await;
    shop.run_jobs().await;
    let told = shop.plan_told().await;
    assert_eq!(told.len(), 4);
    assert!(told.iter().all(|(why, _)| why == "Takeover"));
    plans(&shop, now((true, 1), (false, 1))).await;
    let before = handled(&shop).await;

    // A failed renewal, and nobody asks old code.
    shop.stripe.put(ann.bill("open", 1));
    shop.happen("customer.subscription.updated", ann.plan("past_due", 1))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.plan("ann").await, (false, 1));

    // Back, while one waits for a job that is lost and one that the hook could
    // not apply is stuck. Old code gets both.
    shop.hook.does.store(FAILS, Ordering::Relaxed);
    shop.happen("customer.subscription.deleted", cat.plan("canceled", 0))
        .await;
    shop.sql(
        "UPDATE payment.provider_event SET received_at = now() - interval '25 hours',
             attempts = 11 WHERE status = 'received'",
    )
    .await;
    shop.run_jobs().await;
    let view = shop.subs().await.remove(0);
    assert_eq!(view.status, SubscriptionStatus::Canceled);
    assert_eq!(flags(&view), ["not_told"]);
    let mut alerts = shop.alerts.take();
    alerts.sort_unstable();
    assert_eq!(alerts, ["payments.event_stuck", "payments.not_told"]);
    assert_eq!(shop.plan("cat").await, (true, 1));
    ann.pays(&shop, 1);
    shop.happen("customer.subscription.updated", ann.plan("active", 1))
        .await;
    shop.sql("DELETE FROM platform.job").await;
    assert_eq!(handled(&shop).await, before);
    shop.restart(At::Switch).await;
    wait_ten_minutes(&shop).await;
    shop.run_jobs().await;
    shop.sweep().await;
    assert_eq!(moving(&shop).await, (0, 0));
    assert_eq!(handled(&shop).await, before + 2);
    assert_eq!(shop.plan("ann").await, (true, 2));
    assert_eq!(shop.plan("cat").await, (false, 1));
    assert!(shop.subs().await.iter().all(|view| view.flags.is_empty()));

    // Forward again. What old code did in between counts.
    shop.hook.does.store(WORKS, Ordering::Relaxed);
    shop.happen("customer.subscription.deleted", ann.plan("canceled", 1))
        .await;
    shop.run_jobs().await;
    shop.restart(At::All).await;
    shop.run_jobs().await;
    shop.sweep().await;
    let over = [
        ("ann", (false, 2)),
        ("bob", (false, 1)),
        ("cat", (false, 1)),
        ("dan", (false, 1)),
    ];
    plans(&shop, over).await;

    // All the way back to the build before, which finishes a renewal alone.
    shop.restart(At::Switch).await;
    shop.sweep().await;
    assert_eq!(moving(&shop).await, (0, 0));
    shop.restart(At::Step2).await;
    let eve = Member::stranger("eve");
    eve.joined(&shop).await;
    shop.happen("customer.subscription.updated", eve.plan("unpaid", 0))
        .await;
    assert_eq!(shop.plan("eve").await, (false, 1));
    shop.restart(At::Switch).await;
    import(&shop, "eve", SubscriptionStatus::Active).await;
    shop.restart(At::All).await;
    // Nobody hears that eve is a member before the last event is read.
    assert!(moving(&shop).await.0 > 0);
    shop.run_jobs().await;
    shop.sweep().await;
    assert_eq!(moving(&shop).await, (0, 0));
    assert_eq!(shop.plan("eve").await, (false, 1));
    plans(&shop, over).await;
    assert_eq!(most_handled(&shop).await, 1);
    let both: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payment.provider_event WHERE status <> 'applied'
             OR settled_at IS NULL",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert_eq!(both, 0);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_unread_subscription_event_keeps_only_its_own_hook_off() {
    let mut shop = Shop::open_at(At::Step2).await;
    let ann = Member::stranger("ann");
    ann.joined(&shop).await;
    // Old code took an invoice of one that Stripe no longer shows us.
    let gone = Member::stranger("gone");
    shop.happen("invoice.voided", gone.bill("void", 0)).await;
    shop.run_jobs().await;
    shop.restart(At::Switch).await;
    import(&shop, "ann", SubscriptionStatus::Active).await;
    shop.sql("UPDATE payment.provider_event SET received_at = now() - interval '25 hours'")
        .await;
    for _ in 0..13 {
        shop.run_later().await;
    }
    assert_eq!(shop.alerts.take(), ["payments.event_stuck"]);
    assert_eq!(moving(&shop).await, (1, 0));

    shop.restart(At::All).await;
    shop.run_jobs().await;
    let order = shop.checkout("o1", "cs_1").await;
    shop.pay(order, "cs_1", "pi_1").await;
    assert_eq!(shop.order("o1").await, (true, 1));
    // News of a subscription waits, and so does the hook.
    shop.happen("customer.subscription.updated", ann.plan("past_due", 0))
        .await;
    shop.run_jobs().await;
    shop.sweep().await;
    assert!(shop.plan_told().await.is_empty());
    let again = shop.payments;
    shop.payments = again.clone();
    let id = shop.subs().await[0].id;
    let told = again.tell_subscription_again(id, staff(), "a try").await;
    assert_eq!(told.unwrap_err().code(), "payments.hook_off");

    let unread = EventFilter {
        unread: true,
        ..EventFilter::default()
    };
    let page = shop.payments.list_events(&unread, 10, 0).await.unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.events[0].kind, "invoice.voided");
    let account = main_account();
    let ids = [page.events[0].id];
    shop.payments
        .accept_unread(&account, &ids, staff(), "it was void")
        .await
        .unwrap();
    shop.sweep().await;
    assert_eq!(moving(&shop).await, (0, 0));
    assert_eq!(shop.plan_told().await.len(), 1);
    assert_eq!(shop.plan("ann").await, (false, 1));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn old_code_that_fails_in_ready_is_tried_again() {
    let shop = Shop::open_at(At::Switch).await;
    let ann = Member::stranger("ann");
    ann.joined(&shop).await;
    shop.old.fails.store(FAILS, Ordering::Relaxed);
    for (kind, object) in [
        ("customer.subscription.deleted", ann.plan("canceled", 0)),
        ("refund.created", refund_of(&ann, 0)),
    ] {
        shop.happen(kind, object).await;
    }
    shop.run_later().await;
    // Our rows know, whatever old code does.
    assert_eq!(moving(&shop).await.1, 2);
    let view = shop.subs().await.remove(0);
    assert_eq!(view.status, SubscriptionStatus::Canceled);
    assert!(!view.is_paid_up() && shop.plan("ann").await.0);
    shop.old.fails.store(WORKS, Ordering::Relaxed);
    shop.run_later().await;
    assert_eq!(moving(&shop).await, (0, 0));
    assert!(!shop.plan("ann").await.0);
    assert_eq!(most_handled(&shop).await, 1);
    shop.assert_settled().await;
    shop.close().await;
}

/// While old code decides, it hears of a payment even if we cannot read the
/// subscription.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn old_code_hears_of_what_we_cannot_read() {
    let shop = Shop::open_at(At::Switch).await;
    let ann = Member::stranger("ann");
    ann.pays(&shop, 0);
    let odd = with(
        ann.plan("active", 0),
        json!({ "items": { "has_more": false,
        "data": [{ "id": "si_1", "price": { "id": "price_1" } }] } }),
    );
    shop.stripe.put(odd.clone());
    shop.happen("invoice.paid", ann.bill("paid", 0)).await;
    shop.happen("customer.subscription.updated", odd).await;
    shop.run_jobs().await;
    assert_eq!(handled(&shop).await, 2);
    assert_eq!(moving(&shop).await, (2, 0));
    // Its own hook stays on for what is not a subscription's.
    let order = shop.checkout("o1", "cs_1").await;
    shop.pay(order, "cs_1", "pi_1").await;
    assert_eq!(shop.order("o1").await, (true, 1));

    // Old code fails too, until every try is used up. A sweep gives it both.
    shop.old.fails.store(FAILS, Ordering::Relaxed);
    let refund = refund_of(&ann, 0);
    shop.happen("refund.created", refund).await;
    shop.sql("UPDATE payment.provider_event SET received_at = now() - interval '25 hours'")
        .await;
    for _ in 0..13 {
        shop.run_later().await;
    }
    assert_eq!(moving(&shop).await, (2, 1));
    assert_eq!(shop.alerts.take(), ["payments.event_stuck"; 3]);
    shop.old.fails.store(WORKS, Ordering::Relaxed);
    shop.sweep().await;
    assert_eq!(moving(&shop).await, (3, 0));

    // We can read it now.
    shop.stripe.put(ann.plan("active", 0));
    let mut shop = shop;
    shop.restart(At::Switch).await;
    shop.run_jobs().await;
    assert_eq!(moving(&shop).await, (0, 0));
    assert_eq!(handled(&shop).await, 3);
    assert_eq!(most_handled(&shop).await, 1);
    assert!(!shop.subs().await[0].is_paid_up());
    shop.close().await;
}

/// The build before this one. We had given up on reading it, and then could.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stuck_event_that_old_code_fails_on_is_tried_again() {
    let mut shop = Shop::open_at(At::Step2).await;
    let ann = Member::stranger("ann");
    ann.pays(&shop, 0);
    shop.happen("invoice.paid", ann.bill("paid", 0)).await;
    shop.sql(
        "UPDATE payment.provider_event SET status = 'stuck', reason = 'stripe_unreadable',
             next_attempt_at = NULL",
    )
    .await;
    shop.old.fails.store(FAILS, Ordering::Relaxed);
    shop.restart(At::Step2).await;
    shop.run_jobs().await;
    assert_eq!((handled(&shop).await, moving(&shop).await.1), (0, 1));
    shop.old.fails.store(WORKS, Ordering::Relaxed);
    shop.run_later().await;
    assert_eq!((handled(&shop).await, moving(&shop).await.1), (1, 0));
    shop.close().await;
}

/// Old code gave up on an event that our rows include. Once we decide, it is
/// done, so going back does not give old code old news.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_old_code_gave_up_on_is_finished_by_the_switch() {
    let mut shop = Shop::open_at(At::Switch).await;
    let ann = Member::stranger("ann");
    ann.joined(&shop).await;
    import(&shop, "ann", SubscriptionStatus::Active).await;
    shop.old.fails.store(FAILS, Ordering::Relaxed);
    shop.happen("customer.subscription.updated", ann.plan("active", 0))
        .await;
    shop.sql(
        "UPDATE payment.provider_event SET received_at = now() - interval '25 hours'
             WHERE status = 'received'",
    )
    .await;
    for _ in 0..13 {
        shop.run_later().await;
    }
    assert_eq!(moving(&shop).await, (0, 1));
    // The same, and we had yet to read it. The gate is shut when we do.
    shop.happen("customer.subscription.updated", ann.plan("active", 0))
        .await;
    shop.sql(
        "UPDATE payment.provider_event SET status = 'stuck', reason = 'old_code:unread'
             WHERE status = 'received'",
    )
    .await;
    let gone = Member::stranger("gone");
    shop.happen("invoice.voided", gone.bill("void", 0)).await;
    shop.sql("UPDATE payment.provider_event SET status = 'applied' WHERE status = 'received'")
        .await;
    shop.old.fails.store(WORKS, Ordering::Relaxed);
    let before = handled(&shop).await;
    shop.restart(At::All).await;
    shop.run_jobs().await;
    assert_eq!(moving(&shop).await, (1, 2));
    let unread: Vec<crate::EventId> =
        sqlx::query_scalar("SELECT id FROM payment.provider_event WHERE settled_at IS NULL")
            .fetch_all(shop.pool())
            .await
            .unwrap();
    shop.payments
        .accept_unread(&main_account(), &unread, staff(), "it was void")
        .await
        .unwrap();
    shop.sweep().await;
    assert_eq!(moving(&shop).await, (0, 0));
    shop.happen("customer.subscription.deleted", ann.plan("canceled", 0))
        .await;
    shop.run_jobs().await;
    shop.restart(At::Switch).await;
    wait_ten_minutes(&shop).await;
    shop.run_jobs().await;
    shop.sweep().await;
    assert_eq!(handled(&shop).await, before);
    assert!(!shop.plan("ann").await.0);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_paused_worker_cannot_write_old_news() {
    let shop = Shop::open_at(At::All).await;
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
    let shop = Shop::open_at(At::All).await;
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
    let shop = Shop::open_at(At::All).await;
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
    let shop = Arc::new(Shop::open_at(At::All).await);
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
