//! What a subscription comes to, and what the product is told.

use serde_json::{json, Value};

use super::club::{flags, line, plan, starts, Member, PRICE};
use super::objects::{applied, dispute, intent, refund, with};
use super::replay::orders;
use super::shop::{staff, Shop};
use crate::{BillingReason, PaymentStatus, SubscriptionStatus, SubscriptionView};

fn seconds(time: Option<chrono::DateTime<chrono::Utc>>) -> Option<i64> {
    time.map(|time| time.timestamp())
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn joining_gives_access_and_says_what_was_bought() {
    let shop = Shop::open().await;
    // Every list comes in pages of one.
    shop.stripe.set_page(1);
    let ann = shop.invite("ann", None).await;
    let two_things = |member: &Member, month| {
        let items = json!([member.item("a", month), member.item("b", month)]);
        json!({ "items": { "object": "list", "has_more": false, "data": items } })
    };
    ann.pays(&shop, 0);
    let bill = with(
        ann.bill("paid", 0),
        json!({ "lines": { "data": [
            with(line(0), json!({ "id": "il_x", "parent": { "type": "invoice_item_details" },
                "period": { "start": starts(5), "end": starts(5) } })),
            line(0),
        ] } }),
    );
    shop.stripe.put(bill);
    shop.stripe
        .put(with(ann.plan("active", 0), two_things(&ann, 0)));
    shop.happen("checkout.session.completed", ann.checked_out())
        .await;
    shop.run_jobs().await;

    let view = shop.member(&ann).await;
    assert_eq!(view.provider_id.as_deref(), Some("sub_ann"));
    assert_eq!(view.status, SubscriptionStatus::Active);
    let prices: Vec<_> = view.items.iter().map(|item| item.price.as_str()).collect();
    assert_eq!(prices, ["price_a", "price_b"]);
    assert_eq!(view.items[0].period_end.timestamp(), starts(1));
    assert!(view.is_paid_up() && view.flags.is_empty());
    let first = view.latest_payment.unwrap();
    assert!(first.is_settled());
    let record = first.record.as_ref().unwrap();
    assert_eq!((record.id(), record.purpose()), ("ann", "subscription"));
    let link = first.subscription.as_ref().unwrap();
    assert_eq!((link.id, link.reason), (view.id, BillingReason::First));
    assert_eq!(seconds(link.period_start), Some(starts(0)));
    assert_eq!(seconds(link.period_end), Some(starts(1)));
    assert_eq!(first.expected.as_ref().unwrap().amount(), PRICE);
    // The checkout is the subscription's, so there is one payment.
    assert_eq!(shop.all().await, [first]);

    assert_eq!(shop.plan("ann").await, (true, 1));
    assert_eq!(shop.plan_told().await.len(), 1);
    // The rest of the news changes nothing, and nobody is told again.
    ann.joined(&shop).await;
    shop.stripe
        .put(with(ann.plan("active", 0), two_things(&ann, 0)));
    shop.assert_settled().await;
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.close().await;
}

type History = Vec<(&'static str, Value)>;
/// What happened after someone joined, oldest first, and whether they have
/// access at the end of it.
type Story = fn(&Member) -> (History, bool);

fn renewal(m: &Member) -> (History, bool) {
    let history = vec![
        ("invoice.created", m.bill("draft", 1)),
        ("customer.subscription.updated", m.plan("active", 1)),
        ("payment_intent.succeeded", m.money("succeeded", 1)),
        ("invoice_payment.paid", m.applied("paid", 1)),
        ("invoice.paid", m.bill("paid", 1)),
    ];
    (history, true)
}

fn failed_renewal(m: &Member) -> (History, bool) {
    let history = vec![
        ("customer.subscription.updated", m.plan("active", 1)),
        ("invoice.finalized", m.bill("open", 1)),
        (
            "payment_intent.payment_failed",
            m.money("requires_payment_method", 1),
        ),
        ("customer.subscription.updated", m.plan("past_due", 1)),
    ];
    (history, false)
}

fn paid_after_failing(m: &Member) -> (History, bool) {
    let (mut history, _) = failed_renewal(m);
    history.remove(2);
    history.extend([
        ("payment_intent.succeeded", m.money("succeeded", 1)),
        ("invoice_payment.paid", m.applied("paid", 1)),
        ("invoice.paid", m.bill("paid", 1)),
        ("customer.subscription.updated", m.plan("active", 1)),
    ]);
    (history, true)
}

fn cancelled_after_failing(m: &Member) -> (History, bool) {
    let (mut history, _) = failed_renewal(m);
    history.extend([
        ("invoice.voided", m.bill("void", 1)),
        ("customer.subscription.deleted", m.plan("canceled", 1)),
    ]);
    (history, false)
}

fn changed_then_cancelled(m: &Member) -> (History, bool) {
    let dearer = json!({ "items": { "has_more": false, "data": [m.item("b", 0)] } });
    let leaving = json!({ "cancel_at_period_end": true, "cancel_at": starts(1) });
    let dearer = with(m.plan("active", 0), dearer);
    let history = vec![
        ("customer.subscription.updated", dearer.clone()),
        ("customer.subscription.updated", with(dearer, leaving)),
        // They think better of it, then of that.
        ("customer.subscription.updated", m.plan("active", 0)),
        ("customer.subscription.deleted", m.plan("canceled", 0)),
    ];
    (history, false)
}

fn refunded(m: &Member) -> (History, bool) {
    let (mut history, _) = renewal(m);
    let back = refund(
        &format!("re_{}", m.name),
        &m.intent_id(1),
        PRICE,
        "succeeded",
    );
    history.remove(0);
    history.push(("refund.created", back));
    (history, false)
}

fn disputed(m: &Member) -> (History, bool) {
    let (mut history, _) = renewal(m);
    let id = format!("dp_{}", m.name);
    let taken = |status| dispute(&id, &m.intent_id(1), PRICE, status);
    history.drain(..2);
    history.extend([
        ("charge.dispute.created", taken("needs_response")),
        ("charge.dispute.closed", taken("lost")),
    ]);
    // The plan moved on before any of it.
    history.insert(0, ("customer.subscription.updated", m.plan("active", 1)));
    (history, false)
}

/// Taken by a bank days later, while Stripe already says `active`.
fn slow_bank_fails_by_published_description(m: &Member) -> (History, bool) {
    let history = vec![
        ("customer.subscription.updated", m.plan("active", 1)),
        // Stripe has it, and sends no event that we take.
        ("", m.applied("open", 1)),
        ("payment_intent.processing", m.money("processing", 1)),
        ("invoice.updated", m.bill("open", 1)),
        (
            "payment_intent.payment_failed",
            m.money("requires_payment_method", 1),
        ),
    ];
    (history, false)
}

/// The last state of it, with its own IDs taken out.
fn result(view: &SubscriptionView, name: &str) -> String {
    let text = serde_json::to_string(view).unwrap();
    let mut ids = vec![view.id.0];
    ids.extend(view.latest_payment.as_ref().map(|payment| payment.id.0));
    let text = (ids.iter()).fold(text, |text, id| text.replace(&id.to_string(), "ID"));
    text.replace(name, "NAME")
}

async fn check(name: &str, story: Story) {
    let shop = Shop::open().await;
    let (history, has_access) = story(&Member::stranger("x"));
    let length = history.len();
    let mut runs: Vec<(Vec<usize>, bool)> = vec![((0..length).collect(), true)];
    runs.extend((orders(length, 60).into_iter()).map(|order| (order, false)));
    for one in 0..length {
        // Every event twice, then one of them again after all the rest.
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
        let name = format!("{name}{run}x");
        let member = shop.join(&name).await;
        assert_eq!(shop.plan(&name).await, (true, 1));
        let (history, _) = story(&member);
        if !as_it_happened {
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
            if !history[*event].0.is_empty() {
                assert_eq!(shop.deliver(&bodies[*event]).await, 200);
            }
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
        let mut view = shop.member(&member).await;
        let (_, told) = shop.plan_told().await.pop().unwrap();
        assert_eq!(told, serde_json::to_value(&view).unwrap(), "{name}");
        assert_eq!(shop.plan(&name).await.0, has_access, "{name} {order:?}");
        // An order in which Stripe had moved on already shows no step back.
        if let Some(payment) = &mut view.latest_payment {
            assert!(payment.flags.is_empty(), "{name}: {:?}", payment.flags);
            payment.objects.sort_by(|one, two| one.id().cmp(two.id()));
        }
        let result = result(&view, &name);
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

/// Every event is in the same second, too.
mod in_any_order {
    use super::check;
    stories!(
        renewal,
        failed_renewal,
        paid_after_failing,
        cancelled_after_failing,
        changed_then_cancelled,
        refunded,
        disputed,
        slow_bank_fails_by_published_description
    );
}

/// Stripe says `active` through all of this.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_renewal_that_is_not_kept_never_looks_paid() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    ann.pays(&shop, 1);
    shop.happen("invoice.paid", ann.bill("paid", 1)).await;
    shop.run_jobs().await;
    assert_eq!(shop.plan("ann").await, (true, 1));

    // Only the refund is news, and it reaches the subscription.
    let pi = ann.intent_id(1);
    for (amount, status, access) in [
        (1, "succeeded", false),
        (1, "failed", true),
        (PRICE, "pending", false),
        (PRICE, "canceled", true),
    ] {
        shop.happen("refund.updated", refund("re_1", &pi, amount, status))
            .await;
        shop.run_jobs().await;
        assert_eq!(shop.plan("ann").await.0, access, "{amount} {status}");
        let view = shop.member(&ann).await;
        assert_eq!(view.status, SubscriptionStatus::Active);
        assert_eq!(view.is_paid_up(), access);
    }
    // A late refund of an earlier month is about that month.
    let old = refund("re_0", &ann.intent_id(0), PRICE, "succeeded");
    shop.happen("refund.created", old).await;
    shop.run_jobs().await;
    assert!(shop.plan("ann").await.0);
    let (_, told) = shop.told().await.pop().unwrap();
    assert_eq!(told["subscription"]["reason"], "first");
    assert_eq!(told["refunds"].as_array().unwrap().len(), 1);

    // The next invoice, in every state that is not paid.
    for (bill, money) in [
        ("draft", "requires_payment_method"),
        ("open", "requires_payment_method"),
        ("open", "processing"),
        ("open", "requires_action"),
        ("uncollectible", "requires_payment_method"),
        ("void", "canceled"),
        ("a_new_word", "requires_payment_method"),
    ] {
        shop.stripe.put(ann.plan("active", 2));
        shop.stripe.put(ann.money(money, 2));
        shop.stripe.put(ann.applied("open", 2));
        shop.happen("invoice.updated", ann.bill(bill, 2)).await;
        shop.run_jobs().await;
        assert!(!shop.member(&ann).await.is_paid_up(), "{bill} {money}");
        assert!(!shop.plan("ann").await.0, "{bill} {money}");
    }
    shop.close().await;
}

/// Neither of the two events below names the subscription, or says anything
/// that a stored invoice would show.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_earlier_invoice_for_the_same_time_still_counts_by_published_description() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    // The renewal is not paid, and then a small change is.
    let change = |total: i64| {
        with(
            ann.bill("paid", 1),
            json!({ "id": "in_change", "total": total, "billing_reason": "subscription_update",
                "lines": { "data": [{ "id": "il_c", "parent": { "type": "invoice_item_details" },
                    "period": { "start": starts(1) + 600, "end": starts(2) } }] } }),
        )
    };
    shop.happen("invoice.finalized", ann.bill("open", 1)).await;
    let latest = json!({ "latest_invoice": "in_change" });
    shop.stripe.put(intent("pi_change", "succeeded", 50));
    shop.stripe.put(applied("in_change", "pi_change", "paid"));
    shop.stripe.put(change(50));
    let changed = with(ann.plan("active", 1), latest);
    shop.happen("customer.subscription.updated", changed.clone())
        .await;
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    assert!(view.earlier_unpaid && !view.is_paid_up());
    let latest = view.latest_payment.unwrap();
    assert_eq!(
        latest.subscription.as_ref().unwrap().reason,
        BillingReason::Change
    );
    assert!(latest.is_settled());
    assert!(!shop.plan("ann").await.0);

    // It is paid, then given back.
    shop.stripe.put(ann.money("succeeded", 1));
    shop.stripe.put(ann.applied("paid", 1));
    shop.happen("invoice.paid", ann.bill("paid", 1)).await;
    shop.run_jobs().await;
    assert!(shop.plan("ann").await.0);
    let back = refund("re_1", &ann.intent_id(1), PRICE, "succeeded");
    shop.happen("refund.created", back).await;
    shop.run_jobs().await;
    assert!(!shop.plan("ann").await.0);
    shop.assert_settled().await;

    // Next month is for another time.
    ann.pays(&shop, 2);
    shop.happen("invoice.paid", ann.bill("paid", 2)).await;
    shop.run_jobs().await;
    assert!(shop.member(&ann).await.is_paid_up());
    shop.close().await;
}

/// An invoice of theirs made at some time, for a period that is now theirs.
async fn billed_at(
    shop: &Shop,
    member: &Member,
    (id, status, reason): (&str, &str, &str),
    (from, until): (i64, i64),
    made: i64,
) {
    billed(shop, member, (id, status, reason), (from, until), json!({})).await;
    let mut objects = shop.stripe.objects();
    let mut bill = objects.remove(id).unwrap();
    bill["created"] = json!(made);
    shop.happen("invoice.updated", bill).await;
    shop.run_jobs().await;
}

/// An invoice of theirs, paid if there is money, and now the latest.
async fn billed(
    shop: &Shop,
    member: &Member,
    (id, status, reason): (&str, &str, &str),
    (from, until): (i64, i64),
    plan: Value,
) {
    // Within the month they joined, a change is for part of it.
    let is_part = from == starts(0);
    let line = json!({ "id": format!("il_{id}"), "period": { "start": from, "end": until },
        "parent": { "type": "subscription_item_details",
            "subscription_item_details": { "proration": is_part } } });
    let bill = with(
        member.bill(status, 0),
        json!({ "id": id, "created": from, "billing_reason": reason,
            "lines": { "data": [line] } }),
    );
    if status == "paid" {
        let pi = format!("pi_{id}");
        shop.stripe.put(intent(&pi, "succeeded", PRICE));
        shop.stripe.put(applied(id, &pi, "paid"));
    }
    let item = with(
        member.item("a", 0),
        // The seller may choose an ID.
        json!({ "price": { "id": "gold-monthly" }, "current_period_start": from, "current_period_end": until }),
    );
    let now = json!({ "latest_invoice": id, "items": { "has_more": false, "data": [item] } });
    shop.stripe
        .put(with(with(member.plan("active", 0), now), plan));
    shop.happen("invoice.updated", bill).await;
    shop.run_jobs().await;
}

/// Stripe keeps the plan as it was until the change is paid for, and voids the
/// invoice if it never is.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_change_that_nobody_paid_for_takes_nothing_away() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    let month = (starts(0), starts(1));
    let change = |status| ("in_up", status, "subscription_update");
    let waits = json!({ "pending_update": { "expires_at": starts(1) } });
    for (status, plan, access) in [
        ("open", waits, true),
        // Made at once, and owed.
        ("open", json!({}), false),
        ("void", json!({}), true),
    ] {
        billed(&shop, &ann, change(status), month, plan).await;
        let view = shop.member(&ann).await;
        assert_eq!(
            (view.is_paid_up(), shop.plan("ann").await.0),
            (access, access)
        );
        let latest = view.latest_payment.unwrap().subscription.unwrap();
        assert_eq!(latest.reason == BillingReason::Change, !access, "{status}");
    }
    // A renewal that is void was never paid.
    shop.happen("invoice.voided", ann.bill("void", 1)).await;
    shop.happen("customer.subscription.updated", ann.plan("active", 1))
        .await;
    shop.run_jobs().await;
    assert!(!shop.plan("ann").await.0);
    shop.assert_settled().await;
    shop.close().await;
}

/// They leave a yearly plan and get the rest of the money back, or the other way
/// about.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn money_back_for_a_plan_they_left_is_not_about_the_new_one() {
    let shop = Shop::open().await;
    for (name, old, new) in [("ann", 12, 1), ("bob", 1, 12)] {
        let member = shop.join(name).await;
        let part = 86_400 * 3;
        let old = (starts(1), starts(1 + old));
        let new = (starts(1) + part, starts(1 + new) + part);
        let [first, second] = ["old", "new"].map(|id| format!("in_{name}_{id}"));
        for (id, time) in [(&first, old), (&second, new)] {
            let bill = (id.as_str(), "paid", "subscription_update");
            billed(&shop, &member, bill, time, json!({})).await;
        }
        for (invoice, access) in [(first, true), (second, false)] {
            let back = refund(
                &format!("re_{invoice}"),
                &format!("pi_{invoice}"),
                PRICE,
                "succeeded",
            );
            shop.happen("refund.created", back).await;
            shop.run_jobs().await;
            assert_eq!(shop.plan(name).await.0, access, "{invoice}");
        }
    }
    shop.assert_settled().await;
    shop.close().await;
}

/// The first payment may be for part of a month, and a paid change can be taken
/// back. Neither is forgotten once a later change fails.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_change_that_fails_hides_nothing_that_was_paid_before() {
    let shop = Shop::open().await;
    let ann = shop.invite("ann", None).await;
    let month = (starts(0), starts(1));
    let waits = json!({ "pending_update": { "expires_at": starts(1) } });
    let first = ("in_first", "paid", "subscription_create");
    let dearer = ("in_dearer", "paid", "subscription_update");
    let failed = ("in_failed", "open", "subscription_update");
    billed(&shop, &ann, first, month, json!({})).await;
    billed(&shop, &ann, failed, month, waits.clone()).await;
    assert!(shop.plan("ann").await.0);

    billed(&shop, &ann, dearer, month, json!({})).await;
    let taken = dispute("dp_1", "pi_in_dearer", PRICE, "needs_response");
    shop.happen("charge.dispute.created", taken).await;
    shop.run_jobs().await;
    assert!(!shop.plan("ann").await.0);
    billed(&shop, &ann, failed, month, waits).await;
    assert!(!shop.plan("ann").await.0);
    shop.close().await;
}

