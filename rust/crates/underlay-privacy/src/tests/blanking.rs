//! The check cannot see that a blanked row would break a `CHECK`. So for every
//! table Underlay blanks, clear a real row as the register says and let the
//! database judge.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{database, run, underlay};
use crate::{OnBlank, OnDelete, Register};

const ID: &str = "'00000000-0000-0000-0000-0000000000a1'";

/// Every column a deletion clears is filled. A deletion's own marks, such as the
/// message's `erasure_id`, are already set, because the start sets them.
const ROWS: &str = "
    INSERT INTO auth.users (id, email, status, email_verified_at, provider_verified_email,
        failed_login_count, lockout_until, factor_setup_until, suspension_reason, last_active_at)
    VALUES (ID, 'a@example.com', 'deleted', now(), 'a@example.com', 3, now(), now(), 'words',
        now());

    INSERT INTO delivery.hash_key (id, use, method, check_value) VALUES ('k', 'address', 'm', 'v');
    INSERT INTO delivery.purpose (key, kind, channels) VALUES ('p', 'service', '{email}');
    INSERT INTO delivery.erasure (id, person_id, started_at) VALUES (ID, ID, now());
    INSERT INTO delivery.message (id, dedupe_hash, dedupe_key_id, channel, kind, purpose, inputs,
        person_id, address, address_hash, address_key_id, expires_at, status, status_at, erasure_id)
    VALUES (ID, 'h', 'k', 'email', 'service', 'p', '{}', ID, 'a@example.com', 'h', 'k', now(),
        'sent', now(), ID);
    INSERT INTO delivery.attempt (id, message_id, number, provider, stream, address, address_hash,
        address_key_id, content_hash, content_key_id, started_at, lease_until, provider_message_id)
    VALUES (ID, ID, 1, 'x', 'x', 'a@example.com', 'h', 'k', 'h', 'k', now(), now(), 'x');
    INSERT INTO delivery.provider_event (id, provider, kind, event_hash, content_hash, event_key_id,
        message_id, provider_message_id, address_hash, address_key_id, received_at)
    VALUES (ID, 'x', 'x', 'h', 'h', 'k', ID, 'x', 'h', 'k', now());
    INSERT INTO delivery.suppression (id, address, address_hash, address_key_id, scope, reason,
        source, person_id, message_id, stopped_at, erasure_id)
    VALUES (ID, 'a@example.com', 'h', 'k', 'all', 'unsubscribed', 'link', ID, ID, now(), ID);
    INSERT INTO delivery.unsubscribe_token (id, token_hash, message_id, person_id, address,
        address_hash, address_key_id, purpose, expires_at)
    VALUES (ID, 'h', ID, ID, 'a@example.com', 'h', 'k', 'p', now());

    INSERT INTO payment.account (id, name, provider_account_id, mode, api_key_fingerprint,
        checked_at, caught_up_to)
    VALUES (ID, 'a', 'x', 'test', 'f', now(), now());
    INSERT INTO payment.erasure (id) VALUES (ID);
    INSERT INTO payment.payment (id, account_id, source, status, person_id)
    VALUES (ID, ID, 'found', 'ended', ID);
    INSERT INTO payment.subscription (id, account_id, source, status, person_id)
    VALUES (ID, ID, 'found', 'canceled', ID);

    INSERT INTO privacy.request (id, kind, person_id, known_as, asked_by, state, received_at,
        due_at, closed_at, close_reason)
    VALUES (ID, 'deletion', ID, '[{}]', 'person', 'withdrawn', now(), now(), now(), 'asked');
    INSERT INTO privacy.step (request_id, class, outside_ids) VALUES (ID, 'a', '[]');
    INSERT INTO privacy.hold (id, class, tables, scope, person_id, reason, case_ref, review_on,
        placed_by, placed_at, ended_by, ended_at, end_reason)
    VALUES (ID, 'a', '{}', 'person', ID, 'x', '42', now(), ID, now(), ID, now(), 'x'),
        -- It named nobody, so there is nothing to clear.
        (gen_random_uuid(), 'a', '{}', 'class', NULL, 'x', NULL, now(), ID, now(), ID, now(), 'x');

    -- Each condition leaves these out.
    INSERT INTO delivery.message (id, dedupe_hash, dedupe_key_id, channel, kind, purpose, inputs,
        person_id, expires_at, status, status_at)
    VALUES (gen_random_uuid(), 'i', 'k', 'in_app', 'service', 'p', '{}', ID, now(), 'sent', now());
    INSERT INTO delivery.suppression (id, address, address_hash, address_key_id, scope, reason,
        source, person_id, stopped_at, released_at, release_reason)
    VALUES (gen_random_uuid(), 'a@example.com', 'h', 'k', 'all', 'unsubscribed', 'link', ID, now(),
        now(), 'asked');
    INSERT INTO privacy.hold (class, tables, scope, person_id, reason, case_ref, review_on,
        placed_by, placed_at)
    VALUES ('a', '{}', 'person', ID, 'x', '42', now(), ID, now()),
        ('a', '{}', 'class', NULL, 'x', '42', now(), ID, now());";

