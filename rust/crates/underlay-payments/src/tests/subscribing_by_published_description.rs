//! Asking for a subscription, and what staff and the product can do about one.

use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

use super::club::{expected, flags, plan, Member};
use super::objects::{invoice, with};
use super::shop::{restored, staff, At, Shop};
use super::{count, main_account};
use crate::{
    Asked, ErasureId, ErasureReceipt, ImportedSubscription, ObjectKind, PaymentResult,
    StripeObject, SubscriptionFilter, SubscriptionId, SubscriptionStatus,
};

fn code<T: std::fmt::Debug>(result: PaymentResult<T>) -> &'static str {
    result.expect_err("a refusal").code()
}

async fn age(shop: &Shop, hours: i32) {
    for table in ["subscription", "payment"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE payment.{table} SET asked_at = asked_at - make_interval(hours => $1),
                 created_at = created_at - make_interval(hours => $1)"
        )))
        .bind(hours)
        .execute(shop.pool())
        .await
        .unwrap();
    }
}

async fn cancel(shop: &Shop, id: SubscriptionId) -> PaymentResult<()> {
    let mut tx = shop.pool().begin().await.unwrap();
    shop.payments
        .cancel_expected_subscription(&mut tx, id)
        .await?;
    tx.commit().await.unwrap();
    Ok(())
}

async fn forget(shop: &Shop, id: ErasureId, person: Uuid) -> PaymentResult<ErasureReceipt> {
    let mut tx = shop.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM product.person WHERE id = $1")
        .bind(person)
        .execute(&mut *tx)
        .await
        .unwrap();
    let receipt = shop.payments.forget_person(&mut tx, id, person).await?;
    tx.commit().await.unwrap();
    Ok(receipt)
}

fn old_plan(name: &str, status: SubscriptionStatus) -> ImportedSubscription {
    ImportedSubscription {
        account: main_account(),
        provider_id: format!("sub_{name}"),
        record: Some(plan(name)),
        person: None,
        status,
        created_at: Utc::now() - chrono::Duration::days(400),
    }
}