/// Stripe made the change at once, and nobody paid for it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_void_move_to_a_year_is_not_forgotten() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    let year = (starts(1), starts(13));
    for (bill, access) in [
        (("in_year", "void", "subscription_update"), false),
        (("in_small", "paid", "subscription_update"), false),
        (("in_again", "paid", "manual"), true),
    ] {
        billed(&shop, &ann, bill, year, json!({})).await;
        assert_eq!(shop.plan("ann").await.0, access, "{}", bill.0);
    }
    shop.close().await;
}

/// The renewal was paid before they moved up, so it does not pay for the move.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_void_upgrade_is_not_hidden_by_the_renewal_before_it() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    ann.pays(&shop, 1);
    shop.happen("invoice.paid", ann.bill("paid", 1)).await;
    shop.run_jobs().await;
    assert!(shop.plan("ann").await.0);
    for (bill, made, access) in [
        (("in_up", "void", "subscription_update"), 600, false),
        (("in_again", "paid", "manual"), 900, true),
    ] {
        let month = (starts(1), starts(2));
        billed_at(&shop, &ann, bill, month, starts(1) + made).await;
        assert_eq!(shop.plan("ann").await.0, access, "{}", bill.0);
    }
    shop.close().await;
}

/// Stripe credits them for the rest of a year they never paid for, and marks the
/// first month as paid with it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn leaving_a_plan_they_owe_for_is_not_paying_for_it() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    let year = ("in_year", "open", "subscription_cycle");
    billed(&shop, &ann, year, (starts(1), starts(13)), json!({})).await;
    assert!(!shop.plan("ann").await.0);
    let part = 86_400 * 5;
    let month = (starts(1) + part, starts(2) + part);
    let change = ("in_month", "paid", "subscription_update");
    billed(&shop, &ann, change, month, json!({})).await;
    let view = shop.member(&ann).await;
    assert!(view.earlier_unpaid && view.latest_payment.unwrap().is_settled());
    assert!(!shop.plan("ann").await.0);
    // Staff write the year off.
    let void = with(
        ann.bill("void", 0),
        json!({ "id": "in_year", "created": starts(1), "billing_reason": "subscription_cycle",
            "lines": { "data": [with(line(1), json!({ "period":
                { "start": starts(1), "end": starts(13) } }))] } }),
    );
    shop.happen("invoice.voided", void).await;
    shop.run_jobs().await;
    assert!(shop.plan("ann").await.0);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_void_renewal_is_unpaid_until_another_replaces_it() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    shop.happen("invoice.voided", ann.bill("void", 1)).await;
    let small = with(
        ann.bill("paid", 1),
        json!({ "id": "in_small", "total": 50, "billing_reason": "subscription_update",
            "created": starts(1) + 600, "lines": { "data": [{ "id": "il_s",
                "period": { "start": starts(1) + 600, "end": starts(2) },
                "parent": { "type": "invoice_item_details" } }] } }),
    );
    // Collected by hand for part of the month.
    let part = with(
        small.clone(),
        json!({ "id": "in_part", "billing_reason": "manual" }),
    );
    // Staff made it, then thought better of it.
    let mistake = with(
        part.clone(),
        json!({ "id": "in_mistake", "status": "void" }),
    );
    let again = with(
        ann.bill("paid", 1),
        json!({ "id": "in_again", "billing_reason": "manual", "created": starts(1) + 300 }),
    );
    for (bill, access) in [
        (small, false),
        (part, false),
        (again, true),
        (mistake, true),
    ] {
        let id = bill["id"].as_str().unwrap().to_owned();
        let taken = bill["total"].as_i64().unwrap();
        let pi = format!("pi_{id}");
        shop.stripe.put(intent(&pi, "succeeded", taken));
        shop.stripe.put(applied(&id, &pi, "paid"));
        let latest = json!({ "latest_invoice": &id });
        shop.stripe.put(with(ann.plan("active", 1), latest));
        shop.happen("invoice.paid", bill).await;
        shop.run_jobs().await;
        assert_eq!(shop.member(&ann).await.is_paid_up(), access, "{id}");
        assert_eq!(shop.plan("ann").await.0, access, "{id}");
    }
    // Stripe may still call the void one the latest. A draft with nothing on it,
    // from long ago, is about no time at all.
    let draft = with(
        ann.bill("draft", 0),
        json!({ "id": "in_draft", "billing_reason": "manual", "lines": { "data": [] } }),
    );
    shop.happen("invoice.created", draft).await;
    shop.happen("customer.subscription.updated", ann.plan("active", 1))
        .await;
    shop.run_jobs().await;
    assert!(shop.plan("ann").await.0);
    shop.assert_settled().await;
    shop.close().await;
}

