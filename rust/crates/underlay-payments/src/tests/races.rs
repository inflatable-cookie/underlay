//! Several workers at once, ones that stop half-way, and a hook that fails.

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;

use super::objects::{applied, intent, invoice, refund, session, with};
use super::shop::{expected, flags, kept, paid_session, Shop, FAILS, FLAGS, PANICS, WORKS};
use crate::{ErasureId, ObjectKind, PaymentError, PaymentStatus};

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_paused_worker_cannot_write_old_news() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;

    // One worker is told there are no refunds, and stops there.
    let let_go = shop.stripe.hold("/v1/refunds");
    shop.send("charge.updated", json!({ "id": "ch_x" })).await;
    shop.stripe
        .put(json!({ "id": "ch_x", "object": "charge", "livemode": false,
        "status": "succeeded", "captured": true, "amount_captured": 5000, "currency": "gbp",
        "created": 1, "payment_intent": "pi_1", "metadata": {} }));
    let slow = shop.runner();
    let slow = tokio::spawn(async move { slow.run_once().await.unwrap() });
    shop.stripe.until_held().await;

    // Meanwhile a refund is made and applied.
    shop.happen("refund.created", refund("re_1", "pi_1", 5000, "succeeded"))
        .await;
    shop.run_jobs().await;
    assert_eq!(kept(&shop.view(id).await), 0);

    let_go.notify_one();
    slow.await.unwrap();
    let view = shop.view(id).await;
    assert_eq!((view.refunds.len(), kept(&view)), (1, 0));
    assert_eq!(shop.order("o1").await, (false, 1));
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_read_in_flight_can_settle_an_event_marked_stuck() {
    let shop = Shop::open().await;
    shop.stripe.put(intent("pi_late", "succeeded", 5000));
    let let_go = shop.stripe.hold("/v1/refunds");
    shop.send("payment_intent.succeeded", json!({ "id": "pi_late" }))
        .await;
    let runner = shop.runner();
    let worker = tokio::spawn(async move { runner.run_once().await.unwrap() });
    shop.stripe.until_held().await;

    // Another attempt ran out of retries while this read was in flight.
    shop.sql(
        "UPDATE payment.provider_event
         SET status = 'stuck', reason = 'unfinished', next_attempt_at = NULL",
    )
    .await;
    let_go.notify_one();
    assert!(worker.await.unwrap());
    shop.assert_settled().await;
    assert_eq!(kept(&shop.all().await[0]), 5000);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn many_workers_apply_each_change_once() {
    let shop = Shop::open().await;
    for round in 0..5 {
        let (order, cs, pi) = (
            format!("o{round}"),
            format!("cs_{round}"),
            format!("pi_{round}"),
        );
        let id = shop.checkout(&order, &cs).await;
        shop.stripe.put(intent(&pi, "succeeded", 5000));
        let paid = paid_session(&cs, &id, &pi);
        shop.happen("checkout.session.completed", paid.clone())
            .await;
        shop.send("payment_intent.succeeded", json!({ "id": pi }))
            .await;
        // Nobody has heard of these two, and both are about one payment.
        let other = format!("pi_other_{round}");
        shop.stripe.put(intent(&other, "succeeded", 700));
        for kind in ["payment_intent.succeeded", "payment_intent.created"] {
            shop.send(kind, json!({ "id": other })).await;
        }
        let runners: Vec<_> = (0..4)
            .map(|_| {
                let runner = shop.runner();
                tokio::spawn(async move { while runner.run_once().await.unwrap() {} })
            })
            .collect();
        for runner in runners {
            runner.await.unwrap();
        }
        shop.run_later().await;
        assert_eq!(shop.order(&order).await, (true, 1));
    }
    assert_eq!(shop.all().await.len(), 10);
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_worker_that_stops_anywhere_loses_nothing() {
    let shop = Shop::open().await;
    shop.hook.takes_ms.store(5, Ordering::Relaxed);
    for round in 0..40_u64 {
        let (order, cs, pi) = (
            format!("o{round}"),
            format!("cs_{round}"),
            format!("pi_{round}"),
        );
        let id = shop.checkout(&order, &cs).await;
        shop.stripe.put(intent(&pi, "succeeded", 5000));
        shop.happen("checkout.session.completed", paid_session(&cs, &id, &pi))
            .await;
        // The event never exists without its job.
        let jobs = "SELECT count(*) FROM platform.job WHERE status = 'pending'";
        let jobs: i64 = sqlx::query_scalar(jobs)
            .fetch_one(shop.pool())
            .await
            .unwrap();
        assert_eq!(jobs, 1);

        let runner = shop.runner();
        let worker = tokio::spawn(async move { runner.run_once().await });
        tokio::time::sleep(Duration::from_millis(round)).await;
        worker.abort();
        assert!(worker.await.is_err() || shop.order(&order).await == (true, 1));
        // The queue is lost too. A sweep finds what is left.
        shop.sql("DELETE FROM platform.job").await;
        shop.sql(
            "UPDATE payment.provider_event SET next_attempt_at = now()
                  WHERE next_attempt_at IS NOT NULL",
        )
        .await;
        shop.sweep().await;
        assert_eq!(
            shop.order(&order).await,
            (true, 1),
            "stopped after {round} ms"
        );
        assert_eq!(shop.view(id).await.status, PaymentStatus::Paid);
    }
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hook_that_fails_or_panics_undoes_both_sides() {
    let shop = Shop::open().await;
    for (does, order) in [(FAILS, "o1"), (PANICS, "o2")] {
        let id = shop.checkout(order, &format!("cs_{order}")).await;
        let told = shop.told().await.len();
        shop.hook.does.store(does, Ordering::Relaxed);
        shop.pay(id, &format!("cs_{order}"), &format!("pi_{order}"))
            .await;
        assert_eq!(shop.view(id).await.status, PaymentStatus::Open);
        assert_eq!(shop.order(order).await, (false, 0));
        assert_eq!(shop.told().await.len(), told);

        shop.hook.does.store(WORKS, Ordering::Relaxed);
        shop.run_later().await;
        shop.sweep().await;
        assert_eq!(shop.view(id).await.status, PaymentStatus::Paid);
        assert_eq!(shop.order(order).await, (true, 1));
    }
    shop.assert_settled().await;
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hook_that_always_fails_does_not_hide_a_refund() {
    for does in [FAILS, PANICS] {
        let shop = Shop::open().await;
        let id = shop.checkout("o1", "cs_1").await;
        shop.pay(id, "cs_1", "pi_1").await;
        shop.hook.does.store(does, Ordering::Relaxed);
        shop.happen("refund.created", refund("re_1", "pi_1", 5000, "succeeded"))
            .await;
        for _ in 0..11 {
            shop.run_later().await;
            shop.sweep().await;
        }
        assert!(shop.view(id).await.refunds.is_empty());
        shop.sql(
            "UPDATE payment.provider_event SET received_at = now() - interval '25 hours'
                  WHERE kind = 'refund.created'",
        )
        .await;
        for _ in 0..4 {
            shop.run_later().await;
            shop.sweep().await;
        }
        let view = shop.view(id).await;
        assert_eq!((view.refunds.len(), kept(&view)), (1, 0));
        assert_eq!(flags(&view), ["not_told"]);
        let events = shop.events().await;
        let event = events.iter().find(|event| event.kind == "refund.created");
        let event = event.unwrap();
        assert_eq!(event.status, "stuck");
        assert_eq!(event.reason.as_deref(), Some("hook_failed"));
        assert!(event.settled_at.is_some() && event.next_attempt_at.is_none());
        let mut alerts = shop.alerts.take();
        alerts.sort_unstable();
        assert_eq!(alerts, ["payments.event_stuck", "payments.not_told"]);
        assert_eq!(shop.order("o1").await, (true, 1));

        // The next good call puts everything right.
        shop.hook.does.store(WORKS, Ordering::Relaxed);
        shop.payments
            .tell_again(id, super::shop::staff(), "the hook is mended")
            .await
            .unwrap();
        assert!(shop.view(id).await.flags.is_empty());
        assert_eq!(shop.order("o1").await, (false, 1));
        shop.assert_settled().await;
        shop.close().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_flag_from_the_hook_stays_until_it_is_done() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.hook.does.store(FLAGS, Ordering::Relaxed);
    shop.pay(id, "cs_1", "pi_1").await;
    assert_eq!(flags(&shop.view(id).await), ["product:no_seats"]);
    shop.assert_settled().await;
    let told = shop.told().await.len();
    // It is not told again for the same facts.
    shop.send("payment_intent.succeeded", json!({ "id": "pi_1" }))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.told().await.len(), told);

    shop.hook.does.store(WORKS, Ordering::Relaxed);
    shop.payments
        .tell_again(id, super::shop::staff(), "seats were found")
        .await
        .unwrap();
    assert!(shop.view(id).await.flags.is_empty());
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn stripe_being_down_never_uses_up_a_try() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.happen(
        "checkout.session.completed",
        paid_session("cs_1", &id, "pi_1"),
    )
    .await;
    shop.sql("UPDATE payment.provider_event SET received_at = now() - interval '3 days'")
        .await;
    shop.stripe.set_down(true);
    for _ in 0..15 {
        shop.run_later().await;
    }
    let event = &shop.events().await[0];
    assert_eq!((event.status.as_str(), event.attempts), ("received", 0));
    assert_eq!(event.reason.as_deref(), Some("stripe_unclear"));
    shop.stripe.set_down(false);
    shop.run_later().await;
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.close().await;
}

/// Waiting would never end, and nobody would hear of it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_reply_that_waiting_may_not_fix_ends_as_stuck_and_tells_staff() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    let paid = invoice("in_1", "paid", Some(&id.to_string()));
    let odd = with(paid.clone(), json!({ "amount_paid_off_stripe": null }));
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.stripe.put(applied("in_1", "pi_1", "paid"));
    shop.happen("invoice.paid", odd).await;
    // Stripe says that our request for this one is wrong.
    shop.stripe.play(
        "/v1/invoices/in_2?expand[]=amount_paid_off_stripe",
        crate::testing::Play::Reply(400, "{}".into()),
    );
    shop.send("invoice.paid", json!({ "id": "in_2" })).await;
    shop.sql("UPDATE payment.provider_event SET received_at = now() - interval '25 hours'")
        .await;
    for _ in 0..13 {
        shop.run_later().await;
    }
    let events = shop.events().await;
    assert_eq!(events.len(), 2);
    for event in &events {
        assert_eq!((event.status.as_str(), event.attempts), ("stuck", 12));
        assert_eq!(event.reason.as_deref(), Some("stripe_unreadable"));
    }
    assert_eq!(shop.alerts.take(), ["payments.event_stuck"; 2]);
    assert_eq!(shop.order("o1").await, (false, 0));

    // Once it can be read, staff try again.
    shop.stripe.put(paid);
    let event = events
        .iter()
        .find(|event| event.object_id.as_deref() == Some("in_1"));
    shop.payments
        .replay(
            event.unwrap().id,
            super::shop::staff(),
            "Underlay was updated",
        )
        .await
        .unwrap();
    shop.run_jobs().await;
    assert!(shop.view(id).await.is_settled());
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_event_about_nothing_we_can_find_ends_as_stuck() {
    let shop = Shop::open().await;
    shop.send("payment_intent.succeeded", json!({ "id": "pi_nowhere" }))
        .await;
    // One in the other mode is the same.
    let live = with(
        intent("pi_live", "succeeded", 5000),
        json!({ "livemode": true }),
    );
    shop.happen("payment_intent.succeeded", live).await;
    shop.sql("UPDATE payment.provider_event SET received_at = now() - interval '25 hours'")
        .await;
    for _ in 0..13 {
        shop.run_later().await;
    }
    for event in shop.events().await {
        assert_eq!((event.status.as_str(), event.attempts), ("stuck", 12));
        assert_eq!(event.reason.as_deref(), Some("not_ours"));
    }
    assert!(shop.all().await.is_empty());
    assert_eq!(shop.alerts.take(), ["payments.event_stuck"; 2]);

    // Staff can try one again.
    shop.stripe.put(intent("pi_nowhere", "succeeded", 5000));
    let events = shop.events().await;
    let event = events
        .iter()
        .find(|event| event.object_id.as_deref() == Some("pi_nowhere"));
    let event = event.unwrap().id;
    let by = super::shop::staff();
    let blank = shop.payments.replay(event, by, " ").await;
    assert!(matches!(blank, Err(PaymentError::ReasonMissing)));
    shop.payments
        .replay(event, by, "it exists now")
        .await
        .unwrap();
    shop.run_jobs().await;
    assert_eq!(shop.all().await.len(), 1);
    shop.close().await;
}

/// Everything that locks the same rows, over and over. Only `Busy` may be
/// refused, and nothing may be left waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn product_flows_deletions_and_jobs_never_lock_each_other_out() {
    let shop = std::sync::Arc::new(Shop::open().await);
    let person = shop.new_person().await;
    let mut ids = Vec::new();
    for number in 0..4 {
        let mut new = expected(&format!("o{number}"), 5000);
        new.person = Some(person);
        let id = shop.try_expect(new).await.unwrap();
        shop.payments.may_ask(id).await.unwrap();
        let (cs, pi) = (format!("cs_{number}"), format!("pi_{number}"));
        shop.stripe.put(intent(&pi, "succeeded", 5000));
        shop.stripe.put(paid_session(&cs, &id, &pi));
        shop.attach(id, ObjectKind::CheckoutSession, &cs)
            .await
            .unwrap();
        ids.push(id);
    }
    let mut tasks = Vec::new();
    for worker in 0..6_usize {
        let (shop, ids) = (shop.clone(), ids.clone());
        tasks.push(tokio::spawn(async move {
            for round in 0..12 {
                let at = (worker + round) % 4;
                let result = match worker {
                    0 => shop
                        .payments
                        .refresh(ids[at], super::shop::staff(), "a test")
                        .await
                        .map(drop),
                    1 => {
                        let mut tx = shop.pool().begin().await.unwrap();
                        let mut both = ids.clone();
                        both.rotate_left(at);
                        let views = shop.payments.lock_payments(&mut tx, &both).await;
                        tx.commit().await.unwrap();
                        views.map(drop)
                    }
                    2 => {
                        let cs = format!("cs_{at}");
                        shop.attach(ids[at], ObjectKind::CheckoutSession, &cs).await
                    }
                    3 => {
                        shop.send(
                            "payment_intent.succeeded",
                            json!({ "id": format!("pi_{at}") }),
                        )
                        .await;
                        Ok(())
                    }
                    4 => {
                        let runner = shop.runner();
                        while runner.run_once().await.unwrap() {}
                        Ok(())
                    }
                    _ => {
                        let mut tx = shop.pool().begin().await.unwrap();
                        let erasure = ErasureId(uuid::Uuid::now_v7());
                        let done = shop.payments.forget_person(&mut tx, erasure, person).await;
                        // Undone, so there is something to clear next time.
                        tx.rollback().await.unwrap();
                        done.map(drop)
                    }
                };
                assert!(
                    matches!(result, Ok(()) | Err(PaymentError::Busy)),
                    "{result:?}"
                );
            }
        }));
    }
    for task in tasks {
        tokio::time::timeout(Duration::from_secs(60), task)
            .await
            .unwrap()
            .unwrap();
    }
    shop.run_later().await;
    for (number, id) in ids.iter().enumerate() {
        assert_eq!(shop.view(*id).await.status, PaymentStatus::Paid);
        assert_eq!(shop.order(&format!("o{number}")).await, (true, 1));
    }
    shop.assert_settled().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_live_account_applies_nothing_until_its_key_is_confirmed() {
    let mut shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    // Only a live account may start while Stripe is down.
    shop.stripe.go_live();
    shop.sql("UPDATE payment.account SET mode = 'live'").await;
    let mut settings = shop.settings();
    settings.accounts[0].must_be = crate::AccountMustBe::Live;
    shop.stripe.set_down(true);
    shop.restart_with(settings).await;
    assert!(!shop.payments.is_confirmed(&super::main_account()).unwrap());
    shop.stripe.set_down(false);
    for path in ["/v1/account", "/v1/balance"] {
        shop.stripe
            .play(path, crate::testing::Play::Reply(500, "{}".into()));
    }
    let live = json!({ "livemode": true });
    let paid = super::objects::with(paid_session("cs_1", &id, "pi_1"), live.clone());
    shop.stripe.put(super::objects::with(
        intent("pi_1", "succeeded", 5000),
        live,
    ));
    assert_eq!(shop.happen("checkout.session.completed", paid).await, 200);
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Open);
    let event = &shop.events().await[0];
    assert_eq!((event.status.as_str(), event.attempts), ("received", 0));

    let account = shop.stripe.account_id();
    let reply = |body: serde_json::Value| crate::testing::Play::Reply(200, body.to_string());
    let say = |account: &str, is_live: bool| {
        shop.stripe.play(
            "/v1/account",
            reply(json!({ "id": account, "object": "account" })),
        );
        shop.stripe.play(
            "/v1/balance",
            reply(json!({ "object": "balance", "livemode": is_live })),
        );
    };
    // An answer about another account or mode confirms nothing.
    for (account, is_live) in [("acct_other", true), (account.as_str(), false)] {
        say(account, is_live);
        shop.run_later().await;
        assert!(!shop.payments.is_confirmed(&super::main_account()).unwrap());
        let event = &shop.events().await[0];
        assert_eq!(event.reason.as_deref(), Some("account_unchecked"));
        assert_eq!(shop.view(id).await.status, PaymentStatus::Open);
    }
    say(&account, true);
    shop.run_later().await;
    assert!(shop.payments.is_confirmed(&super::main_account()).unwrap());
    assert_eq!(shop.view(id).await.status, PaymentStatus::Paid);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_checkout_that_saves_a_card_is_no_payment() {
    let shop = Shop::open().await;
    let setup = super::objects::with(
        session("cs_setup", None),
        json!({ "mode": "setup", "status": "complete", "payment_status": "no_payment_required" }),
    );
    shop.happen("checkout.session.completed", setup).await;
    shop.run_jobs().await;
    assert!(shop.all().await.is_empty());
    let event = &shop.events().await[0];
    assert_eq!(
        (event.status.as_str(), event.reason.as_deref()),
        ("applied", Some("no_payment"))
    );
    shop.close().await;
}
