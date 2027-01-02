//! Postgres tests for the stored shapes and `security_changed`.
//!
//! `#[ignore]`d by default because they need a database:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::postgres_tests::
//! ```

use chrono::Duration;
use serde_json::{json, Value};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::{AssertSqlSafe, PgPool, SqlSafeStr};
use underlay_core::Uuid;
use underlay_testing::{TestDatabase, TestDbServer};

use super::*;
use crate::state_postgres::AuthStateStore;
use crate::AuthError;

const PLURAL_SHAPE: &[&str] = &[
    include_str!("../../../migrations/0001_create_auth_tables.sql"),
    include_str!("../../../migrations/0002_create_account_user_profile.sql"),
    include_str!("../../../migrations/0003_repair_passkey_credential_id_unique.sql"),
];
const PLURAL_EXTRAS: &str = include_str!("fixtures/plural_extras.sql");
const SINGULAR_SHAPE: &str = include_str!("fixtures/singular_shape.sql");
const STORED_SHAPES: &str = include_str!("../../../migrations/0004_account_stored_shapes.sql");
const PASSWORD_COST: &str = include_str!("../../../migrations/0005_password_cost_index.sql");
const REMOVED: &str = include_str!("../../../migrations/0006_create_removed_credential.sql");
const LAST_ACTIVE: &str = include_str!("../../../migrations/0007_add_user_last_active_at.sql");
const ACTIVE_MATCHES: &str =
    include_str!("../../../migrations/0008_session_active_matches_status.sql");
/// Every migration from step 1 on.
const STEPS: [&str; 5] = [
    STORED_SHAPES,
    PASSWORD_COST,
    REMOVED,
    LAST_ACTIVE,
    ACTIVE_MATCHES,
];

/// Everything a migration could change, as text to compare.
const SNAPSHOT: &str = r#"
    SELECT string_agg(line, E'\n' ORDER BY line) FROM (
        SELECT format('%s.%s %s %s %s', t.relname, a.attname,
                      format_type(a.atttypid, a.atttypmod), a.attnotnull,
                      pg_get_expr(d.adbin, d.adrelid)) AS line
        FROM pg_class t
        JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped
        LEFT JOIN pg_attrdef d ON d.adrelid = t.oid AND d.adnum = a.attnum
        WHERE t.relnamespace = 'auth'::regnamespace AND t.relkind = 'r'
        UNION ALL
        SELECT format('%s %s %s', conrelid::regclass, conname, pg_get_constraintdef(oid))
        FROM pg_constraint WHERE connamespace = 'auth'::regnamespace
        UNION ALL
        SELECT indexdef FROM pg_indexes WHERE schemaname = 'auth'
        UNION ALL
        SELECT query_to_xml(format('SELECT * FROM %s ORDER BY 1', oid::regclass),
                            TRUE, TRUE, '')::text
        FROM pg_class WHERE relnamespace = 'auth'::regnamespace AND relkind = 'r'
    ) AS lines
"#;

