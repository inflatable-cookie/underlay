//! What catch-up finds of subscriptions.

use serde_json::json;
use uuid::Uuid;

use super::club::{expected, flags, Member};
use super::objects::with;
use super::shop::{staff, Shop};
use crate::{Asked, ErasureId, PaymentError, SubscriptionId, SubscriptionStatus};

fn member(name: &str, id: Uuid) -> Member {
    Member {
        name: name.into(),
        id: Some(SubscriptionId(id)),
    }
}

/// Cancelled, renewed, forgotten and lost, all since the backup.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_finds_every_subscription() {
    for (raised, minutes) in [(true, 60 * 24), (false, 10), (true, 60 * 24 * 40)] {
        let mut shop = Shop::open_long().await;
        let person = shop.new_person().await;
        let ann = shop.invite("ann", Some(person)).await;
        ann.joined(&shop).await;
        let ben = shop.join("ben").await;
        let cat = shop.sign_up(expected("cat", None)).await.unwrap();
        shop.back_up().await;

        // None of this is in the backup. Anchor timestamps to Postgres' clock minus
        // a small margin so host/VM skew cannot push them past catch-up's `until`.
        let at: i64 = sqlx::query_scalar("SELECT floor(extract(epoch FROM now()))::bigint - 2")
            .fetch_one(shop.pool())
            .await
            .unwrap();
        let ago = (chrono::Utc::now().timestamp() - at).max(2);
        let stamped = |object: serde_json::Value| with(object, json!({ "created": at }));
        shop.miss(
            "customer.subscription.deleted",
            stamped(ann.plan("canceled", 0)),
            ago,
        );
        ben.pays(&shop, 1);
        shop.miss("invoice.paid", ben.bill("paid", 1), ago);
        let cat = member("cat", cat.0);
        let dan = member("dan", Uuid::now_v7());
        let eve = member("eve", Uuid::now_v7());
        shop.stripe.put(stamped(cat.checkout()));
        shop.stripe.put(stamped(dan.checkout()));
        shop.stripe.put(stamped(eve.checked_out()));
        eve.pays(&shop, 0);
        shop.miss(
            "customer.subscription.created",
            stamped(eve.plan("active", 0)),
            ago,
        );

        shop.put_back(raised, minutes).await;
        shop.sql("DELETE FROM product.person").await;
        // Until it is read, the cancelled one still looks live.
        assert_eq!(
            forget(&shop, person).await,
            Some("payments.subscription_live")
        );
        shop.run_jobs().await;
        assert_eq!(shop.member(&ann).await.status, SubscriptionStatus::Canceled);
        assert_eq!(forget(&shop, person).await, None);
        assert_eq!(shop.all().await.len(), 4);

        for _ in 0..2 {
            let left = shop.left_over().await;
            assert_eq!(left.subscriptions.len(), 2, "{raised} {minutes}");
            assert!(shop.is_held().await && left.events.is_empty());
            shop.catch_up().await;
        }
        let lost = shop.subs().await;
        let lost: Vec<_> = lost.iter().filter(|view| view.record.is_none()).collect();
        assert_eq!(lost.len(), 2);
        for view in &lost {
            assert_eq!(flags(view), ["lost_row", "unmatched"]);
        }
        // The lost checkout can be looked for, and is found open.
        let found = shop.payments.find_asked_subscription(dan.id.unwrap()).await;
        assert!(matches!(found.unwrap(), Asked::Live(_)));

        let started = lost.iter().find(|view| view.provider_id.is_some()).unwrap();
        let record = super::club::plan("eve");
        shop.payments
            .match_subscription(started.id, record, None, staff(), "their receipt")
            .await
            .unwrap();
        let expired = with(dan.checkout(), json!({ "status": "expired" }));
        shop.happen("checkout.session.expired", expired).await;
        shop.run_jobs().await;
        assert!(shop.left_over().await.subscriptions.is_empty());
        if raised {
            shop.lift().await.unwrap();
        } else {
            shop.sweep().await;
        }
        assert!(!shop.is_held().await, "{raised} {minutes}");
        assert_eq!(shop.plan("eve").await, (true, 1));
        let again = shop.sign_up(expected("eve", None)).await;
        assert!(matches!(again, Err(PaymentError::AlreadySubscribed)));
        let other = shop.new_person().await;
        let again = shop.sign_up(expected("cat", Some(other))).await;
        assert!(matches!(again, Err(PaymentError::ExpectedDiffers)));
        shop.close().await;
    }
}

/// The refusal, if there was one.
async fn forget(shop: &Shop, person: Uuid) -> Option<&'static str> {
    let mut tx = shop.pool().begin().await.unwrap();
    let id = ErasureId(Uuid::now_v7());
    let done = shop.payments.forget_person(&mut tx, id, person).await;
    tx.commit().await.unwrap();
    done.err().map(|error| error.code())
}

/// Someone pays at a checkout whose row was lost, before staff get to it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lost_checkout_that_is_paid_is_one_subscription() {
    let shop = Shop::open_long().await;
    let dan = member("dan", Uuid::now_v7());
    shop.stripe.put(dan.checkout());
    shop.catch_up().await;
    assert!(shop.is_held().await);
    dan.joined(&shop).await;
    let all = shop.subs().await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].provider_id.as_deref(), Some("sub_dan"));
    assert_eq!(flags(&all[0]), ["lost_row", "unmatched"]);
    assert!(shop.is_held().await);
    shop.close().await;
}

/// A read must lock its subscriptions in order of ID, even one that it only
/// learns of from another payment for the same record.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_read_locks_subscriptions_in_order() {
    let shop = Shop::open().await;
    let ann = shop.join("ann").await;
    shop.sql(
        "UPDATE payment.payment SET record_kind = 'order', record_id = 'o1', purpose = 'main'",
    )
    .await;
    shop.sql(
        "INSERT INTO payment.subscription (id, account_id, source, status)
         SELECT '00000000-0000-0000-0000-000000000001', id, 'found', 'canceled'
         FROM payment.account",
    )
    .await;
    shop.sql(
        "INSERT INTO payment.payment (id, account_id, source, record_kind, record_id, status)
         SELECT '00000000-0000-0000-0000-000000000002', id, 'found', 'order', 'o1', 'ended'
         FROM payment.account",
    )
    .await;
    shop.sql(
        "INSERT INTO payment.subscription_payment (account_id, payment_id, subscription_id, reason)
         SELECT id, '00000000-0000-0000-0000-000000000002',
             '00000000-0000-0000-0000-000000000001', 'manual' FROM payment.account",
    )
    .await;
    // Someone has the first one, so the read waits for it and holds no other.
    let mut first = shop.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM payment.subscription ORDER BY id LIMIT 1 FOR UPDATE")
        .execute(&mut *first)
        .await
        .unwrap();
    let id = ann.id.unwrap();
    let reading = shop.payments.refresh_subscription(id, staff(), "look");
    let looking = async {
        let waits = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
            WHERE datname = current_database() AND wait_event_type = 'Lock')";
        let mut conn = shop.pool().acquire().await.unwrap();
        while !sqlx::query_scalar::<_, bool>(waits)
            .fetch_one(&mut *conn)
            .await
            .unwrap()
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let free: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM payment.subscription WHERE id = $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .unwrap();
        first.commit().await.unwrap();
        free
    };
    let (read, free) = tokio::join!(reading, looking);
    read.unwrap();
    assert_eq!(free, Some(1), "it held a later one while it waited");
    shop.close().await;
}
