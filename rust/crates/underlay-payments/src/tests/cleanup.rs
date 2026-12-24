//! Clean-up of old events and (while gated off for Q-012) old payments.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use uuid::Uuid;

use super::objects::{dispute, intent, refund, session, with};
use super::shop::{expected, paid_session, Shop};
use super::{count, main_account};
use crate::cleanup::{CleanUpJob, EVENTS_CLEANED, PAYMENTS_REMOVED};
use crate::error::PaymentError;
use crate::jobs::CLEAN_UP;
use crate::settings::{
    KeepSettings, DEFAULT_APPLIED_EVENT_DAYS, DEFAULT_IGNORED_EVENT_DAYS, MIN_EVENT_HISTORY_DAYS,
    RECOMMENDED_PAYMENT_DAYS,
};
use crate::{PaymentId, Payments, RestoreNumber};

pub(super) async fn db_now(shop: &Shop) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT now()")
        .fetch_one(shop.pool())
        .await
        .unwrap()
}

pub(super) async fn account_id(shop: &Shop) -> Uuid {
    sqlx::query_scalar("SELECT id FROM payment.account WHERE name = 'main'")
        .fetch_one(shop.pool())
        .await
        .unwrap()
}

/// Insert a finalized payment (plus optional object/refund/dispute/event) at exact times.
pub(super) async fn insert_payment(
    shop: &Shop,
    status: &str,
    created_at: DateTime<Utc>,
    paid_at: Option<DateTime<Utc>>,
    attention: &[&str],
) -> Uuid {
    let id = Uuid::now_v7();
    let acc = account_id(shop).await;
    let flags: Vec<String> = attention.iter().map(|flag| (*flag).to_owned()).collect();
    sqlx::query(
        "INSERT INTO payment.payment
             (id, account_id, source, status, currency, amount_paid, paid_at, attention,
              read_ticket, applied_ticket, applied_read_at, created_at, updated_at)
         VALUES ($1, $2, 'found', $3, 'gbp', 5000, $4, $5, 1, 1, $6, $7, $7)",
    )
    .bind(id)
    .bind(acc)
    .bind(status)
    .bind(paid_at)
    .bind(&flags)
    .bind(paid_at.unwrap_or(created_at))
    .bind(created_at)
    .execute(shop.pool())
    .await
    .unwrap();
    id
}

pub(super) async fn insert_event(
    shop: &Shop,
    event_id: &str,
    kind: &str,
    status: &str,
    payment_id: Option<Uuid>,
    received_at: DateTime<Utc>,
    settled_at: Option<DateTime<Utc>>,
) -> Uuid {
    let id = Uuid::now_v7();
    let acc = account_id(shop).await;
    let object_id = (status != "ignored").then_some("pi_1");
    let reason = (status == "stuck").then_some("hook_failed");
    sqlx::query(
        "INSERT INTO payment.provider_event
             (id, account_id, event_id, kind, object_id, source, status, settled_at, reason,
              payment_id, occurred_at, received_at, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, 'webhook', $6, $7, $8, $9, $10, $10, $10, $10)",
    )
    .bind(id)
    .bind(acc)
    .bind(event_id)
    .bind(kind)
    .bind(object_id)
    .bind(status)
    .bind(settled_at)
    .bind(reason)
    .bind(payment_id)
    .bind(received_at)
    .execute(shop.pool())
    .await
    .unwrap();
    id
}

async fn insert_refund(
    shop: &Shop,
    payment_id: Uuid,
    provider_id: &str,
    status: &str,
    requested_at: DateTime<Utc>,
) {
    let acc = account_id(shop).await;
    sqlx::query(
        "INSERT INTO payment.refund
             (id, account_id, payment_id, provider_refund_id, amount, currency, status,
              requested_at, created_at, updated_at)
         VALUES ($1, $2, $3, $4, 1000, 'gbp', $5, $6, $6, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(acc)
    .bind(payment_id)
    .bind(provider_id)
    .bind(status)
    .bind(requested_at)
    .execute(shop.pool())
    .await
    .unwrap();
}

async fn insert_dispute(
    shop: &Shop,
    payment_id: Uuid,
    provider_id: &str,
    status: &str,
    opened_at: DateTime<Utc>,
) {
    let acc = account_id(shop).await;
    sqlx::query(
        "INSERT INTO payment.dispute
             (id, account_id, payment_id, provider_dispute_id, amount, currency, stage, status,
              provider_status, opened_at, created_at, updated_at)
         VALUES ($1, $2, $3, $4, 1000, 'gbp', 'dispute', $5, $5, $6, $6, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(acc)
    .bind(payment_id)
    .bind(provider_id)
    .bind(status)
    .bind(opened_at)
    .execute(shop.pool())
    .await
    .unwrap();
}

async fn exists(shop: &Shop, table: &str, id: Uuid) -> bool {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM payment.{table} WHERE id = $1)"
    )))
    .bind(id)
    .fetch_one(shop.pool())
    .await
    .unwrap()
}

