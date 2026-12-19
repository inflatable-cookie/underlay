//! Postgres tests for the canonical auth migrations.
//!
//! These are `#[ignore]`d by default because they need a database. Provide one
//! and run them explicitly:
//!
//! ```bash
//! UNDERLAY_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres \
//!   effigy rust:test:db -- -p underlay-auth migrations_tests::
//! ```
//!
//! Without `UNDERLAY_TEST_DATABASE_URL`, `TestDbServer` falls back to a
//! testcontainer (which needs a Docker API).

use serde_json::{json, Value};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::SqlSafeStr;
use underlay_testing::{TestDatabase, TestDbServer};
use uuid::Uuid;

use crate::CredentialMetadata;

const CREATE_AUTH_TABLES_SQL: &str = include_str!("../../migrations/0001_create_auth_tables.sql");
const CREATE_ACCOUNT_PROFILE_SQL: &str =
    include_str!("../../migrations/0002_create_account_user_profile.sql");
const REPAIR_PASSKEY_CREDENTIAL_ID_SQL: &str =
    include_str!("../../migrations/0003_repair_passkey_credential_id_unique.sql");

fn auth_migrator(include_repair: bool) -> Migrator {
    let mut migrations = vec![
        Migration::new(
            1,
            "create auth tables".into(),
            MigrationType::Simple,
            CREATE_AUTH_TABLES_SQL.into_sql_str(),
            false,
        ),
        Migration::new(
            2,
            "create account user profile".into(),
            MigrationType::Simple,
            CREATE_ACCOUNT_PROFILE_SQL.into_sql_str(),
            false,
        ),
    ];
    if include_repair {
        migrations.push(Migration::new(
            3,
            "repair passkey credential id unique".into(),
            MigrationType::Simple,
            REPAIR_PASSKEY_CREDENTIAL_ID_SQL.into_sql_str(),
            false,
        ));
    }
    Migrator::with_migrations(migrations)
}

async fn insert_user(db: &TestDatabase, user_id: Uuid) {
    sqlx::query("INSERT INTO auth.users (id, email) VALUES ($1, $2)")
        .bind(user_id)
        .bind(format!("{user_id}@example.test"))
        .execute(db.pool())
        .await
        .expect("insert user");
}

async fn insert_credential(
    db: &TestDatabase,
    user_id: Uuid,
    credential_type: &str,
    metadata: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO auth.credentials \
         (id, user_id, type, secret_encrypted, metadata) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(user_id)
    .bind(credential_type)
    .bind("encrypted")
    .bind(metadata)
    .execute(db.pool())
    .await?;
    Ok(())
}

async fn run_repair(db: &TestDatabase) -> Result<(), sqlx::Error> {
    let mut tx = db.pool().begin().await?;
    match sqlx::raw_sql(REPAIR_PASSKEY_CREDENTIAL_ID_SQL.into_sql_str())
        .execute(&mut *tx)
        .await
    {
        Ok(_) => {
            tx.commit().await?;
            Ok(())
        }
        Err(err) => {
            tx.rollback().await?;
            Err(err)
        }
    }
}

fn passkey_metadata(credential_id: &str) -> Value {
    serde_json::to_value(CredentialMetadata::Passkey {
        credential_id: credential_id.to_string(),
        transports: vec!["internal".to_string()],
        last_counter: 0,
    })
    .expect("passkey metadata should serialize")
}

fn assert_unique_violation(err: &sqlx::Error) {
    match err {
        sqlx::Error::Database(db_err) => {
            assert_eq!(db_err.code().as_deref(), Some("23505"));
            assert_eq!(
                db_err.constraint(),
                Some("idx_auth_passkey_credential_id_unique")
            );
        }
        other => panic!("expected a unique violation, got {other:?}"),
    }
}

