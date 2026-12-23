//! Moving a product over, and back, with events waiting at every stage.

use std::sync::atomic::Ordering;

use serde_json::{json, Value};

use super::main_account;
use super::objects::{applied, intent, invoice, refund, session, with};
use super::shop::{flags, kept, staff, At, Shop, FAILS, WORKS};
use crate::{EventFilter, ObjectKind, PaymentStatus};

/// Sold by the old build, so nothing carries an ID of ours.
fn old_sale(cs: &str, pi: &str) -> Value {
    with(
        session(cs, None),
        json!({ "status": "complete", "payment_status": "paid", "payment_intent": pi }),
    )
}

async fn sell(shop: &Shop, order: &str) -> u16 {
    let (cs, pi) = (format!("cs_{order}"), format!("pi_{order}"));
    shop.stripe.put(intent(&pi, "succeeded", 5000));
    let sale = with(old_sale(&cs, &pi), json!({ "test_order": order }));
    shop.happen("checkout.session.completed", sale).await
}

async fn refund_in_full(shop: &Shop, order: &str) -> u16 {
    let made = refund(
        &format!("re_{order}"),
        &format!("pi_{order}"),
        5000,
        "succeeded",
    );
    shop.happen("refund.created", with(made, json!({ "test_order": order })))
        .await
}

async fn import(shop: &Shop, order: &str) {
    let session = format!("cs_{order}");
    let row = super::people::old_order(order, &session, PaymentStatus::Paid);
    let mut tx = shop.pool().begin().await.unwrap();
    shop.payments.import(&mut tx, row).await.unwrap();
    tx.commit().await.unwrap();
}

/// How often each event was handled by old code.
pub(super) async fn most_handled(shop: &Shop) -> i64 {
    sqlx::query_scalar(
        "SELECT coalesce(max(n), 0) FROM (SELECT count(*) AS n FROM product.fulfilled
         GROUP BY event_id) AS counted",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap()
}

pub(super) async fn moving(shop: &Shop) -> (u64, u64) {
    let moving = shop.payments.moving(&main_account()).await.unwrap();
    (moving.unread, moving.unfinished)
}

