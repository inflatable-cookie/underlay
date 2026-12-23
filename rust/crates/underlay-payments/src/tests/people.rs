//! Importing, clearing and exporting.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use serde_json::json;
use sqlx::PgConnection;
use underlay_db::{DeleteGuard, DeleteRefused};
use uuid::Uuid;

use super::main_account;
use super::objects::{intent, invoice, refund, session, with};
use super::shop::{expected, flags, gbp, kept, order, paid_session, staff, At, Shop};
use crate::{
    AmountRule, Asked, ErasureId, ErasureReceipt, Imported, ImportedPayment, Money, ObjectKind,
    PaymentError, PaymentStatus, StripeObject,
};

pub(super) fn old_order(id: &str, session: &str, status: PaymentStatus) -> ImportedPayment {
    ImportedPayment {
        account: main_account(),
        objects: vec![StripeObject::new(ObjectKind::CheckoutSession, session).unwrap()],
        record: Some(order(id)),
        person: None,
        expected: Some(gbp(5000, AmountRule::Exact)),
        status,
        paid: (status == PaymentStatus::Paid).then(|| Money {
            currency: "gbp".into(),
            amount: 5000,
        }),
        paid_at: None,
        created_at: Utc::now() - Duration::days(1),
        given_back: false,
    }
}

async fn import(shop: &Shop, row: ImportedPayment) -> Imported {
    let mut tx = shop.pool().begin().await.unwrap();
    let done = shop.payments.import(&mut tx, row).await.unwrap();
    tx.commit().await.unwrap();
    done
}