async fn import(shop: &Shop, row: ImportedSubscription) -> PaymentResult<SubscriptionId> {
    let mut tx = shop.pool().begin().await.unwrap();
    let id = shop.payments.import_subscription(&mut tx, row).await?;
    tx.commit().await.unwrap();
    Ok(id)
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_plan_has_one_subscription_at_a_time() {
    let shop = std::sync::Arc::new(Shop::open_at(At::All).await);
    // Many tabs at once.
    let tabs: Vec<_> = (0..8)
        .map(|_| {
            let shop = shop.clone();
            tokio::spawn(async move { shop.sign_up(expected("ann", None)).await.unwrap() })
        })
        .collect();
    let mut ids = std::collections::HashSet::new();
    for tab in tabs {
        ids.insert(tab.await.unwrap());
    }
    assert_eq!(ids.len(), 1);
    let first = ids.into_iter().next().unwrap();

    // Nobody was asked, so someone else may have it instead.
    let person = shop.new_person().await;
    let id = shop.sign_up(expected("ann", Some(person))).await.unwrap();
    assert_ne!(id, first);
    let ask = shop.payments.may_ask_subscription(first).await;
    assert_eq!(code(ask), "payments.ended");
    let key = shop.payments.may_ask_subscription(id).await.unwrap();
    let again = shop.payments.may_ask_subscription(id).await.unwrap();
    let call = |key: &crate::AskKey| key.for_call("checkout").unwrap();
    assert_eq!(call(&key), call(&again));
    assert!(call(&key).contains(&id.to_string()));
    let other = shop.sign_up(expected("ann", None)).await;
    assert_eq!(code(other), "payments.expected_differs");
    assert_eq!(code(cancel(&shop, id).await), "payments.look_first");

    let ann = Member {
        name: "ann".into(),
        id: Some(id),
    };
    shop.stripe.put(ann.checkout());
    let open = StripeObject::new(ObjectKind::CheckoutSession, "cs_ann").unwrap();
    let find = || shop.payments.find_asked_subscription(id);
    assert_eq!(find().await.unwrap(), Asked::Live(open));

    // It starts, and no event has come. Nobody is offered another.
    ann.pays(&shop, 0);
    shop.stripe.put(ann.checked_out());
    assert_eq!(
        find().await.unwrap(),
        Asked::Now(SubscriptionStatus::Active)
    );
    assert_eq!(shop.plan("ann").await, (true, 1));
    for refused in [
        code(shop.sign_up(expected("ann", Some(person))).await),
        code(shop.payments.may_ask_subscription(id).await),
        code(cancel(&shop, id).await),
    ] {
        assert_eq!(refused, "payments.already_subscribed");
    }

    // Coming back is a new one.
    shop.stripe.put(ann.plan("canceled", 0));
    let left = shop
        .payments
        .refresh_subscription(id, staff(), "they left")
        .await
        .unwrap();
    assert_eq!(left.status, SubscriptionStatus::Canceled);
    assert!(!shop.plan("ann").await.0);
    let back = shop.sign_up(expected("ann", Some(person))).await.unwrap();
    assert_ne!(back, id);
    cancel(&shop, back).await.unwrap();
    cancel(&shop, back).await.unwrap();
    assert_eq!(count(shop.pool(), "payment.subscription").await, 3);
}

/// The process stopped after `may_ask_subscription`, before or after Stripe
/// heard.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_ask_that_was_cut_off_is_looked_for_first() {
    let shop = Shop::open_at(At::All).await;
    let id = shop.sign_up(expected("ann", None)).await.unwrap();
    let find = || shop.payments.find_asked_subscription(id);
    let expected_still = Asked::Now(SubscriptionStatus::Expected);
    assert_eq!(find().await.unwrap(), expected_still);
    shop.payments.may_ask_subscription(id).await.unwrap();
    assert!(matches!(find().await.unwrap(), Asked::WaitUntil(_)));
    age(&shop, 48).await;
    let ask = shop.payments.may_ask_subscription(id).await;
    assert_eq!(code(ask), "payments.look_first");
    // Stripe does not answer. That is not "nothing".
    shop.stripe.set_down(true);
    assert_eq!(code(find().await), "payments.stripe_unclear");
    shop.stripe.set_down(false);
    let over = Asked::Now(SubscriptionStatus::NeverStarted);
    assert_eq!(find().await.unwrap(), over);
    assert_eq!(shop.member(&member("ann", id)).await.status, NEVER);

    // One checkout was made, and ran out.
    let bob = shop.invite("bob", None).await;
    let gone = with(bob.checkout(), json!({ "status": "expired" }));
    shop.happen("checkout.session.expired", gone).await;
    shop.run_jobs().await;
    assert_eq!(shop.member(&bob).await.status, NEVER);
    shop.assert_settled().await;
    let next = shop.sign_up(expected("bob", None)).await.unwrap();
    assert_ne!(Some(next), bob.id);

    // It starts after all. The money is kept, and staff hear of it.
    let late = member("ann", id);
    late.joined(&shop).await;
    let found = shop.subs().await;
    let found = found.iter().find(|view| view.provider_id.is_some());
    assert_eq!(flags(found.unwrap()), ["unmatched"]);
    assert_eq!(shop.member(&late).await.status, NEVER);
    assert!(shop.alerts.take().contains(&"payments.unmatched"));
    shop.close().await;
}

const NEVER: SubscriptionStatus = SubscriptionStatus::NeverStarted;

fn member(name: &str, id: SubscriptionId) -> Member {
    Member {
        name: name.into(),
        id: Some(id),
    }
}

