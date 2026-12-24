//! Each database check and unique index refuses the row it exists for.

use std::collections::BTreeSet;

use serde_json::{json, Value};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use super::database::{delivery_database, insert, seed, ERASURE};

const PERSON: Uuid = Uuid::from_u128(0xa1);
const OTHER_PERSON: Uuid = Uuid::from_u128(0xa2);
const MESSAGE: Uuid = Uuid::from_u128(0xb1);
const TIME: &str = "2026-01-01T00:00:00Z";

/// `base` with some columns changed. A null removes nothing: it is stored.
fn with(base: &Value, changes: Value) -> Value {
    let mut row = base.clone();
    let object = row.as_object_mut().unwrap();
    object.insert("id".into(), json!(Uuid::now_v7()));
    object.extend(changes.as_object().unwrap().clone());
    row
}

fn message() -> Value {
    json!({
        "id": MESSAGE, "dedupe_hash": "\\x01", "dedupe_key_id": "dedupe-1", "channel": "email",
        "kind": "optional", "purpose": "newsletter", "inputs": {}, "person_id": PERSON,
        "expires_at": TIME, "status": "queued", "status_at": TIME,
    })
}

fn code() -> Value {
    with(
        &message(),
        json!({
            "dedupe_hash": null, "dedupe_key_id": null, "kind": "service", "purpose": "sign_in",
            "inputs": null, "is_code": true, "status": "sending", "person_id": null,
            "address": "person@example.com", "address_hash": "\\x01",
            "address_key_id": "address-1",
        }),
    )
}

fn attempt() -> Value {
    json!({
        "id": Uuid::from_u128(0xc1), "message_id": MESSAGE, "number": 1, "provider": "postmark",
        "stream": "outbound", "address": "person@example.com", "address_hash": "\\x01",
        "address_key_id": "address-1", "started_at": TIME, "lease_until": TIME,
    })
}

fn event() -> Value {
    json!({
        "id": Uuid::from_u128(0xd1), "provider": "postmark", "kind": "hard_bounce",
        "event_hash": "\\x01", "content_hash": "\\x02", "event_key_id": "event-1",
        "received_at": TIME,
    })
}

fn stop() -> Value {
    json!({
        "id": Uuid::from_u128(0xf1), "address": "person@example.com", "address_hash": "\\x01",
        "address_key_id": "address-1", "scope": "purpose:newsletter", "reason": "unsubscribed",
        "source": "link", "person_id": PERSON, "stopped_at": TIME,
    })
}

fn bounce() -> Value {
    with(
        &stop(),
        json!({ "scope": "all", "reason": "hard_bounce", "person_id": null }),
    )
}

fn consent() -> Value {
    json!({
        "id": Uuid::from_u128(0x11), "person_id": PERSON, "address": "person@example.com",
        "address_hash": "\\x01", "address_key_id": "address-1", "purpose": "newsletter",
        "decision": "granted", "wording_key": "news", "wording_version": 1, "locale": "en",
        "decided_at": TIME, "place": "web:sign_up", "action": "ticked", "import_key": "old-1",
    })
}

fn token() -> Value {
    json!({
        "id": Uuid::from_u128(0x21), "token_hash": "\\x01", "message_id": MESSAGE,
        "address_hash": "\\x01", "address_key_id": "address-1", "purpose": "newsletter",
        "expires_at": TIME,
    })
}

fn click() -> Value {
    json!({
        "id": Uuid::from_u128(0x31), "message_id": MESSAGE, "link": "https://app.example.com",
        "first_at": TIME, "last_at": TIME, "count": 1,
    })
}

