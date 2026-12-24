//! What is paid, settled and kept.

use serde_json::json;

use super::objects::{
    applied, credit_note, dispute, intent, invoice, refund, session, with, MADE_AT,
};
use super::shop::{expected, flags, gbp, has_access, kept, paid_session, Shop};
use crate::{AmountRule, DisputeStage, DisputeStatus, PaymentStatus, RefundStatus};

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_checkout_is_paid_once_and_told_once() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    assert_eq!(shop.order("o1").await, (false, 0));
    shop.pay(id, "cs_1", "pi_1").await;

    let view = shop.view(id).await;
    assert_eq!(view.status, PaymentStatus::Paid);
    assert!(view.is_settled() && view.flags.is_empty(), "{view:?}");
    assert_eq!(kept(&view), 5000);
    assert_eq!(view.paid_at.unwrap().timestamp(), MADE_AT + 60);
    assert_eq!(shop.order("o1").await, (true, 1));
    let told = shop.told().await.len();

    // More events about the same thing change nothing.
    for kind in ["payment_intent.succeeded", "payment_intent.created"] {
        shop.send(kind, json!({ "id": "pi_1" })).await;
    }
    shop.send("charge.succeeded", json!({ "id": "ch_pi_1" }))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.told().await.len(), told);
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.assert_settled().await;
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn refunds_lower_what_is_kept_until_they_fail() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    for (name, amount, status, left) in [
        ("re_1", 1000, "pending", 4000),
        ("re_1", 1000, "succeeded", 4000),
        ("re_2", 4000, "requires_action", 0),
        ("re_2", 4000, "canceled", 4000),
        ("re_1", 1000, "failed", 5000),
        ("re_3", 5000, "succeeded", 0),
        ("re_3", 5000, "failed", 5000),
    ] {
        let kind = "refund.updated";
        shop.happen(kind, refund(name, "pi_1", amount, status))
            .await;
        shop.run_jobs().await;
        let view = shop.view(id).await;
        assert_eq!(kept(&view), left, "{name} {status}");
        assert_eq!(shop.order("o1").await.0, left == 5000, "{name} {status}");
        // It was still paid as asked.
        assert!(view.is_settled());
    }
    assert_eq!(shop.view(id).await.refunds.len(), 3);

    // One we do not understand counts, and is flagged.
    shop.happen("refund.updated", refund("re_3", "pi_1", 5000, "parked"))
        .await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (kept(&view), flags(&view)),
        (0, vec!["unknown_status".into()])
    );
    assert_eq!(view.refunds[2].status, RefundStatus::Pending);
    assert_eq!(shop.alerts.take(), ["payments.unknown_status"]);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_payment_refunded_in_the_same_read_gives_no_access() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(refund("re_1", "pi_1", 5000, "succeeded"));
    shop.pay(id, "cs_1", "pi_1").await;
    let view = shop.view(id).await;
    assert!(view.is_settled());
    assert_eq!(kept(&view), 0);
    assert_eq!(shop.order("o1").await, (false, 0));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn disputes_hold_money_until_they_are_won() {
    use {DisputeStage as Stage, DisputeStatus as Status};
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    for (status, stage, ours, left) in [
        ("warning_needs_response", Stage::Inquiry, Status::Open, 5000),
        ("warning_under_review", Stage::Inquiry, Status::Open, 5000),
        ("warning_closed", Stage::Inquiry, Status::Closed, 5000),
        ("needs_response", Stage::Dispute, Status::Open, 0),
        ("under_review", Stage::Dispute, Status::Open, 0),
        ("lost", Stage::Dispute, Status::Lost, 0),
        ("appeal_under_review", Stage::Dispute, Status::Open, 0),
        ("won", Stage::Dispute, Status::Won, 5000),
        ("prevented", Stage::Dispute, Status::Closed, 5000),
        ("invented", Stage::Dispute, Status::Open, 0),
    ] {
        shop.happen(
            "charge.dispute.updated",
            dispute("dp_1", "pi_1", 5000, status),
        )
        .await;
        shop.run_jobs().await;
        let view = shop.view(id).await;
        let found = (view.disputes[0].stage, view.disputes[0].status);
        assert_eq!((found, kept(&view)), ((stage, ours), left), "{status}");
        assert_eq!(view.disputes[0].provider_status, status);
        assert_eq!(shop.order("o1").await.0, left == 5000, "{status}");
    }
    // Two at once: one lost for part of it, and one in another currency, which
    // cannot be compared.
    shop.stripe.put(dispute("dp_1", "pi_1", 2000, "lost"));
    shop.happen(
        "charge.dispute.created",
        dispute("dp_2", "pi_1", 100, "won"),
    )
    .await;
    shop.run_jobs().await;
    assert_eq!(kept(&shop.view(id).await), 3000);
    let other = with(
        dispute("dp_2", "pi_1", 100, "needs_response"),
        json!({ "currency": "eur" }),
    );
    shop.happen("charge.dispute.updated", other).await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (kept(&view), flags(&view)),
        (0, vec!["currency_differs".into()])
    );
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn less_than_asked_or_another_currency_is_never_settled() {
    let shop = Shop::open().await;
    for (order, change, currency, flag) in [
        (
            "o1",
            json!({ "amount_received": 4999 }),
            "gbp",
            "amount_differs",
        ),
        (
            "o2",
            json!({ "currency": "jpy" }),
            "jpy",
            "currency_differs",
        ),
        (
            "o3",
            json!({ "amount_received": 5001 }),
            "gbp",
            "paid_twice",
        ),
    ] {
        let (cs, pi) = (format!("cs_{order}"), format!("pi_{order}"));
        let id = shop.checkout(order, &cs).await;
        shop.stripe
            .put(with(intent(&pi, "succeeded", 5000), change));
        let paid = with(paid_session(&cs, &id, &pi), json!({ "currency": currency }));
        shop.happen("checkout.session.completed", paid).await;
        shop.run_jobs().await;
        let view = shop.view(id).await;
        assert_eq!(view.status, PaymentStatus::Paid);
        assert_eq!(view.paid.as_ref().unwrap().currency, currency);
        assert_eq!(flags(&view), [flag]);
        // More than was asked is still paid as asked.
        assert_eq!(view.is_settled(), order == "o3");
        assert_eq!(has_access(&view), order == "o3");
    }
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn up_to_needs_a_discount_to_explain_a_lower_price() {
    let shop = Shop::open().await;
    let ask = |order: &str, rule| {
        let mut new = expected(order, 5000);
        new.amount = gbp(5000, rule);
        new
    };
    for (order, rule, received, discount, settled) in [
        ("o1", AmountRule::UpTo, 4000, 0, false),
        ("o2", AmountRule::UpTo, 4000, 1000, true),
        ("o3", AmountRule::UpTo, 0, 5000, true),
        // A code that the product did not allow for explains nothing.
        ("o4", AmountRule::Exact, 4000, 1000, false),
        ("o5", AmountRule::Exact, 0, 5000, false),
    ] {
        let id = shop.try_expect(ask(order, rule)).await.unwrap();
        shop.payments.may_ask(id).await.unwrap();
        let (cs, pi) = (format!("cs_{order}"), format!("pi_{order}"));
        // An abandoned checkout with a bigger discount explains nothing.
        let old = with(
            session(&format!("cs_old_{order}"), Some(&id.to_string())),
            json!({ "status": "expired", "total_details": { "amount_discount": 5000 } }),
        );
        shop.happen("checkout.session.expired", old).await;
        let paid = with(
            paid_session(&cs, &id, &pi),
            json!({ "total_details": { "amount_discount": discount } }),
        );
        let paid = if received == 0 {
            // Stripe takes no payment at all.
            with(
                paid,
                json!({ "payment_intent": null, "payment_status": "no_payment_required" }),
            )
        } else {
            shop.stripe.put(intent(&pi, "succeeded", received));
            paid
        };
        shop.happen("checkout.session.completed", paid).await;
        shop.run_jobs().await;
        let view = shop.view(id).await;
        assert_eq!(
            (view.is_settled(), has_access(&view)),
            (settled, settled),
            "{order}: {view:?}"
        );
        assert!(view.paid_at.is_some());
    }
    shop.close().await;
}

/// Rests on Stripe's published description, not on a recorded reply. It proves
/// our sums, not that Stripe reports it this way.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn by_published_description_an_invoice_is_paid_in_parts_outside_stripe_and_by_credit() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    let named = id.to_string();
    let open = invoice("in_1", "open", Some(&named));
    shop.happen("invoice.finalized", open.clone()).await;

    // Part by card, and it is still open.
    shop.stripe.put(intent("pi_1", "succeeded", 2000));
    shop.happen("invoice_payment.paid", applied("in_1", "pi_1", "paid"))
        .await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!((view.status, kept(&view)), (PaymentStatus::Open, 2000));

    // A bank payment is on its way for the rest.
    shop.stripe.put(intent("pi_2", "processing", 0));
    shop.stripe.put(applied("in_1", "pi_2", "open"));
    shop.send("payment_intent.processing", json!({ "id": "pi_2" }))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Processing);

    // It arrives in part. The rest is marked paid outside Stripe, and by credit.
    shop.stripe.put(intent("pi_2", "succeeded", 1000));
    let paid = with(
        invoice("in_1", "paid", Some(&named)),
        json!({ "amount_paid_off_stripe": 1500, "starting_balance": -700, "ending_balance": -200 }),
    );
    shop.happen("invoice.paid", paid).await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(view.paid.as_ref().unwrap().amount, 4500);
    assert_eq!((view.credit, view.paid_outside), (500, true));
    assert!(view.is_settled() && view.flags.is_empty(), "{view:?}");
    assert_eq!(view.paid_at.unwrap().timestamp(), MADE_AT + 90);
    shop.close().await;
}