async fn database(shape: &[&'static str]) -> TestDatabase {
    let migrations = shape
        .iter()
        .enumerate()
        .map(|(n, sql)| {
            Migration::new(
                n as i64 + 1,
                "shape".into(),
                MigrationType::Simple,
                sql.into_sql_str(),
                false,
            )
        })
        .collect::<Vec<_>>();
    TestDbServer::new()
        .await
        .expect("test database server")
        .create_database(&Migrator::with_migrations(migrations))
        .await
        .expect("database")
}

pub(super) async fn migrated() -> TestDatabase {
    database(&STEPS).await
}

async fn run(pool: &PgPool, sql: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(AssertSqlSafe(sql.to_string()))
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

async fn migrate(pool: &PgPool) -> Result<(), sqlx::Error> {
    for step in STEPS {
        run(pool, step).await?;
    }
    Ok(())
}

async fn snapshot(pool: &PgPool) -> String {
    let lines: Option<String> = sqlx::query_scalar(SNAPSHOT).fetch_one(pool).await.unwrap();
    lines.unwrap_or_default()
}

async fn assert_schema(pool: &PgPool) {
    let mut conn = pool.acquire().await.unwrap();
    if let Err(error) = check_schema(&mut conn).await {
        panic!("{error}");
    }
}

/// Run the migration a second time and expect it to find nothing to do.
async fn assert_second_run_changes_nothing(pool: &PgPool) {
    let before = snapshot(pool).await;
    migrate(pool).await.expect("second run");
    assert_eq!(before, snapshot(pool).await);
}

pub(super) async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {sql}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) async fn add_user(pool: &PgPool, email: &str) -> Uuid {
    let id = Uuid::new_v7();
    sqlx::query("INSERT INTO auth.users (id, email) VALUES ($1, $2)")
        .bind(id.into_inner())
        .bind(email)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// The table names an app's previous build has in its SQL.
struct Names {
    credential: &'static str,
    session: &'static str,
    state: &'static str,
    proof: &'static str,
    attempt: &'static str,
    attempted_at: &'static str,
    alert: &'static str,
    has_role: bool,
}

const PLURAL: Names = Names {
    credential: "auth.credentials",
    session: "auth.sessions",
    state: "auth.auth_state",
    proof: "auth.verification_sessions",
    attempt: "auth.login_attempts",
    attempted_at: "created_at",
    alert: "auth.security_alert_events",
    has_role: false,
};

/// The plural app's SQL with only the renames applied.
const PLURAL_RENAMED: Names = Names {
    attempted_at: "attempted_at",
    ..SINGULAR_NO_ROLE
};

const SINGULAR_NO_ROLE: Names = Names {
    has_role: false,
    ..SINGULAR
};

const SINGULAR: Names = Names {
    credential: "auth.credential",
    session: "auth.session",
    state: "auth.state",
    proof: "auth.verification_session",
    attempt: "auth.login_attempt",
    attempted_at: "attempted_at",
    alert: "auth.security_alert_event",
    has_role: true,
};

/// What a build from before the step writes and reads: one account through
/// sign-up, every method, a session's whole life, a proof and deletion. It names
/// no new column. Returns nothing it left behind except an account to migrate.
async fn previous_build(pool: &PgPool, names: &Names, tag: &str) -> Uuid {
    let kept = Uuid::new_v7();
    let gone = Uuid::new_v7();
    for (user, email) in [(kept, format!("kept-{tag}")), (gone, format!("gone-{tag}"))] {
        let (column, value) = if names.has_role {
            (", role", ", 'editor'")
        } else {
            ("", "")
        };
        exec(
            pool,
            format!(
                "INSERT INTO auth.users (id, email, display_name{column}) \
                 VALUES ('{user}', '{email}@acme.example', 'Robin'{value})"
            ),
        )
        .await;
        for (kind, metadata) in [
            (
                "password",
                json!({"type": "password", "algorithm": "argon2id"}),
            ),
            ("totp", json!({"type": "totp", "issuer": "Acme"})),
            (
                "passkey",
                json!({"type": "passkey", "credential_id": format!("{user}-a")}),
            ),
            (
                "passkey",
                json!({"type": "passkey", "credential_id": format!("{user}-b")}),
            ),
        ] {
            let id = Uuid::new_v7();
            exec(
                pool,
                format!(
                    "INSERT INTO {} (id, user_id, type, secret_encrypted, metadata, verified) \
                     VALUES ('{id}', '{user}', '{kind}', 'enc:v1:x', '{metadata}', {})",
                    names.credential,
                    kind != "totp"
                ),
            )
            .await;
            if kind == "totp" {
                exec(
                    pool,
                    format!("INSERT INTO auth.totp_credential VALUES ('{id}', 7, '[\"hash\"]')"),
                )
                .await;
                exec(
                    pool,
                    format!(
                        "UPDATE {} SET verified = TRUE WHERE id = '{id}'",
                        names.credential
                    ),
                )
                .await;
            }
        }

        for end in [
            "",
            "is_active = FALSE, status = 'revoked', revoked_at = now()",
        ] {
            let id = Uuid::new_v7();
            exec(
                pool,
                format!(
                    "INSERT INTO {} (id, user_id, roles, is_active, access_token_fingerprint, \
                     refresh_token_fingerprint, refresh_token_id, refresh_token_version, \
                     access_token_expires_at, refresh_token_expires_at) \
                     VALUES ('{id}', '{user}', '[\"editor\"]', TRUE, 'a', 'r', '{id}', 1, \
                     now() + interval '15 minutes', now() + interval '30 days')",
                    names.session
                ),
            )
            .await;
            exec(
                pool,
                format!(
                    "UPDATE {} SET refresh_token_version = 2, last_used_at = now() \
                     WHERE id = '{id}' AND refresh_token_version = 1 AND is_active",
                    names.session
                ),
            )
            .await;
            if !end.is_empty() {
                exec(
                    pool,
                    format!("UPDATE {} SET {end} WHERE id = '{id}'", names.session),
                )
                .await;
            }
        }

        exec(
            pool,
            format!(
                "INSERT INTO {} (user_id, purpose, method, expires_at) \
                 VALUES ('{user}', 'password_change', 'totp', now() + interval '5 minutes')",
                names.proof
            ),
        )
        .await;
        exec(
            pool,
            format!(
                "INSERT INTO {} (user_id, ip_address, success, {}) \
                 VALUES ('{user}', '192.0.2.7', FALSE, now())",
                names.attempt, names.attempted_at
            ),
        )
        .await;
    }

    let store = AuthStateStore::with_table(pool.clone(), names.state).unwrap();
    store
        .create(
            Some(kept),
            "totp_setup",
            json!({"n": 1}),
            Duration::minutes(5),
        )
        .await
        .expect("previous build keeps state");
    exec(
        pool,
        format!(
            "INSERT INTO {} (alert_type, ip_address, window_started_at, window_ended_at) \
             VALUES ('login_failures_from_ip', '192.0.2.7', now(), now())",
            names.alert
        ),
    )
    .await;

    // Every address rule an app had refuses a second account on the same text.
    let again = sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO auth.users (id, email, display_name) \
         VALUES ('{}', 'kept-{tag}@acme.example', '')",
        Uuid::new_v7()
    )))
    .execute(pool)
    .await
    .expect_err("address is taken");
    assert_eq!(
        again.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23505")
    );

    let (name, live): (String, i64) = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT u.display_name, (SELECT count(*) FROM {} s \
                                 WHERE s.user_id = u.id AND s.is_active AND s.status = 'active') \
         FROM auth.users u WHERE u.id = '{kept}' AND u.status = 'active'",
        names.session
    )))
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((name.as_str(), live), ("Robin", 1));

    exec(pool, format!("DELETE FROM auth.users WHERE id = '{gone}'")).await;
    assert_eq!(
        count(pool, &format!("{} WHERE user_id = '{gone}'", names.session)).await,
        0
    );
    kept
}