/// Stripe leaves cancelled ones out of a list unless it is asked for them.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_already_cancelled_is_found_by_published_description() {
    let shop = Shop::open_at(At::All).await;
    let ann = shop.invite("ann", None).await;
    ann.pays(&shop, 0);
    shop.stripe.put(ann.plan("canceled", 0));
    age(&shop, 48).await;
    // The checkout was made by another way in, so only this names us.
    shop.stripe.put(with(
        ann.checked_out(),
        json!({ "metadata": {}, "subscription": null }),
    ));
    let found = shop.payments.find_asked_subscription(ann.id.unwrap()).await;
    assert_eq!(found.unwrap(), Asked::Now(SubscriptionStatus::Canceled));
    let view = shop.member(&ann).await;
    assert_eq!(view.provider_id.as_deref(), Some("sub_ann"));
    shop.close().await;
}

/// The product put our ID on the checkout, and forgot the subscription.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_checkout_alone_can_name_us() {
    let shop = Shop::open_at(At::All).await;
    let ann = shop.invite("ann", None).await;
    let bare = Member::stranger("ann");
    bare.pays(&shop, 0);
    shop.stripe.put(ann.checked_out());
    shop.happen("customer.subscription.created", bare.plan("active", 0))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.subs().await.len(), 1);
    assert_eq!(shop.plan("ann").await, (true, 1));

    // Two checkouts were made for one ask, and both were paid.
    let twin = with(
        bare.plan("active", 0),
        json!({ "id": "sub_twin", "latest_invoice": null,
            "metadata": { "underlay_subscription_id": ann.id } }),
    );
    shop.happen("customer.subscription.created", twin).await;
    shop.run_jobs().await;
    let subs = shop.subs().await;
    assert_eq!((subs.len(), flags(&subs[0])), (2, vec!["unmatched".into()]));
    assert_eq!(shop.alerts.take(), ["payments.unmatched"]);
    assert_eq!(shop.plan("ann").await, (true, 1));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_import_is_read_and_stripe_wins() {
    let shop = Shop::open_at(At::All).await;
    // The product thinks that this one is active. It ended.
    let (ann, bob) = (Member::stranger("ann"), Member::stranger("bob"));
    ann.pays(&shop, 0);
    shop.stripe.put(ann.plan("canceled", 0));
    bob.pays(&shop, 3);
    let gone = import(&shop, old_plan("ann", SubscriptionStatus::Active)).await;
    let gone = gone.unwrap();
    let here = import(&shop, old_plan("bob", SubscriptionStatus::PastDue)).await;
    let here = here.unwrap();
    let old = Member::stranger("old");
    shop.stripe.put(with(
        old.plan("canceled", 0),
        json!({ "latest_invoice": null }),
    ));
    let old = import(&shop, old_plan("old", SubscriptionStatus::Canceled)).await;
    shop.run_jobs().await;
    assert_eq!(shop.sub(gone).await.status, SubscriptionStatus::Canceled);
    assert_eq!(shop.sub(old.unwrap()).await.provider_id.unwrap(), "sub_old");
    let view = shop.sub(here).await;
    assert!(view.is_paid_up() && view.latest_payment.unwrap().is_settled());
    assert_eq!(shop.plan("bob").await, (true, 1));

    let again = import(&shop, old_plan("bob", SubscriptionStatus::Canceled)).await;
    assert_eq!(again.unwrap(), here);
    assert_eq!(shop.sub(here).await.status, SubscriptionStatus::Active);
    let early = import(&shop, old_plan("cat", SubscriptionStatus::Expected)).await;
    assert_eq!(code(early), "payments.invalid");

    let checkout = ImportedSubscription {
        provider_id: "cs_dan".into(),
        ..old_plan("dan", SubscriptionStatus::Active)
    };
    assert_eq!(code(import(&shop, checkout).await), "payments.invalid");

    // An event found this one first.
    let dan = Member::stranger("dan");
    dan.joined(&shop).await;
    assert_eq!(shop.plan("dan").await, (false, 0));
    import(&shop, old_plan("dan", SubscriptionStatus::Active))
        .await
        .unwrap();
    shop.sweep().await;
    assert_eq!(shop.plan("dan").await, (true, 1));
    // A plan imported or found counts when someone asks for another.
    let another = shop.sign_up(expected("bob", None)).await;
    assert_eq!(code(another), "payments.already_subscribed");
    shop.close().await;
}