/// Rests on Stripe's published description, not on a recorded reply. It proves
/// our sums, not that Stripe reports it this way.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn by_published_description_credit_notes_never_count_as_money() {
    let shop = Shop::open().await;
    // Before payment: the invoice says paid, and nothing was taken.
    let before = shop.expect("before").await;
    shop.payments.may_ask(before).await.unwrap();
    let paid = with(
        invoice("in_1", "paid", Some(&before.to_string())),
        json!({ "pre_payment_credit_notes_amount": 5000 }),
    );
    shop.stripe.put(with(
        credit_note("cn_1", "in_1", 0, json!([])),
        json!({ "pre_payment_amount": 5000 }),
    ));
    shop.happen("invoice.paid", paid).await;
    // After payment: part refunded to the card, part given as credit.
    let after = shop.expect("after").await;
    shop.payments.may_ask(after).await.unwrap();
    shop.stripe.put(intent("pi_2", "succeeded", 5000));
    shop.stripe.put(applied("in_2", "pi_2", "paid"));
    let paid = invoice("in_2", "paid", Some(&after.to_string()));
    shop.happen("invoice.paid", paid.clone()).await;
    shop.run_jobs().await;
    let view = shop.view(before).await;
    assert_eq!(
        (view.status, view.is_settled()),
        (PaymentStatus::Paid, false)
    );
    assert_eq!(flags(&view), ["amount_differs", "credit_note"]);
    assert_eq!(shop.order("after").await, (true, 1));

    shop.stripe.put(refund("re_2", "pi_2", 1000, "succeeded"));
    shop.stripe.put(with(
        paid,
        json!({ "post_payment_credit_notes_amount": 3000 }),
    ));
    let refunds = json!([{ "amount_refunded": 1000, "refund": "re_2", "type": "refund" }]);
    let note = credit_note("cn_2", "in_2", 3000, refunds);
    shop.happen("credit_note.created", note.clone()).await;
    shop.run_jobs().await;
    let view = shop.view(after).await;
    assert_eq!((view.credited_back, kept(&view)), (2000, 2000));
    assert_eq!(flags(&view), ["credit_note"]);
    assert_eq!(shop.order("after").await, (false, 1));

    // A void note gave nothing back.
    shop.happen(
        "credit_note.voided",
        with(note, json!({ "status": "void" })),
    )
    .await;
    shop.run_jobs().await;
    assert_eq!(kept(&shop.view(after).await), 4000);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn money_is_recorded_after_a_payment_ended_and_when_paid_twice() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    let named = id.to_string();
    let expired = with(
        session("cs_1", Some(&named)),
        json!({ "status": "expired" }),
    );
    shop.happen("checkout.session.expired", expired).await;
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Ended);

    // The money comes anyway, from a checkout nobody told us of.
    shop.stripe.put(intent("pi_2", "succeeded", 5000));
    shop.happen(
        "checkout.session.completed",
        paid_session("cs_2", &id, "pi_2"),
    )
    .await;
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Paid);
    assert_eq!(shop.order("o1").await, (true, 1));

    // And from another.
    shop.stripe.put(intent("pi_3", "succeeded", 5000));
    shop.happen(
        "checkout.session.completed",
        paid_session("cs_3", &id, "pi_3"),
    )
    .await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (kept(&view), flags(&view)),
        (10_000, vec!["paid_twice".into()])
    );
    assert_eq!(shop.alerts.take(), ["payments.paid_twice"]);

    // Giving one back puts it right, and access stays.
    shop.happen("refund.created", refund("re_1", "pi_3", 5000, "pending"))
        .await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert!(view.flags.is_empty() && has_access(&view), "{view:?}");
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_final_state_never_goes_back_and_a_lost_refund_is_kept() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(refund("re_1", "pi_1", 1000, "succeeded"));
    shop.pay(id, "cs_1", "pi_1").await;
    let paid_at = shop.view(id).await.paid_at;

    let open = session("cs_1", Some(&id.to_string()));
    shop.stripe
        .put(intent("pi_1", "requires_payment_method", 0));
    shop.happen("checkout.session.completed", open).await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!((view.status, view.paid_at), (PaymentStatus::Paid, paid_at));
    assert!(!view.is_settled());
    assert_eq!((view.refunds.len(), kept(&view)), (1, 0));
    assert_eq!(
        flags(&view),
        ["amount_differs", "goes_backwards", "refund_missing"]
    );
    assert!(!shop.order("o1").await.0);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_checkout_status_means_what_the_contract_says() {
    let shop = Shop::open().await;
    for (number, (status, paid, pi, ours)) in [
        (
            "open",
            "unpaid",
            "requires_payment_method",
            PaymentStatus::Open,
        ),
        (
            "complete",
            "unpaid",
            "processing",
            PaymentStatus::Processing,
        ),
        (
            "complete",
            "unpaid",
            "requires_capture",
            PaymentStatus::Processing,
        ),
        (
            "complete",
            "unpaid",
            "requires_payment_method",
            PaymentStatus::Ended,
        ),
        ("complete", "unpaid", "canceled", PaymentStatus::Ended),
        ("complete", "unpaid", "invented", PaymentStatus::Unknown),
        ("invented", "unpaid", "processing", PaymentStatus::Unknown),
        ("expired", "unpaid", "canceled", PaymentStatus::Ended),
    ]
    .into_iter()
    .enumerate()
    {
        let (order, cs, pi_id) = (
            format!("o{number}"),
            format!("cs_{number}"),
            format!("pi_{number}"),
        );
        let id = shop.checkout(&order, &cs).await;
        shop.stripe.put(intent(&pi_id, pi, 0));
        let changed = with(
            session(&cs, Some(&id.to_string())),
            json!({ "status": status, "payment_status": paid, "payment_intent": pi_id }),
        );
        shop.happen("checkout.session.completed", changed).await;
        shop.run_jobs().await;
        assert_eq!(shop.view(id).await.status, ours, "{status} {paid} {pi}");
        assert!(!shop.order(&order).await.0);
    }
    shop.close().await;
}