pub(super) async fn exec(pool: &PgPool, sql: String) {
    if let Err(error) = sqlx::query(AssertSqlSafe(sql.clone())).execute(pool).await {
        panic!("{sql}: {error}");
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_empty_database_gets_the_stored_shapes_with_or_without_the_history() {
    let mut history = PLURAL_SHAPE.to_vec();
    history.extend(STEPS);
    for shape in [STEPS.to_vec(), history] {
        let db = database(&shape).await;
        assert_schema(db.pool()).await;
        assert_second_run_changes_nothing(db.pool()).await;

        // No product's role names or default are left in the canonical schema.
        assert!(!snapshot(db.pool()).await.contains("student"));
        add_user(db.pool(), "robin@acme.example").await;
        db.cleanup().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_singular_shape_grows_and_its_previous_build_keeps_working() {
    let db = database(&[SINGULAR_SHAPE]).await;
    let pool = db.pool();
    let kept = previous_build(pool, &SINGULAR, "before").await;
    run(
        pool,
        &format!(
            "UPDATE auth.users SET email_verified_at = '2026-01-02T03:04:05Z' WHERE id = '{kept}'"
        ),
    )
    .await
    .unwrap();

    migrate(pool).await.expect("migration");
    assert_schema(pool).await;
    assert_second_run_changes_nothing(pool).await;

    let (role, version, verified): (String, i32, bool) = sqlx::query_as(
        "SELECT role, security_version, email_verified_at = '2026-01-02T03:04:05Z' \
         FROM auth.users WHERE id = $1",
    )
    .bind(kept.into_inner())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((role.as_str(), version, verified), ("editor", 0, true));
    assert_eq!(count(pool, "auth.credential").await, 4);
    assert_eq!(
        count(pool, "auth.totp_credential WHERE last_counter = 7").await,
        1
    );
    assert_eq!(count(pool, "auth.session WHERE is_active").await, 1);

    // The product still owns its role column, its length limits and its indexes.
    let after = snapshot(pool).await;
    for kept in [
        "users.role text t 'member'::text",
        "users_role_check",
        "verification_purpose_length_check",
        "acme_email_folded",
    ] {
        assert!(after.contains(kept), "{kept} is gone");
    }
    assert!(!after.contains("users_email_canonical_unique"));

    previous_build(pool, &SINGULAR, "after").await;
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_plural_shape_is_renamed_with_its_rows() {
    let mut shape = PLURAL_SHAPE.to_vec();
    shape.push(PLURAL_EXTRAS);
    let db = database(&shape).await;
    let pool = db.pool();
    let kept = previous_build(pool, &PLURAL, "before").await;

    let half_set_up = add_user(pool, "half@acme.example").await;
    let no_record = add_user(pool, "norecord@acme.example").await;
    let session = |id: Uuid, active: bool, status: &str, mfa: &str| {
        format!(
            "INSERT INTO auth.sessions (id, user_id, roles, is_active, status, \
             access_token_fingerprint, refresh_token_fingerprint, refresh_token_id, \
             refresh_token_version, access_token_expires_at, refresh_token_expires_at, \
             mfa_method, mfa_verified_at) \
             VALUES ('{id}', '{half_set_up}', '[]', {active}, '{status}', 'a', 'r', '{id}', 1, \
             now(), now() + interval '1 day', {mfa});"
        )
    };
    let raised = Uuid::new_v7();
    let only_flag = Uuid::new_v7();
    let only_status = Uuid::new_v7();
    let expired = Uuid::new_v7();
    run(
        pool,
        &format!(
            "INSERT INTO auth.credentials (id, user_id, type, secret_encrypted, metadata, verified)
             VALUES (gen_random_uuid(), '{half_set_up}', 'totp', 'x', '{{}}', FALSE),
                    (gen_random_uuid(), '{no_record}', 'totp', 'x', '{{}}', TRUE);
             INSERT INTO auth.login_attempts (user_id, ip_address, success) VALUES
                    ('{half_set_up}', 'not an address', FALSE), (NULL, '2001:db8::1', TRUE);
             {} {} {} {}",
            session(
                raised,
                true,
                "active",
                "'backup_code', '2026-12-23T09:00:00Z'"
            ),
            session(only_flag, false, "active", "NULL, NULL"),
            session(only_status, true, "revoked", "NULL, NULL"),
            session(expired, true, "expired", "NULL, NULL"),
        ),
    )
    .await
    .unwrap();

    migrate(pool).await.expect("migration");
    assert_schema(pool).await;
    assert_second_run_changes_nothing(pool).await;

    // Rows moved with their tables. The account keeps its methods and session.
    assert_eq!(
        count(pool, &format!("auth.credential WHERE user_id = '{kept}'")).await,
        4
    );
    assert_eq!(
        count(
            pool,
            &format!("auth.session WHERE user_id = '{kept}' AND is_active AND status = 'active'")
        )
        .await,
        1
    );
    assert_eq!(count(pool, "auth.verification_session").await, 1);
    assert_eq!(count(pool, "auth.state").await, 1);
    assert_eq!(
        count(pool, "auth.users WHERE email_verified_at IS NOT NULL").await,
        0
    );

    // An unfinished authenticator is gone. A finished one stays on.
    let enrolled: Vec<(sqlx::types::Uuid, i64, Value)> = sqlx::query_as(
        "SELECT c.user_id, t.last_counter, t.backup_code_hashes \
         FROM auth.credential c JOIN auth.totp_credential t ON t.credential_id = c.id \
         WHERE c.user_id IN ($1, $2)",
    )
    .bind(half_set_up.into_inner())
    .bind(no_record.into_inner())
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(enrolled, [(no_record.into_inner(), 0, json!([]))]);
    assert_eq!(
        count(
            pool,
            &format!("auth.credential WHERE user_id = '{half_set_up}'")
        )
        .await,
        0
    );

    // Sessions that disagreed are ended. The product's second factor is copied.
    let state = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (bool, String, bool, Value)>(
                "SELECT is_active, status, revoked_at IS NOT NULL, auth_methods \
                 FROM auth.session WHERE id = $1",
            )
            .bind(id.into_inner())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let (is_active, status, _, methods) = state(raised).await;
    assert_eq!((is_active, status.as_str()), (true, "active"));
    let proofs: Vec<SessionProof> = serde_json::from_value(methods).unwrap();
    assert_eq!(proofs.len(), 1);
    assert_eq!(proofs[0].method, Method::RecoveryCode);
    assert_eq!(proofs[0].at.to_rfc3339(), "2026-12-23T09:00:00+00:00");
    assert_eq!(
        state(only_flag).await,
        (false, "revoked".to_string(), true, json!([]))
    );
    let (is_active, status, ..) = state(only_status).await;
    assert_eq!((is_active, status.as_str()), (false, "revoked"));
    let (is_active, status, ..) = state(expired).await;
    assert_eq!((is_active, status.as_str()), (false, "expired"));

    // An unreadable IP is cleared, and the rest are INET.
    let ips: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT DISTINCT host(ip_address) AS ip FROM auth.login_attempt ORDER BY ip NULLS LAST",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        ips,
        [
            Some("192.0.2.7".to_string()),
            Some("2001:db8::1".to_string()),
            None
        ]
    );
    assert_eq!(
        count(
            pool,
            "auth.security_alert_event WHERE scope_key = '192.0.2.7'"
        )
        .await,
        1
    );

    // A raise taken away later is not copied back.
    run(pool, "UPDATE auth.session SET auth_methods = '[]'")
        .await
        .unwrap();
    migrate(pool).await.unwrap();
    assert_eq!(state(raised).await.3, json!([]));

    previous_build(pool, &PLURAL_RENAMED, "after").await;
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn any_older_address_rule_is_replaced() {
    for rule in [
        "ALTER TABLE auth.users ADD CONSTRAINT acme UNIQUE (email)",
        "CREATE UNIQUE INDEX acme ON auth.users (lower(email))",
        "CREATE UNIQUE INDEX acme ON auth.users (email) WHERE status <> 'deleted'",
        "CREATE UNIQUE INDEX acme ON auth.users (email, status)",
        "ALTER TABLE auth.users ADD CONSTRAINT acme EXCLUDE (email WITH =)",
        "ALTER TABLE auth.users ADD CONSTRAINT acme UNIQUE (email);
         CREATE UNIQUE INDEX acme2 ON auth.users (lower(email))",
    ] {
        let db = database(&[SINGULAR_SHAPE]).await;
        let pool = db.pool();
        run(pool, "DROP INDEX auth.acme_email_folded")
            .await
            .unwrap();
        run(pool, rule).await.unwrap();
        // A rule on another column that only mentions the address stays.
        run(
            pool,
            "CREATE UNIQUE INDEX acme_own ON auth.users (display_name, created_at)
             WHERE email IS NOT NULL",
        )
        .await
        .unwrap();

        migrate(pool).await.expect(rule);
        assert_schema(pool).await;
        let unique: Vec<String> = sqlx::query_scalar(
            "SELECT indexrelid::regclass::text FROM pg_index \
             WHERE indrelid = 'auth.users'::regclass AND (indisunique OR indisexclusion) \
             ORDER BY 1",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(
            unique,
            [
                "auth.acme_own",
                "auth.users_email_canonical_unique",
                "auth.users_pkey"
            ],
            "{rule}"
        );

        let insert = "INSERT INTO auth.users (id, email) VALUES (gen_random_uuid(), $1)";
        for (email, taken) in [
            ("Robin@acme.example", false),
            ("robin@ACME.example", true),
            // Only A-Z is folded, so these are two addresses.
            ("é@acme.example", false),
            ("É@acme.example", false),
        ] {
            let result = sqlx::query(insert).bind(email).execute(pool).await;
            assert_eq!(result.is_err(), taken, "{email}");
        }
        db.cleanup().await.unwrap();
    }
}

/// Older copies hold text as VARCHAR, take UUIDs from an extension, and have rules
/// of their own that the flows would trip over.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn older_spellings_and_rules_become_the_stored_shapes() {
    let db = database(&[SINGULAR_SHAPE]).await;
    let pool = db.pool();
    run(
        pool,
        "DROP INDEX auth.acme_email_folded;
         ALTER TABLE auth.users ALTER COLUMN email TYPE VARCHAR(255),
             ALTER COLUMN status TYPE VARCHAR(32), ALTER COLUMN status SET DEFAULT 'active',
             ADD CONSTRAINT acme UNIQUE (email);
         ALTER TABLE auth.credential ALTER COLUMN type TYPE VARCHAR(32);
         ALTER TABLE auth.session ALTER COLUMN status DROP DEFAULT,
             ALTER COLUMN status TYPE VARCHAR(32), ALTER COLUMN status SET DEFAULT 'active',
             ADD CHECK (is_active = (status = 'active')),
             ALTER COLUMN revocation_reason SET DEFAULT NULL::varchar,
             ADD CHECK (revocation_reason IN ('signed_out'));
         CREATE UNIQUE INDEX acme_key ON auth.session (id, user_id);
         ALTER TABLE auth.users ADD COLUMN profile JSONB;
         CREATE UNIQUE INDEX acme_profile ON auth.users ((profile ->> 'email'));
         ALTER TABLE auth.verification_session
             ADD COLUMN session_id UUID REFERENCES auth.session (id);
         CREATE FUNCTION public.gen_random_uuid() RETURNS uuid LANGUAGE sql
             AS 'SELECT pg_catalog.gen_random_uuid()';
         ALTER TABLE auth.login_attempt ALTER COLUMN id SET DEFAULT public.gen_random_uuid();",
    )
    .await
    .unwrap();
    run(
        pool,
        "INSERT INTO auth.users (id, email, display_name)
         VALUES (gen_random_uuid(), 'robin@acme.example', 'Robin');
         ALTER TABLE auth.session DROP CONSTRAINT session_check;
         INSERT INTO auth.session (id, user_id, roles, is_active, status,
             access_token_fingerprint, refresh_token_fingerprint, refresh_token_id,
             refresh_token_version, access_token_expires_at, refresh_token_expires_at)
         SELECT id, id, '[]', FALSE, 'active', 'a', 'r', id, 1, now(), now() FROM auth.users;
         ALTER TABLE auth.session
             ADD CONSTRAINT session_check CHECK (is_active = (status = 'active')) NOT VALID;",
    )
    .await
    .unwrap();

    migrate(pool).await.unwrap();
    assert_schema(pool).await;
    assert_second_run_changes_nothing(pool).await;

    let again =
        "INSERT INTO auth.users (id, email) VALUES (gen_random_uuid(), 'ROBIN@acme.example')";
    assert!(run(pool, again).await.is_err());
    assert_eq!(count(pool, "auth.users").await, 1);
    // The reason is one the older list refused.
    assert_eq!(
        count(
            pool,
            "auth.session WHERE status = 'revoked' \
             AND revocation_reason = 'session_state_mismatch'"
        )
        .await,
        1
    );
    assert_eq!(
        count(pool, "pg_indexes WHERE indexname = 'acme_profile'").await,
        1
    );
    db.cleanup().await.unwrap();
}

/// A list that lacks one of Underlay's values and has one of the app's own.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_apps_own_values_stay_allowed() {
    let db = database(&[SINGULAR_SHAPE]).await;
    let pool = db.pool();
    run(
        pool,
        "ALTER TABLE auth.users DROP CONSTRAINT users_status_check,
             ADD CONSTRAINT users_status_check
                 CHECK (status IN ('active', 'suspended', 'pending'));
         ALTER TABLE auth.credential DROP CONSTRAINT credentials_type_check,
             ADD CONSTRAINT credentials_type_check CHECK (type ~ '^(password|passkey|acme_card)$');
         ALTER TABLE auth.session DROP CONSTRAINT sessions_status_check,
             ADD CONSTRAINT sessions_status_check CHECK (status IN ('active', 'paused'));
         INSERT INTO auth.users (id, email, display_name, status)
         VALUES (gen_random_uuid(), 'robin@acme.example', 'Robin', 'pending');",
    )
    .await
    .unwrap();

    migrate(pool).await.unwrap();
    assert_schema(pool).await;
    assert_second_run_changes_nothing(pool).await;

    for (status, allowed) in [
        ("pending", true),
        ("active", true),
        ("suspended", true),
        ("deleted", true),
        ("other", false),
    ] {
        let sql = format!("UPDATE auth.users SET status = '{status}'");
        assert_eq!(run(pool, &sql).await.is_ok(), allowed, "{status}");
    }
    for (kind, allowed) in [("acme_card", true), ("totp", true), ("other", false)] {
        let sql = format!(
            "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata)
             SELECT gen_random_uuid(), id, '{kind}', 'x', '{{}}' FROM auth.users"
        );
        assert_eq!(run(pool, &sql).await.is_ok(), allowed, "{kind}");
    }
    for (status, allowed) in [
        ("paused", true),
        ("revoked", true),
        ("expired", true),
        ("other", false),
    ] {
        let sql = format!(
            "INSERT INTO auth.session (id, user_id, roles, is_active, status,
                 access_token_fingerprint, refresh_token_fingerprint, refresh_token_id,
                 refresh_token_version, access_token_expires_at, refresh_token_expires_at)
             SELECT gen_random_uuid(), id, '[]', FALSE, '{status}', 'a', 'r', id, 1, now(), now()
             FROM auth.users"
        );
        assert_eq!(run(pool, &sql).await.is_ok(), allowed, "{status}");
    }
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn what_cannot_be_moved_stops_it_before_anything_changes() {
    let user = "INSERT INTO auth.users (id, email) VALUES
        ('00000000-0000-0000-0000-000000000001', 'robin@acme.example'),
        ('00000000-0000-0000-0000-000000000002', 'sam@acme.example');";
    let credential = |user: u8, kind: &str, metadata: &str| {
        format!(
            "INSERT INTO auth.credentials (id, user_id, type, secret_encrypted, metadata) VALUES
             (gen_random_uuid(), '00000000-0000-0000-0000-00000000000{user}', '{kind}', 'x',
              '{metadata}');"
        )
    };
    let google = r#"{"google_user_id": "g-1"}"#;
    let cases = [
        (
            "INSERT INTO auth.users (id, email) VALUES
             (gen_random_uuid(), 'ROBIN@acme.example');"
                .to_string(),
            "1 address(es) in auth.users.email belong to more than one account",
        ),
        (
            credential(1, "passkey", "{}"),
            "1 passkey row(s) in auth.credentials have no metadata credential_id",
        ),
        (
            credential(1, "passkey", r#"{"credential_id": ""}"#),
            "1 passkey row(s) in auth.credentials have no metadata credential_id",
        ),
        (
            credential(1, "oauth_google", r#"{"googleUserId": "g-1"}"#),
            "1 Google link(s) in auth.credentials have no metadata google_user_id",
        ),
        (
            credential(1, "oauth_google", google) + &credential(2, "oauth_google", google),
            "1 Google account(s) in auth.credentials are linked to more than one account",
        ),
        (
            "DROP INDEX auth.idx_auth_passkey_credential_id_unique;".to_string()
                + &credential(1, "passkey", r#"{"credential_id": "p-1"}"#)
                + &credential(2, "passkey", r#"{"credential_id": "p-1"}"#),
            "1 passkey ID(s) in auth.credentials are stored more than once",
        ),
        (
            "DROP INDEX auth.idx_auth_password_unique;".to_string()
                + &credential(1, "password", "{}")
                + &credential(1, "password", "{}"),
            "1 account(s) in auth.credentials have two passwords",
        ),
        (
            "CREATE DOMAIN public.acme_address AS TEXT;
             ALTER TABLE auth.users ALTER COLUMN email TYPE public.acme_address;"
                .to_string(),
            "auth.users.email must be TEXT",
        ),
        (
            "CREATE TABLE auth.session (id UUID PRIMARY KEY);".to_string(),
            "auth.sessions and auth.session both exist",
        ),
    ];
    let plural = cases.map(|(rows, message)| (PLURAL_SHAPE, rows, message));
    let named = user.replace("(id, email)", "(id, display_name, email)");
    let named = named.replace("', 'robin", "', 'Robin', 'robin");
    let named = named.replace("', 'sam", "', 'Sam', 'sam");
    let singular = |sql: String| sql.replace("auth.credentials", "auth.credential");
    let from_singular = [
        (
            singular(
                credential(1, "oauth_google", google) + &credential(2, "oauth_google", google),
            ),
            "1 Google account(s) in auth.credential are linked to more than one account",
        ),
        (
            "ALTER TABLE auth.users DROP CONSTRAINT users_status_check;
             UPDATE auth.users SET status = 'pending' WHERE email LIKE 'sam@%';"
                .to_string(),
            "1 row(s) in auth.users have a status that Underlay does not know",
        ),
    ]
    .map(|(rows, message)| (&[SINGULAR_SHAPE][..], rows, message));

    for (shape, rows, message) in plural.into_iter().chain(from_singular) {
        let user = if shape.len() == 1 { &named } else { user };
        let db = database(shape).await;
        let pool = db.pool();
        run(pool, &format!("{user}{rows}")).await.unwrap();
        let before = snapshot(pool).await;

        let error = migrate(pool).await.expect_err(message).to_string();
        assert!(error.contains(message), "{error}");
        assert!(!error.contains("acme.example"), "{error}");
        assert_eq!(before, snapshot(pool).await, "{message}");
        db.cleanup().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn stored_rules_hold() {
    let db = migrated().await;
    let pool = db.pool();
    let robin = add_user(pool, "robin@acme.example").await;
    let sam = add_user(pool, "sam@acme.example").await;
    let code = |user: Option<Uuid>, purpose: &str, version: Option<i32>| {
        let user = user.map_or("NULL".to_string(), |id| format!("'{id}'"));
        let version = version.map_or("NULL".to_string(), |v| v.to_string());
        format!(
            "INSERT INTO auth.email_code (user_id, email, purpose, code_hash, security_version, \
             expires_at) VALUES ({user}, 'robin@acme.example', '{purpose}', 'h', {version}, now())"
        )
    };
    let google = |user: Uuid| {
        format!(
            "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata) VALUES \
             (gen_random_uuid(), '{user}', 'oauth_google', 'x', '{{\"google_user_id\": \"g\"}}')"
        )
    };
    for (sql, allowed) in [
        // Nobody can close someone else's code by asking for another.
        (code(None, "entry", None), true),
        (code(None, "entry", None), true),
        (code(None, "contact_confirm", None), true),
        (code(None, "contact_confirm", None), true),
        (code(Some(robin), "password_reset", Some(0)), true),
        (code(Some(robin), "password_reset", Some(0)), true),
        (code(Some(robin), "login", Some(0)), true),
        (code(Some(robin), "login", Some(0)), false),
        // An account and its version come together.
        (code(Some(robin), "email_verify", None), false),
        (code(None, "entry", Some(0)), false),
        (code(None, "contact_confirm", Some(0)), false),
        // One Google account belongs to one account.
        (google(robin), true),
        (google(sam), false),
    ] {
        assert_eq!(run(pool, &sql).await.is_ok(), allowed, "{sql}");
    }
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_sessions_two_columns_cannot_disagree() {
    let db = database(&[STORED_SHAPES]).await;
    let pool = db.pool();
    let user = add_user(pool, "robin@acme.example").await;
    let insert = |active: bool, status: &str, reason: &str| {
        let id = Uuid::new_v7();
        let sql = format!(
            "INSERT INTO auth.session (id, user_id, roles, is_active, status, revocation_reason, \
             access_token_fingerprint, refresh_token_fingerprint, refresh_token_id, \
             refresh_token_version, access_token_expires_at, refresh_token_expires_at) \
             VALUES ('{id}', '{user}', '[]', {active}, '{status}', {reason}, 'a', 'r', '{id}', 1, \
             now(), now())"
        );
        (id, sql)
    };
    // What an older build may have left, and what it becomes.
    let mut rows = Vec::new();
    for (active, status, reason, becomes) in [
        (true, "active", "NULL", "true active - false"),
        (false, "revoked", "'logout'", "false revoked logout false"),
        (
            false,
            "active",
            "NULL",
            "false revoked session_state_mismatch true",
        ),
        (true, "revoked", "'logout'", "false revoked logout true"),
        (
            true,
            "expired",
            "NULL",
            "false expired session_state_mismatch true",
        ),
    ] {
        let (id, sql) = insert(active, status, reason);
        exec(pool, sql).await;
        rows.push((id, becomes));
    }
    // A rule that was never checked against the rows is not enough.
    exec(
        pool,
        "ALTER TABLE auth.session ADD CONSTRAINT session_is_active_matches_status \
         CHECK (is_active = (status = 'active')) NOT VALID"
            .into(),
    )
    .await;
    run(pool, ACTIVE_MATCHES).await.expect("migration");
    for (id, becomes) in rows {
        let row: String = sqlx::query_scalar(
            "SELECT concat_ws(' ', is_active::text, status, COALESCE(revocation_reason, '-'), \
             (revoked_at IS NOT NULL)::text) FROM auth.session WHERE id = $1",
        )
        .bind(id.into_inner())
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(row, becomes);
    }
    let after = snapshot(pool).await;
    run(pool, ACTIVE_MATCHES).await.expect("second run");
    assert_eq!(snapshot(pool).await, after);

    for (active, status, allowed) in [
        (true, "active", true),
        (false, "revoked", true),
        (false, "expired", true),
        (false, "active", false),
        (true, "revoked", false),
        (true, "expired", false),
    ] {
        let inserted = run(pool, &insert(active, status, "NULL").1).await;
        let update = format!("UPDATE auth.session SET is_active = {active}, status = '{status}'");
        for result in [inserted, run(pool, &update).await] {
            let broken = result.err().map(|error| {
                let error = error.into_database_error().unwrap();
                error.constraint().unwrap().to_string()
            });
            let rule = (!allowed).then(|| "session_is_active_matches_status".to_string());
            assert_eq!(broken, rule, "{active} {status}");
        }
    }
    db.cleanup().await.unwrap();

    // Before 0004 the table has its old name.
    let db = database(PLURAL_SHAPE).await;
    let error = run(db.pool(), ACTIVE_MATCHES).await.unwrap_err();
    assert!(error.to_string().contains("apply migration 0004 first"));
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_schema_check_names_what_is_wrong() {
    let db = migrated().await;
    for (change, expected) in [
        (
            "ALTER TABLE auth.session DROP COLUMN auth_methods",
            "auth.session.auth_methods: column is missing",
        ),
        (
            "DROP TABLE auth.email_code",
            "auth.email_code: table is missing",
        ),
        (
            "CREATE TABLE auth.sessions (id UUID)",
            "auth.sessions: old table name; migration 0004 renames it to auth.session",
        ),
        (
            "ALTER TABLE auth.users ALTER COLUMN security_version TYPE bigint",
            "auth.users.security_version: type is bigint, not integer",
        ),
        (
            "ALTER TABLE auth.users ALTER COLUMN security_version DROP NOT NULL",
            "auth.users.security_version: must be NOT NULL",
        ),
        (
            "ALTER TABLE auth.login_attempt ALTER COLUMN user_id SET NOT NULL",
            "auth.login_attempt.user_id: must allow NULL",
        ),
        (
            "ALTER TABLE auth.users ALTER COLUMN email_verified_at SET DEFAULT now()",
            "auth.users.email_verified_at: default is now(); it should have none",
        ),
        (
            "ALTER TABLE auth.email_code ALTER COLUMN max_attempts SET DEFAULT 50",
            "auth.email_code.max_attempts: default is 50, not 5",
        ),
        (
            "ALTER TABLE auth.email_code ALTER COLUMN id DROP DEFAULT",
            "auth.email_code.id: has no default; it should be gen_random_uuid()",
        ),
        (
            "ALTER TABLE auth.users ADD COLUMN nickname TEXT NOT NULL",
            "auth.users.nickname: extra column must allow NULL or have a default",
        ),
        (
            "DROP INDEX auth.credential_google_id_unique",
            "auth.credential.metadata: unique index is missing: btree (((metadata ->> \
             'google_user_id'::text))) WHERE (type = 'oauth_google'::text)",
        ),
        (
            "DROP INDEX auth.session_refresh_token_expires_at_idx",
            "auth.session.refresh_token_expires_at: index is missing: btree \
             (refresh_token_expires_at)",
        ),
        (
            "ALTER TABLE auth.users ADD CONSTRAINT acme UNIQUE (email)",
            "auth.users.email: acme is another uniqueness rule on the address",
        ),
        (
            "ALTER TABLE auth.verification_session ADD CHECK (method IN ('totp', 'passkey'))",
            "auth.verification_session.method: values are checked in Rust; drop CHECK ((method = \
             ANY (ARRAY['totp'::text, 'passkey'::text])))",
        ),
        (
            "ALTER TABLE auth.session DROP CONSTRAINT session_status_check",
            "auth.session.status: needs a CHECK that lists active, revoked, expired",
        ),
        (
            "ALTER TABLE auth.credential ADD CONSTRAINT short CHECK (type IN ('password', 'totp', \
             'passkey'))",
            "auth.credential.type: a CHECK does not allow oauth_google",
        ),
        (
            "ALTER TABLE auth.credential DROP CONSTRAINT credential_passkey_id_check",
            "auth.credential.metadata: needs CHECK (((type <> 'passkey'::text) OR \
             (COALESCE((metadata ->> 'credential_id'::text), ''::text) <> ''::text)))",
        ),
        (
            "ALTER TABLE auth.state DROP CONSTRAINT state_user_id_fkey",
            "auth.state.user_id: needs a foreign key to auth.users with ON DELETE CASCADE",
        ),
        (
            "ALTER TABLE auth.session DROP CONSTRAINT session_is_active_matches_status",
            "auth.session.is_active: needs CHECK ((is_active = (status = 'active'::text)))",
        ),
        (
            "ALTER TABLE auth.users DROP COLUMN last_active_at",
            "auth.users.last_active_at: column is missing",
        ),
        (
            "ALTER TABLE auth.state ADD FOREIGN KEY (session_id) REFERENCES auth.session (id)",
            "auth.state.session_id: must have no foreign key",
        ),
        (
            "CREATE UNIQUE INDEX acme ON auth.verification_session (user_id, purpose)",
            "auth.verification_session.user_id: acme is an extra uniqueness rule; drop it",
        ),
        (
            "ALTER TABLE auth.rate_limit_counters DROP CONSTRAINT rate_limit_counters_pkey",
            "auth.rate_limit_counters.key: must be the primary key",
        ),
    ] {
        let mut tx = db.pool().begin().await.unwrap();
        sqlx::raw_sql(change).execute(&mut *tx).await.unwrap();
        let Err(SchemaCheckError::Wrong(problems)) = check_schema(&mut tx).await else {
            panic!("{change} was not noticed");
        };
        let problems: Vec<String> = problems.iter().map(ToString::to_string).collect();
        assert_eq!(problems, [expected], "{change}");
        tx.rollback().await.unwrap();
    }

    // What a product may add.
    run(
        db.pool(),
        "ALTER TABLE auth.users ADD COLUMN nickname TEXT, ADD COLUMN tier TEXT NOT NULL DEFAULT 'a',
             ADD COLUMN n BIGINT GENERATED ALWAYS AS IDENTITY, ADD CHECK (char_length(email) < 256);
         CREATE INDEX acme ON auth.users (email, created_at);
         CREATE TABLE auth.acme_invitation (id UUID PRIMARY KEY, note TEXT NOT NULL);",
    )
    .await
    .unwrap();
    assert_schema(db.pool()).await;
    db.cleanup().await.unwrap();
}

/// Two sessions, and one open challenge, code and proof of every kind.
async fn add_open_work(pool: &PgPool, user: Uuid, email: &str, methods: Value) -> [Uuid; 2] {
    let sessions = [Uuid::new_v7(), Uuid::new_v7()];
    for id in sessions {
        exec(
            pool,
            format!(
                "INSERT INTO auth.session (id, user_id, roles, is_active, \
                 access_token_fingerprint, refresh_token_fingerprint, refresh_token_id, \
                 refresh_token_version, access_token_expires_at, refresh_token_expires_at, \
                 auth_methods) VALUES ('{id}', '{user}', '[]', TRUE, 'a', 'r', '{id}', 1, now(), \
                 now() + interval '1 day', '{methods}')"
            ),
        )
        .await;
    }
    exec(
        pool,
        format!(
            "INSERT INTO auth.state (id, user_id, state_type, state, expires_at) \
             VALUES (gen_random_uuid(), '{user}', 'login', '{{}}', now() + interval '5 minutes')"
        ),
    )
    .await;
    exec(
        pool,
        format!(
            "INSERT INTO auth.email_code (user_id, email, purpose, code_hash, security_version, \
             expires_at) VALUES \
             ('{user}', '{email}', 'login', 'h', 0, now()), \
             ('{user}', 'new-{email}', 'email_new_address', 'h', 0, now()), \
             (NULL, '{email}', 'entry', 'h', NULL, now()), \
             (NULL, '{email}', 'google_confirm', 'h', NULL, now()), \
             (NULL, '{email}', 'contact_confirm', 'h', NULL, now())"
        ),
    )
    .await;
    exec(
        pool,
        format!(
            "INSERT INTO auth.verification_session (user_id, purpose, method, expires_at) \
             VALUES ('{user}', 'password_reset', 'email_totp', now())"
        ),
    )
    .await;
    sessions
}

async fn open_work(pool: &PgPool, user: Uuid, email: &str) -> [i64; 4] {
    [
        count(pool, &format!("auth.state WHERE user_id = '{user}'")).await,
        count(
            pool,
            &format!(
                "auth.email_code WHERE used_at IS NULL \
                 AND (user_id = '{user}' OR (user_id IS NULL AND email = '{email}'))"
            ),
        )
        .await,
        count(
            pool,
            &format!("auth.verification_session WHERE used_at IS NULL AND user_id = '{user}'"),
        )
        .await,
        count(
            pool,
            &format!("auth.session WHERE is_active AND status = 'active' AND user_id = '{user}'"),
        )
        .await,
    ]
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_security_change_puts_earlier_proofs_out_of_date() {
    let db = migrated().await;
    let pool = db.pool();
    // Stored with capitals, as an older build may have.
    let robin = add_user(pool, "Robin@acme.example").await;
    let sam = add_user(pool, "sam@acme.example").await;
    let none = json!([]);
    let [first, second] = add_open_work(pool, robin, "robin@acme.example", none.clone()).await;
    let [sams, _] = add_open_work(pool, sam, "sam@acme.example", none).await;

    // Rolled back with the change it belongs to.
    let mut tx = pool.begin().await.unwrap();
    security_changed(&mut tx, robin, SessionEffect::EndAll { reason: "x" })
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        open_work(pool, robin, "robin@acme.example").await,
        [1, 5, 1, 2]
    );

    let mut conn = pool.acquire().await.unwrap();
    let change = security_changed(&mut conn, robin, SessionEffect::Keep)
        .await
        .unwrap();
    assert_eq!(change.security_version, 1);
    assert!(change.sessions_ended.is_empty());
    assert_eq!(
        open_work(pool, robin, "robin@acme.example").await,
        [0, 0, 0, 2]
    );

    // Another account's session is not touched, even when it is named.
    let change = security_changed(
        &mut conn,
        robin,
        SessionEffect::End {
            sessions: &[first, sams],
            reason: "signed_out",
        },
    )
    .await
    .unwrap();
    assert_eq!(change.security_version, 2);
    assert_eq!(change.sessions_ended, [first]);

    // The one that is left.
    let change = security_changed(
        &mut conn,
        robin,
        SessionEffect::EndAll {
            reason: "password_changed",
        },
    )
    .await
    .unwrap();
    assert_eq!(change.sessions_ended, [second]);
    let (status, reason): (String, String) =
        sqlx::query_as("SELECT status, revocation_reason FROM auth.session WHERE id = $1")
            .bind(second.into_inner())
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), reason.as_str()),
        ("revoked", "password_changed")
    );

    assert_eq!(open_work(pool, sam, "sam@acme.example").await, [1, 5, 1, 2]);
    assert_eq!(
        security_changed(&mut conn, Uuid::new_v7(), SessionEffect::Keep).await,
        Err(AuthError::UserNotFound)
    );
    drop(conn);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn removing_a_second_factor_makes_the_other_sessions_basic() {
    let db = migrated().await;
    let pool = db.pool();
    let mut conn = pool.acquire().await.unwrap();
    let proof = |method: &str| json!({"method": method, "at": "2026-12-23T09:00:00Z"});
    for (n, (before, after)) in [
        (vec!["password", "totp"], vec!["password"]),
        (vec!["password", "email_totp"], vec!["password"]),
        (vec!["email_totp", "recovery_code"], vec!["email_totp"]),
        (vec!["oauth_google", "passkey"], vec!["oauth_google"]),
        (vec!["passkey"], vec![]),
        // A method a later build added is not trusted.
        (vec!["password", "future"], vec!["password"]),
    ]
    .into_iter()
    .enumerate()
    {
        let email = format!("robin{n}@acme.example");
        let robin = add_user(pool, &email).await;
        let stored = |methods: &[&str]| Value::Array(methods.iter().map(|m| proof(m)).collect());
        let [current, other] = add_open_work(pool, robin, &email, stored(&before)).await;
        security_changed(
            &mut conn,
            robin,
            SessionEffect::Lower {
                except: Some(current),
            },
        )
        .await
        .unwrap();
        for (session, expected) in [(current, &before), (other, &after)] {
            let methods: Value =
                sqlx::query_scalar("SELECT auth_methods FROM auth.session WHERE id = $1")
                    .bind(session.into_inner())
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(methods, stored(expected), "{before:?}");
        }
        assert_eq!(open_work(pool, robin, &email).await[3], 2);
    }
    drop(conn);
    db.cleanup().await.unwrap();
}