/// The product noted that someone asked to leave, and Stripe still charges them.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_import_is_not_over_because_the_product_says_so() {
    let shop = Shop::open_at(At::All).await;
    let person = shop.new_person().await;
    let ann = Member::stranger("ann");
    ann.pays(&shop, 0);
    let mut old = old_plan("ann", SubscriptionStatus::Canceled);
    old.person = Some(person);
    let id = import(&shop, old).await.unwrap();
    let refusals = || async {
        let another = shop.sign_up(expected("ann", None)).await;
        assert_eq!(code(another), "payments.already_subscribed");
        let refused = forget(&shop, ErasureId(Uuid::now_v7()), person).await;
        assert_eq!(code(refused), "payments.subscription_live");
    };
    refusals().await;
    shop.run_jobs().await;
    assert_eq!(shop.sub(id).await.status, SubscriptionStatus::Active);
    assert_eq!(shop.plan("ann").await, (true, 1));
    refusals().await;

    // The product has two for one plan. Nobody pays for both unnoticed.
    let twin = Member::stranger("twin");
    twin.pays(&shop, 0);
    let mut row = old_plan("twin", SubscriptionStatus::Active);
    row.record = Some(plan("ann"));
    let twin_id = import(&shop, row).await.unwrap();
    shop.run_jobs().await;
    assert_eq!(flags(&shop.sub(twin_id).await), ["paid_twice"]);
    assert_eq!(shop.alerts.take(), ["payments.paid_twice"]);
    shop.stripe.put(ann.plan("canceled", 0));
    for id in [id, twin_id] {
        shop.payments
            .refresh_subscription(id, staff(), "one is over")
            .await
            .unwrap();
    }
    assert!(flags(&shop.sub(twin_id).await).is_empty());

    // An event found this one before the product said whose it is.
    let late = Member::stranger("late");
    late.joined(&shop).await;
    let mut row = old_plan("late", SubscriptionStatus::Active);
    row.record = Some(plan("ann"));
    let late_id = import(&shop, row).await.unwrap();
    shop.run_jobs().await;
    assert_eq!(flags(&shop.sub(late_id).await), ["paid_twice"]);
    shop.close().await;
}

