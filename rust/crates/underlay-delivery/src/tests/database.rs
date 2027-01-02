//! The migration, the start-up checks and the triggers, on real Postgres.
//!
//! `#[ignore]`d by default because they need a database:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-delivery
//! ```

use serde_json::{json, Value};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::{PgPool, SqlSafeStr};
use underlay_jobs::postgres::JobRepository;
use underlay_jobs::JobConfig;
use underlay_testing::{TestDatabase, TestDbServer};
use uuid::Uuid;

use super::{held, settings};
use crate::keys::stored_row;
use crate::{
    check_keys, check_schema, HashKey, HashKeys, KeyCheckError, KeyUse, SchemaCheckError,
    DELIVERY_LIFT_SQL, DELIVERY_LIST_SQL, DELIVERY_RETENTION_SQL, DELIVERY_SOURCE_SQL,
    DELIVERY_TABLES_SQL, DELIVERY_TOTALS_SQL,
};

/// The migrations a product already has from the previous build.
pub(super) const PREVIOUS: [&str; 8] = [
    include_str!("../../../underlay-auth/migrations/0001_create_auth_tables.sql"),
    include_str!("../../../underlay-auth/migrations/0002_create_account_user_profile.sql"),
    include_str!("../../../underlay-auth/migrations/0003_repair_passkey_credential_id_unique.sql"),
    include_str!("../../../underlay-jobs/migrations/0001_create_job_tables.sql"),
    include_str!("../../../underlay-jobs/migrations/0002_add_job_notify.sql"),
    include_str!("../../../underlay-jobs/migrations/0004_add_job_dead_letters.sql"),
    include_str!("../../../underlay-jobs/migrations/0005_add_shutdown_resolution.sql"),
    include_str!("../../../underlay-jobs/migrations/0006_add_job_scheduled_task.sql"),
];