async fn start_with(shop: &mut Shop, keep: KeepSettings) {
    let mut settings = shop.settings();
    settings.keep = keep;
    shop.restart_with(settings).await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn keep_settings_defaults_limits_and_q012_gate() {
    let defaults = KeepSettings::new(RECOMMENDED_PAYMENT_DAYS);
    assert_eq!(defaults.applied_events_days, DEFAULT_APPLIED_EVENT_DAYS);
    assert_eq!(defaults.applied_events_days, 365);
    assert_eq!(defaults.ignored_events_days, DEFAULT_IGNORED_EVENT_DAYS);
    assert_eq!(defaults.ignored_events_days, 90);
    assert_eq!(defaults.payments_days, RECOMMENDED_PAYMENT_DAYS);
    assert!(!defaults.remove_old_payments);

    let shop = Shop::open().await;
    let err = shop.payments.remove_old_payments().await.unwrap_err();
    assert!(matches!(err, PaymentError::CleanupDisabled));
    assert_eq!(err.code(), "payments.cleanup_disabled");

    for bad in [
        KeepSettings {
            applied_events_days: MIN_EVENT_HISTORY_DAYS - 1,
            ..defaults
        },
        KeepSettings {
            ignored_events_days: MIN_EVENT_HISTORY_DAYS - 1,
            ..defaults
        },
        KeepSettings::new(0),
        KeepSettings {
            applied_events_days: 400_000,
            ..defaults
        },
        KeepSettings {
            ignored_events_days: 400_000,
            ..defaults
        },
        KeepSettings::new(400_000),
    ] {
        let mut settings = shop.settings();
        settings.keep = bad;
        let err = Payments::start(shop.pool().clone(), settings, shop.alerts.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "payments.settings_invalid", "{bad:?}");
    }

    // Sweep schedules event clean-up once a day at lower priority, never payment removal.
    let old = db_now(&shop).await - Duration::days(3000);
    let old_payment = insert_payment(&shop, "paid", old, Some(old), &[]).await;
    shop.payments.sweep().await.unwrap();
    let jobs: Vec<(String, i32)> =
        sqlx::query_as("SELECT job_type, priority FROM platform.job WHERE job_type = $1")
            .bind(CLEAN_UP)
            .fetch_all(shop.pool())
            .await
            .unwrap();
    assert_eq!(jobs, [(CLEAN_UP.to_owned(), -1)]);
    shop.run_jobs().await;
    assert!(exists(&shop, "payment", old_payment).await);
    // Running sweep again the same day does not queue another clean-up job.
    shop.payments.sweep().await.unwrap();
    assert_eq!(count(shop.pool(), "platform.job").await, 1);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn events_are_kept_and_removed_around_their_limits_and_rules() {
    let shop = Shop::open().await;
    let now = db_now(&shop).await;
    let applied_just_before = now - Duration::days(365) + Duration::seconds(2);
    let applied_just_after = now - Duration::days(365) - Duration::seconds(2);
    let ignored_just_before = now - Duration::days(90) + Duration::seconds(2);
    let ignored_just_after = now - Duration::days(90) - Duration::seconds(2);
    let very_old = now - Duration::days(400);

    let clean_pay = insert_payment(&shop, "paid", very_old, Some(very_old), &[]).await;
    sqlx::query("UPDATE payment.payment SET applied_read_at = $2 WHERE id = $1")
        .bind(clean_pay)
        .bind(applied_just_before)
        .execute(shop.pool())
        .await
        .unwrap();
    let flagged_pay =
        insert_payment(&shop, "paid", very_old, Some(very_old), &["amount_differs"]).await;
    let open_pay = insert_payment(&shop, "open", very_old, None, &[]).await;
    let pending_ref_pay = insert_payment(&shop, "paid", very_old, Some(very_old), &[]).await;
    insert_refund(&shop, pending_ref_pay, "re_pend", "pending", very_old).await;
    let open_disp_pay = insert_payment(&shop, "paid", very_old, Some(very_old), &[]).await;
    insert_dispute(&shop, open_disp_pay, "dp_open", "open", very_old).await;
    let done_ref_pay = insert_payment(&shop, "paid", very_old, Some(very_old), &[]).await;
    insert_refund(&shop, done_ref_pay, "re_ok", "succeeded", very_old).await;
    insert_dispute(&shop, done_ref_pay, "dp_won", "won", very_old).await;

    let untold_pay = insert_payment(&shop, "paid", very_old, Some(very_old), &[]).await;
    sqlx::query("UPDATE payment.payment SET version = 2, told_version = 1 WHERE id = $1")
        .bind(untold_pay)
        .execute(shop.pool())
        .await
        .unwrap();
    let reading_pay = insert_payment(&shop, "paid", very_old, Some(very_old), &[]).await;
    sqlx::query("UPDATE payment.payment SET read_ticket = 2, applied_ticket = 1 WHERE id = $1")
        .bind(reading_pay)
        .execute(shop.pool())
        .await
        .unwrap();
    let unread_at_pay = insert_payment(&shop, "paid", very_old, Some(very_old), &[]).await;
    sqlx::query("UPDATE payment.payment SET applied_read_at = $2 WHERE id = $1")
        .bind(unread_at_pay)
        .bind(very_old - Duration::seconds(10))
        .execute(shop.pool())
        .await
        .unwrap();

    let ev_applied_keep = insert_event(
        &shop,
        "evt_a_keep",
        "payment_intent.succeeded",
        "applied",
        Some(clean_pay),
        applied_just_before,
        Some(applied_just_before),
    )
    .await;
    let ev_applied_go = insert_event(
        &shop,
        "evt_a_go",
        "payment_intent.succeeded",
        "applied",
        Some(clean_pay),
        applied_just_after,
        Some(applied_just_after),
    )
    .await;
    let ev_done_ref_go = insert_event(
        &shop,
        "evt_done_ref_go",
        "charge.refunded",
        "applied",
        Some(done_ref_pay),
        very_old,
        Some(very_old),
    )
    .await;
    let ev_ignored_keep = insert_event(
        &shop,
        "evt_i_keep",
        "customer.created",
        "ignored",
        None,
        ignored_just_before,
        None,
    )
    .await;
    let ev_ignored_go = insert_event(
        &shop,
        "evt_i_go",
        "customer.created",
        "ignored",
        None,
        ignored_just_after,
        None,
    )
    .await;
    let ev_unsettled = insert_event(
        &shop,
        "evt_unsettled",
        "payment_intent.succeeded",
        "applied",
        Some(clean_pay),
        very_old,
        None,
    )
    .await;
    let ev_received = insert_event(
        &shop,
        "evt_received",
        "payment_intent.succeeded",
        "received",
        Some(clean_pay),
        very_old,
        None,
    )
    .await;
    let ev_stuck = insert_event(
        &shop,
        "evt_stuck",
        "payment_intent.succeeded",
        "stuck",
        Some(clean_pay),
        very_old,
        Some(very_old),
    )
    .await;
    let ev_flagged = insert_event(
        &shop,
        "evt_flagged",
        "payment_intent.succeeded",
        "applied",
        Some(flagged_pay),
        very_old,
        Some(very_old),
    )
    .await;
    let ev_open = insert_event(
        &shop,
        "evt_open",
        "payment_intent.succeeded",
        "applied",
        Some(open_pay),
        very_old,
        Some(very_old),
    )
    .await;
    let ev_pending_ref = insert_event(
        &shop,
        "evt_pend_ref",
        "charge.refunded",
        "applied",
        Some(pending_ref_pay),
        very_old,
        Some(very_old),
    )
    .await;
    let ev_open_disp = insert_event(
        &shop,
        "evt_open_disp",
        "charge.dispute.created",
        "applied",
        Some(open_disp_pay),
        very_old,
        Some(very_old),
    )
    .await;
    let ev_untold = insert_event(
        &shop,
        "evt_untold",
        "payment_intent.succeeded",
        "applied",
        Some(untold_pay),
        very_old,
        Some(very_old),
    )
    .await;
    let ev_reading = insert_event(
        &shop,
        "evt_reading",
        "payment_intent.succeeded",
        "applied",
        Some(reading_pay),
        very_old,
        Some(very_old),
    )
    .await;
    let ev_unread_at = insert_event(
        &shop,
        "evt_unread_at",
        "payment_intent.succeeded",
        "applied",
        Some(unread_at_pay),
        very_old,
        Some(very_old),
    )
    .await;

    // Account held: nothing goes.
    shop.sql(
        "UPDATE payment.account SET held_since = now() - interval '1 day',
             held_reason = 'missing_event'",
    )
    .await;
    let deleted = shop
        .payments
        .run_clean_up(CleanUpJob::default(), 500)
        .await
        .unwrap();
    assert_eq!(deleted, 0);
    assert!(exists(&shop, "provider_event", ev_applied_go).await);

    // Caught up marker behind the event: still kept.
    shop.sql("UPDATE payment.account SET held_since = NULL, held_reason = NULL")
        .await;
    sqlx::query("UPDATE payment.account SET caught_up_to = $1")
        .bind(very_old - Duration::days(1))
        .execute(shop.pool())
        .await
        .unwrap();
    let deleted = shop
        .payments
        .run_clean_up(CleanUpJob::default(), 500)
        .await
        .unwrap();
    assert_eq!(deleted, 0);

    // Clear hold and catch-up marker: only eligible events go.
    shop.sql("UPDATE payment.account SET caught_up_to = now()")
        .await;
    let deleted = shop
        .payments
        .run_clean_up(CleanUpJob::default(), 500)
        .await
        .unwrap();
    assert_eq!(deleted, 3);
    for gone in [ev_applied_go, ev_done_ref_go, ev_ignored_go] {
        assert!(!exists(&shop, "provider_event", gone).await, "{gone}");
    }
    for kept in [
        ev_applied_keep,
        ev_ignored_keep,
        ev_unsettled,
        ev_received,
        ev_stuck,
        ev_flagged,
        ev_open,
        ev_pending_ref,
        ev_open_disp,
        ev_untold,
        ev_reading,
        ev_unread_at,
    ] {
        assert!(exists(&shop, "provider_event", kept).await, "{kept}");
    }
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM product.audit_log WHERE action = $1")
            .bind(EVENTS_CLEANED)
            .fetch_one(shop.pool())
            .await
            .unwrap();
    assert_eq!(audited, 1);

    // Restore pending keeps events too.
    let mut shop = shop;
    let ev_restore_keep = insert_event(
        &shop,
        "evt_restore_keep",
        "customer.created",
        "ignored",
        None,
        very_old,
        None,
    )
    .await;
    let mut settings = shop.settings();
    settings.restore_number = RestoreNumber::new(1).unwrap();
    shop.restart_with(settings).await;
    let deleted = shop
        .payments
        .run_clean_up(CleanUpJob::default(), 500)
        .await
        .unwrap();
    assert_eq!(deleted, 0);
    assert!(exists(&shop, "provider_event", ev_restore_keep).await);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn payments_follow_age_late_refund_dispute_changeability_and_cascade() {
    let mut shop = Shop::open().await;
    let mut keep = KeepSettings::new(2557);
    keep.remove_old_payments = true;
    start_with(&mut shop, keep).await;

    let now = db_now(&shop).await;
    let before = now - Duration::days(2557) + Duration::seconds(2);
    let after = now - Duration::days(2557) - Duration::seconds(2);
    let ancient = now - Duration::days(3000);

    let paid_keep = insert_payment(&shop, "paid", ancient, Some(before), &[]).await;
    let paid_go = insert_payment(&shop, "paid", ancient, Some(after), &["unmatched"]).await;
    let acc = account_id(&shop).await;
    sqlx::query(
        "INSERT INTO payment.payment_object (account_id, object_id, kind, payment_id)
         VALUES ($1, 'pi_gone', 'payment_intent', $2)",
    )
    .bind(acc)
    .bind(paid_go)
    .execute(shop.pool())
    .await
    .unwrap();
    insert_refund(&shop, paid_go, "re_gone", "succeeded", after).await;
    insert_dispute(&shop, paid_go, "dp_gone", "lost", after).await;
    let ev_with_pay = insert_event(
        &shop,
        "evt_with_pay",
        "payment_intent.succeeded",
        "stuck",
        Some(paid_go),
        after,
        Some(after),
    )
    .await;

    // Unpaid ended payment counts from created_at.
    let ended_keep = insert_payment(&shop, "ended", before, None, &[]).await;
    let ended_go = insert_payment(&shop, "ended", after, None, &[]).await;

    // Late refund / dispute push age forward.
    let late_ref_keep = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    insert_refund(&shop, late_ref_keep, "re_late_keep", "succeeded", before).await;
    let late_ref_go = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    insert_refund(&shop, late_ref_go, "re_late_go", "succeeded", after).await;
    let late_disp_keep = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    insert_dispute(&shop, late_disp_keep, "dp_late_keep", "won", before).await;
    let late_disp_go = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    insert_dispute(&shop, late_disp_go, "dp_late_go", "closed", after).await;

    // Anything that can still change stays regardless of age.
    let live_open = insert_payment(&shop, "open", ancient, None, &[]).await;
    let live_proc = insert_payment(&shop, "processing", ancient, None, &[]).await;
    let live_unk = insert_payment(&shop, "unknown", ancient, None, &[]).await;
    let pend_ref = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    insert_refund(&shop, pend_ref, "re_pend", "pending", ancient).await;
    let unk_ref = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    insert_refund(&shop, unk_ref, "re_unk", "a_new_status", ancient).await;
    let open_disp = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    insert_dispute(&shop, open_disp, "dp_open", "open", ancient).await;
    let unk_disp = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    insert_dispute(&shop, unk_disp, "dp_unk", "a_new_status", ancient).await;

    // A newer merged_into child protects its parent from cascade deletion.
    let parent_protected = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    let child_new = insert_payment(&shop, "ended", before, None, &[]).await;
    sqlx::query("UPDATE payment.payment SET amount_paid = 0, currency = NULL, merged_into = $2 WHERE id = $1")
        .bind(child_new)
        .bind(parent_protected)
        .execute(shop.pool())
        .await
        .unwrap();

    // An old merged_into child and parent both go together.
    let parent_go = insert_payment(&shop, "paid", ancient, Some(ancient), &[]).await;
    let child_go = insert_payment(&shop, "ended", ancient, None, &[]).await;
    sqlx::query("UPDATE payment.payment SET amount_paid = 0, currency = NULL, merged_into = $2 WHERE id = $1")
        .bind(child_go)
        .bind(parent_go)
        .execute(shop.pool())
        .await
        .unwrap();

    let removed = shop.payments.remove_old_payments().await.unwrap();
    assert_eq!(removed.payments, 6);
    for gone in [
        paid_go,
        ended_go,
        late_ref_go,
        late_disp_go,
        parent_go,
        child_go,
    ] {
        assert!(!exists(&shop, "payment", gone).await, "{gone}");
    }
    assert!(!exists(&shop, "provider_event", ev_with_pay).await);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM payment.payment_object WHERE object_id = 'pi_gone'"
        )
        .fetch_one(shop.pool())
        .await
        .unwrap(),
        0
    );
    for kept in [
        paid_keep,
        ended_keep,
        late_ref_keep,
        late_disp_keep,
        live_open,
        live_proc,
        live_unk,
        pend_ref,
        unk_ref,
        open_disp,
        unk_disp,
        parent_protected,
        child_new,
    ] {
        assert!(exists(&shop, "payment", kept).await, "{kept}");
    }
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM product.audit_log WHERE action = $1")
            .bind(PAYMENTS_REMOVED)
            .fetch_one(shop.pool())
            .await
            .unwrap();
    assert_eq!(audited, 1);
    shop.close().await;
}

#[cfg(feature = "subscriptions")]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn final_subscriptions_go_once_old_and_empty() {
    let mut shop = Shop::open().await;
    let mut keep = KeepSettings::new(2557);
    keep.remove_old_payments = true;
    start_with(&mut shop, keep).await;

    let acc = account_id(&shop).await;
    let now = db_now(&shop).await;
    let before = now - Duration::days(2557) + Duration::seconds(2);
    let after = now - Duration::days(2557) - Duration::seconds(2);
    let ancient = now - Duration::days(3000);

    let add_sub = |status: &'static str, ended: Option<DateTime<Utc>>, made: DateTime<Utc>| {
        let pool = shop.pool().clone();
        async move {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO payment.subscription
                     (id, account_id, source, status, ended_at, created_at, updated_at)
                 VALUES ($1, $2, 'found', $3, $4, $5, $5)",
            )
            .bind(id)
            .bind(acc)
            .bind(status)
            .bind(ended)
            .bind(made)
            .execute(&pool)
            .await
            .unwrap();
            id
        }
    };
    let link = |sub: Uuid, pay: Uuid| {
        let pool = shop.pool().clone();
        async move {
            sqlx::query(
                "INSERT INTO payment.subscription_payment
                     (account_id, payment_id, subscription_id, reason)
                 VALUES ($1, $2, $3, 'first')",
            )
            .bind(acc)
            .bind(pay)
            .bind(sub)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("UPDATE payment.subscription SET latest_payment_id = $2 WHERE id = $1")
                .bind(sub)
                .bind(pay)
                .execute(&pool)
                .await
                .unwrap();
        }
    };

    let final_keep_age = add_sub("canceled", Some(before), ancient).await;
    let final_go_empty = add_sub("never_started", None, after).await;
    let final_go_with_old_pay = add_sub("canceled", Some(after), ancient).await;
    let old_pay = insert_payment(&shop, "paid", ancient, Some(after), &[]).await;
    link(final_go_with_old_pay, old_pay).await;
    let final_keep_new_pay = add_sub("canceled", Some(after), ancient).await;
    let new_pay = insert_payment(&shop, "paid", ancient, Some(before), &[]).await;
    link(final_keep_new_pay, new_pay).await;
    let active_keep = add_sub("active", None, ancient).await;
    let active_old_pay = insert_payment(&shop, "paid", ancient, Some(after), &[]).await;
    link(active_keep, active_old_pay).await;

    let removed = shop.payments.remove_old_payments().await.unwrap();
    assert_eq!((removed.payments, removed.subscriptions), (2, 2));
    for gone in [final_go_empty, final_go_with_old_pay] {
        assert!(!exists(&shop, "subscription", gone).await, "{gone}");
    }
    for kept in [final_keep_age, final_keep_new_pay, active_keep] {
        assert!(exists(&shop, "subscription", kept).await, "{kept}");
    }
    let latest: Option<Uuid> =
        sqlx::query_scalar("SELECT latest_payment_id FROM payment.subscription WHERE id = $1")
            .bind(active_keep)
            .fetch_one(shop.pool())
            .await
            .unwrap();
    assert_eq!(latest, None);
    shop.close().await;
}

