//! Clearing and exporting payments.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_db::{DeleteGuard, DeleteRefused};
use uuid::Uuid;

use super::objects::{intent, invoice, refund, session};
use super::shop::{expected, gbp, order, paid_session, staff, Shop};
use crate::{AmountRule, ErasureId, ErasureReceipt, PaymentError};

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
    assert_eq!(shop.all().await.len(), 3);
    shop.close().await;
}

/// One ask that made several checkouts, and money that came after they left. All
/// of it carries our ID, so it lands on the row that was cleared.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_second_payment_from_one_ask_is_on_the_same_row() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let mut new = expected("o1", 5000);
    new.person = Some(person);
    let id = shop.try_expect(new).await.unwrap();
    shop.payments.may_ask(id).await.unwrap();
    shop.pay(id, "cs_1", "pi_1").await;
    shop.pay(id, "cs_2", "pi_2").await;
    let mut conn = shop.pool().acquire().await.unwrap();
    let export = shop.payments.export_person(&mut conn, person).await;
    drop(conn);
    assert_eq!(export.unwrap().payments, [shop.view(id).await]);
    assert_eq!(super::shop::kept(&shop.view(id).await), 10_000);
    shop.alerts.take();

    assert_eq!(
        forget(&shop, ErasureId(Uuid::now_v7()), person)
            .await
            .payments,
        [id]
    );
    shop.pay(id, "cs_3", "pi_3").await;
    let ours = serde_json::json!({ "metadata": { "underlay_payment_id": id.to_string() } });
    for (kind, object) in [
        (
            "payment_intent.succeeded",
            intent("pi_4", "succeeded", 5000),
        ),
        ("invoice.finalized", invoice("in_5", "open", None)),
    ] {
        shop.happen(kind, super::objects::with(object, ours.clone()))
            .await;
    }
    shop.run_jobs().await;
    let all = shop.all().await;
    assert_eq!(all.len(), 1);
    assert_eq!((all[0].person, super::shop::kept(&all[0])), (None, 20_000));
    assert!(all[0].record.is_some());
    shop.assert_settled().await;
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
                shop.try_expect(new).await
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
    Arc::into_inner(shop).unwrap().close().await;
}