fn migrator(files: &[&'static str]) -> Migrator {
    Migrator::with_migrations(
        files
            .iter()
            .zip(1..)
            .map(|(sql, version)| {
                Migration::new(
                    version,
                    format!("migration {version}").into(),
                    MigrationType::Simple,
                    sql.into_sql_str(),
                    false,
                )
            })
            .collect(),
    )
}

pub(super) async fn database(files: &[&'static str]) -> TestDatabase {
    let server = TestDbServer::new().await.expect("start Postgres");
    server
        .create_database(&migrator(files))
        .await
        .expect("create the database")
}

pub(super) async fn delivery_database() -> TestDatabase {
    database(&[
        DELIVERY_TABLES_SQL,
        DELIVERY_LIST_SQL,
        DELIVERY_LIFT_SQL,
        DELIVERY_RETENTION_SQL,
        DELIVERY_TOTALS_SQL,
        DELIVERY_SOURCE_SQL,
    ])
    .await
}

async fn run(pool: &PgPool, sql: &'static str) {
    sqlx::raw_sql(sql).execute(pool).await.expect(sql);
}

async fn catalog(pool: &PgPool) -> Vec<String> {
    let mut conn = pool.acquire().await.unwrap();
    underlay_db::describe_schema(&mut conn, "delivery")
        .await
        .unwrap()
}

async fn missing(pool: &PgPool) -> Vec<String> {
    let mut conn = pool.acquire().await.unwrap();
    match check_schema(&mut conn).await {
        Ok(()) => Vec::new(),
        Err(SchemaCheckError::Missing(lines)) => lines,
        Err(error) => panic!("{error}"),
    }
}

/// Insert a JSON object, so columns left out take their defaults.
pub(super) async fn insert(
    conn: &mut sqlx::PgConnection,
    table: &str,
    row: &Value,
) -> Result<(), sqlx::Error> {
    let columns: Vec<_> = row
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let columns = columns.join(", ");
    let sql = format!(
        "INSERT INTO delivery.{table} ({columns})
         SELECT {columns} FROM jsonb_populate_record(NULL::delivery.{table}, $1)"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(row)
        .execute(conn)
        .await
        .map(drop)
}

/// Keys, purposes, wording and one erasure that other rows point at.
pub(super) async fn seed(pool: &PgPool) {
    let mut conn = pool.acquire().await.unwrap();
    for key in settings() {
        let (id, key_use, method, check) = stored_row(&key);
        sqlx::query(
            "INSERT INTO delivery.hash_key (id, use, method, check_value, is_current)
             VALUES ($1, $2, $3, $4, TRUE)",
        )
        .bind(id)
        .bind(key_use)
        .bind(method)
        .bind(check)
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    for (table, row) in [
        (
            "purpose",
            json!({ "key": "sign_in", "kind": "service", "channels": ["email"] }),
        ),
        (
            "purpose",
            json!({ "key": "newsletter", "kind": "optional", "rule": "needs_consent",
                    "channels": ["email", "in_app"] }),
        ),
        (
            "consent_wording",
            json!({ "key": "news", "version": 1, "locale": "en", "text": "Send me news",
                    "published_at": "2026-01-01T00:00:00Z" }),
        ),
        (
            "erasure",
            json!({ "id": ERASURE, "person_id": Uuid::now_v7(),
                    "started_at": "2026-01-01T00:00:00Z" }),
        ),
    ] {
        insert(&mut conn, table, &row).await.unwrap();
    }
}

pub(super) const ERASURE: Uuid = Uuid::from_u128(0xe1);

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_migration_builds_the_expected_schema_from_empty_and_may_run_twice() {
    let db = database(&[]).await;
    let before = missing(db.pool()).await;
    assert!(before.contains(&"column message.id uuid not null".to_owned()));
    assert_eq!(before.len(), include_str!("../schema.txt").lines().count());

    run(db.pool(), DELIVERY_TABLES_SQL).await;
    run(db.pool(), DELIVERY_LIST_SQL).await;
    run(db.pool(), DELIVERY_LIFT_SQL).await;
    run(db.pool(), DELIVERY_RETENTION_SQL).await;
    run(db.pool(), DELIVERY_TOTALS_SQL).await;
    run(db.pool(), DELIVERY_SOURCE_SQL).await;
    let built = catalog(db.pool()).await;
    let mut expected: Vec<_> = include_str!("../schema.txt").lines().collect();
    expected.sort_unstable();
    assert_eq!(built, expected, "\n{}\n", built.join("\n"));
    assert_eq!(missing(db.pool()).await, Vec::<String>::new());

    seed(db.pool()).await;
    run(db.pool(), DELIVERY_TABLES_SQL).await;
    run(db.pool(), DELIVERY_LIST_SQL).await;
    run(db.pool(), DELIVERY_LIFT_SQL).await;
    run(db.pool(), DELIVERY_RETENTION_SQL).await;
    run(db.pool(), DELIVERY_TOTALS_SQL).await;
    run(db.pool(), DELIVERY_SOURCE_SQL).await;
    assert_eq!(catalog(db.pool()).await, built);
    let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM delivery.hash_key")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(keys, 3, "running again keeps the rows");
    db.cleanup().await.unwrap();
}

/// Every object and row outside `delivery`.
async fn everything_else(pool: &PgPool) -> Vec<String> {
    let mut seen: Vec<String> = sqlx::query_scalar(
        "SELECT format('%s.%s %s %s', table_schema, table_name, column_name, data_type)
         FROM information_schema.columns
         WHERE table_schema NOT IN ('delivery', 'pg_catalog', 'information_schema')
         UNION ALL
         SELECT schemaname || ' ' || indexdef FROM pg_indexes
         WHERE schemaname NOT IN ('delivery', 'pg_catalog')
         UNION ALL
         SELECT conrelid::regclass::text || pg_get_constraintdef(oid) FROM pg_constraint
         WHERE connamespace NOT IN (
             SELECT oid FROM pg_namespace WHERE nspname IN ('delivery', 'pg_catalog',
             'information_schema')
         )
         UNION ALL
         SELECT proname::text || prosrc FROM pg_proc
         WHERE pronamespace IN (SELECT oid FROM pg_namespace WHERE nspname IN
             ('auth', 'account', 'platform', 'public'))
         UNION ALL
         SELECT to_jsonb(u)::text FROM auth.users u
         UNION ALL
         SELECT to_jsonb(j)::text FROM platform.job j
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    seen.sort();
    seen
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_migration_leaves_existing_data_and_the_previous_build_alone() {
    let db = database(&PREVIOUS).await;
    sqlx::query("INSERT INTO auth.users (id, email) VALUES ($1, 'person@example.com')")
        .bind(Uuid::now_v7())
        .execute(db.pool())
        .await
        .unwrap();
    let jobs = JobRepository::new(db.pool().clone());
    let config = JobConfig::default();
    jobs.create("before", json!({ "n": 1 }), &config)
        .await
        .unwrap();

    let before = everything_else(db.pool()).await;
    let next: Vec<_> = PREVIOUS
        .into_iter()
        .chain([
            DELIVERY_TABLES_SQL,
            DELIVERY_LIST_SQL,
            DELIVERY_LIFT_SQL,
            DELIVERY_RETENTION_SQL,
            DELIVERY_TOTALS_SQL,
            DELIVERY_SOURCE_SQL,
        ])
        .collect();
    migrator(&next).run(db.pool()).await.unwrap();
    assert_eq!(everything_else(db.pool()).await, before);
    assert_eq!(missing(db.pool()).await, Vec::<String>::new());

    // The previous build knows nothing of the new schema and carries on.
    let mut previous = migrator(&PREVIOUS);
    previous.set_ignore_missing(true);
    previous.run(db.pool()).await.unwrap();
    jobs.create("after", json!({ "n": 2 }), &config)
        .await
        .unwrap();
    let claimed = jobs.claim_batch("previous-build", 10).await.unwrap();
    assert_eq!(claimed.len(), 2);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_schema_check_names_what_is_missing_and_allows_extras() {
    let db = delivery_database().await;
    run(
        db.pool(),
        "ALTER TABLE delivery.message ADD COLUMN cost INTEGER;
         CREATE INDEX extra_idx ON delivery.message (created_at);
         CREATE TABLE delivery.later (id UUID PRIMARY KEY);",
    )
    .await;
    assert_eq!(missing(db.pool()).await, Vec::<String>::new());

    run(
        db.pool(),
        "DROP INDEX delivery.attempt_open_idx;
         DROP INDEX delivery.message_dedupe_idx;
         CREATE INDEX message_dedupe_idx ON delivery.message (dedupe_key_id, dedupe_hash);
         ALTER TABLE delivery.message DROP CONSTRAINT message_forgotten_whole;
         ALTER TABLE delivery.suppression DROP CONSTRAINT suppression_release_reason;
         ALTER TABLE delivery.suppression ADD CONSTRAINT suppression_release_reason
             CHECK ((released_at IS NULL) = (release_reason IS NULL)) NOT VALID;
         ALTER TABLE delivery.suppression ALTER COLUMN address_hash DROP NOT NULL;
         ALTER TABLE delivery.click DROP COLUMN count;
         ALTER TABLE delivery.click ALTER COLUMN link TYPE VARCHAR(20);
         ALTER TABLE delivery.attempt DROP CONSTRAINT attempt_message_id_fkey;
         ALTER TABLE delivery.attempt ADD FOREIGN KEY (message_id)
             REFERENCES delivery.message (id);
         ALTER TABLE delivery.consent_record DISABLE TRIGGER consent_record_keep;",
    )
    .await;
    let mut expected = [
        "check message_forgotten_whole on message",
        "check suppression_release_reason on suppression",
        "column click.count integer not null",
        "column click.link text not null",
        "column suppression.address_hash bytea not null",
        "foreign key attempt (message_id) to delivery.message (id) on delete cascade",
        "trigger consent_record_keep on consent_record",
        "unique index attempt (message_id) partial",
        "unique index message (dedupe_key_id, dedupe_hash)",
    ];
    expected.sort_unstable();
    let mut found = missing(db.pool()).await;
    found.sort();
    assert_eq!(found, expected);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_key_check_names_each_wrong_key_without_its_secret() {
    let db = delivery_database().await;
    let mut conn = db.pool().acquire().await.unwrap();
    // Nothing is stored yet, so nothing can be wrong.
    check_keys(&mut conn, &held(None)).await.unwrap();
    seed(db.pool()).await;
    check_keys(&mut conn, &held(None)).await.unwrap();
    // The first half of a key change: in settings, not yet in the table.
    let newer = HashKey::new("address-2", KeyUse::Address, [b'b'; 32]).unwrap();
    check_keys(&mut conn, &held(Some(newer))).await.unwrap();

    let key = |id: &str, key_use, letter: u8| HashKey::new(id, key_use, vec![letter; 32]).unwrap();
    let wrong = HashKeys::new(vec![
        key("address-9", KeyUse::Address, b'a'),
        key("dedupe-1", KeyUse::Dedupe, b'x'),
        key("event-1", KeyUse::Address, b'e'),
        key("dedupe-9", KeyUse::Dedupe, b'y'),
        key("event-9", KeyUse::Event, b'z'),
    ])
    .unwrap();
    let error = check_keys(&mut conn, &wrong).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "delivery hash keys: \
         key \"address-1\" for address hashes is missing from settings; \
         the secret for key \"dedupe-1\" is not the one the database was written with; \
         key \"event-1\" is stored for event hashes, and settings use it for address hashes"
    );
    let printed = format!("{error:?} {wrong:?}");
    assert!(!printed.contains("xxxx") && !printed.contains("120, 120"));

    run(
        db.pool(),
        "UPDATE delivery.hash_key SET method = 'later' WHERE id = 'event-1'",
    )
    .await;
    let error = check_keys(&mut conn, &held(None)).await.unwrap_err();
    assert!(error.to_string().contains("\"event-1\" uses a method"));

    run(
        db.pool(),
        "UPDATE delivery.hash_key SET method = 'hmac-sha-256', check_value = '' WHERE id = 'event-1'",
    )
    .await;
    assert!(matches!(
        check_keys(&mut conn, &held(None)).await,
        Err(KeyCheckError::Keys(problems)) if problems.len() == 1
    ));
    drop(conn);
    db.cleanup().await.unwrap();
}

async fn refused(pool: &PgPool, doing: Option<&str>, sql: &'static str) -> bool {
    let mut tx = pool.begin().await.unwrap();
    if let Some(doing) = doing {
        sqlx::query("SELECT set_config('delivery.consent_change', $1, TRUE)")
            .bind(doing)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    match sqlx::raw_sql(sql).execute(&mut *tx).await {
        Ok(_) => {
            tx.commit().await.unwrap();
            false
        }
        Err(error) => {
            let code = error.as_database_error().and_then(|error| error.code());
            assert_eq!(code.as_deref(), Some("23001"), "{sql}: {error}");
            true
        }
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn published_wording_and_consent_records_cannot_be_rewritten() {
    let db = delivery_database().await;
    let pool = db.pool();
    seed(pool).await;
    run(
        pool,
        "INSERT INTO delivery.consent_wording VALUES ('news', 2, 'en', 'Draft', NULL);
         UPDATE delivery.consent_wording SET text = 'Better' WHERE version = 2;
         UPDATE delivery.consent_wording SET published_at = now() WHERE version = 2;
         INSERT INTO delivery.consent_wording VALUES ('news', 3, 'en', 'Draft', NULL);
         DELETE FROM delivery.consent_wording WHERE version = 3;",
    )
    .await;
    for sql in [
        "UPDATE delivery.consent_wording SET text = 'Other' WHERE version = 2",
        "UPDATE delivery.consent_wording SET published_at = NULL WHERE version = 2",
        "DELETE FROM delivery.consent_wording WHERE version = 2",
        "TRUNCATE delivery.consent_wording CASCADE",
    ] {
        assert!(refused(pool, None, sql).await, "{sql}");
    }

    let mut conn = pool.acquire().await.unwrap();
    for id in 1..=2 {
        insert(
            &mut conn,
            "consent_record",
            &json!({
                "id": Uuid::from_u128(id), "person_id": Uuid::from_u128(7),
                "address": "person@example.com", "address_hash": "\\x01",
                "address_key_id": "address-1", "purpose": "newsletter", "decision": "granted",
                "wording_key": "news", "wording_version": 1, "locale": "en",
                "decided_at": "2026-01-01T00:00:00Z", "place": "web:sign_up", "action": "ticked",
                "evidence": "import-1",
            }),
        )
        .await
        .unwrap();
    }
    drop(conn);

    // Nobody can agree to a draft, whoever wrote the record.
    run(
        pool,
        "INSERT INTO delivery.consent_wording VALUES ('news', 4, 'en', 'Draft', NULL)",
    )
    .await;
    for imported in ["TRUE", "FALSE"] {
        let sql = format!(
            "INSERT INTO delivery.consent_record
                 (id, person_id, address, address_hash, address_key_id, purpose, decision,
                  wording_key, wording_version, locale, decided_at, place, action, imported)
             VALUES (gen_random_uuid(), gen_random_uuid(), 'person@example.com', '\\x01',
                  'address-1', 'newsletter', 'granted', 'news', 4, 'en', now(), 'web', 'ticked',
                  {imported})"
        );
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(pool)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("published wording"), "{error}");
    }

    for doing in [None, Some("something_else")] {
        for sql in [
            "UPDATE delivery.consent_record SET decision = 'withdrawn'",
            "UPDATE delivery.consent_record SET address_hash = '\\x02'",
            "UPDATE delivery.consent_record SET erasure_id = (SELECT id FROM delivery.erasure)",
            "DELETE FROM delivery.consent_record",
            "TRUNCATE delivery.consent_record",
        ] {
            assert!(refused(pool, doing, sql).await, "{doing:?} {sql}");
        }
    }

    // Each function may change only what it exists to change.
    for (doing, sql, expected) in [
        (
            "rehash",
            "UPDATE delivery.consent_record SET address_hash = '\\x02'",
            false,
        ),
        (
            "rehash",
            "UPDATE delivery.consent_record SET decision = 'withdrawn'",
            true,
        ),
        ("rehash", "DELETE FROM delivery.consent_record", true),
        ("clean_up", "DELETE FROM delivery.consent_record", true),
        ("erasure", "DELETE FROM delivery.consent_record", true),
        (
            "erasure",
            "UPDATE delivery.consent_record SET erasure_id = (SELECT id FROM delivery.erasure),
             decided_at = now()",
            true,
        ),
        (
            "erasure",
            "UPDATE delivery.consent_record SET erasure_id = (SELECT id FROM delivery.erasure)",
            false,
        ),
        // A row in one erasure stays with it.
        (
            "erasure",
            "UPDATE delivery.consent_record SET erasure_id = NULL",
            true,
        ),
        (
            "erasure",
            "UPDATE delivery.consent_record SET forgotten_at = now(), decision = 'withdrawn',
             keep_until = now(), person_id = NULL, address = NULL, evidence = NULL",
            true,
        ),
        (
            "erasure",
            "UPDATE delivery.consent_record SET forgotten_at = now(),
             keep_until = now() + CASE WHEN sequence = 1 THEN '-1 day' ELSE '1 day' END::interval,
             person_id = NULL, address = NULL, evidence = NULL",
            false,
        ),
        // Once cleared, nothing puts an address back.
        (
            "erasure",
            "UPDATE delivery.consent_record SET address = 'person@example.com'",
            true,
        ),
        (
            "rehash",
            "UPDATE delivery.consent_record SET address_hash = '\\x03'",
            true,
        ),
        (
            "clean_up",
            "DELETE FROM delivery.consent_record WHERE sequence = 2",
            true,
        ),
        (
            "clean_up",
            "DELETE FROM delivery.consent_record WHERE sequence = 1",
            false,
        ),
        ("erasure", "TRUNCATE delivery.consent_record", true),
        (
            "erasure",
            "DELETE FROM delivery.consent_record WHERE sequence = 2",
            true,
        ),
    ] {
        assert_eq!(
            refused(pool, Some(doing), sql).await,
            expected,
            "{doing}: {sql}"
        );
    }
    db.cleanup().await.unwrap();
}
