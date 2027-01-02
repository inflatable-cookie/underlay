//! Closing an account, clearing each sort of record, and removing the empty row.

use sqlx::{AssertSqlSafe, PgPool};
use underlay_core::Uuid;
use underlay_testing::TestDatabase;

use super::postgres_tests::{add_user, count, migrated};
use super::{close_account, forget_account, remove_shell, AccountRecords};
use crate::{AuthError, AuthResult};

const ALL: [AccountRecords; 4] = [
    AccountRecords::Records,
    AccountRecords::Methods,
    AccountRecords::Challenges,
    AccountRecords::Account,
];

/// Every table a closed account can leave rows in, by the class that clears it.
const TABLES: [(&str, &str); 8] = [
    ("auth.session", "user_id"),
    ("auth.login_attempt", "user_id"),
    ("auth.security_alert_event", "scope_key"),
    ("auth.credential", "user_id"),
    ("auth.removed_credential", "user_id"),
    ("auth.state", "user_id"),
    ("auth.email_code", "user_id"),
    ("auth.verification_session", "user_id"),
];

async fn exec(pool: &PgPool, sql: String) {
    let done = sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await;
    done.unwrap();
}

/// One row in every table, and one that names only the address or an IP.
async fn fill(pool: &PgPool, id: Uuid) {
    let sql = "
        UPDATE auth.users SET email_verified_at = now(), provider_verified_email = email,
            suspension_reason = 'words', failed_login_count = 2, lockout_until = now(),
            factor_setup_until = now(), last_active_at = now() WHERE id = ID;
        INSERT INTO auth.session (id, user_id, roles, is_active, access_token_fingerprint,
            refresh_token_fingerprint, refresh_token_id, refresh_token_version,
            access_token_expires_at, refresh_token_expires_at)
        VALUES (ID, ID, '[]', TRUE, 'a' || ID, 'r' || ID, ID, 1, now() + interval '1 hour',
            now() + interval '1 hour');
        INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata)
        VALUES (gen_random_uuid(), ID, 'password', 'x', '{}'), (ID, ID, 'totp', 'x', '{}');
        INSERT INTO auth.totp_credential (credential_id, backup_code_hashes) VALUES (ID, '[]');
        INSERT INTO auth.state (id, user_id, state_type, state, expires_at)
        VALUES (ID, ID, 'login', '{}', now());
        INSERT INTO auth.email_code (user_id, email, purpose, code_hash, security_version,
            expires_at) VALUES (ID, 'x@acme.example', 'entry', 'h', 0, now() + interval '1 hour');
        INSERT INTO auth.email_code (email, purpose, code_hash, expires_at)
        VALUES ('x@acme.example', 'reset', 'h', now() + interval '1 hour');
        INSERT INTO auth.verification_session (user_id, purpose, method, expires_at)
        VALUES (ID, 'p', 'password', now() + interval '1 hour');
        INSERT INTO auth.login_attempt (user_id, success) VALUES (ID, TRUE), (NULL, FALSE);
        INSERT INTO auth.security_alert_event (alert_type, scope_key, window_started_at,
            window_ended_at, failed_attempts, distinct_user_count, lockout_count)
        VALUES ('x', ID, now(), now(), 1, 1, 1), ('x', '192.0.2.1', now(), now(), 1, 1, 1);";
    exec(pool, sql.replace("ID", &format!("'{id}'"))).await;
}

async fn close(pool: &PgPool, account: Uuid) -> bool {
    let mut tx = pool.begin().await.unwrap();
    let closed = close_account(&mut tx, account).await.unwrap();
    tx.commit().await.unwrap();
    closed
}

async fn forget(pool: &PgPool, account: Uuid, what: AccountRecords) -> AuthResult<u64> {
    let mut tx = pool.begin().await.unwrap();
    let changed = forget_account(&mut tx, account, what).await?;
    tx.commit().await.unwrap();
    Ok(changed.values().sum())
}

async fn remove(pool: &PgPool, account: Uuid) -> AuthResult<bool> {
    let mut tx = pool.begin().await.unwrap();
    let removed = remove_shell(&mut tx, account).await?;
    tx.commit().await.unwrap();
    Ok(removed)
}

async fn rows(pool: &PgPool, account: Uuid) -> Vec<i64> {
    let mut rows = Vec::new();
    for (table, column) in TABLES {
        rows.push(count(pool, &format!("{table} WHERE {column}::text = '{account}'")).await);
    }
    rows
}