/// Rows that a condition leaves out.
const LEFT_OUT: [(&str, i64); 3] = [
    ("delivery.message", 1),
    ("delivery.suppression", 1),
    ("privacy.hold", 2),
];

/// What the part's own code sets, where that is not a null.
fn own_code(table: &str, column: &str) -> &'static str {
    match (table, column) {
        ("auth.users", "email") => "'deleted-a1@deleted.invalid'",
        ("payment.payment" | "payment.subscription", "erasure_id") => ID,
        ("privacy.hold", "person_cleared_at") => "CASE scope WHEN 'person' THEN now() END",
        (_, "forgotten_at" | "subject_cleared_at" | "person_cleared_at") => "now()",
        _ => "NULL",
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_row_underlay_blanks_can_be_blanked_as_registered() {
    let migrations = super::parts::migrations();
    let files: Vec<_> = migrations.iter().map(String::as_str).collect();
    let db = database(&files).await;
    run(
        db.pool(),
        &ROWS
            .replace("ID,", &format!("{ID},"))
            .replace("ID)", &format!("{ID})")),
    )
    .await;
    let catalog = crate::catalog::Catalog::read(&mut db.pool().acquire().await.unwrap())
        .await
        .unwrap();

    let register = Register::new(underlay());
    let mut blanked = BTreeSet::new();
    for entry in register.entries() {
        let table = entry.table.name;
        let mut set = Vec::new();
        let mut marked = BTreeSet::new();
        for (_, column) in &entry.columns {
            let nullable = || {
                let mut found = catalog.columns_of(table);
                found.any(|real| real.name == column.name && real.nullable)
            };
            let value = match column.on_blank {
                Some(OnBlank::OwnCode) => own_code(table, column.name),
                Some(OnBlank::Cleared) if nullable() => "NULL",
                Some(OnBlank::Cleared) => "DEFAULT",
                _ => continue,
            };
            set.push(format!("{} = {value}", column.name));
            marked.insert(column.name.to_owned());
        }
        if entry.on_delete() != Some(OnDelete::Blank) || marked.is_empty() {
            continue;
        }
        // Both rows of an entry are blanked at once, and only its own.
        let sql = format!(
            "WITH before AS MATERIALIZED (SELECT ctid AS place, to_jsonb(t) AS row FROM {table} t),
                 blanked AS (UPDATE {table} t SET {} FROM before
                     WHERE before.place = t.ctid AND ({condition})
                     RETURNING before.row AS before, to_jsonb(t) AS after)
             SELECT before, after FROM blanked",
            set.join(", "),
            condition = entry.table.condition.unwrap_or("TRUE"),
        );
        let rows: Vec<(Value, Value)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .fetch_all(db.pool())
            .await
            .unwrap_or_else(|error| panic!("{table}: {error}"));
        let all: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(db.pool())
                .await
                .unwrap();
        let left_out = LEFT_OUT.iter().find(|(name, _)| *name == table);
        let left_out = left_out.map_or(0, |(_, rows)| *rows);
        assert_eq!(rows.len() as i64, all - left_out, "{table}");
        let changed: BTreeSet<_> = { rows.iter() }
            .flat_map(|(before, after)| {
                let columns = before.as_object().unwrap().iter();
                columns.filter(|(name, value)| after[name.as_str()] != **value)
            })
            .map(|(name, _)| name.clone())
            .collect();
        assert_eq!(changed, marked, "{table}: fill every marked column above");
        blanked.insert(table);
    }
    assert_eq!(blanked.len(), 11, "{blanked:?}");
    db.cleanup().await.unwrap();
}
