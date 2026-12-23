//! Asking for money: once for each record, whatever else is going on.

use chrono::{Duration, Utc};
use serde_json::json;

use super::main_account;
use super::objects::{applied, intent, invoice, session, with};
use super::shop::{expected, flags, gbp, kept, order, paid_session, restored, staff, Shop};
use crate::{
    AmountRule, Asked, ObjectKind, PaymentError, PaymentId, PaymentStatus, RecordRef, StripeObject,
};

const HOURS_AGO: &str = "UPDATE payment.payment SET created_at = created_at - interval '1 hour',
     asked_at = asked_at - interval '1 hour'";

async fn age(shop: &Shop, hours: usize) {
    for _ in 0..hours {
        shop.sql(HOURS_AGO).await;
    }
}

async fn cancel(shop: &Shop, id: PaymentId) -> crate::PaymentResult<()> {
    let mut tx = shop.pool().begin().await.unwrap();
    let result = shop.payments.cancel_expected(&mut tx, id).await;
    // A refusal leaves the product's transaction usable.
    tx.commit().await.unwrap();
    result
}

fn checkout(id: &str) -> StripeObject {
    StripeObject::new(ObjectKind::CheckoutSession, id).unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn two_tabs_share_one_payment_and_one_checkout() {
    let shop = std::sync::Arc::new(Shop::open().await);
    let tabs: Vec<_> = (0..8)
        .map(|_| {
            let shop = shop.clone();
            tokio::spawn(async move {
                let id = shop.expect("o1").await;
                shop.payments
                    .may_ask(id)
                    .await
                    .unwrap()
                    .for_call("checkout")
                    .unwrap()
            })
        })
        .collect();
    let mut keys = Vec::new();
    for tab in tabs {
        keys.push(tab.await.unwrap());
    }
    keys.dedup();
    assert_eq!(keys.len(), 1);
    assert_eq!(shop.all().await.len(), 1);
    // Another purpose is another payment, for the same order.
    let mut deposit = expected("o1", 5000);
    deposit.record = order("o1").with_purpose("deposit").unwrap();
    let deposit = shop.try_expect(deposit).await.unwrap();
    let deposit = shop.payments.may_ask(deposit).await.unwrap();
    assert_ne!(deposit.for_call("checkout").unwrap(), keys[0]);
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_new_price_replaces_only_what_nobody_was_asked_for() {
    let shop = Shop::open().await;
    let old = shop.expect("o1").await;
    let new = shop.try_expect(expected("o1", 6000)).await.unwrap();
    assert_ne!(old, new);
    // The tab with the old price gets no checkout.
    assert!(matches!(
        shop.payments.may_ask(old).await,
        Err(PaymentError::Ended)
    ));
    shop.payments.may_ask(new).await.unwrap();
    let again = shop.try_expect(expected("o1", 7000)).await;
    assert!(matches!(again, Err(PaymentError::ExpectedDiffers)));
    let person = shop.new_person().await;
    let mut theirs = expected("o1", 6000);
    theirs.person = Some(person);
    let theirs = shop.try_expect(theirs).await;
    assert!(matches!(theirs, Err(PaymentError::ExpectedDiffers)));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_paid_order_is_asked_for_again_only_on_purpose() {
    let shop = Shop::open().await;
    let first = shop.checkout("o1", "cs_1").await;
    shop.pay(first, "cs_1", "pi_1").await;
    assert!(matches!(
        shop.payments.may_ask(first).await,
        Err(PaymentError::AlreadyPaid)
    ));
    let again = shop.try_expect(expected("o1", 5000)).await;
    assert!(matches!(again, Err(PaymentError::AlreadyPaid)));

    let mut new = expected("o1", 5000);
    new.asks_again = true;
    let second = shop.try_expect(new).await.unwrap();
    shop.payments.may_ask(second).await.unwrap();
    shop.stripe.put(session("cs_2", Some(&second.to_string())));
    shop.pay(second, "cs_2", "pi_2").await;
    for id in [first, second] {
        let view = shop.view(id).await;
        assert!(view.is_settled() && view.flags.is_empty(), "{view:?}");
    }
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn keys_run_out_before_stripe_forgets_them() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    let key = shop.payments.may_ask(id).await.unwrap();
    let now = Utc::now();
    assert!(key
        .for_call_at("checkout", now + Duration::minutes(22 * 60))
        .is_ok());
    let late = key.for_call_at("checkout", now + Duration::minutes(23 * 60 + 1));
    assert!(matches!(late, Err(PaymentError::AskExpired)));

    age(&shop, 19).await;
    let again = shop.payments.may_ask(id).await.unwrap();
    assert_eq!(
        again.for_call("checkout").unwrap(),
        key.for_call("checkout").unwrap()
    );
    age(&shop, 2).await;
    assert!(matches!(
        shop.payments.may_ask(id).await,
        Err(PaymentError::LookFirst)
    ));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_slow_bank_payment_refuses_a_second_ask_all_week() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(intent("pi_1", "processing", 0));
    let waiting = with(
        paid_session("cs_1", &id, "pi_1"),
        json!({ "payment_status": "unpaid" }),
    );
    shop.happen("checkout.session.completed", waiting).await;
    shop.run_jobs().await;
    for _ in 0..7 {
        assert!(matches!(
            shop.payments.may_ask(id).await,
            Err(PaymentError::Processing)
        ));
        assert_eq!(shop.expect("o1").await, id);
        assert_eq!(
            shop.find_asked(id).await,
            Asked::Now(PaymentStatus::Processing)
        );
        assert!(matches!(
            cancel(&shop, id).await,
            Err(PaymentError::LookFirst)
        ));
        age(&shop, 24).await;
    }
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn find_asked_finds_a_checkout_nobody_attached() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    assert_eq!(shop.find_asked(id).await, Asked::Now(PaymentStatus::Open));
    shop.payments.may_ask(id).await.unwrap();
    // The worker stopped between asking Stripe and `attach`. Ours is on the last
    // page, among checkouts of other people.
    let recent = json!({ "created": Utc::now().timestamp() });
    let ours = with(session("cs_ours", Some(&id.to_string())), recent.clone());
    shop.stripe.put(ours);
    for other in 0..7 {
        shop.stripe
            .put(with(session(&format!("cs_x{other}"), None), recent.clone()));
    }
    shop.stripe.set_page(3);
    // A list that stops half-way proves nothing.
    let since = "/v1/checkout/sessions?limit=100&created[gte]=";
    let created: i64 =
        sqlx::query_scalar("SELECT extract(epoch FROM created_at)::bigint FROM payment.payment")
            .fetch_one(shop.pool())
            .await
            .unwrap();
    for second in [created - 3600, created - 3601] {
        let page_two = format!("{since}{second}&starting_after=cs_x4");
        shop.stripe
            .play(&page_two, crate::testing::Play::Reply(500, "{}".into()));
    }
    let half = shop.payments.find_asked(id).await;
    assert!(matches!(half, Err(PaymentError::StripeUnclear)), "{half:?}");
    assert_eq!(shop.view(id).await.objects, []);

    shop.stripe.set_page(100);
    assert_eq!(shop.find_asked(id).await, Asked::Live(checkout("cs_ours")));
    assert_eq!(shop.view(id).await.objects, [checkout("cs_ours")]);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn nothing_found_ends_the_payment_only_after_a_day() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    assert!(matches!(shop.find_asked(id).await, Asked::WaitUntil(_)));
    age(&shop, 23).await;
    assert!(matches!(shop.find_asked(id).await, Asked::WaitUntil(_)));
    age(&shop, 1).await;
    assert_eq!(shop.find_asked(id).await, Asked::Now(PaymentStatus::Ended));
    let next = shop.expect("o1").await;
    assert_ne!(next, id);

    // The call arrives after all. It is never lost, and never sent back to `open`.
    shop.happen(
        "payment_intent.created",
        with(
            intent("pi_1", "requires_action", 0),
            json!({ "metadata": { "underlay_payment_id": id.to_string() } }),
        ),
    )
    .await;
    shop.run_jobs().await;
    let view = shop.view(id).await;
    assert_eq!(
        (view.status, flags(&view)),
        (PaymentStatus::Ended, vec!["goes_backwards".into()])
    );
    let pi = StripeObject::new(ObjectKind::PaymentIntent, "pi_1").unwrap();
    assert_eq!(shop.find_asked(id).await, Asked::Live(pi));
    shop.close().await;
}

/// Apps leave recovery links off. If one is on, an expired checkout has ended,
/// and money that comes through its link is still ours to report.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn money_through_a_recovery_link_is_kept_and_alerts_by_published_description() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    let link = json!({ "recovery": { "enabled": true, "url": "x",
        "expires_at": Utc::now().timestamp() + 86_400 } });
    let expired = with(
        session("cs_1", Some(&id.to_string())),
        json!({ "status": "expired", "after_expiration": link }),
    );
    shop.happen("checkout.session.expired", expired).await;
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.status, PaymentStatus::Ended);
    let again = shop.checkout("o1", "cs_2").await;
    shop.pay(again, "cs_2", "pi_2").await;
    shop.alerts.take();

    // Its checkout may or may not carry our ID.
    for (cs, pi, metadata, flag) in [
        ("cs_3", "pi_3", json!({}), "unmatched"),
        (
            "cs_4",
            "pi_4",
            json!({ "underlay_payment_id": id.to_string() }),
            "paid_twice",
        ),
    ] {
        shop.stripe.put(intent(pi, "succeeded", 5000));
        let recovered = with(
            paid_session(cs, &id, pi),
            json!({ "metadata": metadata, "recovered_from": "cs_1" }),
        );
        shop.happen("checkout.session.completed", recovered).await;
        shop.run_jobs().await;
        let views = shop.all().await;
        let mut found = views
            .iter()
            .filter(|view| view.objects.contains(&checkout(cs)));
        let view = found.next().unwrap();
        assert_eq!((view.status, kept(view)), (PaymentStatus::Paid, 5000));
        assert_eq!(flags(view), [flag]);
        assert!(shop
            .alerts
            .take()
            .contains(&format!("payments.{flag}").as_str()));
    }
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.assert_settled().await;
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_declined_payment_is_cancelled_and_asked_for_again() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    let key = shop
        .payments
        .may_ask(id)
        .await
        .unwrap()
        .for_call("pay")
        .unwrap();
    let declined = intent("pi_1", "requires_payment_method", 0);
    shop.stripe.put(declined.clone());
    shop.attach(id, ObjectKind::PaymentIntent, "pi_1")
        .await
        .unwrap();
    shop.run_jobs().await;
    assert!(matches!(
        shop.try_expect(expected("o1", 6000)).await,
        Err(PaymentError::ExpectedDiffers)
    ));
    shop.stripe
        .put(with(declined, json!({ "status": "canceled" })));
    let view = shop
        .payments
        .refresh(id, staff(), "it was declined")
        .await
        .unwrap();
    assert_eq!(view.status, PaymentStatus::Ended);
    let next = shop.expect("o1").await;
    let new = shop
        .payments
        .may_ask(next)
        .await
        .unwrap()
        .for_call("pay")
        .unwrap();
    assert_ne!(key, new);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn cancelling_and_asking_at_once_never_does_both() {
    let shop = std::sync::Arc::new(Shop::open().await);
    for round in 0..15 {
        let id = shop.expect(&format!("o{round}")).await;
        let asking = {
            let shop = shop.clone();
            tokio::spawn(async move { shop.payments.may_ask(id).await })
        };
        let cancelled = cancel(&shop, id).await;
        let asked = asking.await.unwrap();
        match (&cancelled, &asked) {
            (Ok(()), Err(PaymentError::Ended)) | (Err(PaymentError::LookFirst), Ok(_)) => {}
            both => panic!("{both:?}"),
        }
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn money_found_at_stripe_is_matched_and_then_blocks_another_ask() {
    let shop = Shop::open().await;
    shop.happen("invoice.finalized", invoice("in_1", "open", None))
        .await;
    shop.happen("payment_intent.processing", intent("pi_1", "processing", 0))
        .await;
    shop.run_jobs().await;
    let mut alerts = shop.alerts.take();
    alerts.sort_unstable();
    assert_eq!(alerts, ["payments.unmatched"; 2]);
    for view in shop.all().await {
        let name = format!("o-{}", view.objects[0].id());
        let (id, amount) = (view.id, gbp(5000, AmountRule::Exact));
        // One that nobody was asked for gives way.
        let unasked = shop.expect(&name).await;
        let matched = |record: RecordRef| {
            shop.payments
                .match_record(id, record, amount.clone(), None, staff(), "they rang")
        };
        matched(order(&name)).await.unwrap();
        assert_eq!(shop.view(unasked).await.status, PaymentStatus::Ended);
        assert!(shop.view(id).await.flags.is_empty());

        let twice = matched(order("other")).await;
        assert!(matches!(twice, Err(PaymentError::AlreadyMatched)));
        let dearer = shop.try_expect(expected(&name, 6000)).await;
        assert!(matches!(dearer, Err(PaymentError::ExpectedDiffers)));
        assert!(matches!(
            cancel(&shop, id).await,
            Err(PaymentError::LookFirst)
        ));
        assert_eq!(shop.expect(&name).await, id);
        let ask = shop.payments.may_ask(id).await;
        assert!(matches!(
            ask,
            Err(PaymentError::LookFirst | PaymentError::Processing)
        ));
    }
    // An order that may still be paid is not taken over.
    let busy = shop.checkout("busy", "cs_1").await;
    shop.happen(
        "payment_intent.succeeded",
        intent("pi_2", "succeeded", 5000),
    )
    .await;
    shop.run_jobs().await;
    let views = shop.all().await;
    let found = views.iter().find(|view| view.record.is_none()).unwrap().id;
    let matching = || {
        let amount = gbp(5000, AmountRule::Exact);
        shop.payments
            .match_record(found, order("busy"), amount, None, staff(), "they rang")
    };
    assert!(matches!(matching().await, Err(PaymentError::RecordBusy)));
    // One that is paid already is matched, and both are flagged.
    shop.pay(busy, "cs_1", "pi_1").await;
    matching().await.unwrap();
    for id in [busy, found] {
        assert_eq!(flags(&shop.view(id).await), ["paid_twice"]);
    }
    assert_eq!(shop.order("busy").await, (true, 1));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn attach_refuses_what_belongs_to_another() {
    let mut shop = Shop::open().await;
    let one = shop.checkout("o1", "cs_1").await;
    let two = shop.expect("o2").await;
    let session = ObjectKind::CheckoutSession;
    let taken = shop.attach(two, session, "cs_1").await;
    assert!(matches!(taken, Err(PaymentError::ObjectTaken)));
    shop.attach(one, session, "cs_1").await.unwrap();

    let other = crate::testing::ScriptedStripe::start().await;
    let name = crate::AccountName::new("other").unwrap();
    let mut settings = shop.settings();
    settings.accounts.push(other.settings(name.clone()));
    shop.restart_with(settings).await;
    let mut tx = shop.pool().begin().await.unwrap();
    let object = checkout("cs_5");
    let wrong = shop
        .payments
        .attach(&mut tx, one, &name, object.clone())
        .await;
    assert!(matches!(wrong, Err(PaymentError::ObjectWrongAccount)));
    drop(tx);

    // Outside a transaction, no lock would hold.
    let mut conn = shop.pool().acquire().await.unwrap();
    let open = shop
        .payments
        .attach(&mut conn, one, &main_account(), object)
        .await;
    assert!(matches!(open, Err(PaymentError::WrongIsolation)));
    drop(conn);

    // An event in the other account that names our payment settles nothing here.
    shop.stripe.set_down(false);
    let forged = paid_session("cs_forged", &two, "pi_forged");
    other.put(intent("pi_forged", "succeeded", 5000));
    other.put(forged.clone());
    let body = other.make_event("checkout.session.completed", forged);
    let signature = other.signer().sign(&body);
    shop.payments
        .receive(&name, &signature, &body)
        .await
        .unwrap();
    shop.run_jobs().await;
    assert_eq!(shop.view(two).await.status, PaymentStatus::Open);
    let views = shop.all().await;
    let found = views.iter().find(|view| view.account == name).unwrap();
    assert_eq!(
        (found.record.as_ref(), flags(found)),
        (None, vec!["unmatched".to_owned()])
    );
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn after_a_restore_nobody_is_asked_until_staff_say_so() {
    let mut shop = Shop::open().await;
    let forgotten = shop.expect("o1").await;
    let fresh = shop.expect("o2").await;
    // The backup is from before `may_ask`, but the checkout was made.
    shop.stripe.put(with(
        session("cs_1", Some(&forgotten.to_string())),
        json!({ "created": Utc::now().timestamp() }),
    ));
    let settings = restored(shop.settings());
    shop.restart_with(settings).await;
    shop.run_jobs().await;
    let account = main_account();
    assert!(shop.payments.is_held(&account).await.unwrap());
    for id in [forgotten, fresh] {
        assert!(matches!(
            shop.payments.may_ask(id).await,
            Err(PaymentError::Held)
        ));
        assert!(matches!(
            cancel(&shop, id).await,
            Err(PaymentError::LookFirst)
        ));
    }
    assert!(matches!(
        shop.try_expect(expected("o3", 1)).await,
        Err(PaymentError::Held)
    ));

    // Events are still applied, and the product knows not to send a receipt.
    shop.pay(fresh, "cs_2", "pi_2").await;
    assert_eq!(shop.told().await.last().unwrap().0, "Restore");
    assert_eq!(shop.order("o2").await, (true, 0));
    assert_eq!(
        shop.find_asked(forgotten).await,
        Asked::Live(checkout("cs_1"))
    );

    let empty = shop.try_expect(expected("o3", 1)).await;
    assert!(matches!(empty, Err(PaymentError::Held)));
    let blank = shop.payments.lift_hold(&account, staff(), "").await;
    assert!(matches!(blank, Err(PaymentError::ReasonMissing)));
    shop.payments
        .lift_hold(&account, staff(), "all read")
        .await
        .unwrap();
    assert!(!shop.payments.is_held(&account).await.unwrap());
    // The one with a surviving row still counts as asked for.
    let dearer = shop.try_expect(expected("o1", 6000)).await;
    assert!(matches!(dearer, Err(PaymentError::ExpectedDiffers)));
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product.audit_log WHERE action = 'payments.hold_lifted'",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert_eq!(audited, 1);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_ends_what_was_never_asked_for_at_once() {
    let mut shop = Shop::open().await;
    let id = shop.expect("o1").await;
    let settings = restored(shop.settings());
    shop.restart_with(settings).await;
    assert_eq!(shop.find_asked(id).await, Asked::Now(PaymentStatus::Ended));

    // A checkout whose row was lost is recorded, and says so.
    let lost = uuid::Uuid::now_v7().to_string();
    shop.happen("checkout.session.expired", session("cs_1", Some(&lost)))
        .await;
    shop.run_jobs().await;
    let views = shop.all().await;
    let found = views.iter().find(|view| view.record.is_none()).unwrap();
    assert_eq!(flags(found), ["lost_row", "unmatched"]);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_invoice_with_no_id_of_ours_is_found_by_its_link() {
    let shop = Shop::open().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    shop.stripe.put(invoice("in_1", "open", None));
    shop.attach(id, ObjectKind::Invoice, "in_1").await.unwrap();
    age(&shop, 48).await;
    let object = StripeObject::new(ObjectKind::Invoice, "in_1").unwrap();
    assert_eq!(shop.find_asked(id).await, Asked::Live(object));
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.stripe.put(applied("in_1", "pi_1", "paid"));
    shop.happen("invoice.paid", invoice("in_1", "paid", None))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_empty_shop_records_its_first_payment_and_alerts_on_unmatched_money() {
    let shop = Shop::open().await;
    assert!(shop.all().await.is_empty());
    assert_eq!(super::count(shop.pool(), "platform.job").await, 0);

    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    let account = main_account();
    let find = |stripe_id| shop.payments.payment_by_stripe_id(&account, stripe_id);
    assert_eq!(find("cs_1").await.unwrap().unwrap().id, id);
    assert_eq!(find("pi_1").await.unwrap().unwrap().id, id);
    assert!(find("pi_unknown").await.unwrap().is_none());

    assert_eq!(
        shop.happen(
            "payment_intent.succeeded",
            intent("pi_unknown", "succeeded", 5000)
        )
        .await,
        200,
    );
    shop.run_jobs().await;
    let unmatched = find("pi_unknown").await.unwrap().unwrap();
    assert_eq!(kept(&unmatched), 5000);
    assert_eq!(flags(&unmatched), ["unmatched"]);
    assert_eq!(shop.alerts.take(), ["payments.unmatched"]);
    let events = shop
        .payments
        .list_events(&crate::EventFilter::default(), 10, 0)
        .await
        .unwrap();
    assert!(events.events.iter().any(|event| {
        event.object_id.as_deref() == Some("pi_unknown")
            && event.payment_id == Some(unmatched.id.0)
            && event.status == "applied"
    }));
    shop.close().await;
}