/// The product imports what it was just asked for, before we heard that it
/// started.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_import_can_be_first_with_what_was_asked_for() {
    let shop = Shop::open_at(At::All).await;
    let person = shop.new_person().await;
    let ann = shop.invite("ann", Some(person)).await;
    ann.pays(&shop, 0);
    let mut row = old_plan("ann", SubscriptionStatus::Active);
    row.person = Some(person);
    let id = import(&shop, row).await.unwrap();
    ann.joined(&shop).await;
    let view = shop.sub(id).await;
    assert!(view.is_paid_up() && view.flags.is_empty());
    assert_eq!(shop.member(&ann).await.status, NEVER);
    assert!(shop.plan("ann").await.0);

    shop.happen("customer.subscription.deleted", ann.plan("canceled", 0))
        .await;
    shop.run_jobs().await;
    let next = shop.sign_up(expected("ann", None)).await.unwrap();
    cancel(&shop, next).await.unwrap();
    let receipt = forget(&shop, ErasureId(Uuid::now_v7()), person).await;
    assert_eq!(receipt.unwrap().subscriptions.len(), 2);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn staff_can_list_read_again_and_tell_again() {
    let shop = Shop::open_at(At::All).await;
    let ann = shop.join("ann").await;
    shop.join("bob").await;
    let id = ann.id.unwrap();
    let list = |filter: SubscriptionFilter| {
        let payments = &shop.payments;
        async move {
            let page = payments.list_subscriptions(&filter, 1, 0).await.unwrap();
            (page.total, page.subscriptions[0].id)
        }
    };
    assert_eq!(list(SubscriptionFilter::default()).await.0, 2);
    let of_ann = SubscriptionFilter {
        account: Some(main_account()),
        record: Some(plan("ann")),
        flag: None,
    };
    assert_eq!(list(of_ann).await, (1, id));

    let told = shop.plan_told().await.len();
    let blank = shop
        .payments
        .tell_subscription_again(id, staff(), " ")
        .await;
    assert_eq!(code(blank), "payments.reason_missing");
    shop.payments
        .tell_subscription_again(id, staff(), "they rang")
        .await
        .unwrap();
    let calls = shop.plan_told().await;
    assert_eq!((calls.len(), calls[told].0.as_str()), (told + 1, "Support"));

    // The product cancelled it at Stripe, and reads it at once.
    shop.stripe.put(ann.plan("canceled", 0));
    let view = shop
        .payments
        .refresh_subscription(id, staff(), "they rang")
        .await
        .unwrap();
    assert_eq!(view.status, SubscriptionStatus::Canceled);
    assert!(view.latest_payment.is_some() && !shop.plan("ann").await.0);
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM product.audit_log WHERE resource_type = 'payment_subscription'
         ORDER BY occurred_at",
    )
    .fetch_all(shop.pool())
    .await
    .unwrap();
    assert_eq!(
        audited,
        [
            "payments.subscription_told_again",
            "payments.subscription_refreshed"
        ]
    );
    let nobody = SubscriptionId(Uuid::now_v7());
    let unknown = shop
        .payments
        .refresh_subscription(nobody, staff(), "a guess")
        .await;
    assert_eq!(code(unknown), "payments.subscription_unknown");
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn after_a_restore_nobody_is_offered_one_until_staff_say_so() {
    let mut shop = Shop::open_at(At::All).await;
    let ann = shop.join("ann").await;
    // The backup is from before anyone was asked for this one.
    let bob = member("bob", shop.sign_up(expected("bob", None)).await.unwrap());
    shop.stripe.put(bob.checkout());
    let settings = restored(shop.settings_at(At::All));
    shop.restart_with(settings).await;
    let id = bob.id.unwrap();
    for refused in [
        code(shop.payments.may_ask_subscription(id).await),
        code(shop.sign_up(expected("cat", None)).await),
    ] {
        assert_eq!(refused, "payments.held");
    }
    assert_eq!(code(cancel(&shop, id).await), "payments.look_first");
    let found = shop.payments.find_asked_subscription(id).await.unwrap();
    assert!(matches!(found, Asked::Live(_)));

    // News is still applied, and the product knows to send nothing.
    shop.happen("customer.subscription.deleted", ann.plan("canceled", 0))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.plan_told().await.pop().unwrap().0, "Restore");
    assert!(!shop.plan("ann").await.0);

    shop.payments
        .lift_hold(&main_account(), staff(), "all read")
        .await
        .unwrap();
    // It may have been asked for, so it still counts.
    let person = shop.new_person().await;
    let other = shop.sign_up(expected("bob", Some(person))).await;
    assert_eq!(code(other), "payments.expected_differs");
    assert_eq!(shop.sign_up(expected("bob", None)).await.unwrap(), id);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_with_a_live_subscription_cannot_be_forgotten() {
    let mut shop = Shop::open_at(At::All).await;
    let (person, other) = (shop.new_person().await, shop.new_person().await);
    let ann = shop.invite("ann", Some(person)).await;
    let kept = shop.sign_up(expected("bob", Some(other))).await.unwrap();
    // Never asked for, so it is no obstacle.
    let idle = shop.sign_up(expected("idle", Some(person))).await.unwrap();
    let erasure = ErasureId(Uuid::now_v7());
    // Someone could still finish that checkout.
    let refused = forget(&shop, erasure, person).await;
    assert_eq!(code(refused), "payments.subscription_live");
    ann.joined(&shop).await;
    let refused = forget(&shop, erasure, person).await;
    assert_eq!(code(refused), "payments.subscription_live");
    assert_eq!(count(shop.pool(), "payment.erasure").await, 0);

    let mut conn = shop.pool().acquire().await.unwrap();
    let export = shop.payments.export_person(&mut conn, person).await;
    drop(conn);
    let export = export.unwrap();
    let ours: Vec<_> = export.subscriptions.iter().map(|view| view.id).collect();
    assert_eq!(ours, [ann.id.unwrap(), idle]);
    assert_eq!(export.subscriptions[0], shop.member(&ann).await);
    assert_eq!(export.payments.len(), 1);
    assert_eq!(export.payments[0].person, Some(person));

    shop.stripe.put(ann.plan("canceled", 0));
    shop.payments
        .refresh_subscription(ann.id.unwrap(), staff(), "they are leaving")
        .await
        .unwrap();
    let receipt = forget(&shop, erasure, person).await.unwrap();
    assert_eq!(receipt.subscriptions, [ann.id.unwrap(), idle]);
    assert_eq!(receipt.payments.len(), 1);
    assert_eq!(forget(&shop, erasure, person).await.unwrap(), receipt);
    assert_eq!(shop.sub(kept).await.person, Some(other));
    assert_eq!(shop.sub(idle).await.status, NEVER);
    let ask = shop.payments.may_ask_subscription(idle).await;
    assert_eq!(code(ask), "payments.person_erased");

    // A last invoice, long after. Its payment is nobody's either.
    let last = with(
        ann.bill("open", 0),
        json!({ "id": "in_last", "billing_reason": "manual" }),
    );
    shop.happen("invoice.finalized", last).await;
    shop.run_jobs().await;
    assert_eq!(shop.all().await.len(), 2);
    let mut again = old_plan("ann", SubscriptionStatus::Active);
    again.person = Some(person);
    import(&shop, again).await.unwrap();
    let mut late = old_plan("late", SubscriptionStatus::Canceled);
    late.person = Some(person);
    import(&shop, late).await.unwrap();
    let new = shop.sign_up(expected("new", Some(person))).await;
    assert_eq!(code(new), "payments.person_erased");
    for row in super::everything_stored(shop.pool()).await {
        assert!(
            !row.contains(&person.to_string()) || row.starts_with("product."),
            "{row}"
        );
    }

    // After a restore we may have forgotten that one was asked for.
    let settings = restored(shop.settings_at(At::All));
    shop.restart_with(settings).await;
    let refused = forget(&shop, ErasureId(Uuid::now_v7()), other).await;
    assert_eq!(code(refused), "payments.subscription_live");
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_account_with_a_live_subscription_is_not_retired() {
    let shop = Shop::open_at(At::All).await;
    let ann = shop.join("ann").await;
    let bob = shop.sign_up(expected("bob", None)).await.unwrap();
    let audit = underlay_db::audit::AuditTable::parse("product.audit_log").unwrap();
    let account = main_account();
    let refused = crate::retire_account(shop.pool(), &audit, &account, staff(), "moved").await;
    assert_eq!(code(refused), "payments.account_in_use");
    crate::retire_closed_account(shop.pool(), &audit, &account, staff(), "closed")
        .await
        .unwrap();
    let (ann, bob) = (shop.member(&ann).await, shop.sub(bob).await);
    assert_eq!(ann.status, SubscriptionStatus::Canceled);
    assert!(ann.ended_at.is_some());
    assert_eq!(bob.status, NEVER);
    shop.close().await;
}

/// The subscription rows and jobs, and what the product stored of them.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn subscriptions_leave_no_personal_details_behind() {
    let shop = Shop::open_at(At::All).await;
    let ann = shop.join("ann").await;
    shop.happen(
        "customer.subscription.updated",
        ann.plan("Zephyrine LEAK", 0),
    )
    .await;
    shop.happen("invoice.paid", invoice("in_1", "paid", None))
        .await;
    shop.run_jobs().await;
    let stored = super::everything_stored(shop.pool()).await.join("\n");
    assert!(stored.contains("payment.subscription ") && stored.contains("sub_ann"));
    let stored = stored.to_lowercase();
    for marker in ["leak", "zephyrine", "7700900918", "cus_"] {
        assert!(!stored.contains(marker), "{marker} was stored");
    }
    shop.close().await;
}
