//! Money that moves from one invoice to another is counted once.

use serde_json::json;

use super::objects::{applied, intent, invoice, refund, session, with};
use super::shop::{flags, kept, paid_session, Shop};
use crate::{ObjectKind, PaymentId, PaymentStatus};

/// An order paid by an invoice, with its money linked.
async fn billed(shop: &Shop, order: &str, bill: &str, pi: &str) -> PaymentId {
    let id = shop.expect(order).await;
    shop.payments.may_ask(id).await.unwrap();
    shop.stripe.put(intent(pi, "succeeded", 5000));
    shop.stripe.put(applied(bill, pi, "paid"));
    shop.happen("invoice.paid", invoice(bill, "paid", Some(&id.to_string())))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.order(order).await, (true, 1));
    id
}

async fn total(shop: &Shop) -> i64 {
    let views = shop.all().await;
    views
        .iter()
        .filter_map(|view| Some(view.paid.as_ref()?.amount))
        .sum()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn money_taken_off_an_invoice_and_then_refunded() {
    let shop = Shop::open().await;
    let id = billed(&shop, "o1", "in_1", "pi_1").await;
    shop.stripe.put(applied("in_1", "pi_1", "canceled"));
    shop.happen(
        "invoice.updated",
        invoice("in_1", "open", Some(&id.to_string())),
    )
    .await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!((view.status, kept(&view)), (PaymentStatus::Paid, 0));
    assert_eq!(flags(&view), ["amount_differs", "goes_backwards"]);
    assert_eq!(shop.order("o1").await, (false, 1));
    let views = shop.all().await;
    let loose = views
        .iter()
        .find(|view| view.record.is_none())
        .unwrap()
        .clone();
    assert_eq!((loose.status, kept(&loose)), (PaymentStatus::Paid, 5000));
    assert_eq!(total(&shop).await, 5000);

    shop.happen("refund.created", refund("re_1", "pi_1", 5000, "succeeded"))
        .await;
    shop.run_jobs().await;
    assert_eq!(kept(&shop.view(loose.id).await), 0);
    assert!(shop.view(id).await.refunds.is_empty());
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn money_put_on_another_invoice_follows_it_with_its_refund() {
    let shop = Shop::open().await;
    let one = billed(&shop, "o1", "in_1", "pi_1").await;
    shop.happen("refund.created", refund("re_1", "pi_1", 1000, "succeeded"))
        .await;
    let two = shop.expect("o2").await;
    shop.payments.may_ask(two).await.unwrap();
    shop.happen(
        "invoice.finalized",
        invoice("in_2", "open", Some(&two.to_string())),
    )
    .await;
    shop.run_jobs().await;

    shop.stripe.put(applied("in_1", "pi_1", "canceled"));
    shop.stripe
        .put(invoice("in_1", "open", Some(&one.to_string())));
    shop.stripe
        .put(invoice("in_2", "paid", Some(&two.to_string())));
    shop.happen("invoice_payment.paid", applied("in_2", "pi_1", "paid"))
        .await;
    shop.run_jobs().await;
    let (from, to) = (shop.view(one).await, shop.view(two).await);
    assert_eq!((kept(&from), from.refunds.len()), (0, 0));
    assert_eq!((kept(&to), to.refunds.len()), (4000, 1));
    assert_eq!(total(&shop).await, 5000);
    assert_eq!(shop.order("o1").await, (false, 1));
    assert_eq!(shop.all().await.len(), 2);
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_unmatched_payment_put_on_an_invoice_is_merged_away() {
    let shop = Shop::open().await;
    shop.happen(
        "payment_intent.succeeded",
        intent("pi_1", "succeeded", 5000),
    )
    .await;
    shop.run_jobs().await;
    let loose = shop.all().await[0].id;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    shop.stripe.put(applied("in_1", "pi_1", "paid"));
    shop.happen(
        "invoice.paid",
        invoice("in_1", "paid", Some(&id.to_string())),
    )
    .await;
    shop.run_jobs().await;
    let merged = shop.view(loose).await;
    assert_eq!((merged.status, kept(&merged)), (PaymentStatus::Ended, 0));
    assert!(merged.flags.is_empty() && merged.objects.is_empty());
    let into: Option<PaymentId> =
        sqlx::query_scalar("SELECT merged_into FROM payment.payment WHERE id = $1")
            .bind(loose)
            .fetch_one(shop.pool())
            .await
            .unwrap();
    assert_eq!(into, Some(id));
    assert_eq!(
        (total(&shop).await, shop.order("o1").await),
        (5000, (true, 1))
    );
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn attach_takes_over_what_an_event_found_first() {
    let shop = Shop::open().await;
    // The event beat `attach`, and the product forgot the metadata.
    let paid = with(
        session("cs_1", None),
        json!({ "status": "complete", "payment_status": "paid", "payment_intent": "pi_1" }),
    );
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.stripe.put(refund("re_1", "pi_1", 100, "succeeded"));
    shop.happen("checkout.session.completed", paid).await;
    shop.run_jobs().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    shop.attach(id, ObjectKind::CheckoutSession, "cs_1")
        .await
        .unwrap();
    assert_eq!(total(&shop).await, 0);
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!((kept(&view), view.refunds.len()), (4900, 1));
    assert_eq!(total(&shop).await, 5000);

    // The same, but every job is lost. The sweep knows that a read is owed.
    shop.happen(
        "payment_intent.succeeded",
        intent("pi_2", "succeeded", 5000),
    )
    .await;
    shop.run_jobs().await;
    let two = shop.expect("o2").await;
    shop.attach(two, ObjectKind::PaymentIntent, "pi_2")
        .await
        .unwrap();
    shop.sql("DELETE FROM platform.job").await;
    shop.sql("UPDATE payment.payment SET updated_at = now() - interval '2 hours'")
        .await;
    shop.sweep().await;
    assert_eq!(shop.order("o2").await, (true, 1));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_customers_own_reference_is_never_believed() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(intent("pi_9", "succeeded", 1));
    let forged = with(
        paid_session("cs_9", &id, "pi_9"),
        json!({ "metadata": {}, "client_reference_id": id.to_string() }),
    );
    shop.happen("checkout.session.completed", forged).await;
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Open);
    assert_eq!(shop.all().await.len(), 2);
    assert_eq!(shop.alerts.take(), ["payments.unmatched"]);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deleted_draft_ends_and_a_strange_invoice_does_not_exist() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    shop.happen(
        "invoice.created",
        invoice("in_1", "draft", Some(&id.to_string())),
    )
    .await;
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Open);
    let gone = json!({ "id": "in_1", "object": "invoice", "deleted": true });
    shop.happen("invoice.deleted", gone).await;
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Ended);
    shop.assert_settled().await;

    // Never seen, and nobody said it was deleted.
    shop.send("invoice.paid", json!({ "id": "in_2" })).await;
    shop.run_jobs().await;
    assert_eq!(shop.events().await[0].reason.as_deref(), Some("not_ours"));
    assert_eq!(shop.all().await.len(), 1);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn money_on_its_way_beside_an_open_invoice_stops_another_ask() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    let ours = json!({ "metadata": { "underlay_payment_id": id.to_string() } });
    shop.happen(
        "payment_intent.processing",
        with(intent("pi_1", "processing", 0), ours),
    )
    .await;
    shop.happen(
        "invoice.finalized",
        invoice("in_1", "open", Some(&id.to_string())),
    )
    .await;
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Processing);
    let ask = shop.payments.may_ask(id).await;
    assert!(matches!(ask, Err(crate::PaymentError::Processing)));
    shop.close().await;
}