/// Stripe bills some plans only after the first period, and makes no invoice
/// before that.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_not_billed_yet_owes_nothing() {
    let shop = Shop::open().await;
    let ann = shop.invite("ann", None).await;
    for (status, access) in [("incomplete", false), ("active", true)] {
        let none = json!({ "latest_invoice": null });
        let now = with(ann.plan(status, 0), none);
        shop.happen("customer.subscription.updated", now).await;
        shop.run_jobs().await;
        assert_eq!(shop.member(&ann).await.is_paid_up(), access);
        assert_eq!(shop.plan("ann").await.0, access);
    }
    let waits = json!({ "pending_update": { "expires_at": starts(1) } });
    let failed = ("in_up", "open", "subscription_update");
    billed(&shop, &ann, failed, (starts(0), starts(1)), waits).await;
    assert!(shop.plan("ann").await.0);
    shop.happen("invoice.finalized", ann.bill("open", 1)).await;
    shop.happen("customer.subscription.updated", ann.plan("active", 1))
        .await;
    shop.run_jobs().await;
    assert!(!shop.plan("ann").await.0);
    shop.close().await;
}

/// We hear of one only after a renewal that failed. All that counts is read.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_unpaid_renewal_from_before_we_knew_it_counts() {
    let shop = Shop::open().await;
    shop.stripe.set_page(1);
    let ann = Member::stranger("ann");
    ann.pays(&shop, 0);
    let month = (starts(1), starts(2));
    shop.stripe.put(with(
        ann.bill("open", 1),
        // The credit for the old plan runs longer than what the new one costs.
        json!({ "lines": { "data": [line(1), { "id": "il_credit",
            "period": { "start": starts(1), "end": starts(9) },
            "parent": { "type": "subscription_item_details",
                "subscription_item_details": { "proration": true } } }] } }),
    ));
    let change = ("in_change", "paid", "subscription_update");
    billed(&shop, &ann, change, month, json!({})).await;
    let view = shop.subs().await.remove(0);
    assert!(view.latest_payment.as_ref().unwrap().status == PaymentStatus::Paid);
    assert!(view.earlier_unpaid && !view.is_paid_up());
    let renewal = shop.all().await.into_iter().find(|payment| {
        let link = payment.subscription.as_ref().unwrap();
        link.reason == BillingReason::Renewal
    });
    let link = renewal.unwrap().subscription.unwrap();
    assert_eq!(seconds(link.period_end), Some(starts(2)));
    // Last month is not about now, so nobody asked for it.
    assert_eq!(shop.all().await.len(), 2);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_paused_one_is_not_paid_up() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    for (status, access) in [("paused", false), ("active", true)] {
        shop.happen("customer.subscription.updated", ann.plan(status, 0))
            .await;
        shop.run_jobs().await;
        assert_eq!(shop.member(&ann).await.is_paid_up(), access);
        assert_eq!(shop.plan("ann").await.0, access);
    }
    shop.close().await;
}