async fn forget(shop: &Shop, erasure: ErasureId, person: Uuid) -> ErasureReceipt {
    let mut tx = shop.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM product.person WHERE id = $1")
        .bind(person)
        .execute(&mut *tx)
        .await
        .unwrap();
    let receipt = shop
        .payments
        .forget_person(&mut tx, erasure, person)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    receipt
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_import_is_read_and_stripe_wins() {
    let shop = Shop::open_at(At::Ready).await;
    // The product thinks it is paid. Stripe has refunded it since.
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.stripe.put(refund("re_1", "pi_1", 5000, "succeeded"));
    shop.stripe.put(with(
        session("cs_1", None),
        json!({ "status": "complete", "payment_status": "paid", "payment_intent": "pi_1" }),
    ));
    let paid = old_order("o1", "cs_1", PaymentStatus::Paid);
    let Imported::Added(id) = import(&shop, paid.clone()).await else {
        panic!("not added");
    };
    assert_eq!(kept(&shop.view(id).await), 5000);
    shop.run_jobs().await;
    let read = shop.view(id).await;
    assert_eq!((kept(&read), read.objects.len()), (0, 2));

    // Again, and with something else to say. Only what is empty is filled.
    assert_eq!(import(&shop, paid.clone()).await, Imported::Unchanged(id));
    let mut other = paid.clone();
    (other.status, other.paid) = (PaymentStatus::Open, None);
    other.expected = Some(gbp(1, AmountRule::Exact));
    assert_eq!(import(&shop, other).await, Imported::Unchanged(id));
    assert_eq!(shop.view(id).await, read);

    // One the product had wrong: it said ended, and the checkout is open.
    shop.stripe.put(session("cs_2", None));
    import(&shop, old_order("o2", "cs_2", PaymentStatus::Ended)).await;
    // An old one that nothing happened to is never read, and never told.
    let mut old = old_order("o3", "cs_3", PaymentStatus::Paid);
    old.created_at = Utc::now() - Duration::days(400);
    let Imported::Added(old) = import(&shop, old).await else {
        panic!("not added");
    };
    shop.run_jobs().await;
    let views = shop.all().await;
    let of = |name: &str| {
        let mut views = views.iter();
        views
            .find(|view| view.record.as_ref().unwrap().id() == name)
            .unwrap()
    };
    assert_eq!(
        (of("o2").status, flags(of("o2"))),
        (PaymentStatus::Open, vec![])
    );
    assert_eq!(of("o3").id, old);
    assert_eq!(
        shop.payments.moving(&main_account()).await.unwrap().untold,
        2
    );
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_import_gives_a_record_to_what_an_event_found_first() {
    let shop = Shop::open().await;
    let sale = with(
        session("cs_1", None),
        json!({ "status": "complete", "payment_status": "paid", "payment_intent": "pi_1" }),
    );
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.happen("checkout.session.completed", sale).await;
    shop.run_jobs().await;
    let id = shop.all().await[0].id;
    let paid = old_order("o1", "cs_1", PaymentStatus::Paid);
    assert_eq!(import(&shop, paid).await, Imported::Filled(id));
    shop.sweep().await;
    assert!(shop.view(id).await.is_settled());
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_open_invoice_that_was_imported_is_found_not_ended() {
    let shop = Shop::open().await;
    let recent = json!({ "created": Utc::now().timestamp() });
    shop.stripe.put(with(invoice("in_1", "open", None), recent));
    let mut row = old_order("o1", "x", PaymentStatus::Open);
    row.objects = vec![StripeObject::new(ObjectKind::Invoice, "in_1").unwrap()];
    row.created_at = Utc::now() - Duration::days(90);
    let object = row.objects[0].clone();
    let Imported::Added(id) = import(&shop, row).await else {
        panic!("not added");
    };
    assert_eq!(shop.expect("o1").await, id);
    assert!(matches!(
        shop.payments.may_ask(id).await,
        Err(PaymentError::LookFirst)
    ));
    let dearer = shop.try_expect(expected("o1", 6000)).await;
    assert!(matches!(dearer, Err(PaymentError::ExpectedDiffers)));
    assert_eq!(shop.find_asked(id).await, Asked::Live(object));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_cleared_person_never_comes_back() {
    let shop = Shop::open().await;
    let (person, other) = (shop.new_person().await, shop.new_person().await);
    let mut new = expected("o1", 5000);
    new.person = Some(person);
    let id = shop.try_expect(new.clone()).await.unwrap();
    shop.payments.may_ask(id).await.unwrap();
    shop.stripe.put(session("cs_1", Some(&id.to_string())));
    shop.pay(id, "cs_1", "pi_1").await;
    let mut theirs = expected("o2", 5000);
    theirs.person = Some(other);
    let theirs = shop.try_expect(theirs).await.unwrap();

    let mut conn = shop.pool().acquire().await.unwrap();
    let export = shop
        .payments
        .export_person(&mut conn, person)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(export.payments, [shop.view(id).await]);
    assert!(serde_json::to_string(&export).unwrap().contains("pi_1"));

    let erasure = ErasureId(Uuid::now_v7());
    let receipt = forget(&shop, erasure, person).await;
    assert_eq!(receipt.payments, [id]);
    assert_eq!(forget(&shop, erasure, person).await, receipt);
    let view = shop.view(id).await;
    assert_eq!((view.person, view.record.is_some()), (None, true));
    assert_eq!(shop.view(theirs).await.person, Some(other));

    // A refund long after. The hook gets no person.
    shop.happen("refund.created", refund("re_1", "pi_1", 5000, "succeeded"))
        .await;
    shop.run_jobs().await;
    assert!(!shop.order("o1").await.0);
    assert!(shop.told().await.last().unwrap().1["person"].is_null());

    // Nothing puts them back.
    let mut row = old_order("o1", "cs_1", PaymentStatus::Paid);
    row.person = Some(person);
    assert_eq!(import(&shop, row).await, Imported::Unchanged(id));
    let mut late = old_order("o3", "cs_3", PaymentStatus::Paid);
    late.person = Some(person);
    let Imported::Added(late) = import(&shop, late).await else {
        panic!("not added");
    };
    assert_eq!(shop.view(late).await.person, None);
    (new.record, new.asks_again) = (order("o4"), true);
    assert!(matches!(
        shop.try_expect(new).await,
        Err(PaymentError::PersonErased)
    ));
    shop.happen(
        "payment_intent.succeeded",
        intent("pi_7", "succeeded", 5000),
    )
    .await;
    shop.run_jobs().await;
    let views = shop.all().await;
    let loose = views.iter().find(|view| view.record.is_none()).unwrap().id;
    let amount = gbp(5000, AmountRule::Exact);
    let matched = shop
        .payments
        .match_record(
            loose,
            order("o7"),
            amount,
            Some(person),
            staff(),
            "they rang",
        )
        .await;
    assert!(matches!(matched, Err(PaymentError::PersonErased)));

    // Not on any row, by any name.
    for row in super::everything_stored(shop.pool()).await {
        assert!(
            !row.contains(&person.to_string()) || row.starts_with("product.told"),
            "{row}"
        );
    }
    // Deleting the product's own row deletes no payment.
    assert_eq!(shop.all().await.len(), 4);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_deleted_while_buying_is_on_no_row() {
    let shop = std::sync::Arc::new(Shop::open().await);
    for round in 0..20 {
        let person = shop.new_person().await;
        let buying = {
            let shop = shop.clone();
            tokio::spawn(async move {
                let mut new = expected(&format!("o{round}"), 5000);
                new.person = Some(person);
                let bought = shop.try_expect(new).await;
                let mut row = old_order(
                    &format!("p{round}"),
                    &format!("cs_{round}"),
                    PaymentStatus::Paid,
                );
                row.person = Some(person);
                import(&shop, row).await;
                bought
            })
        };
        if round % 2 == 0 {
            tokio::task::yield_now().await;
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(round / 3)).await;
        }
        forget(&shop, ErasureId(Uuid::now_v7()), person).await;
        let bought = buying.await.unwrap();
        assert!(
            matches!(bought, Ok(_) | Err(PaymentError::PersonErased)),
            "{bought:?}"
        );
        let left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM payment.payment WHERE person_id = $1")
                .bind(person)
                .fetch_one(shop.pool())
                .await
                .unwrap();
        assert_eq!(left, 0, "round {round}");
    }
}

/// The feature was turned off after someone subscribed. Their rows
/// are still there.
#[cfg(not(feature = "subscriptions"))]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_subscription_row_is_cleared_with_the_feature_off() {
    let shop = Shop::open().await;
    let tables = include_str!("../../migrations/0002_create_subscription_tables.sql");
    sqlx::raw_sql(tables).execute(shop.pool()).await.unwrap();
    let person = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO payment.subscription (id, account_id, source, status, person_id)
         SELECT $1, id, 'found', 'active', $1 FROM payment.account",
    )
    .bind(person)
    .execute(shop.pool())
    .await
    .unwrap();
    forget(&shop, ErasureId(Uuid::now_v7()), person).await;
    let cleared: bool = sqlx::query_scalar(
        "SELECT person_id IS NULL AND erasure_id IS NOT NULL AND status = 'active'
         FROM payment.subscription",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert!(cleared);
    shop.close().await;
}

/// So that a new one cannot be missed: every column that could hold a person is
/// named here, and is cleared and exported above.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn only_one_column_holds_a_person() {
    let shop = Shop::open().await;
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT table_name || '.' || column_name FROM information_schema.columns
         WHERE table_schema = 'payment' AND column_name ~ 'person|user|customer|name|email'
         ORDER BY 1",
    )
    .fetch_all(shop.pool())
    .await
    .unwrap();
    let mut expected = vec!["account.name", "payment.person_id"];
    expected.extend(cfg!(feature = "subscriptions").then_some("subscription.person_id"));
    assert_eq!(columns, expected);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn payments_leave_no_personal_details_behind() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    shop.happen("refund.created", refund("re_1", "pi_1", 1, "succeeded"))
        .await;
    shop.happen(
        "charge.dispute.created",
        super::objects::dispute("dp_1", "pi_1", 1, "Zephyrine LEAK"),
    )
    .await;
    shop.happen("invoice.paid", invoice("in_1", "paid", None))
        .await;
    shop.stripe.put(paid_session("cs_1", &id, "pi_1"));
    shop.hook
        .does
        .store(super::shop::FAILS, std::sync::atomic::Ordering::Relaxed);
    shop.run_later().await;
    let stored = super::everything_stored(shop.pool()).await.join("\n");
    assert!(stored.contains("platform.job") && stored.contains("hook_failed"));
    let stored = stored.to_lowercase();
    for marker in ["leak", "zephyrine", "7700900918", "918273645", "8273\""] {
        assert!(!stored.contains(marker), "{marker} was stored");
    }
    shop.close().await;
}

/// Says that these people are held. Rows that name nobody are kept with them.
#[derive(Debug)]
struct Holds(&'static str, Vec<Uuid>);

#[async_trait]
impl DeleteGuard for Holds {
    async fn may_delete(
        &self,
        _: &mut PgConnection,
        class: &str,
        person: Option<Uuid>,
    ) -> Result<(), DeleteRefused> {
        if class == self.0 && person.is_none_or(|person| self.1.contains(&person)) {
            return Err(DeleteRefused::Held);
        }
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_keeps_who_paid() {
    let mut shop = Shop::open_at(At::Ready).await;
    let (ann, bo) = (shop.new_person().await, shop.new_person().await);
    for (person, order) in [(ann, "o1"), (bo, "o2")] {
        let session = format!("cs_{order}");
        shop.stripe.put(super::objects::session(&session, None));
        let mut row = old_order(order, &session, PaymentStatus::Open);
        row.person = Some(person);
        import(&shop, row).await;
    }
    let mut settings = shop.settings_at(At::Ready);
    settings.delete_guard = Some(Arc::new(Holds("payment.link", vec![ann])));
    shop.restart_with(settings).await;

    let mut tx = shop.pool().begin().await.unwrap();
    let id = ErasureId(Uuid::now_v7());
    let refused = shop.payments.forget_person(&mut tx, id, ann).await;
    assert_eq!(refused.unwrap_err().code(), "privacy.held");
    tx.commit().await.unwrap();
    let receipt = forget(&shop, ErasureId(Uuid::now_v7()), bo).await;
    assert_eq!(receipt.payments.len(), 1);
    let named: Vec<Uuid> =
        sqlx::query_scalar("SELECT person_id FROM payment.payment WHERE person_id IS NOT NULL")
            .fetch_all(shop.pool())
            .await
            .unwrap();
    assert_eq!(named, [ann]);
    shop.close().await;
}