#[cfg(feature = "subscriptions")]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn event_clean_up_keeps_live_and_flagged_subscription_events() {
    let shop = Shop::open().await;
    let acc = account_id(&shop).await;
    let now = db_now(&shop).await;
    let old = now - Duration::days(400);
    let read_at = now - Duration::days(300);

    let add_sub = |status: &'static str, attention: &'static [&'static str]| {
        let pool = shop.pool().clone();
        async move {
            let id = Uuid::now_v7();
            let flags: Vec<String> = attention.iter().map(|f| (*f).to_owned()).collect();
            sqlx::query(
                "INSERT INTO payment.subscription
                     (id, account_id, source, status, attention, read_ticket, applied_ticket,
                      applied_read_at, ended_at, created_at, updated_at)
                 VALUES ($1, $2, 'found', $3, $4, 1, 1, $5, $6, $7, $7)",
            )
            .bind(id)
            .bind(acc)
            .bind(status)
            .bind(&flags)
            .bind(read_at)
            .bind((status == "canceled").then_some(old))
            .bind(old)
            .execute(&pool)
            .await
            .unwrap();
            id
        }
    };
    let add_sub_event = |event_id: &'static str, sub: Uuid| {
        let pool = shop.pool().clone();
        async move {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO payment.provider_event
                     (id, account_id, event_id, kind, object_id, source, status, settled_at,
                      subscription_id, occurred_at, received_at, created_at, updated_at)
                 VALUES ($1, $2, $3, 'customer.subscription.updated', 'sub_1', 'webhook',
                         'applied', $4, $5, $4, $4, $4, $4)",
            )
            .bind(id)
            .bind(acc)
            .bind(event_id)
            .bind(old)
            .bind(sub)
            .execute(&pool)
            .await
            .unwrap();
            id
        }
    };

    let active = add_sub("active", &[]).await;
    let flagged = add_sub("canceled", &["unmatched"]).await;
    let done = add_sub("canceled", &[]).await;
    let ev_active = add_sub_event("evt_sub_active", active).await;
    let ev_flagged = add_sub_event("evt_sub_flagged", flagged).await;
    let ev_done = add_sub_event("evt_sub_done", done).await;
    shop.sql("UPDATE payment.account SET caught_up_to = now()")
        .await;

    let deleted = shop
        .payments
        .run_clean_up(CleanUpJob::default(), 500)
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    assert!(exists(&shop, "provider_event", ev_active).await);
    assert!(exists(&shop, "provider_event", ev_flagged).await);
    assert!(!exists(&shop, "provider_event", ev_done).await);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_killed_clean_up_job_is_recovered_and_resumes_from_its_cursor() {
    let shop = Shop::open().await;
    let old = db_now(&shop).await - Duration::days(400);
    for i in 0..5 {
        insert_event(
            &shop,
            &format!("evt_crash_{i}"),
            "customer.created",
            "ignored",
            None,
            old,
            None,
        )
        .await;
    }
    shop.sql("UPDATE payment.account SET caught_up_to = now()")
        .await;

    // Batch 1 deletes 2 events and commits the follow-up cursor job.
    assert_eq!(
        shop.payments
            .run_clean_up(CleanUpJob::default(), 2)
            .await
            .unwrap(),
        2
    );
    assert_eq!(count(shop.pool(), "payment.provider_event").await, 3);

    let repo = underlay_jobs::postgres::JobRepository::new(shop.pool().clone());
    let claimed = repo.claim_batch("dead-worker", 1).await.unwrap();
    assert_eq!(claimed.len(), 1);
    let job_id = claimed[0].id.0;
    let cursor_before = claimed[0].payload.clone();
    assert!(cursor_before.get("after").is_some());

    // Claimed 9 minutes ago: left alone by sweep.
    sqlx::query(
        "UPDATE platform.job SET status = 'running',
             claimed_at = now() - interval '9 minutes',
             started_at = now() - interval '9 minutes',
             heartbeat_at = now() - interval '9 minutes'
         WHERE id = $1",
    )
    .bind(job_id)
    .execute(shop.pool())
    .await
    .unwrap();
    shop.payments.sweep().await.unwrap();
    let (status, payload): (String, serde_json::Value) =
        sqlx::query_as("SELECT status, payload FROM platform.job WHERE id = $1")
            .bind(job_id)
            .fetch_one(shop.pool())
            .await
            .unwrap();
    assert_eq!(status, "running");
    assert_eq!(payload, cursor_before);

    // Claimed 11 minutes ago: sweep recovers it with cursor intact and queues no duplicate.
    sqlx::query(
        "UPDATE platform.job SET
             claimed_at = now() - interval '11 minutes',
             started_at = now() - interval '11 minutes',
             heartbeat_at = now() - interval '11 minutes'
         WHERE id = $1",
    )
    .bind(job_id)
    .execute(shop.pool())
    .await
    .unwrap();
    shop.payments.sweep().await.unwrap();
    let jobs: Vec<(String, i32, serde_json::Value)> =
        sqlx::query_as("SELECT status, attempts, payload FROM platform.job WHERE job_type = $1")
            .bind(CLEAN_UP)
            .fetch_all(shop.pool())
            .await
            .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].0, "pending");
    assert_eq!(jobs[0].2, cursor_before);

    shop.run_jobs().await;
    let (status, attempts): (String, i32) =
        sqlx::query_as("SELECT status, attempts FROM platform.job WHERE id = $1")
            .bind(job_id)
            .fetch_one(shop.pool())
            .await
            .unwrap();
    assert_eq!((status.as_str(), attempts), ("succeeded", 2));
    assert_eq!(count(shop.pool(), "payment.provider_event").await, 0);
    let total_deleted: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum((details->>'deleted')::bigint), 0)::bigint
         FROM product.audit_log WHERE action = $1",
    )
    .bind(EVENTS_CLEANED)
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert_eq!(total_deleted, 5);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn cleanup_gives_way_handles_concurrent_runs_and_resumes_across_batches() {
    let mut shop = Shop::open().await;
    let mut keep = KeepSettings::new(2557);
    keep.remove_old_payments = true;
    start_with(&mut shop, keep).await;

    let old = db_now(&shop).await - Duration::days(3000);
    let mut pay_ids = Vec::new();
    for _ in 0..5 {
        pay_ids.push(insert_payment(&shop, "paid", old, Some(old), &[]).await);
    }
    let locked_pay = pay_ids[0];
    let mut ev_ids = Vec::new();
    for i in 0..5 {
        ev_ids.push(
            insert_event(
                &shop,
                &format!("evt_batch_{i}"),
                "customer.created",
                "ignored",
                None,
                old,
                None,
            )
            .await,
        );
    }
    shop.sql("UPDATE payment.account SET caught_up_to = now()")
        .await;

    // A live transaction holds one payment; clean-up skips it without waiting.
    let mut tx = shop.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM payment.payment WHERE id = $1 FOR NO KEY UPDATE")
        .bind(locked_pay)
        .execute(&mut *tx)
        .await
        .unwrap();
    let removed = shop.payments.remove_old_payments_batched(2).await.unwrap();
    assert_eq!(removed.payments, 4);
    assert!(exists(&shop, "payment", locked_pay).await);
    tx.rollback().await.unwrap();

    // Event clean-up stops after one batch of 2 and queues the next with a cursor.
    let deleted = shop
        .payments
        .run_clean_up(CleanUpJob::default(), 2)
        .await
        .unwrap();
    assert_eq!(deleted, 2);
    let queued: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM platform.job WHERE job_type = $1 LIMIT 1")
            .bind(CLEAN_UP)
            .fetch_one(shop.pool())
            .await
            .unwrap();
    let next: CleanUpJob = serde_json::from_value(queued).unwrap();
    assert!(next.after.is_some());

    // Two concurrent event clean-ups and two concurrent payment clean-ups never double-count.
    let p = Arc::new(shop.payments.clone());
    let (e1, e2) = tokio::join!(
        p.run_clean_up(next.clone(), 2),
        p.run_clean_up(next.clone(), 2)
    );
    assert_eq!(e1.unwrap() + e2.unwrap(), 3);
    let (r1, r2) = tokio::join!(
        p.remove_old_payments_batched(2),
        p.remove_old_payments_batched(2)
    );
    assert_eq!(r1.unwrap().payments + r2.unwrap().payments, 1);
    shop.run_jobs().await;
    assert_eq!(count(shop.pool(), "payment.provider_event").await, 0);
    assert_eq!(count(shop.pool(), "payment.payment").await, 0);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn catch_up_and_long_gap_do_not_bring_back_removed_items() {
    let mut shop = Shop::open().await;
    let mut keep = KeepSettings::new(2557);
    keep.remove_old_payments = true;
    start_with(&mut shop, keep).await;

    let now = db_now(&shop).await;
    let old = now - Duration::days(3000);
    let old_ts = old.timestamp();
    let removed_pay = insert_payment(&shop, "paid", old, Some(old), &[]).await;
    let removed_ev = insert_event(
        &shop,
        "evt_removed",
        "payment_intent.succeeded",
        "applied",
        Some(removed_pay),
        old,
        Some(old),
    )
    .await;
    // A recently-occurred event cascade-deleted with the old payment must also stay gone.
    let recent_ev_at = now - Duration::days(2);
    let removed_recent_ev = insert_event(
        &shop,
        "evt_removed_recent",
        "payment_intent.succeeded",
        "applied",
        Some(removed_pay),
        recent_ev_at,
        Some(recent_ev_at),
    )
    .await;
    let kept_open = insert_payment(&shop, "open", old, None, &[]).await;
    let acc = account_id(&shop).await;
    sqlx::query(
        "INSERT INTO payment.payment_object (account_id, object_id, kind, payment_id)
         VALUES ($1, 'cs_kept_open', 'checkout_session', $2)",
    )
    .bind(acc)
    .bind(kept_open)
    .execute(shop.pool())
    .await
    .unwrap();
    shop.sql("UPDATE payment.account SET caught_up_to = now()")
        .await;

    // Stripe still holds the removed checkout, intent, refund, dispute and event.
    shop.stripe.put(with(
        session("cs_removed", Some(&removed_pay.to_string())),
        json!({ "status": "complete", "payment_status": "paid",
                "payment_intent": "pi_removed", "created": old_ts }),
    ));
    shop.stripe.put(with(
        intent("pi_removed", "succeeded", 5000),
        json!({ "created": old_ts }),
    ));
    shop.stripe.put(with(
        refund("re_removed", "pi_removed", 1000, "succeeded"),
        json!({ "created": old_ts }),
    ));
    shop.stripe.put(with(
        dispute("dp_removed", "pi_removed", 1000, "won"),
        json!({ "created": old_ts }),
    ));
    shop.stripe.add_event(json!({
        "id": "evt_removed", "object": "event", "type": "payment_intent.succeeded",
        "livemode": false, "created": old_ts,
        "data": { "object": { "id": "pi_removed", "object": "payment_intent" } }
    }));
    shop.stripe.add_event(json!({
        "id": "evt_removed_recent", "object": "event", "type": "payment_intent.succeeded",
        "livemode": false, "created": recent_ev_at.timestamp(),
        "data": { "object": { "id": "pi_removed", "object": "payment_intent" } }
    }));

    // Stripe also has the kept open checkout (now paid) and a fresh payment.
    let fresh_pay = shop.try_expect(expected("fresh", 5000)).await.unwrap();
    shop.payments.may_ask(fresh_pay).await.unwrap();
    let fresh_ts = (now - Duration::minutes(10)).timestamp();
    shop.stripe.put(with(
        paid_session("cs_fresh", &fresh_pay, "pi_fresh"),
        json!({ "created": fresh_ts }),
    ));
    shop.stripe.put(with(
        intent("pi_fresh", "succeeded", 5000),
        json!({ "created": fresh_ts }),
    ));
    shop.stripe.put(with(
        session("cs_kept_open", Some(&kept_open.to_string())),
        json!({ "status": "expired", "created": old_ts }),
    ));

    // Remove the old event and old payment.
    assert_eq!(
        shop.payments
            .run_clean_up(CleanUpJob::default(), 500)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        shop.payments.remove_old_payments().await.unwrap().payments,
        1
    );
    assert!(!exists(&shop, "provider_event", removed_ev).await);
    assert!(!exists(&shop, "provider_event", removed_recent_ev).await);
    assert!(!exists(&shop, "payment", removed_pay).await);

    // Long-gap catch-up covering the removed payment's era brings nothing removed back,
    // still refreshes the kept open payment, and still picks up the fresh payment.
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '3100 days'")
        .await;
    shop.payments.sweep().await.unwrap();
    shop.run_jobs().await;

    assert!(!exists(&shop, "payment", removed_pay).await);
    let brought_back: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payment.provider_event
         WHERE event_id IN ('evt_removed', 'evt_removed_recent')
             OR object_id IN ('cs_removed', 'pi_removed', 're_removed', 'dp_removed')",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert_eq!(brought_back, 0);
    assert_eq!(
        shop.view(PaymentId(kept_open)).await.status.as_str(),
        "ended"
    );
    assert_eq!(shop.view(fresh_pay).await.status.as_str(), "paid");
    assert!(!shop.payments.is_held(&main_account()).await.unwrap());

    // Normal catch-up also does not bring back removed items or hold the account.
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '5 days'")
        .await;
    shop.payments.sweep().await.unwrap();
    shop.run_jobs().await;
    let brought_back: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payment.provider_event
         WHERE event_id IN ('evt_removed', 'evt_removed_recent')
             OR object_id IN ('cs_removed', 'pi_removed', 're_removed', 'dp_removed')",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert_eq!(brought_back, 0);
    assert!(!exists(&shop, "payment", removed_pay).await);
    assert!(!shop.payments.is_held(&main_account()).await.unwrap());
    shop.close().await;
}