#[cfg(not(feature = "subscriptions"))]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn without_the_feature_a_subscriptions_payment_is_unmatched() {
    let shop = Shop::open().await;
    shop.stripe.put(intent("pi_1", "succeeded", 900));
    shop.stripe.put(applied("in_1", "pi_1", "paid"));
    let bill = with(
        invoice("in_1", "paid", None),
        json!({ "parent": { "type": "subscription_details",
            "subscription_details": { "subscription": "sub_1" } } }),
    );
    assert_eq!(shop.happen("invoice.paid", bill).await, 200);
    shop.run_jobs().await;
    let first = shop.all().await;
    assert_eq!(first.len(), 1);
    let id = first[0].id;
    assert_eq!(flags(&first[0]), ["unmatched"]);

    assert_eq!(
        shop.happen("refund.created", refund("re_1", "pi_1", 900, "succeeded"))
            .await,
        200
    );
    assert_eq!(
        shop.send("customer.subscription.updated", json!({ "id": "sub_1" }))
            .await,
        200
    );
    shop.run_jobs().await;
    let after = shop.all().await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, id);
    assert_eq!(flags(&after[0]), ["unmatched"]);
    assert_eq!(kept(&after[0]), 0);

    let events = shop.events().await;
    assert_eq!(events.len(), 3);
    for event in events {
        match event.kind.as_str() {
            "invoice.paid" | "refund.created" => {
                assert_eq!(event.status, "applied");
                assert_eq!(event.payment_id, Some(id.0));
            }
            "customer.subscription.updated" => {
                assert_eq!(event.status, "ignored");
                assert!(event.object_id.is_none() && event.payment_id.is_none());
            }
            kind => panic!("unexpected event kind {kind}"),
        }
    }
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_uncollectible_invoice_tells_the_product_and_clears_when_reopened_or_paid() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    let named = id.to_string();

    // Finalised and told as open first.
    let open = invoice("in_1", "open", Some(&named));
    assert_eq!(shop.happen("invoice.finalized", open.clone()).await, 200);
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Open, false)
    );
    assert!(view.flags.is_empty(), "{view:?}");
    let told = shop.told().await;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].1["status"], "open");
    assert_eq!(told[0].1["uncollectible"], false);

    // Marked uncollectible: status stays open, no flag or alert, product is told.
    let uncollectible = invoice("in_1", "uncollectible", Some(&named));
    assert_eq!(
        shop.happen("invoice.marked_uncollectible", uncollectible.clone())
            .await,
        200
    );
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Open, true)
    );
    assert!(view.flags.is_empty(), "{view:?}");
    assert_eq!(shop.alerts.take(), [""; 0]);
    let told = shop.told().await;
    assert_eq!(told.len(), 2);
    assert_eq!(told[1].0, "Event");
    assert_eq!(told[1].1["status"], "open");
    assert_eq!(told[1].1["uncollectible"], true);

    // A processing payment leaves it processing and still uncollectible.
    shop.stripe.put(intent("pi_1", "processing", 0));
    shop.stripe.put(applied("in_1", "pi_1", "open"));
    assert_eq!(
        shop.send("payment_intent.processing", json!({ "id": "pi_1" }))
            .await,
        200
    );
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Processing, true)
    );
    assert!(view.flags.is_empty(), "{view:?}");
    assert_eq!(shop.told().await.len(), 3);

    // Reopening the invoice clears it and tells again.
    shop.stripe.put(intent("pi_1", "canceled", 0));
    assert_eq!(shop.happen("invoice.updated", open).await, 200);
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Open, false)
    );
    assert!(view.flags.is_empty(), "{view:?}");
    let told = shop.told().await;
    assert_eq!(told.len(), 4);
    assert_eq!(told[3].1["uncollectible"], false);

    // Marked uncollectible again, then paid: clears uncollectible and grants access.
    assert_eq!(
        shop.happen("invoice.marked_uncollectible", uncollectible)
            .await,
        200
    );
    shop.run_jobs().await;
    assert!(shop.view(id).await.uncollectible);
    assert_eq!(shop.told().await.len(), 5);

    shop.stripe.put(intent("pi_2", "succeeded", 5000));
    shop.stripe.put(applied("in_1", "pi_2", "paid"));
    let paid = invoice("in_1", "paid", Some(&named));
    assert_eq!(shop.happen("invoice.paid", paid).await, 200);
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Paid, false)
    );
    assert!(view.is_settled() && view.flags.is_empty(), "{view:?}");
    assert_eq!(shop.order("o1").await, (true, 1));
    let told = shop.told().await;
    assert_eq!(told.len(), 6);
    assert_eq!(told[5].1["status"], "paid");
    assert_eq!(told[5].1["uncollectible"], false);
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_uncollectible_invoice_is_found_by_reconcile_and_repeat_read() {
    let shop = Shop::open_long().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    let named = id.to_string();

    let open = invoice("in_1", "open", Some(&named));
    assert_eq!(shop.happen("invoice.finalized", open.clone()).await, 200);
    shop.run_jobs().await;
    assert_eq!(shop.told().await.len(), 1);
    assert!(!shop.view(id).await.uncollectible);

    // Missed webhook: found by catch-up reconcile.
    shop.miss(
        "invoice.marked_uncollectible",
        invoice("in_1", "uncollectible", Some(&named)),
        10,
    );
    shop.catch_up().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Open, true)
    );
    assert!(view.flags.is_empty(), "{view:?}");
    let told = shop.told().await;
    assert_eq!(told.len(), 2);
    assert_eq!(told[1].0, "CatchUp");
    assert_eq!(told[1].1["uncollectible"], true);

    // Changed directly in Stripe with no event: found by repeat read (`refresh`).
    shop.stripe.put(open);
    let refreshed = shop
        .payments
        .refresh(id, super::shop::staff(), "reconcile")
        .await
        .unwrap();
    assert_eq!(
        (refreshed.status, refreshed.uncollectible),
        (PaymentStatus::Open, false)
    );
    let told = shop.told().await;
    assert_eq!(told.len(), 3);
    assert_eq!(told[2].0, "Support");
    assert_eq!(told[2].1["uncollectible"], false);

    // Marked uncollectible again via refresh, then paid via catch-up reconcile.
    shop.stripe
        .put(invoice("in_1", "uncollectible", Some(&named)));
    let refreshed = shop
        .payments
        .refresh(id, super::shop::staff(), "reconcile")
        .await
        .unwrap();
    assert!(refreshed.uncollectible);
    assert_eq!(shop.told().await.len(), 4);

    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.stripe.put(applied("in_1", "pi_1", "paid"));
    shop.miss("invoice.paid", invoice("in_1", "paid", Some(&named)), 5);
    shop.catch_up().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Paid, false)
    );
    assert!(view.is_settled() && view.flags.is_empty(), "{view:?}");
    assert_eq!(shop.order("o1").await, (true, 1));
    let told = shop.told().await;
    assert_eq!(told.len(), 5);
    assert_eq!(told[4].0, "CatchUp");
    assert_eq!(told[4].1["uncollectible"], false);
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn repeated_and_reordered_uncollectible_events_change_nothing() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    let named = id.to_string();

    let open = invoice("in_1", "open", Some(&named));
    let uncollectible = invoice("in_1", "uncollectible", Some(&named));
    assert_eq!(shop.happen("invoice.finalized", open.clone()).await, 200);
    assert_eq!(
        shop.happen("invoice.marked_uncollectible", uncollectible.clone())
            .await,
        200
    );
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Open, true)
    );
    let told = shop.told().await.len();

    // Repeated uncollectible and out-of-order finalized while Stripe still says uncollectible.
    assert_eq!(
        shop.send("invoice.marked_uncollectible", uncollectible.clone())
            .await,
        200
    );
    assert_eq!(shop.send("invoice.finalized", open).await, 200);
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Open, true)
    );
    assert_eq!(shop.told().await.len(), told);

    // Paid, then a late uncollectible event arrives while Stripe still says paid.
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.stripe.put(applied("in_1", "pi_1", "paid"));
    let paid = invoice("in_1", "paid", Some(&named));
    assert_eq!(shop.happen("invoice.paid", paid).await, 200);
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Paid, false)
    );
    let told = shop.told().await.len();

    assert_eq!(
        shop.send("invoice.marked_uncollectible", uncollectible)
            .await,
        200
    );
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Paid, false)
    );
    assert_eq!(shop.told().await.len(), told);
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hook_that_fails_on_uncollectible_is_told_again() {
    use super::shop::{FAILS, WORKS};
    use std::sync::atomic::Ordering;

    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    let named = id.to_string();

    let open = invoice("in_1", "open", Some(&named));
    assert_eq!(shop.happen("invoice.finalized", open).await, 200);
    shop.run_jobs().await;
    assert_eq!(shop.told().await.len(), 1);
    assert!(!shop.view(id).await.uncollectible);

    // Fail the hook on the first attempt of invoice.marked_uncollectible.
    shop.hook.does.store(FAILS, Ordering::Relaxed);
    let uncollectible = invoice("in_1", "uncollectible", Some(&named));
    assert_eq!(
        shop.happen("invoice.marked_uncollectible", uncollectible)
            .await,
        200
    );
    shop.run_jobs().await;
    // Transaction rolled back, so the row and told log do not have it yet.
    assert!(!shop.view(id).await.uncollectible);
    assert_eq!(shop.told().await.len(), 1);

    // Now the hook succeeds on retry.
    shop.hook.does.store(WORKS, Ordering::Relaxed);
    shop.run_later().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, view.uncollectible),
        (PaymentStatus::Open, true)
    );
    assert!(view.flags.is_empty(), "{view:?}");
    let told = shop.told().await;
    assert_eq!(told.len(), 2);
    assert_eq!(told[1].0, "Event");
    assert_eq!(told[1].1["status"], "open");
    assert_eq!(told[1].1["uncollectible"], true);
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.assert_settled().await;
    shop.close().await;
}