async fn two_people() -> (TestDatabase, Uuid, Uuid) {
    let db = migrated().await;
    let robin = add_user(db.pool(), "robin@acme.example").await;
    let sam = add_user(db.pool(), "sam@acme.example").await;
    fill(db.pool(), robin).await;
    fill(db.pool(), sam).await;
    (db, robin, sam)
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn closing_ends_everything_and_loses_nothing() {
    let (db, robin, sam) = two_people().await;
    let pool = db.pool();
    let before = rows(pool, sam).await;
    for what in ALL {
        let open = forget(pool, robin, what).await;
        assert!(matches!(open, Err(AuthError::BadRequest(_))), "{what:?}");
    }
    assert!(matches!(
        remove(pool, robin).await,
        Err(AuthError::BadRequest(_))
    ));
    assert!(close(pool, robin).await);
    // Twice changes nothing more that matters.
    assert!(close(pool, robin).await);
    assert!(!close(pool, Uuid::new_v7()).await, "never there");

    let closed = format!("auth.users WHERE id = '{robin}' AND status = 'deleted'");
    assert_eq!(count(pool, &closed).await, 1);
    // Both methods moved, and an unfinished sign-in is gone.
    assert_eq!(rows(pool, robin).await, [1, 1, 1, 0, 2, 0, 1, 1]);
    let live = "auth.session WHERE is_active OR status = 'active'";
    assert_eq!(count(pool, live).await, 1, "Sam's");
    let open = format!("auth.email_code WHERE user_id = '{robin}' AND used_at IS NULL");
    assert_eq!(count(pool, &open).await, 0);
    assert_eq!(rows(pool, sam).await, before);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn each_sort_is_cleared_alone_and_in_any_order() {
    let (db, robin, sam) = two_people().await;
    let pool = db.pool();
    let before = rows(pool, sam).await;
    close(pool, robin).await;
    assert_eq!(
        forget(pool, robin, AccountRecords::Account).await.unwrap(),
        1
    );
    let freed = "auth.users WHERE email = 'robin@acme.example'";
    assert_eq!(count(pool, freed).await, 0);
    assert_eq!(rows(pool, robin).await, [1, 1, 1, 0, 2, 0, 1, 1]);
    forget(pool, robin, AccountRecords::Methods).await.unwrap();
    assert_eq!(rows(pool, robin).await, [1, 1, 1, 0, 0, 0, 1, 1]);
    forget(pool, robin, AccountRecords::Challenges)
        .await
        .unwrap();
    assert_eq!(rows(pool, robin).await, [1, 1, 1, 0, 0, 0, 0, 0]);
    forget(pool, robin, AccountRecords::Records).await.unwrap();
    assert_eq!(rows(pool, robin).await, [0; 8]);
    for what in ALL {
        assert_eq!(forget(pool, robin, what).await.unwrap(), 0, "{what:?}");
    }
    let shell: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(u) FROM auth.users u WHERE id = $1")
            .bind(robin.into_inner())
            .fetch_one(pool)
            .await
            .unwrap();
    let left: Vec<_> = { shell.as_object().unwrap().iter() }
        .filter(|(_, value)| !value.is_null() && **value != 0)
        .map(|(name, _)| name.as_str())
        .collect();
    let stays = ["created_at", "email", "id", "security_version", "status"];
    assert_eq!(left[..5], stays);
    assert_eq!(left[5..], ["updated_at"]);

    // What names only an address or an IP is not known to be theirs.
    assert_eq!(
        count(pool, "auth.email_code WHERE user_id IS NULL").await,
        2
    );
    assert_eq!(
        count(pool, "auth.login_attempt WHERE user_id IS NULL").await,
        2
    );
    assert_eq!(rows(pool, sam).await, before);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_shell_stays_while_any_table_points_at_it() {
    let (db, robin, sam) = two_people().await;
    let pool = db.pool();
    // One key cascades, one is quoted, and one has two columns.
    exec(
        pool,
        "CREATE SCHEMA \"Odd\";
         ALTER TABLE auth.users ADD UNIQUE (security_version, id);
         CREATE TABLE \"Odd\".\"Order\" (\"The Buyer\" UUID REFERENCES auth.users ON DELETE CASCADE);
         CREATE TABLE \"Odd\".pair (version INT, buyer UUID,
             FOREIGN KEY (version, buyer) REFERENCES auth.users (security_version, id));"
            .into(),
    )
    .await;
    close(pool, robin).await;
    assert!(matches!(
        remove(pool, robin).await,
        Err(AuthError::BadRequest(_))
    ));
    for what in ALL {
        forget(pool, robin, what).await.unwrap();
    }
    for (table, row) in [
        ("\"Odd\".\"Order\"", format!("('{robin}')")),
        (
            "\"Odd\".pair",
            format!("((SELECT security_version FROM auth.users WHERE id = '{robin}'), '{robin}')"),
        ),
    ] {
        exec(pool, format!("INSERT INTO {table} VALUES {row}")).await;
        assert!(!remove(pool, robin).await.unwrap(), "{table}");
        assert_eq!(count(pool, table).await, 1);
        exec(pool, format!("DELETE FROM {table}")).await;
    }
    assert!(remove(pool, robin).await.unwrap());
    assert!(remove(pool, robin).await.unwrap(), "already gone");
    assert_eq!(count(pool, "auth.users").await, 1, "{sam} is still here");
    db.cleanup().await.unwrap();
}