fn throttle() -> Value {
    json!({
        "id": Uuid::from_u128(0x41), "person_id": PERSON, "throttle_key": "weekly",
        "state": "reserved", "reserved_at": TIME,
    })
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
async fn every_check_and_unique_index_refuses_the_row_it_exists_for() {
    let db = delivery_database().await;
    seed(db.pool()).await;
    let mut conn = db.pool().acquire().await.unwrap();
    for (table, row) in [
        ("message", message()),
        ("attempt", attempt()),
        ("provider_event", event()),
        ("suppression", stop()),
        ("suppression", bounce()),
        ("consent_record", consent()),
        ("unsubscribe_token", token()),
        ("click", click()),
        ("throttle_claim", throttle()),
        (
            "purpose",
            json!({ "key": "news", "kind": "optional", "rule": "needs_consent",
                    "channels": ["email"], "replaces": "newsletter" }),
        ),
    ] {
        insert(&mut conn, table, &row).await.unwrap();
    }

    let purpose = json!({ "key": "offers", "kind": "optional", "rule": "needs_consent",
                          "channels": ["email"] });
    let purpose = |changes: Value| {
        let mut row = purpose.clone();
        row.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        row
    };
    let another = json!({ "dedupe_hash": "\\x02" });
    let message = |changes| with(&with(&message(), another.clone()), changes);
    let code = |changes| with(&code(), changes);
    let forgotten = json!({ "forgotten_at": TIME, "erasure_id": ERASURE, "person_id": null,
                            "inputs": null });
    let forgotten = |changes| message(with(&forgotten, changes));
    let finished = json!({ "number": 2, "finished_at": TIME, "outcome": "accepted" });
    let attempt = |changes| with(&with(&attempt(), finished.clone()), changes);
    let event = |changes| with(&event(), changes);
    let stop = |changes| with(&stop(), changes);
    let bounce = |changes| with(&bounce(), changes);
    let consent = |changes| with(&with(&consent(), json!({ "import_key": null })), changes);
    let kept = json!({ "forgotten_at": TIME, "erasure_id": ERASURE, "keep_until": TIME,
                       "person_id": null, "address": null });
    let kept = |changes| consent(with(&kept, changes));
    let throttle = |changes| with(&throttle(), changes);
    let key = |id: &str, key_use: &str, current: bool| {
        json!({ "id": id, "use": key_use, "method": "hmac-sha-256", "check_value": "\\x01",
                "is_current": current })
    };
    let no_hash = json!({ "address": null, "address_hash": null, "address_key_id": null });
    let without_hash = |changes: Value| {
        let mut row = no_hash.clone();
        row.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        row
    };

    // Rows that must be allowed, next to the ones that must not.
    for (table, row) in [
        ("hash_key", key("address-2", "address", false)),
        ("purpose", purpose(json!({}))),
        ("message", message(json!({}))),
        (
            "message",
            message(json!({ "status": "a_later_status", "channel": "a_later_channel" })),
        ),
        ("message", message(json!({ "channel": "in_app" }))),
        ("message", code(json!({}))),
        ("message", code(json!({ "status": "failed" }))),
        (
            "message",
            forgotten(json!({ "address_hash": "\\x01", "address_key_id": "address-1" })),
        ),
        ("attempt", attempt(json!({}))),
        (
            "attempt",
            attempt(json!({ "content_hash": "\\x01", "content_key_id": "event-1" })),
        ),
        ("provider_event", event(json!({ "event_hash": "\\x03" }))),
        // Someone else at the address, and a contact, each hold their own stop.
        ("suppression", stop(json!({ "person_id": OTHER_PERSON }))),
        ("suppression", stop(json!({ "person_id": null }))),
        (
            "suppression",
            stop(json!({ "person_id": null, "address": null, "erasure_id": ERASURE })),
        ),
        (
            "suppression",
            stop(json!({ "released_at": TIME, "release_reason": "agreed" })),
        ),
        (
            "suppression",
            stop(json!({ "scope": "a_later_scope", "reason": "a_later_reason" })),
        ),
        ("suppression", bounce(json!({ "reason": "operator_block" }))),
        (
            "consent_record",
            consent(json!({ "decision": "withdrawn", "wording_key": null,
            "wording_version": null, "locale": null })),
        ),
        (
            "consent_record",
            consent(json!({ "person_id": null, "address_proved_at": TIME })),
        ),
        (
            "consent_record",
            consent(without_hash(json!({ "imported": true }))),
        ),
        ("consent_record", kept(json!({}))),
        ("consent_record", consent(json!({ "purpose": null }))),
        ("throttle_claim", throttle(json!({}))),
        (
            "throttle_claim",
            throttle(json!({ "person_id": null, "address_hash": "\\x01",
            "address_key_id": "address-1" })),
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
            "hash_key",
            key("other", "other", false),
            "hash_key_use_known",
        ),
        (
            "hash_key",
            key("address-2", "address", true),
            "hash_key_current_idx",
        ),
        (
            "purpose",
            purpose(json!({ "kind": "other" })),
            "purpose_kind_known",
        ),
        (
            "purpose",
            purpose(json!({ "rule": "other" })),
            "purpose_rule_known",
        ),
        (
            "purpose",
            purpose(json!({ "rule": null })),
            "purpose_rule_only_optional",
        ),
        (
            "purpose",
            purpose(json!({ "kind": "service" })),
            "purpose_rule_only_optional",
        ),
        (
            "purpose",
            purpose(json!({ "channels": [] })),
            "purpose_channels_not_empty",
        ),
        (
            "purpose",
            purpose(json!({ "channels": [null] })),
            "purpose_channels_not_empty",
        ),
        (
            "purpose",
            purpose(json!({ "replaces": "newsletter" })),
            "purpose_replaces_key",
        ),
        (
            "erasure",
            json!({ "id": Uuid::now_v7(), "person_id": PERSON, "started_at": TIME }),
            "",
        ),
        (
            "message",
            message(json!({ "kind": "other" })),
            "message_kind_known",
        ),
        (
            "message",
            message(json!({ "address": "person@example.com" })),
            "message_hash_pair",
        ),
        (
            "message",
            message(json!({ "address_hash": "\\x01" })),
            "message_hash_pair",
        ),
        (
            "message",
            message(json!({ "address_key_id": "address-1" })),
            "message_hash_pair",
        ),
        (
            "message",
            code(json!({ "status": "queued" })),
            "message_code_never_queued",
        ),
        (
            "message",
            code(json!({ "inputs": { "code": 1 } })),
            "message_code_never_queued",
        ),
        (
            "message",
            code(json!({ "kind": "optional" })),
            "message_code_never_queued",
        ),
        (
            "message",
            code(json!({ "channel": "sms" })),
            "message_code_never_queued",
        ),
        (
            "message",
            message(json!({ "dedupe_hash": null })),
            "message_dedupe_unless_code",
        ),
        (
            "message",
            message(json!({ "dedupe_key_id": null })),
            "message_dedupe_unless_code",
        ),
        (
            "message",
            code(json!({ "dedupe_hash": "\\x09", "dedupe_key_id": "dedupe-1" })),
            "message_dedupe_unless_code",
        ),
        (
            "message",
            message(json!({ "dedupe_hash": "\\x01" })),
            "message_dedupe_idx",
        ),
        (
            "message",
            message(json!({ "person_id": null })),
            "message_for_somebody",
        ),
        (
            "message",
            message(
                json!({ "channel": "in_app", "address": "person@example.com",
            "address_hash": "\\x01", "address_key_id": "address-1" }),
            ),
            "message_for_somebody",
        ),
        (
            "message",
            message(json!({ "channel": "in_app", "person_id": null })),
            "message_for_somebody",
        ),
        (
            "message",
            message(json!({ "person_id": null, "status": "skipped", "reason": null })),
            "message_for_somebody",
        ),
        (
            "message",
            message(json!({ "person_id": null, "reason": "address_unusable" })),
            "message_for_somebody",
        ),
        (
            "message",
            forgotten(json!({ "erasure_id": null })),
            "message_forgotten_whole",
        ),
        (
            "message",
            forgotten(json!({ "person_id": PERSON })),
            "message_forgotten_whole",
        ),
        (
            "message",
            forgotten(json!({ "inputs": {} })),
            "message_forgotten_whole",
        ),
        (
            "message",
            forgotten(
                json!({ "address": "person@example.com", "address_hash": "\\x01",
            "address_key_id": "address-1" }),
            ),
            "message_forgotten_whole",
        ),
        (
            "attempt",
            attempt(json!({ "address_hash": null })),
            "attempt_hash_pair",
        ),
        (
            "attempt",
            attempt(without_hash(json!({ "address": "person@example.com" }))),
            "attempt_hash_pair",
        ),
        (
            "attempt",
            attempt(json!({ "content_hash": "\\x01" })),
            "attempt_content_pair",
        ),
        (
            "attempt",
            attempt(json!({ "outcome": null })),
            "attempt_finished_with_outcome",
        ),
        (
            "attempt",
            attempt(json!({ "finished_at": null })),
            "attempt_finished_with_outcome",
        ),
        (
            "attempt",
            attempt(json!({ "outcome": "maybe" })),
            "attempt_outcome_known",
        ),
        (
            "attempt",
            attempt(json!({ "number": 1 })),
            "attempt_number_idx",
        ),
        (
            "attempt",
            attempt(json!({ "finished_at": null, "outcome": null })),
            "attempt_open_idx",
        ),
        (
            "provider_event",
            event(json!({ "event_hash": "\\x03", "address_hash": "\\x01" })),
            "provider_event_hash_pair",
        ),
        (
            "provider_event",
            event(json!({ "content_hash": "\\x03" })),
            "provider_event_once_idx",
        ),
        (
            "suppression",
            stop(json!({ "address": null })),
            "suppression_person_with_address",
        ),
        (
            "suppression",
            stop(json!({ "released_at": TIME })),
            "suppression_release_reason",
        ),
        (
            "suppression",
            stop(json!({ "release_reason": "agreed" })),
            "suppression_release_reason",
        ),
        ("suppression", stop(json!({})), "suppression_live_owner_idx"),
        (
            "suppression",
            bounce(json!({ "person_id": PERSON })),
            "suppression_live_address_idx",
        ),
        (
            "consent_record",
            consent(json!({ "decision": "maybe" })),
            "consent_record_decision_known",
        ),
        (
            "consent_record",
            consent(json!({ "address_key_id": null })),
            "consent_record_hash_pair",
        ),
        (
            "consent_record",
            consent(json!({ "purpose": null, "decision": "withdrawn" })),
            "consent_record_lift",
        ),
        (
            "consent_record",
            consent(json!({ "purpose": null, "imported": true })),
            "consent_record_lift",
        ),
        (
            "consent_record",
            consent(json!({ "purpose": null, "actor": OTHER_PERSON })),
            "consent_record_lift",
        ),
        (
            "consent_record",
            consent(json!({ "locale": null })),
            "consent_record_whole_wording",
        ),
        (
            "consent_record",
            consent(json!({ "decision": "withdrawn", "person_id": null,
            "address": null })),
            "consent_record_from_somebody",
        ),
        (
            "consent_record",
            consent(json!({ "wording_key": null, "wording_version": null,
            "locale": null })),
            "consent_record_granted_to_words",
        ),
        (
            "consent_record",
            consent(json!({ "person_id": null })),
            "consent_record_contact_proved",
        ),
        (
            "consent_record",
            consent(without_hash(json!({}))),
            "consent_record_can_stop",
        ),
        (
            "consent_record",
            consent(without_hash(json!({ "imported": true,
            "decision": "withdrawn" }))),
            "consent_record_can_stop",
        ),
        (
            "consent_record",
            kept(json!({ "keep_until": null })),
            "consent_record_forgotten_whole",
        ),
        (
            "consent_record",
            kept(json!({ "erasure_id": null })),
            "consent_record_forgotten_whole",
        ),
        (
            "consent_record",
            kept(json!({ "person_id": PERSON })),
            "consent_record_forgotten_whole",
        ),
        (
            "consent_record",
            kept(json!({ "actor": PERSON })),
            "consent_record_forgotten_whole",
        ),
        (
            "consent_record",
            kept(json!({ "evidence": "import-1" })),
            "consent_record_forgotten_whole",
        ),
        (
            "consent_record",
            kept(json!({ "import_key": "old-2" })),
            "consent_record_forgotten_whole",
        ),
        (
            "consent_record",
            kept(json!({ "address": "person@example.com" })),
            "consent_record_forgotten_whole",
        ),
        (
            "consent_record",
            consent(json!({ "import_key": "old-1" })),
            "consent_record_import_key_key",
        ),
        (
            "unsubscribe_token",
            with(&token(), json!({})),
            "unsubscribe_token_token_hash_key",
        ),
        (
            "click",
            with(&click(), json!({})),
            "click_message_id_link_key",
        ),
        (
            "group_total",
            json!({ "group_id": Uuid::from_u128(0x51), "status": "sent", "count": 1, "clicked": 2 }),
            "group_total_parts",
        ),
        (
            "throttle_claim",
            throttle(json!({ "person_id": null, "address_hash": "\\x01" })),
            "throttle_claim_hash_pair",
        ),
        (
            "throttle_claim",
            throttle(json!({ "person_id": null })),
            "throttle_claim_one_owner",
        ),
        (
            "throttle_claim",
            throttle(json!({ "address_hash": "\\x01",
            "address_key_id": "address-1" })),
            "throttle_claim_one_owner",
        ),
        (
            "throttle_claim",
            throttle(json!({ "state": "other" })),
            "throttle_claim_state_known",
        ),
    ];
    let mut covered = BTreeSet::new();
    for (table, row, expected) in cases {
        if expected.is_empty() {
            // One erasure a person: the first is stored, a second is refused.
            insert(&mut conn, table, &row).await.unwrap();
            let refused = refused_by(&mut conn, table, &with(&row, json!({}))).await;
            assert_eq!(refused.as_deref(), Some("erasure_person_id_key"));
            covered.insert("erasure_person_id_key".to_owned());
            continue;
        }
        let refused = refused_by(&mut conn, table, &row).await;
        assert_eq!(refused.as_deref(), Some(expected), "{table}: {row}");
        covered.insert(expected.to_owned());
    }

    // The identity column cannot be written, so its index needs no case.
    covered.insert("consent_record_sequence_key".into());
    let rules: BTreeSet<String> = sqlx::query_scalar(
        "SELECT conname::text FROM pg_constraint c
         JOIN pg_namespace n ON n.oid = c.connamespace
         WHERE n.nspname = 'delivery' AND c.contype = 'c'
         UNION
         SELECT c.relname::text FROM pg_index i
         JOIN pg_class c ON c.oid = i.indexrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'delivery' AND i.indisunique AND NOT i.indisprimary",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(covered, rules, "a rule has no refusal test");
    drop(conn);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_named_key_cannot_be_removed_and_stops_and_tokens_outlive_their_message() {
    let db = delivery_database().await;
    seed(db.pool()).await;
    let mut conn = db.pool().acquire().await.unwrap();
    let linked = json!({ "message_id": MESSAGE });
    for (table, row) in [
        ("message", message()),
        ("attempt", attempt()),
        ("click", click()),
        ("provider_event", with(&event(), linked.clone())),
        ("suppression", with(&stop(), linked.clone())),
        ("unsubscribe_token", token()),
        ("throttle_claim", with(&throttle(), linked)),
    ] {
        insert(&mut conn, table, &row).await.unwrap();
    }
    for key in ["address-1", "dedupe-1", "event-1"] {
        let error = sqlx::query("DELETE FROM delivery.hash_key WHERE id = $1")
            .bind(key)
            .execute(&mut *conn)
            .await
            .unwrap_err();
        assert!(error
            .as_database_error()
            .unwrap()
            .is_foreign_key_violation());
    }

    sqlx::query("DELETE FROM delivery.message")
        .execute(&mut *conn)
        .await
        .unwrap();
    let left: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT 'attempt', count(*), count(message_id) FROM delivery.attempt
         UNION ALL SELECT 'click', count(*), count(message_id) FROM delivery.click
         UNION ALL SELECT 'event', count(*), count(message_id) FROM delivery.provider_event
         UNION ALL SELECT 'stop', count(*), count(message_id) FROM delivery.suppression
         UNION ALL SELECT 'throttle', count(*), count(message_id) FROM delivery.throttle_claim
         UNION ALL SELECT 'token', count(*), count(message_id) FROM delivery.unsubscribe_token
         ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    let left: Vec<_> = left
        .iter()
        .map(|(table, rows, linked)| (table.as_str(), *rows, *linked))
        .collect();
    assert_eq!(
        left,
        [
            ("attempt", 0, 0),
            ("click", 0, 0),
            ("event", 0, 0),
            // These outlive their message.
            ("stop", 1, 0),
            ("throttle", 1, 0),
            ("token", 1, 0),
        ]
    );
    drop(conn);
    db.cleanup().await.unwrap();
}
