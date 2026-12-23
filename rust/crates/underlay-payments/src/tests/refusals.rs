//! Each database check, foreign key and unique index refuses the row it exists
//! for, and allows the one beside it.

use std::collections::BTreeSet;

use serde_json::{json, Value};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use super::{database, insert, TABLES};

const ACCOUNT: Uuid = Uuid::from_u128(0xa1);
const OTHER_ACCOUNT: Uuid = Uuid::from_u128(0xa2);
const PAYMENT: Uuid = Uuid::from_u128(0xb1);
const OTHER_PAYMENT: Uuid = Uuid::from_u128(0xb2);
const ERASURE: Uuid = Uuid::from_u128(0xe1);
const NOWHERE: Uuid = Uuid::from_u128(0xff);
const TIME: &str = "2026-01-01T00:00:00Z";

/// `base` with some columns changed and a new ID, if it has one.
fn with(base: &Value, changes: Value) -> Value {
    let mut row = base.clone();
    let object = row.as_object_mut().unwrap();
    if object.contains_key("id") {
        object.insert("id".into(), json!(Uuid::now_v7()));
    }
    object.extend(changes.as_object().unwrap().clone());
    row
}

fn account() -> Value {
    json!({
        "id": ACCOUNT, "name": "main", "provider_account_id": "acct_1", "mode": "test",
        "api_key_fingerprint": "\\x01", "checked_at": TIME, "caught_up_to": TIME,
    })
}

/// One we asked for, still open.
fn payment() -> Value {
    json!({
        "id": PAYMENT, "account_id": ACCOUNT, "source": "expected", "record_kind": "order",
        "record_id": "7", "expected_currency": "gbp", "amount_expected": 5000,
        "amount_rule": "exact", "status": "open",
    })
}

/// One found at Stripe, with nothing asked.
fn found() -> Value {
    json!({ "id": OTHER_PAYMENT, "account_id": ACCOUNT, "source": "found", "status": "open" })
}

fn object() -> Value {
    json!({ "account_id": ACCOUNT, "object_id": "pi_1", "kind": "payment_intent",
            "payment_id": PAYMENT })
}

fn refund() -> Value {
    json!({
        "id": Uuid::from_u128(0xc1), "account_id": ACCOUNT, "payment_id": PAYMENT,
        "provider_refund_id": "re_1", "amount": 100, "currency": "gbp", "status": "pending",
        "requested_at": TIME,
    })
}

fn dispute() -> Value {
    json!({
        "id": Uuid::from_u128(0xd1), "account_id": ACCOUNT, "payment_id": PAYMENT,
        "provider_dispute_id": "du_1", "amount": 100, "currency": "gbp", "stage": "dispute",
        "status": "open", "provider_status": "needs_response", "opened_at": TIME,
    })
}

fn event() -> Value {
    json!({
        "id": Uuid::from_u128(0xf1), "account_id": ACCOUNT, "event_id": "evt_1",
        "kind": "invoice.paid", "object_id": "in_1", "source": "webhook", "status": "received",
        "payment_id": PAYMENT, "occurred_at": TIME,
    })
}

async fn seed(conn: &mut PgConnection) {
    for (table, row) in [
        ("account", account()),
        (
            "account",
            with(
                &account(),
                json!({ "id": OTHER_ACCOUNT, "name": "live", "mode": "live" }),
            ),
        ),
        ("erasure", json!({ "id": ERASURE })),
        ("payment", payment()),
        ("payment", found()),
        ("payment_object", object()),
        ("refund", refund()),
        ("dispute", dispute()),
        ("provider_event", event()),
    ] {
        insert(conn, table, &row).await.unwrap();
    }
}