/// Stripe marks an invoice too small to charge as paid, and adds it to what the
/// customer owes. The next one collects it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_invoice_too_small_to_charge_by_published_description() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    let small = json!({ "total": 20, "starting_balance": 0, "ending_balance": 20 });
    shop.stripe.put(ann.plan("active", 1));
    shop.happen("invoice.paid", with(ann.bill("paid", 1), small))
        .await;
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    let payment = view.latest_payment.as_ref().unwrap();
    assert_eq!(payment.expected.as_ref().unwrap().amount(), 0);
    assert!(view.is_paid_up() && flags(&view).is_empty());

    let collects = json!({ "starting_balance": 20, "ending_balance": 0 });
    shop.stripe.put(ann.plan("active", 2));
    shop.stripe.put(ann.applied("paid", 2));
    for (taken, paid_up) in [(PRICE, false), (PRICE + 20, true)] {
        shop.stripe
            .put(intent(&ann.intent_id(2), "succeeded", taken));
        let bill = with(ann.bill("paid", 2), collects.clone());
        shop.happen("invoice.paid", bill).await;
        shop.run_jobs().await;
        assert_eq!(shop.member(&ann).await.is_paid_up(), paid_up);
    }
    shop.close().await;
}

/// Free for a month, then paid by invoice: `active` before anything is paid.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn active_is_not_paid_by_published_description() {
    let shop = Shop::open().await;
    let ann = shop.invite("ann", None).await;
    shop.stripe.put(ann.checked_out());
    shop.stripe
        .put(with(ann.bill("paid", 0), json!({ "total": 0 })));
    shop.happen("customer.subscription.created", ann.plan("trialing", 0))
        .await;
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    assert_eq!(view.status, SubscriptionStatus::Trialing);
    assert!(view.is_paid_up() && shop.plan("ann").await.0);

    let by_invoice = json!({ "collection_method": "send_invoice" });
    shop.stripe.put(ann.bill("open", 1));
    shop.happen(
        "customer.subscription.updated",
        with(ann.plan("active", 1), by_invoice),
    )
    .await;
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    assert_eq!(view.status, SubscriptionStatus::Active);
    assert_eq!(view.latest_payment.unwrap().status, PaymentStatus::Open);
    assert!(!shop.plan("ann").await.0);
    shop.close().await;
}