/// The feature was turned off after someone subscribed. Their rows
/// are still there.
#[cfg(not(feature = "subscriptions"))]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_live_subscription_is_respected_with_the_feature_off() {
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
    let mut tx = shop.pool().begin().await.unwrap();
    let erasure = ErasureId(Uuid::now_v7());
    let refused = shop.payments.forget_person(&mut tx, erasure, person).await;
    assert_eq!(refused.unwrap_err().code(), "payments.subscription_live");
    drop(tx);
    let audit = underlay_db::audit::AuditTable::parse("product.audit_log").unwrap();
    let account = super::main_account();
    let staff = crate::Actor::Staff(Uuid::nil());
    let refused = crate::retire_account(shop.pool(), &audit, &account, staff, "moved").await;
    assert_eq!(refused.unwrap_err().code(), "payments.account_in_use");

    shop.sql("UPDATE payment.subscription SET status = 'canceled'")
        .await;
    forget(&shop, erasure, person).await;
    let cleared: bool = sqlx::query_scalar(
        "SELECT person_id IS NULL AND erasure_id IS NOT NULL AND status = 'canceled'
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
    let mut shop = Shop::open().await;
    let (ann, bo) = (shop.new_person().await, shop.new_person().await);
    for (person, order) in [(ann, "o1"), (bo, "o2")] {
        let mut new = expected(order, 5000);
        new.person = Some(person);
        let _ = shop.try_expect(new).await.unwrap();
    }
    let mut settings = shop.settings();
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

/// What contract 063 looks at before it deletes someone.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_a_deletion_should_wait_for() {
    let shop = Shop::open().await;
    let (person, other) = (shop.new_person().await, shop.new_person().await);
    for (person, order, checkout, payment) in [
        (person, "o1", "cs_1", "pi_1"),
        (other, "o2", "cs_2", "pi_2"),
    ] {
        let mut new = expected(order, 5000);
        new.person = Some(person);
        let id = shop.try_expect(new).await.unwrap();
        shop.payments.may_ask(id).await.unwrap();
        shop.stripe.put(session(checkout, Some(&id.to_string())));
        shop.pay(id, checkout, payment).await;
    }
    let look = async |person| {
        let mut conn = shop.pool().acquire().await.unwrap();
        let found = shop.payments.before_forgetting(&mut conn, person).await;
        let found = found.unwrap();
        let waits = (found.open_dispute.is_some(), found.pending_refund.is_some());
        (found.can_still_charge, waits)
    };
    assert_eq!(look(person).await, (false, (false, false)));
    shop.happen("refund.created", refund("re_1", "pi_1", 5, "pending"))
        .await;
    shop.run_jobs().await;
    assert_eq!(look(person).await, (false, (false, true)));
    let dispute = super::objects::dispute("dp_1", "pi_1", 1, "needs_response");
    shop.happen("charge.dispute.created", dispute).await;
    shop.run_jobs().await;
    assert_eq!(look(person).await, (false, (true, true)));
    assert_eq!(look(other).await, (false, (false, false)));
    shop.sql("UPDATE payment.refund SET status = 'succeeded'")
        .await;
    shop.sql("UPDATE payment.dispute SET status = 'won'").await;
    assert_eq!(look(person).await, (false, (false, false)));

    #[cfg(feature = "subscriptions")]
    for (status, charges) in [("active", true), ("canceled", false)] {
        sqlx::query(
            "INSERT INTO payment.subscription (id, account_id, source, status, person_id,
                 provider_subscription_id)
             SELECT gen_random_uuid(), id, 'found', $2, $1, $2 FROM payment.account",
        )
        .bind(if charges { other } else { person })
        .bind(status)
        .execute(shop.pool())
        .await
        .unwrap();
        let who = if charges { other } else { person };
        assert_eq!(look(who).await.0, charges, "{status}");
    }
    shop.close().await;
}

/// Whoever approves a deletion sees a concern only once, so its time is when it last changed
/// or became theirs, and not when it was last read.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_dispute_is_as_new_as_its_last_change_or_its_person() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let id = shop.try_expect(expected("o1", 5000)).await.unwrap();
    shop.payments.may_ask(id).await.unwrap();
    shop.stripe.put(session("cs_1", Some(&id.to_string())));
    shop.pay(id, "cs_1", "pi_1").await;
    let status = async |status: &str| {
        let dispute = super::objects::dispute("dp_1", "pi_1", 1, status);
        shop.happen("charge.dispute.updated", dispute).await;
        shop.run_jobs().await;
    };
    let since = async || {
        let mut conn = shop.pool().acquire().await.unwrap();
        let found = shop.payments.before_forgetting(&mut conn, person).await;
        found.unwrap().open_dispute
    };
    let age = async || {
        shop.sql("UPDATE payment.dispute SET updated_at = now() - interval '20 days'")
            .await;
    };
    let is_new =
        |since: Option<DateTime<Utc>>| since.unwrap() > Utc::now() - chrono::Duration::days(1);
    status("needs_response").await;
    age().await;
    assert_eq!(since().await, None);
    // It becomes theirs.
    let mut conn = shop.pool().acquire().await.unwrap();
    let mut row = crate::rows::find(&mut conn, id).await.unwrap();
    row.view.person = Some(person);
    crate::rows::save(&mut conn, &row).await.unwrap();
    drop(conn);
    assert!(is_new(since().await));
    // Read again, with nothing new.
    age().await;
    status("needs_response").await;
    assert!(!is_new(since().await));
    // Closed, then open again.
    status("warning_closed").await;
    assert_eq!(since().await, None);
    age().await;
    status("needs_response").await;
    assert!(is_new(since().await));
    shop.close().await;
}