async fn view_of(shop: &Shop, order: &str) -> crate::PaymentView {
    let views = shop.all().await;
    let mut of_order = views.into_iter().filter(|view| {
        view.record
            .as_ref()
            .is_some_and(|record| record.id() == order)
    });
    of_order.next().unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn there_and_back_twice_with_events_waiting() {
    let mut shop = Shop::open_at(At::Receive).await;
    assert_eq!(sell(&shop, "a").await, 200);
    assert_eq!(sell(&shop, "b").await, 200);
    assert_eq!(refund_in_full(&shop, "b").await, 200);
    assert_eq!(shop.all().await.len(), 0);
    let fulfilled = super::count(shop.pool(), "product.fulfilled").await;

    // Ready reads what the old build finished, and tells nobody.
    shop.restart(At::Ready).await;
    for order in ["a", "b"] {
        import(&shop, order).await;
    }
    shop.run_jobs().await;
    assert_eq!(moving(&shop).await, (0, 0));
    assert_eq!(kept(&view_of(&shop, "a").await), 5000);
    assert_eq!(kept(&view_of(&shop, "b").await), 0);
    // The old code still decides, and a sale is recorded beside it.
    assert_eq!(sell(&shop, "c").await, 200);
    assert_eq!(shop.order("c").await, (true, 1));
    import(&shop, "c").await;
    shop.run_jobs().await;
    assert!(shop.told().await.is_empty());
    assert_eq!(
        super::count(shop.pool(), "product.fulfilled").await,
        fulfilled + 1
    );

    // Switch tells the product of each once. Nothing changes, so no receipt.
    shop.restart(At::Switch).await;
    shop.run_jobs().await;
    let told = shop.told().await;
    assert_eq!(told.len(), 3);
    assert!(told.iter().all(|(why, _)| why == "Takeover"));
    for (order, now) in [("a", (true, 1)), ("b", (false, 1)), ("c", (true, 1))] {
        assert_eq!(shop.order(order).await, now, "{order}");
    }
    assert_eq!(sell(&shop, "d").await, 200);
    assert_eq!(
        super::count(shop.pool(), "product.fulfilled").await,
        fulfilled + 1
    );

    // Back to Ready while that one waits, and one the hook could not apply is
    // stuck. The old code gets both.
    shop.hook.does.store(FAILS, Ordering::Relaxed);
    assert_eq!(refund_in_full(&shop, "c").await, 200);
    shop.sql(
        "UPDATE payment.provider_event SET received_at = now() - interval '25 hours',
                  attempts = 11 WHERE kind = 'refund.created' AND status = 'received'",
    )
    .await;
    let runner = shop.runner();
    while runner.run_once().await.unwrap() {
        shop.sql(
            "DELETE FROM platform.job WHERE payload->>'event' IN (SELECT id::text
                  FROM payment.provider_event WHERE kind = 'checkout.session.completed')",
        )
        .await;
    }
    assert_eq!(shop.order("c").await, (true, 1));
    shop.restart(At::Ready).await;
    shop.sql("UPDATE payment.provider_event SET received_at = received_at - interval '1 hour'")
        .await;
    shop.sweep().await;
    assert_eq!(moving(&shop).await, (0, 0));
    assert_eq!(shop.order("c").await, (false, 1));
    assert_eq!(shop.order("d").await, (true, 1));
    assert!(!shop
        .all()
        .await
        .iter()
        .any(|view| flags(view).contains(&"not_told".into())));
    // A refund here must still count at the next Switch.
    assert_eq!(refund_in_full(&shop, "a").await, 200);
    assert_eq!(shop.order("a").await, (false, 1));

    shop.hook.does.store(WORKS, Ordering::Relaxed);
    import(&shop, "d").await;
    shop.restart(At::Switch).await;
    shop.run_jobs().await;
    shop.sweep().await;
    for (order, now) in [
        ("a", (false, 1)),
        ("b", (false, 1)),
        ("c", (false, 1)),
        ("d", (true, 1)),
    ] {
        assert_eq!(shop.order(order).await, now, "{order}");
    }

    // Back to Ready and the build before it, a refund there, then forward.
    shop.restart(At::Ready).await;
    shop.sweep().await;
    assert_eq!(moving(&shop).await, (0, 0));
    shop.restart(At::Receive).await;
    assert_eq!(refund_in_full(&shop, "d").await, 200);
    shop.restart(At::Ready).await;
    shop.restart(At::Switch).await;
    assert_eq!(moving(&shop).await.0, 1);
    shop.run_jobs().await;
    shop.sweep().await;
    assert_eq!(shop.order("d").await, (false, 1));
    assert_eq!(kept(&view_of(&shop, "d").await), 0);
    assert_eq!(most_handled(&shop).await, 1);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_hook_stays_off_while_a_finished_event_is_unread() {
    let mut shop = Shop::open_at(At::Ready).await;
    sell(&shop, "a").await;
    import(&shop, "a").await;
    shop.run_jobs().await;
    // The old code applies a refund, and our read of it fails for good.
    refund_in_full(&shop, "a").await;
    shop.stripe.play(
        "/v1/refunds/re_a",
        crate::testing::Play::Reply(404, "{}".into()),
    );
    shop.sql(
        "UPDATE payment.provider_event SET received_at = now() - interval '25 hours'
              WHERE kind = 'refund.created'",
    )
    .await;
    for _ in 0..13 {
        shop.run_later().await;
    }
    assert_eq!(shop.alerts.take(), ["payments.event_stuck"]);
    assert_eq!(moving(&shop).await, (1, 0));

    shop.restart(At::Switch).await;
    shop.run_jobs().await;
    // A new sale waits behind it. Nobody is told that "a" is paid in full.
    assert_eq!(sell(&shop, "b").await, 200);
    shop.run_jobs().await;
    shop.sweep().await;
    assert!(shop.told().await.is_empty());
    assert_eq!(shop.order("a").await, (false, 1));
    let events = shop.events().await;
    assert_eq!(events[0].status, "received");

    // Staff see which it is, and accept it.
    let unread = EventFilter {
        unread: true,
        ..EventFilter::default()
    };
    let page = shop.payments.list_events(&unread, 10, 0).await.unwrap();
    assert_eq!(
        (page.total, page.events[0].kind.as_str()),
        (1, "refund.created")
    );
    // Better: it can be read after all, so nothing is lost.
    let found =
        crate::testing::Play::Reply(200, refund("re_a", "pi_a", 5000, "succeeded").to_string());
    shop.stripe.play("/v1/refunds/re_a", found);
    shop.run_later().await;
    shop.sweep().await;
    assert_eq!(moving(&shop).await.0, 0);
    assert_eq!(shop.order("a").await, (false, 1));
    let told = shop.told().await;
    assert!(
        told.iter().all(|(_, facts)| facts["refunds"] != json!([])
            || facts["objects"].to_string().contains("cs_b")),
        "{told:?}"
    );
    // The one that waited is applied, once.
    assert_eq!(shop.all().await.len(), 2);
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn staff_can_accept_an_event_that_cannot_be_read() {
    let mut shop = Shop::open_at(At::Ready).await;
    // In a sandbox that was cleared, say.
    shop.send("payment_intent.succeeded", json!({ "id": "pi_gone" }))
        .await;
    shop.run_jobs().await;
    shop.restart(At::Switch).await;
    shop.run_jobs().await;
    assert_eq!(moving(&shop).await.0, 1);
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    assert_eq!(shop.order("o1").await, (false, 0));

    let unread = EventFilter {
        unread: true,
        ..EventFilter::default()
    };
    let page = shop.payments.list_events(&unread, 10, 0).await.unwrap();
    let account = main_account();
    let ids: Vec<_> = page.events.iter().map(|event| event.id).collect();
    shop.payments
        .accept_unread(&account, &ids, staff(), "a cleared sandbox")
        .await
        .unwrap();
    shop.sweep().await;
    assert_eq!(moving(&shop).await.0, 0);
    assert_eq!(shop.order("o1").await, (true, 1));
    // Starting again does not bring it back.
    shop.restart(At::Switch).await;
    shop.run_jobs().await;
    assert_eq!(moving(&shop).await.0, 0);
    shop.close().await;
}

/// An invoice of a subscription, paid.
fn billed(shop: &Shop, bill: &str, pi: &str) -> Value {
    shop.stripe.put(intent(pi, "succeeded", 900));
    shop.stripe.put(applied(bill, pi, "paid"));
    with(
        invoice(bill, "paid", None),
        json!({ "parent": { "type": "subscription_details",
            "subscription_details": { "subscription": "sub_1" } } }),
    )
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_subscriptions_payments_stay_with_old_code() {
    let mut shop = Shop::open_at(At::Step2).await;
    shop.happen("invoice.paid", billed(&shop, "in_1", "pi_1"))
        .await;
    shop.happen("refund.created", refund("re_1", "pi_1", 900, "succeeded"))
        .await;
    // The subscription's own events never leave the request.
    assert_eq!(
        shop.send("customer.subscription.updated", json!({ "id": "sub_1" }))
            .await,
        200
    );
    assert_eq!(super::count(shop.pool(), "product.fulfilled").await, 1);
    shop.run_jobs().await;
    assert_eq!(super::count(shop.pool(), "product.fulfilled").await, 3);
    assert!(shop.all().await.is_empty());
    let events = shop.events().await;
    for event in events
        .iter()
        .filter(|event| !event.kind.starts_with("customer."))
    {
        assert_eq!(
            (event.status.as_str(), event.reason.as_deref()),
            ("applied", Some("old_code"))
        );
        assert!(event.settled_at.is_none());
    }
    // They do not keep the hook off, now or after another start.
    assert_eq!(moving(&shop).await, (0, 0));
    shop.restart(At::Step2).await;
    shop.run_jobs().await;
    assert_eq!(most_handled(&shop).await, 1);

    // Old code that fails is tried again.
    shop.old.fails.store(FAILS, Ordering::Relaxed);
    shop.happen("invoice.paid", billed(&shop, "in_2", "pi_2"))
        .await;
    shop.run_jobs().await;
    assert_eq!(moving(&shop).await.1, 1);
    shop.old.fails.store(WORKS, Ordering::Relaxed);
    shop.run_later().await;
    assert_eq!(moving(&shop).await.1, 0);

    // A product with no subscriptions of its own records one as unmatched.
    let mut settings = shop.settings_at(At::Step2);
    if let crate::Stage::Switch(product) = &mut settings.stage {
        product.old_subscriptions = false;
    }
    shop.restart_with(settings).await;
    shop.happen("invoice.paid", billed(&shop, "in_3", "pi_3"))
        .await;
    shop.run_jobs().await;
    assert_eq!(flags(&shop.all().await[0]), ["unmatched"]);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn before_ready_nothing_can_be_asked_for() {
    let shop = Shop::open_at(At::Receive).await;
    let early = shop.try_expect(super::shop::expected("o1", 1)).await;
    assert_eq!(early.unwrap_err().code(), "payments.not_ready");
    assert_eq!(super::count(shop.pool(), "platform.job").await, 0);
    shop.close().await;

    let shop = Shop::open_at(At::Ready).await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.attach(id, ObjectKind::CheckoutSession, "cs_1")
        .await
        .unwrap();
    let told = shop.payments.tell_again(id, staff(), "too early").await;
    assert_eq!(told.unwrap_err().code(), "payments.hook_off");
    shop.close().await;
}