/// Stripe does not promise `cancel_at` for one that ends with its period.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn when_it_will_end_is_worked_out_by_published_description() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    for (change, ends) in [
        (json!({ "cancel_at_period_end": true }), Some(starts(1))),
        (json!({}), None),
        (json!({ "cancel_at": starts(3) }), Some(starts(3))),
    ] {
        shop.happen(
            "customer.subscription.updated",
            with(ann.plan("active", 0), change),
        )
        .await;
        shop.run_jobs().await;
        assert_eq!(seconds(shop.member(&ann).await.cancel_at), ends);
        let (_, told) = shop.plan_told().await.pop().unwrap();
        assert_eq!(told["cancel_at"].is_null(), ends.is_none());
    }
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_new_word_or_a_step_back_gives_nothing() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    for word in ["a_new_word", "never_started", "expected"] {
        shop.happen("customer.subscription.updated", ann.plan(word, 0))
            .await;
        shop.run_jobs().await;
        let view = shop.member(&ann).await;
        assert_eq!(view.status, SubscriptionStatus::Unknown, "{word}");
        assert_eq!(flags(&view), ["unknown_status"]);
        assert!(!shop.plan("ann").await.0);
    }
    assert_eq!(shop.alerts.take(), ["payments.unknown_status"]);

    shop.happen("customer.subscription.deleted", ann.plan("canceled", 0))
        .await;
    shop.run_jobs().await;
    assert!(flags(&shop.member(&ann).await).is_empty());
    shop.happen("customer.subscription.updated", ann.plan("active", 0))
        .await;
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    assert_eq!(view.status, SubscriptionStatus::Canceled);
    assert!(view.ended_at.is_some());
    assert_eq!(flags(&view), ["goes_backwards"]);
    assert!(!shop.plan("ann").await.0);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_that_nobody_knows_is_kept_and_matched_later() {
    let shop = Shop::open().await;
    let ann = Member::stranger("ann");
    ann.joined(&shop).await;
    let found = shop.subs().await.remove(0);
    assert_eq!(flags(&found), ["unmatched"]);
    let payment = found.latest_payment.as_ref().unwrap();
    assert_eq!(
        (payment.record.as_ref(), payment.is_settled()),
        (None, false)
    );
    let mut alerts = shop.alerts.take();
    alerts.sort_unstable();
    assert_eq!(alerts, ["payments.unmatched"; 2]);

    // The plan has a subscription already. Nobody pays for two unawares.
    let bob = shop.join("bob").await;
    let matching = |name: &'static str| {
        let payments = &shop.payments;
        async move {
            payments
                .match_subscription(found.id, plan(name), None, staff(), "they rang")
                .await
        }
    };
    assert_eq!(
        matching("bob").await.unwrap_err().code(),
        "payments.record_busy"
    );
    matching("ann").await.unwrap();
    assert_eq!(
        matching("ann").await.unwrap_err().code(),
        "payments.already_matched"
    );
    let view = shop.sub(found.id).await;
    assert!(flags(&view).is_empty() && view.is_paid_up());
    assert!(view.latest_payment.unwrap().is_settled());
    assert_eq!(shop.plan("ann").await, (true, 1));

    // A renewal belongs to it too.
    ann.pays(&shop, 1);
    shop.happen("invoice.paid", ann.bill("paid", 1)).await;
    shop.run_jobs().await;
    assert_eq!(shop.subs().await.len(), 2);
    let payments = shop.all().await;
    assert!(payments.iter().all(crate::PaymentView::is_settled));
    assert!(shop.member(&bob).await.is_paid_up());
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.close().await;
}