fn assert_duplicate_migration_error(err: &sqlx::Error) {
    let message = err.to_string();
    assert!(
        message.contains("underlay-auth migration 0003")
            && message.contains("duplicate passkey credential_id")
            && message.contains("resolve duplicates"),
        "unclear duplicate error: {message}"
    );
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn canonical_migrations_reject_duplicate_passkey_credential_ids() {
    let server = TestDbServer::new().await.expect("test database server");
    let db = server
        .create_database(&auth_migrator(true))
        .await
        .expect("migrated database");
    let user_id = Uuid::now_v7();
    insert_user(&db, user_id).await;

    // Build metadata through the real Rust type: the index must follow the
    // snake_case key the type actually writes.
    let metadata = passkey_metadata("credential-id-1");
    assert_eq!(metadata["credential_id"], "credential-id-1");
    assert!(metadata.get("credentialId").is_none());

    insert_credential(&db, user_id, "passkey", &metadata)
        .await
        .expect("first passkey should insert");

    let err = insert_credential(&db, user_id, "passkey", &metadata)
        .await
        .expect_err("second passkey with the same credential id should be rejected");
    assert_unique_violation(&err);

    db.cleanup().await.expect("cleanup database");
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn repair_migration_renames_legacy_metadata_keys() {
    let server = TestDbServer::new().await.expect("test database server");
    let db = server
        .create_database(&auth_migrator(false))
        .await
        .expect("migrated database");
    let user_id = Uuid::now_v7();
    insert_user(&db, user_id).await;

    insert_credential(
        &db,
        user_id,
        "passkey",
        &json!({
            "type": "passkey",
            "credentialId": "legacy-passkey",
            "transports": ["usb"],
            "lastCounter": 42
        }),
    )
    .await
    .expect("legacy passkey should insert");
    insert_credential(
        &db,
        user_id,
        "password",
        &json!({
            "type": "password",
            "algorithm": "argon2id",
            "memoryKb": 65536,
            "iterations": 3,
            "parallelism": 4
        }),
    )
    .await
    .expect("legacy password should insert");
    insert_credential(
        &db,
        user_id,
        "oauth_google",
        &json!({
            "type": "oauth_google",
            "googleUserId": "google-sub-1",
            "scopes": ["email"]
        }),
    )
    .await
    .expect("legacy oauth metadata should insert");
    insert_credential(
        &db,
        user_id,
        "passkey",
        &json!({
            "type": "passkey",
            "credentialId": "ignored-legacy",
            "credential_id": "kept-new",
            "transports": [],
            "last_counter": 1
        }),
    )
    .await
    .expect("passkey with existing new key should insert");

    run_repair(&db)
        .await
        .expect("repair migration should succeed");

    let passkey: Value = sqlx::query_scalar(
        "SELECT metadata FROM auth.credentials \
         WHERE type = 'passkey' AND metadata->>'credential_id' = 'legacy-passkey'",
    )
    .fetch_one(db.pool())
    .await
    .expect("renamed passkey row");
    assert_eq!(
        passkey,
        json!({
            "type": "passkey",
            "credential_id": "legacy-passkey",
            "transports": ["usb"],
            "last_counter": 42
        })
    );

    let password: Value =
        sqlx::query_scalar("SELECT metadata FROM auth.credentials WHERE type = 'password'")
            .fetch_one(db.pool())
            .await
            .expect("password row");
    assert_eq!(password["memory_kb"], 65536);
    assert!(password.get("memoryKb").is_none());

    let oauth: Value =
        sqlx::query_scalar("SELECT metadata FROM auth.credentials WHERE type = 'oauth_google'")
            .fetch_one(db.pool())
            .await
            .expect("oauth row");
    assert_eq!(oauth["google_user_id"], "google-sub-1");
    assert!(oauth.get("googleUserId").is_none());

    let kept_new: Value = sqlx::query_scalar(
        "SELECT metadata FROM auth.credentials \
         WHERE type = 'passkey' AND metadata->>'credential_id' = 'kept-new'",
    )
    .fetch_one(db.pool())
    .await
    .expect("row with existing new key");
    assert_eq!(kept_new["credential_id"], "kept-new");

    let err = insert_credential(&db, user_id, "passkey", &passkey_metadata("legacy-passkey"))
        .await
        .expect_err("renamed legacy passkey credential id should now be unique");
    assert_unique_violation(&err);

    db.cleanup().await.expect("cleanup database");
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn repair_migration_refuses_existing_duplicates_without_changing_rows() {
    let server = TestDbServer::new().await.expect("test database server");
    let db = server
        .create_database(&auth_migrator(false))
        .await
        .expect("migrated database");
    let user_id = Uuid::now_v7();
    insert_user(&db, user_id).await;

    let metadata = passkey_metadata("duplicate-passkey");
    insert_credential(&db, user_id, "passkey", &metadata)
        .await
        .expect("first duplicate should insert before repair");
    insert_credential(&db, user_id, "passkey", &metadata)
        .await
        .expect("second duplicate should insert before repair");

    let err = run_repair(&db)
        .await
        .expect_err("repair migration must refuse existing duplicates");
    assert_duplicate_migration_error(&err);

    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT metadata FROM auth.credentials \
         WHERE type = 'passkey' AND metadata->>'credential_id' = 'duplicate-passkey'",
    )
    .fetch_all(db.pool())
    .await
    .expect("duplicate rows should still exist");
    assert_eq!(rows.len(), 2, "migration must not delete or merge rows");
    assert!(rows.iter().all(|row| row == &metadata));

    db.cleanup().await.expect("cleanup database");
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn repair_migration_refuses_mixed_legacy_and_new_duplicates() {
    let server = TestDbServer::new().await.expect("test database server");
    let db = server
        .create_database(&auth_migrator(false))
        .await
        .expect("migrated database");
    let user_id = Uuid::now_v7();
    insert_user(&db, user_id).await;

    let legacy_metadata = json!({
        "type": "passkey",
        "credentialId": "mixed-duplicate",
        "transports": ["usb"],
        "lastCounter": 7
    });
    let new_metadata = passkey_metadata("mixed-duplicate");
    insert_credential(&db, user_id, "passkey", &legacy_metadata)
        .await
        .expect("legacy duplicate should insert before repair");
    insert_credential(&db, user_id, "passkey", &new_metadata)
        .await
        .expect("new-key duplicate should insert before repair");

    let err = run_repair(&db)
        .await
        .expect_err("repair migration must refuse a mixed legacy/new duplicate");
    assert_duplicate_migration_error(&err);

    let legacy_row: Value = sqlx::query_scalar(
        "SELECT metadata FROM auth.credentials \
         WHERE type = 'passkey' AND metadata->>'credentialId' = 'mixed-duplicate'",
    )
    .fetch_one(db.pool())
    .await
    .expect("legacy duplicate row should still exist unchanged");
    assert_eq!(legacy_row, legacy_metadata);

    let new_row: Value = sqlx::query_scalar(
        "SELECT metadata FROM auth.credentials \
         WHERE type = 'passkey' AND metadata->>'credential_id' = 'mixed-duplicate'",
    )
    .fetch_one(db.pool())
    .await
    .expect("new-key duplicate row should still exist unchanged");
    assert_eq!(new_row, new_metadata);

    db.cleanup().await.expect("cleanup database");
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn repair_migration_accepts_an_already_correct_index() {
    let server = TestDbServer::new().await.expect("test database server");
    let db = server
        .create_database(&auth_migrator(false))
        .await
        .expect("migrated database");

    // Simulate an app that already rebuilt the index on credential_id.
    sqlx::raw_sql(
        "DROP INDEX auth.idx_auth_passkey_credential_id_unique; \
         CREATE UNIQUE INDEX idx_auth_passkey_credential_id_unique \
             ON auth.credentials ((metadata->>'credential_id')) \
             WHERE type = 'passkey';"
            .into_sql_str(),
    )
    .execute(db.pool())
    .await
    .expect("pre-fixed index");

    let user_id = Uuid::now_v7();
    insert_user(&db, user_id).await;
    insert_credential(
        &db,
        user_id,
        "passkey",
        &json!({
            "type": "passkey",
            "credentialId": "already-fixed",
            "transports": [],
            "lastCounter": 0
        }),
    )
    .await
    .expect("legacy row should insert before repair");

    run_repair(&db)
        .await
        .expect("repair migration should accept an already-correct index");
    run_repair(&db)
        .await
        .expect("repair migration should remain safe when re-run");

    let index_def: String = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes \
         WHERE schemaname = 'auth' AND indexname = 'idx_auth_passkey_credential_id_unique'",
    )
    .fetch_one(db.pool())
    .await
    .expect("passkey unique index");
    assert!(index_def.contains("UNIQUE"));
    assert!(index_def.contains("credential_id"));
    assert!(!index_def.contains("credentialId"));

    let metadata: Value =
        sqlx::query_scalar("SELECT metadata FROM auth.credentials WHERE type = 'passkey'")
            .fetch_one(db.pool())
            .await
            .expect("renamed row");
    assert_eq!(metadata["credential_id"], "already-fixed");

    let err = insert_credential(&db, user_id, "passkey", &passkey_metadata("already-fixed"))
        .await
        .expect_err("already-fixed index should enforce uniqueness");
    assert_unique_violation(&err);

    db.cleanup().await.expect("cleanup database");
}