/// Which rule refused the row, or `None` if it was stored. Nothing is kept.
async fn refused_by(conn: &mut PgConnection, table: &str, row: &Value) -> Option<String> {
    let mut tx = conn.begin().await.unwrap();
    let result = insert(&mut tx, table, row).await;
    tx.rollback().await.unwrap();
    result.err().map(|error| {
        let error = error.into_database_error().expect("a database refusal");
        error.constraint().unwrap_or(error.message()).to_owned()
    })
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_check_key_and_unique_index_refuses_the_row_it_exists_for() {
    let db = database(&[TABLES]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    seed(&mut conn).await;

    let account = |changes| {
        let base = with(
            &account(),
            json!({ "name": "next", "provider_account_id": "acct_2" }),
        );
        with(&base, changes)
    };
    let payment = |changes| with(&with(&payment(), json!({ "record_id": "8" })), changes);
    let found = |changes| with(&found(), changes);
    let object = |changes| with(&with(&object(), json!({ "object_id": "pi_2" })), changes);
    let refund = |changes| {
        with(
            &with(&refund(), json!({ "provider_refund_id": "re_2" })),
            changes,
        )
    };
    let dispute = |changes| {
        with(
            &with(&dispute(), json!({ "provider_dispute_id": "du_2" })),
            changes,
        )
    };
    let event = |changes| with(&with(&event(), json!({ "event_id": "evt_2" })), changes);

    // Rows that must be allowed, next to the ones that must not.
    for (table, row) in [
        ("account", account(json!({}))),
        (
            "account",
            account(json!({ "held_since": TIME, "held_reason": "missing_event" })),
        ),
        // The same Stripe ID in the other mode is another account.
        (
            "account",
            account(json!({ "provider_account_id": "acct_3", "mode": "live" })),
        ),
        ("payment", payment(json!({}))),
        (
            "payment",
            payment(json!({ "record_id": "7", "purpose": "deposit" })),
        ),
        (
            "payment",
            payment(json!({ "record_id": "7", "status": "ended" })),
        ),
        (
            "payment",
            payment(json!({ "record_id": "7", "status": "paid", "paid_at": TIME,
                            "currency": "jpy", "amount_paid": 5000 })),
        ),
        // Real money is never refused for a record that already has a payment.
        (
            "payment",
            found(json!({ "record_kind": "order", "record_id": "7" })),
        ),
        ("payment", found(json!({ "status": "a_later_status" }))),
        ("payment", found(json!({ "erasure_id": ERASURE }))),
        ("payment", found(json!({ "person_id": NOWHERE }))),
        (
            "payment",
            found(json!({ "status": "ended", "merged_into": PAYMENT })),
        ),
        (
            "payment",
            found(json!({ "read_ticket": 2, "applied_ticket": 1, "applied_read_at": TIME })),
        ),
        ("payment", found(json!({ "version": 2, "told_version": 2 }))),
        ("payment_object", object(json!({}))),
        (
            "refund",
            refund(json!({ "status": "a_later_status", "amount": 0, "currency": "jpy" })),
        ),
        ("dispute", dispute(json!({}))),
        ("provider_event", event(json!({}))),
        // The same event ID in another account is another event.
        (
            "provider_event",
            event(json!({ "event_id": "evt_1", "account_id": OTHER_ACCOUNT, "payment_id": null })),
        ),
        (
            "provider_event",
            event(json!({ "status": "ignored", "object_id": null, "payment_id": null })),
        ),
        (
            "provider_event",
            event(json!({ "status": "stuck", "reason": "not_ours" })),
        ),
    ] {
        assert_eq!(
            refused_by(&mut conn, table, &row).await,
            None,
            "{table}: {row}"
        );
    }

    let cases = [
        (
            "account",
            account(json!({ "mode": "sandbox" })),
            "account_mode_known",
        ),
        (
            "account",
            account(json!({ "name": "main" })),
            "account_name_key",
        ),
        (
            "account",
            account(json!({ "provider_account_id": "acct_1" })),
            "account_provider_idx",
        ),
        (
            "account",
            account(json!({ "held_since": TIME })),
            "account_held_with_reason",
        ),
        (
            "account",
            account(json!({ "held_reason": "why" })),
            "account_held_with_reason",
        ),
        (
            "account",
            account(json!({ "restore_number": -1 })),
            "account_restore_number_not_negative",
        ),
        (
            "payment",
            payment(json!({ "account_id": NOWHERE })),
            "payment_account_id_fkey",
        ),
        (
            "payment",
            found(json!({ "erasure_id": NOWHERE })),
            "payment_erasure_id_fkey",
        ),
        (
            "payment",
            payment(json!({ "record_id": "7" })),
            "payment_live_record_idx",
        ),
        (
            "payment",
            payment(json!({ "record_id": "7", "account_id": OTHER_ACCOUNT, "status": "unknown" })),
            "payment_live_record_idx",
        ),
        (
            "payment",
            found(json!({ "record_kind": "order" })),
            "payment_whole_record",
        ),
        (
            "payment",
            found(json!({ "record_id": "7" })),
            "payment_whole_record",
        ),
        (
            "payment",
            found(json!({ "erasure_id": ERASURE, "person_id": NOWHERE })),
            "payment_erased_has_no_person",
        ),
        (
            "payment",
            found(json!({ "amount_expected": 1 })),
            "payment_whole_expectation",
        ),
        (
            "payment",
            found(json!({ "amount_rule": "exact", "expected_currency": "gbp" })),
            "payment_whole_expectation",
        ),
        (
            "payment",
            payment(json!({ "record_kind": null, "record_id": null })),
            "payment_expected_can_be_checked",
        ),
        (
            "payment",
            payment(json!({ "amount_expected": null, "amount_rule": null,
                            "expected_currency": null })),
            "payment_expected_can_be_checked",
        ),
        (
            "payment",
            payment(json!({ "expected_currency": "GBP" })),
            "payment_expected_currency_format",
        ),
        (
            "payment",
            found(json!({ "currency": "gb" })),
            "payment_currency_format",
        ),
        (
            "payment",
            found(json!({ "currency": "gbp\n" })),
            "payment_currency_format",
        ),
        (
            "payment",
            payment(json!({ "amount_expected": -1 })),
            "payment_expected_not_negative",
        ),
        (
            "payment",
            found(json!({ "currency": "gbp", "amount_paid": -1 })),
            "payment_amounts_not_negative",
        ),
        (
            "payment",
            found(json!({ "currency": "gbp", "amount_credit": -1 })),
            "payment_amounts_not_negative",
        ),
        (
            "payment",
            found(json!({ "currency": "gbp", "amount_discount": -1 })),
            "payment_amounts_not_negative",
        ),
        (
            "payment",
            found(json!({ "currency": "gbp", "amount_credited_back": -1 })),
            "payment_amounts_not_negative",
        ),
        (
            "payment",
            found(json!({ "amount_paid": 1 })),
            "payment_money_has_currency",
        ),
        (
            "payment",
            found(json!({ "amount_credit": 1 })),
            "payment_money_has_currency",
        ),
        (
            "payment",
            found(json!({ "amount_discount": 1 })),
            "payment_money_has_currency",
        ),
        (
            "payment",
            found(json!({ "amount_credited_back": 1 })),
            "payment_money_has_currency",
        ),
        (
            "payment",
            found(json!({ "status": "paid" })),
            "payment_paid_with_time",
        ),
        (
            "payment",
            found(json!({ "paid_at": TIME })),
            "payment_paid_with_time",
        ),
        (
            "payment",
            found(json!({ "applied_ticket": 1, "applied_read_at": TIME })),
            "payment_read_was_asked_for",
        ),
        (
            "payment",
            found(json!({ "read_ticket": 1, "applied_ticket": 1 })),
            "payment_read_was_asked_for",
        ),
        (
            "payment",
            found(json!({ "applied_read_at": TIME })),
            "payment_read_was_asked_for",
        ),
        (
            "payment",
            found(json!({ "told_version": 1 })),
            "payment_told_what_is_known",
        ),
        (
            "payment",
            found(json!({ "merged_into": PAYMENT })),
            "payment_merged_counts_nothing",
        ),
        (
            "payment",
            found(
                json!({ "status": "ended", "currency": "gbp", "amount_paid": 1,
                          "merged_into": PAYMENT }),
            ),
            "payment_merged_counts_nothing",
        ),
        (
            "payment",
            found(json!({ "id": NOWHERE, "status": "ended", "merged_into": NOWHERE })),
            "payment_merged_counts_nothing",
        ),
        (
            "payment",
            found(json!({ "account_id": OTHER_ACCOUNT, "status": "ended",
                          "merged_into": PAYMENT })),
            "payment_merged_into_fkey",
        ),
        (
            "payment_object",
            object(json!({ "object_id": "pi_1" })),
            "payment_object_pkey",
        ),
        (
            "payment_object",
            object(json!({ "account_id": OTHER_ACCOUNT })),
            "payment_object_payment_fkey",
        ),
        (
            "refund",
            refund(json!({ "account_id": OTHER_ACCOUNT })),
            "refund_payment_fkey",
        ),
        (
            "refund",
            refund(json!({ "provider_refund_id": "re_1" })),
            "refund_provider_idx",
        ),
        (
            "refund",
            refund(json!({ "amount": -1 })),
            "refund_amount_not_negative",
        ),
        (
            "refund",
            refund(json!({ "currency": "GBP" })),
            "refund_currency_format",
        ),
        (
            "dispute",
            dispute(json!({ "account_id": OTHER_ACCOUNT })),
            "dispute_payment_fkey",
        ),
        (
            "dispute",
            dispute(json!({ "provider_dispute_id": "du_1" })),
            "dispute_provider_idx",
        ),
        (
            "dispute",
            dispute(json!({ "amount": -1 })),
            "dispute_amount_not_negative",
        ),
        (
            "dispute",
            dispute(json!({ "currency": "pound" })),
            "dispute_currency_format",
        ),
        (
            "provider_event",
            event(json!({ "account_id": OTHER_ACCOUNT })),
            "provider_event_payment_fkey",
        ),
        (
            "provider_event",
            event(json!({ "account_id": NOWHERE, "payment_id": null })),
            "provider_event_account_id_fkey",
        ),
        (
            "provider_event",
            event(json!({ "event_id": "evt_1" })),
            "provider_event_once_idx",
        ),
        (
            "provider_event",
            event(json!({ "attempts": -1 })),
            "provider_event_attempts_not_negative",
        ),
        (
            "provider_event",
            event(json!({ "status": "ignored", "payment_id": null })),
            "provider_event_ignored_names_nothing",
        ),
        (
            "provider_event",
            event(json!({ "status": "ignored", "object_id": null })),
            "provider_event_ignored_names_nothing",
        ),
        (
            "provider_event",
            event(
                json!({ "status": "ignored", "object_id": null, "payment_id": null,
                          "settled_at": TIME }),
            ),
            "provider_event_ignored_names_nothing",
        ),
        (
            "provider_event",
            event(json!({ "status": "stuck" })),
            "provider_event_stuck_with_reason",
        ),
    ];
    let mut covered = BTreeSet::new();
    for (table, row, expected) in cases {
        let refused = refused_by(&mut conn, table, &row).await;
        assert_eq!(refused.as_deref(), Some(expected), "{table}: {row}");
        covered.insert(expected.to_owned());
    }

    // A payment in no account is refused before its own key is looked at, so
    // these two are only ever seen when an account is deleted, below. The ID is
    // already unique, so its pair with the account cannot clash first.
    for rule in [
        "payment_object_account_id_fkey",
        "refund_account_id_fkey",
        "dispute_account_id_fkey",
        "payment_in_account_key",
    ] {
        covered.insert(rule.into());
    }
    let rules: BTreeSet<String> = sqlx::query_scalar(
        "SELECT conname::text FROM pg_constraint c
         JOIN pg_namespace n ON n.oid = c.connamespace
         WHERE n.nspname = 'payment' AND c.contype IN ('c', 'f', 'u')
             AND c.conname !~ 'subscription'
         UNION
         SELECT c.relname::text FROM pg_index i
         JOIN pg_class c ON c.oid = i.indexrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'payment' AND i.indisunique AND NOT i.indisprimary
             AND c.relname !~ 'subscription'",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap()
    .into_iter()
    .collect();
    covered.remove("payment_object_pkey");
    assert_eq!(covered, rules, "a rule has no refusal test");
    drop(conn);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_account_and_an_erasure_outlive_what_names_them_and_a_payment_takes_its_rows() {
    let db = database(&[TABLES]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    seed(&mut conn).await;
    for (account, row) in [(ACCOUNT, "main"), (OTHER_ACCOUNT, "live")] {
        let gone = sqlx::query("DELETE FROM payment.account WHERE id = $1")
            .bind(account)
            .execute(&mut *conn)
            .await;
        assert_eq!(gone.is_err(), row == "main", "{row}");
    }
    // One row at a time, so each table's own key to the account is what refuses.
    for table in ["payment_object", "refund", "dispute", "provider_event"] {
        let mut tx = conn.begin().await.unwrap();
        let others = ["payment_object", "refund", "dispute", "provider_event"]
            .into_iter()
            .filter(|other| *other != table)
            .map(|other| format!("DELETE FROM payment.{other};"))
            .collect::<String>();
        let sql = format!(
            "{others} ALTER TABLE payment.{table} DROP CONSTRAINT {table}_payment_fkey;
             DELETE FROM payment.payment; DELETE FROM payment.account;"
        );
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await
            .unwrap_err();
        let rule = error.as_database_error().unwrap().constraint();
        assert_eq!(rule, Some(&*format!("{table}_account_id_fkey")));
        tx.rollback().await.unwrap();
    }

    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "UPDATE payment.payment SET status = 'ended', merged_into = '{PAYMENT}',
             erasure_id = '{ERASURE}' WHERE id = '{OTHER_PAYMENT}'"
    )))
    .execute(&mut *conn)
    .await
    .unwrap();
    let error = sqlx::query("DELETE FROM payment.erasure")
        .execute(&mut *conn)
        .await
        .unwrap_err();
    let rule = error.as_database_error().unwrap().constraint();
    assert_eq!(rule, Some("payment_erasure_id_fkey"));

    sqlx::query("DELETE FROM payment.payment WHERE id = $1")
        .bind(PAYMENT)
        .execute(&mut *conn)
        .await
        .unwrap();
    for table in [
        "payment",
        "payment_object",
        "refund",
        "dispute",
        "provider_event",
    ] {
        let left = super::count(db.pool(), &format!("payment.{table}")).await;
        assert_eq!(left, 0, "{table}");
    }
    drop(conn);
    db.cleanup().await.unwrap();
}

#[cfg(feature = "subscriptions")]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_subscription_rule_refuses_the_row_it_exists_for() {
    let db = database(&[TABLES]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    seed(&mut conn).await;
    let id = Uuid::from_u128(0x51);
    let ours = json!({
        "id": id, "account_id": ACCOUNT, "source": "expected", "record_kind": "plan",
        "record_id": "7", "provider_subscription_id": "sub_1", "status": "active",
        "latest_payment_id": PAYMENT,
    });
    let link = json!({ "account_id": ACCOUNT, "payment_id": PAYMENT, "subscription_id": id,
        "reason": "first" });
    insert(&mut conn, "subscription", &ours).await.unwrap();
    insert(&mut conn, "subscription_payment", &link)
        .await
        .unwrap();

    let next = with(
        &ours,
        json!({ "record_id": "8", "provider_subscription_id": "sub_2" }),
    );
    let sub = |changes| ("subscription", with(&next, changes));
    let paid = |changes| {
        let base = with(&link, json!({ "payment_id": OTHER_PAYMENT }));
        ("subscription_payment", with(&base, changes))
    };
    let event = |changes| {
        let base = with(&event(), json!({ "event_id": "evt_2" }));
        ("provider_event", with(&base, changes))
    };
    for (table, row) in [
        sub(json!({})),
        sub(json!({ "record_id": "7", "purpose": "extra" })),
        sub(json!({ "record_id": "7", "status": "canceled" })),
        // One found at Stripe is never refused.
        sub(json!({ "record_id": "7", "source": "found" })),
        sub(json!({ "provider_subscription_id": null, "status": "a_later_status" })),
        paid(json!({})),
        event(json!({ "subscription_id": id, "payment_id": null })),
    ] {
        let refused = refused_by(&mut conn, table, &row).await;
        assert_eq!(refused, None, "{table}: {row}");
    }

    let unasked = json!({ "source": "found", "record_kind": null, "record_id": null });
    let unasked = |changes| ("subscription", with(&with(&next, unasked.clone()), changes));
    let cases = [
        (
            sub(json!({ "account_id": NOWHERE, "latest_payment_id": null })),
            "subscription_account_id_fkey",
        ),
        (
            sub(json!({ "account_id": OTHER_ACCOUNT })),
            "subscription_latest_payment_fkey",
        ),
        (
            sub(json!({ "erasure_id": NOWHERE })),
            "subscription_erasure_id_fkey",
        ),
        (
            sub(json!({ "record_id": "7" })),
            "subscription_live_record_idx",
        ),
        (
            sub(json!({ "provider_subscription_id": "sub_1" })),
            "subscription_provider_idx",
        ),
        (
            unasked(json!({ "record_id": "7" })),
            "subscription_whole_record",
        ),
        (
            unasked(json!({ "source": "expected" })),
            "subscription_expected_has_record",
        ),
        (
            sub(json!({ "erasure_id": ERASURE, "person_id": NOWHERE })),
            "subscription_erased_has_no_person",
        ),
        (sub(json!({ "items": {} })), "subscription_items_are_a_list"),
        (
            sub(json!({ "applied_ticket": 1, "applied_read_at": TIME })),
            "subscription_read_was_asked_for",
        ),
        (
            sub(json!({ "read_ticket": 1, "applied_ticket": 1 })),
            "subscription_read_was_asked_for",
        ),
        (
            sub(json!({ "told_version": 1 })),
            "subscription_told_what_is_known",
        ),
        (
            paid(json!({ "account_id": OTHER_ACCOUNT })),
            "subscription_payment_payment_fkey",
        ),
        (
            paid(json!({ "subscription_id": NOWHERE })),
            "subscription_payment_subscription_fkey",
        ),
        (
            event(json!({ "subscription_id": NOWHERE })),
            "provider_event_subscription_fkey",
        ),
        (
            event(
                json!({ "status": "ignored", "object_id": null, "payment_id": null,
            "subscription_id": id }),
            ),
            "provider_event_ignored_names_no_subscription",
        ),
    ];
    let mut covered = BTreeSet::new();
    for ((table, row), expected) in cases {
        let refused = refused_by(&mut conn, table, &row).await;
        assert_eq!(refused.as_deref(), Some(expected), "{table}: {row}");
        covered.insert(expected.to_owned());
    }
    // As for payments: seen only when an account goes, or never.
    for rule in [
        "subscription_payment_account_id_fkey",
        "subscription_in_account_key",
    ] {
        covered.insert(rule.into());
    }
    let rules: BTreeSet<String> = sqlx::query_scalar(
        "SELECT conname::text FROM pg_constraint c
         JOIN pg_namespace n ON n.oid = c.connamespace
         WHERE n.nspname = 'payment' AND c.contype IN ('c', 'f', 'u')
             AND c.conname ~ 'subscription'
         UNION
         SELECT c.relname::text FROM pg_index i
         JOIN pg_class c ON c.oid = i.indexrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'payment' AND i.indisunique AND NOT i.indisprimary
             AND c.relname ~ 'subscription'",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(covered, rules, "a rule has no refusal test");

    // A payment that goes takes its link, and leaves the subscription.
    sqlx::raw_sql("DELETE FROM payment.payment")
        .execute(&mut *conn)
        .await
        .unwrap();
    let left: (Option<Uuid>, Uuid) =
        sqlx::query_as("SELECT latest_payment_id, account_id FROM payment.subscription")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert_eq!(left, (None, ACCOUNT));
    let links = super::count(db.pool(), "payment.subscription_payment").await;
    assert_eq!(links, 0);
    drop(conn);
    db.cleanup().await.unwrap();
}
