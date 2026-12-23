//! The same events in every order, doubled, or one of them very late or found by
//! catch-up. The rows
//! end the same, and the product's last call agrees with them.

use serde_json::{json, Value};

use super::objects::{applied, credit_note, dispute, intent, invoice, refund, session, with};
use super::shop::Shop;
use crate::PaymentId;

type History = Vec<(&'static str, Value)>;

/// Give `n` its own history: what happened, oldest first.
type Story = fn(n: &str, payment: &str) -> History;

fn completed(n: &str, payment: &str, paid: &str) -> Value {
    with(
        session(&format!("cs_{n}"), Some(payment)),
        json!({ "status": "complete", "payment_status": paid, "payment_intent": format!("pi_{n}") }),
    )
}

fn purchase(n: &str, payment: &str) -> History {
    let pi = format!("pi_{n}");
    vec![
        (
            "payment_intent.created",
            intent(&pi, "requires_payment_method", 0),
        ),
        (
            "payment_intent.payment_failed",
            intent(&pi, "requires_payment_method", 0),
        ),
        ("payment_intent.succeeded", intent(&pi, "succeeded", 5000)),
        ("checkout.session.completed", completed(n, payment, "paid")),
    ]
}

fn slow_bank(n: &str, payment: &str) -> History {
    let pi = format!("pi_{n}");
    vec![
        ("payment_intent.processing", intent(&pi, "processing", 0)),
        (
            "checkout.session.completed",
            completed(n, payment, "unpaid"),
        ),
        ("payment_intent.succeeded", intent(&pi, "succeeded", 5000)),
        (
            "checkout.session.async_payment_succeeded",
            completed(n, payment, "paid"),
        ),
    ]
}

fn in_parts(n: &str, payment: &str) -> History {
    let (bill, a, b) = (format!("in_{n}"), format!("pi_{n}_a"), format!("pi_{n}_b"));
    vec![
        ("invoice.finalized", invoice(&bill, "open", Some(payment))),
        ("payment_intent.succeeded", intent(&a, "succeeded", 2000)),
        ("invoice_payment.paid", applied(&bill, &a, "paid")),
        ("payment_intent.succeeded", intent(&b, "succeeded", 3000)),
        ("invoice_payment.paid", applied(&bill, &b, "paid")),
        ("invoice.paid", invoice(&bill, "paid", Some(payment))),
    ]
}

fn refunds(n: &str, payment: &str) -> History {
    let (pi, a, b) = (format!("pi_{n}"), format!("re_{n}_a"), format!("re_{n}_b"));
    vec![
        ("payment_intent.succeeded", intent(&pi, "succeeded", 5000)),
        ("checkout.session.completed", completed(n, payment, "paid")),
        ("refund.created", refund(&a, &pi, 1000, "succeeded")),
        ("refund.created", refund(&b, &pi, 4000, "pending")),
        ("refund.failed", refund(&b, &pi, 4000, "failed")),
    ]
}

fn disputes(n: &str, payment: &str) -> History {
    let (pi, a, b) = (format!("pi_{n}"), format!("dp_{n}_a"), format!("dp_{n}_b"));
    vec![
        ("payment_intent.succeeded", intent(&pi, "succeeded", 5000)),
        ("checkout.session.completed", completed(n, payment, "paid")),
        (
            "charge.dispute.created",
            dispute(&a, &pi, 5000, "needs_response"),
        ),
        ("charge.dispute.closed", dispute(&a, &pi, 5000, "won")),
        (
            "charge.dispute.created",
            dispute(&b, &pi, 1500, "prevented"),
        ),
    ]
}

/// Rests on Stripe's published description, not on a recorded reply. It proves
/// our sums, not that Stripe reports it this way.
fn credited_by_published_description(n: &str, payment: &str) -> History {
    let (bill, pi, note) = (format!("in_{n}"), format!("pi_{n}"), format!("cn_{n}"));
    let after = with(
        invoice(&bill, "paid", Some(payment)),
        json!({ "post_payment_credit_notes_amount": 1200 }),
    );
    vec![
        ("payment_intent.succeeded", intent(&pi, "succeeded", 5000)),
        ("invoice_payment.paid", applied(&bill, &pi, "paid")),
        ("invoice.paid", invoice(&bill, "paid", Some(payment))),
        (
            "credit_note.created",
            credit_note(&note, &bill, 1200, json!([])),
        ),
        ("invoice.updated", after),
    ]
}

/// Bought from a link that nobody asked for, so no object has our ID.
fn stranger(n: &str, _: &str) -> History {
    let (cs, pi, re) = (format!("cs_{n}"), format!("pi_{n}"), format!("re_{n}"));
    let paid = with(
        session(&cs, None),
        json!({ "status": "complete", "payment_status": "paid", "payment_intent": pi }),
    );
    vec![
        (
            "charge.succeeded",
            json!({ "id": format!("ch_{pi}"), "object": "charge",
            "livemode": false, "status": "succeeded", "captured": true, "amount_captured": 5000,
            "currency": "gbp", "created": super::objects::MADE_AT, "payment_intent": pi,
            "metadata": {} }),
        ),
        ("payment_intent.succeeded", intent(&pi, "succeeded", 5000)),
        ("checkout.session.completed", paid),
        ("refund.created", refund(&re, &pi, 2000, "succeeded")),
    ]
}

/// Every order of `0..n`, or a spread of about `most` when there are too many.
pub(super) fn orders(n: usize, most: usize) -> Vec<Vec<usize>> {
    let mut all = vec![vec![]];
    for next in 0..n {
        let grown = all.iter().flat_map(|order: &Vec<usize>| {
            (0..=order.len()).map(move |at| {
                let mut order = order.clone();
                order.insert(at, next);
                order
            })
        });
        all = grown.collect();
    }
    let step = all.len().div_ceil(most);
    all.into_iter().step_by(step).collect()
}

/// The rows of the last payment, with its own IDs taken out.
async fn result(shop: &Shop, n: &str, id: PaymentId) -> String {
    let mut found = None;
    for view in shop.all().await {
        let text = serde_json::to_string(&view).unwrap();
        if text.contains(&format!("_{n}\"")) || text.contains(&format!("_{n}_")) {
            assert!(found.is_none(), "two payments for one story");
            let (told,): (Value,) = sqlx::query_as(
                "SELECT facts FROM product.told WHERE payment = $1 ORDER BY number DESC LIMIT 1",
            )
            .bind(view.id)
            .fetch_one(shop.pool())
            .await
            .unwrap();
            assert_eq!(told, serde_json::to_value(&view).unwrap(), "{n}");
            found = Some((text, view.id));
        }
    }
    let (text, found) = found.expect("a payment for the story");
    text.replace(&found.to_string(), "ID")
        .replace(&id.to_string(), "ID")
        .replace(&format!("order-{n}"), "ORDER")
        .replace(&format!("_{n}"), "_N")
}

async fn check(name: &str, story: Story) {
    let shop = Shop::open().await;
    let length = story("x", "x").len();
    let mut runs: Vec<(Vec<usize>, bool)> = vec![((0..length).collect(), true)];
    for order in orders(length, 120) {
        runs.push((order, false));
    }
    for one in 0..length {
        // Every event doubled, then one of them again after all the rest.
        let doubled = (0..length).flat_map(|event| [event, event]);
        runs.push((doubled.chain([one]).collect(), true));
    }
    for missing in 0..length {
        runs.push((
            (0..length).filter(|event| *event != missing).collect(),
            false,
        ));
    }
    let mut first = None;
    for (run, (order, as_it_happened)) in runs.into_iter().enumerate() {
        let n = format!("{name}{run}");
        let id = shop.expect(&format!("order-{n}")).await;
        shop.payments.may_ask(id).await.unwrap();
        let history = story(&n, &id.to_string());
        if !as_it_happened {
            // Every event is late: Stripe has already moved on.
            for (_, object) in &history {
                shop.stripe.put(object.clone());
            }
        }
        let bodies: Vec<_> = (history.iter())
            .map(|(kind, object)| shop.stripe.make_event(kind, object.clone()))
            .collect();
        for event in &order {
            if as_it_happened {
                shop.stripe.put(history[*event].1.clone());
            }
            assert_eq!(shop.deliver(&bodies[*event]).await, 200);
            // Sometimes several arrive before a worker looks.
            if run % 3 != 0 {
                shop.run_jobs().await;
            }
        }
        // The one sent again put back what it said. It is old news.
        for (_, object) in &history {
            shop.stripe.put(object.clone());
        }
        shop.run_jobs().await;
        shop.run_later().await;
        if order.len() < length {
            shop.catch_up().await;
        }
        if as_it_happened {
            let last = &history[length - 1];
            shop.send(last.0, last.1.clone()).await;
            shop.run_jobs().await;
        }
        let result = result(&shop, &n, id).await;
        let first = first.get_or_insert_with(|| result.clone());
        assert_eq!(&result, first, "{name} in the order {order:?}");
    }
    shop.assert_settled().await;
    shop.close().await;
}

macro_rules! stories {
    ($($story:ident),+) => {$(
        #[tokio::test]
        #[ignore = "requires Postgres"]
        async fn $story() {
            check(stringify!($story).replace('_', "").as_str(), super::$story).await;
        }
    )+};
}

mod in_any_order {
    use super::check;
    stories!(
        purchase,
        slow_bank,
        in_parts,
        refunds,
        disputes,
        stranger,
        credited_by_published_description
    );
}