/// The product may ask for one of its invoices as a payment of its own.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_payment_the_product_asked_for_keeps_its_record() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    let mut new = super::shop::expected("o1", PRICE);
    new.record = super::shop::order("o1");
    let id = shop.try_expect(new).await.unwrap();
    shop.payments.may_ask(id).await.unwrap();
    let ours = json!({ "metadata": { "underlay_payment_id": id.to_string() } });
    shop.stripe.put(ann.plan("active", 1));
    shop.stripe.put(ann.money("succeeded", 1));
    shop.stripe.put(ann.applied("paid", 1));
    shop.happen("invoice.paid", with(ann.bill("paid", 1), ours))
        .await;
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    let latest = view.latest_payment.as_ref().unwrap();
    assert_eq!((latest.id, view.is_paid_up()), (id, true));
    assert_eq!(latest.record.as_ref().unwrap().id(), "o1");
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_subscription_invoice_marked_uncollectible_tells_the_subscription_hook() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    assert!(shop.member(&ann).await.is_paid_up());

    // Renewal opens first: latest_payment is open and not uncollectible.
    shop.stripe.put(ann.plan("active", 1));
    shop.stripe.put(ann.money("requires_payment_method", 1));
    shop.stripe.put(ann.applied("open", 1));
    assert_eq!(
        shop.happen("invoice.finalized", ann.bill("open", 1)).await,
        200
    );
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    let latest = view.latest_payment.as_ref().unwrap();
    assert_eq!(
        (latest.status, latest.uncollectible),
        (PaymentStatus::Open, false)
    );
    assert!(!view.is_paid_up());
    let plan_told = shop.plan_told().await.len();

    // Renewal is marked uncollectible: status stays open, latest_payment.uncollectible
    // becomes true, subscription_changed is called, is_paid_up() stays false, no alert/flag.
    assert_eq!(
        shop.happen("invoice.marked_uncollectible", ann.bill("uncollectible", 1))
            .await,
        200
    );
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    let latest = view.latest_payment.as_ref().unwrap();
    assert_eq!(
        (latest.status, latest.uncollectible),
        (PaymentStatus::Open, true)
    );
    assert!(latest.flags.is_empty() && view.flags.is_empty(), "{view:?}");
    assert!(!view.is_paid_up());
    assert_eq!(shop.alerts.take(), [""; 0]);
    let calls = shop.plan_told().await;
    assert_eq!(calls.len(), plan_told + 1);
    assert_eq!(calls.last().unwrap().1["latest_payment"]["status"], "open");
    assert_eq!(
        calls.last().unwrap().1["latest_payment"]["uncollectible"],
        true
    );

    // Repeating or reordering the finalized event changes nothing.
    assert_eq!(
        shop.send("invoice.marked_uncollectible", ann.bill("uncollectible", 1))
            .await,
        200
    );
    assert_eq!(
        shop.send("invoice.finalized", ann.bill("open", 1)).await,
        200
    );
    shop.run_jobs().await;
    assert_eq!(shop.plan_told().await.len(), plan_told + 1);

    // Paid afterwards: clears uncollectible, tells subscription_changed, is_paid_up() is true.
    ann.pays(&shop, 1);
    assert_eq!(shop.happen("invoice.paid", ann.bill("paid", 1)).await, 200);
    shop.run_jobs().await;
    let view = shop.member(&ann).await;
    let latest = view.latest_payment.as_ref().unwrap();
    assert_eq!(
        (latest.status, latest.uncollectible),
        (PaymentStatus::Paid, false)
    );
    assert!(view.is_paid_up() && latest.flags.is_empty(), "{view:?}");
    assert!(shop.plan("ann").await.0);
    let calls = shop.plan_told().await;
    assert_eq!(calls.len(), plan_told + 2);
    assert_eq!(calls.last().unwrap().1["latest_payment"]["status"], "paid");
    assert_eq!(
        calls.last().unwrap().1["latest_payment"]["uncollectible"],
        false
    );
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.assert_settled().await;
    shop.close().await;
}
