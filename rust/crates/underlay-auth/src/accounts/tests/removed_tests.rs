//! A method that was removed or replaced is kept where nothing signs in with it.

use serde_json::{json, Value};
use underlay_core::Uuid;

use super::postgres_tests::{add_user, count, exec, migrated};
use super::{move_to_removed, RemovedBecause};

const ID: &str = "11111111-1111-4111-8111-111111111111";

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_removed_method_is_copied_whole_and_no_longer_live() {
    let db = migrated().await;
    let pool = db.pool();
    // A product's own column, on both tables.
    exec(pool, "ALTER TABLE auth.credential ADD nickname TEXT".into()).await;
    exec(
        pool,
        "ALTER TABLE auth.removed_credential ADD nickname TEXT".into(),
    )
    .await;
    let robin = add_user(pool, "robin@acme.example").await;
    let sam = add_user(pool, "sam@acme.example").await;
    let id = ID.parse::<Uuid>().unwrap();
    let add = |owner: Uuid| {
        format!(
            "WITH added AS (
                 INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata,
                     verified, display_name, nickname, last_used_at)
                 VALUES ('{ID}', '{owner}', 'totp', 'enc:1', '{{\"a\": 1}}', TRUE, 'Phone', 'Mine',
                     now()) RETURNING id)
             INSERT INTO auth.totp_credential (credential_id, last_counter, backup_code_hashes)
             SELECT id, 7, '[\"h\"]' FROM added"
        )
    };
    let shift = async |owner: Uuid, because| {
        let mut tx = pool.begin().await.unwrap();
        let moved = move_to_removed(&mut tx, owner, id, because).await.unwrap();
        tx.commit().await.unwrap();
        moved
    };
    exec(pool, add(robin)).await;
    assert!(!shift(sam, RemovedBecause::Removed).await, "not theirs");
    assert_eq!(count(pool, "auth.removed_credential").await, 0);

    // New recovery codes: the old ones are kept, and the live row stays to be changed.
    assert!(shift(robin, RemovedBecause::Replaced).await);
    assert_eq!(count(pool, "auth.totp_credential").await, 1);
    for because in [
        RemovedBecause::Removed,
        RemovedBecause::Reset,
        RemovedBecause::Closed,
    ] {
        assert!(shift(robin, because).await);
        assert!(!shift(robin, because).await, "already gone");
        assert_eq!(count(pool, "auth.credential").await, 0);
        assert_eq!(count(pool, "auth.totp_credential").await, 0);
        // The table with a unique rule is free for the same method at once.
        exec(pool, add(robin)).await;
    }
    let kept: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(r) - '{id,added_at,last_used_at,removed_at}'::text[]
         FROM auth.removed_credential r
         WHERE added_at IS NOT NULL AND last_used_at IS NOT NULL ORDER BY removed_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let same = |reason: &str| {
        json!({
            "credential_id": ID, "user_id": robin.to_string(), "type": "totp",
            "secret_encrypted": "enc:1", "metadata": { "a": 1 }, "verified": true,
            "display_name": "Phone", "nickname": "Mine", "last_counter": 7,
            "backup_code_hashes": ["h"], "reason": reason,
        })
    };
    let reasons = ["replaced", "removed", "reset", "closed"];
    assert_eq!(kept, reasons.map(same));
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_removed_passkey_can_be_added_to_another_account() {
    let db = migrated().await;
    let pool = db.pool();
    let mut tx = pool.begin().await.unwrap();
    for name in ["robin", "sam"] {
        let owner = add_user(pool, &format!("{name}@acme.example")).await;
        let id = Uuid::new_v7();
        sqlx::query(
            "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata)
             VALUES ($1, $2, 'passkey', 'x', '{\"credential_id\": \"same\"}')",
        )
        .bind(id.into_inner())
        .bind(owner.into_inner())
        .execute(&mut *tx)
        .await
        .unwrap();
        let because = RemovedBecause::Removed;
        assert!(move_to_removed(&mut tx, owner, id, because).await.unwrap());
    }
    tx.commit().await.unwrap();
    assert_eq!(count(pool, "auth.removed_credential").await, 2);
    db.cleanup().await.unwrap();
}
