//! Integration tests for the security-alert store against a real Postgres.
//!
//! `#[ignore]`d by default (needs a database). Run with:
//!
//! ```bash
//! UNDERLAY_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres \
//!   effigy rust:test:db -- -p underlay-db -- security_alerts::integration
//! ```

use chrono::{Duration, Utc};
use serde_json::json;
use uuid::Uuid;

use underlay_testing::TestDb;

use super::store::{
    has_recent_alert_in_table, has_recent_scoped_alert_in_table,
    insert_alert_event_if_not_in_cooldown, insert_alert_event_into_table,
    insert_scoped_alert_event_if_not_in_cooldown, insert_scoped_alert_event_into_table,
    load_account_signal_counts_from_table, load_global_signal_counts_from_table,
    load_ip_signal_counts_from_table,
};
use super::tables::{LoginAttemptsTable, SecurityAlertEventsTable};
use super::types::{
    LoginAttemptSignalCounts, ScopedSecurityAlertEventInput, SecurityAlertEventInput,
    SecurityAlertType,
};
use super::{
    insert_alert_event_if_not_in_cooldown_in_tx, insert_alert_event_into_table_in_tx,
    insert_scoped_alert_event_if_not_in_cooldown_in_tx, insert_scoped_alert_event_into_table_in_tx,
};

struct Fixture {
    db: TestDb,
    login_attempts: LoginAttemptsTable,
    alert_events: SecurityAlertEventsTable,
}

/// Create the login-attempts and alert-events tables in this test's isolated
/// schema, matching the crate's example migrations (`0001`/`0002`).
async fn setup() -> Fixture {
    let db = TestDb::new().await;
    let schema = db.schema_name().to_string();

    sqlx::query(sqlx::AssertSqlSafe(format!(
        r#"
        CREATE TABLE {schema}.login_attempts (
            id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
            user_id UUID NULL,
            ip_address INET NOT NULL,
            success BOOLEAN NOT NULL,
            failure_reason TEXT NULL,
            attempted_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )
        "#
    )))
    .execute(db.pool())
    .await
    .expect("create login_attempts");

    sqlx::query(sqlx::AssertSqlSafe(format!(
        r#"
        CREATE TABLE {schema}.security_alert_events (
            id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            alert_type TEXT NOT NULL,
            scope_key TEXT NOT NULL DEFAULT '',
            ip_address INET NULL,
            window_started_at TIMESTAMPTZ NOT NULL,
            window_ended_at TIMESTAMPTZ NOT NULL,
            failed_attempts BIGINT NOT NULL DEFAULT 0,
            distinct_user_count BIGINT NOT NULL DEFAULT 0,
            lockout_count BIGINT NOT NULL DEFAULT 0,
            details JSONB NOT NULL DEFAULT '{{}}'::jsonb
        )
        "#
    )))
    .execute(db.pool())
    .await
    .expect("create security_alert_events");

    let login_attempts =
        LoginAttemptsTable::parse(format!("{schema}.login_attempts")).expect("valid table");
    let alert_events = SecurityAlertEventsTable::parse(format!("{schema}.security_alert_events"))
        .expect("valid table");

    Fixture {
        db,
        login_attempts,
        alert_events,
    }
}

async fn record_attempt(
    fx: &Fixture,
    user_id: Option<Uuid>,
    ip: &str,
    success: bool,
    failure_reason: Option<&str>,
) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {}.login_attempts (user_id, ip_address, success, failure_reason) \
         VALUES ($1, $2::inet, $3, $4)",
        fx.db.schema_name()
    )))
    .bind(user_id)
    .bind(ip)
    .bind(success)
    .bind(failure_reason)
    .execute(fx.db.pool())
    .await
    .expect("insert login attempt");
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn ip_signal_counts_aggregate_failures_users_and_lockouts() {
    let fx = setup().await;
    let ip = "203.0.113.7";
    let user_a = Uuid::now_v7();
    let user_b = Uuid::now_v7();

    record_attempt(&fx, Some(user_a), ip, false, Some("bad_password")).await;
    record_attempt(&fx, Some(user_b), ip, false, Some("account_locked")).await;
    record_attempt(&fx, Some(user_a), ip, true, None).await; // success ignored
    record_attempt(&fx, Some(user_a), "198.51.100.1", false, None).await; // other IP ignored

    let counts = load_ip_signal_counts_from_table(
        fx.db.pool(),
        &fx.login_attempts,
        ip,
        Utc::now() - Duration::hours(1),
    )
    .await
    .expect("ip counts");

    assert_eq!(counts.failed_attempts, 2);
    assert_eq!(counts.distinct_users, 2);
    assert_eq!(counts.lockouts, 1);
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn account_and_global_counts_scope_correctly() {
    let fx = setup().await;
    let user = Uuid::now_v7();

    record_attempt(&fx, Some(user), "203.0.113.7", false, None).await;
    record_attempt(&fx, Some(user), "198.51.100.1", false, None).await;
    record_attempt(&fx, Some(Uuid::now_v7()), "192.0.2.5", false, None).await;

    let since = Utc::now() - Duration::hours(1);

    let account =
        load_account_signal_counts_from_table(fx.db.pool(), &fx.login_attempts, user, since)
            .await
            .expect("account counts");
    assert_eq!(account.failed_attempts, 2);
    assert_eq!(account.distinct_ips, 2);

    let global = load_global_signal_counts_from_table(fx.db.pool(), &fx.login_attempts, since)
        .await
        .expect("global counts");
    assert_eq!(global.failed_attempts, 3);
    assert_eq!(global.distinct_ips, 3);
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn ip_alert_insert_and_cooldown() {
    let fx = setup().await;
    let now = Utc::now();
    let ip = "203.0.113.7";

    assert!(!has_recent_alert_in_table(
        fx.db.pool(),
        &fx.alert_events,
        SecurityAlertType::LoginFailuresFromIp,
        ip,
        Duration::minutes(30),
        now,
    )
    .await
    .expect("cooldown check"));

    let id = insert_alert_event_into_table(
        fx.db.pool(),
        &fx.alert_events,
        &SecurityAlertEventInput {
            alert_type: SecurityAlertType::LoginFailuresFromIp,
            ip_address: ip.to_string(),
            window_started_at: now - Duration::minutes(5),
            window_ended_at: now,
            counts: LoginAttemptSignalCounts {
                failed_attempts: 8,
                distinct_users: 3,
                lockouts: 1,
            },
            details: json!({ "note": "burst" }),
        },
    )
    .await
    .expect("insert alert");
    assert_ne!(id, Uuid::nil());

    // Now within cooldown.
    assert!(has_recent_alert_in_table(
        fx.db.pool(),
        &fx.alert_events,
        SecurityAlertType::LoginFailuresFromIp,
        ip,
        Duration::minutes(30),
        now,
    )
    .await
    .expect("cooldown check"));

    // A different alert type on the same IP is not in cooldown.
    assert!(!has_recent_alert_in_table(
        fx.db.pool(),
        &fx.alert_events,
        SecurityAlertType::LockoutsFromIp,
        ip,
        Duration::minutes(30),
        now,
    )
    .await
    .expect("cooldown check"));
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn scoped_alert_insert_and_cooldown() {
    let fx = setup().await;
    let now = Utc::now();
    let scope = format!("account:{}", Uuid::now_v7());

    let id = insert_scoped_alert_event_into_table(
        fx.db.pool(),
        &fx.alert_events,
        &ScopedSecurityAlertEventInput {
            alert_type: SecurityAlertType::LoginFailuresForAccount,
            scope_key: scope.clone(),
            ip_address: None,
            window_started_at: now - Duration::minutes(5),
            window_ended_at: now,
            failed_attempts: 12,
            details: json!({}),
        },
    )
    .await
    .expect("insert scoped alert");
    assert_ne!(id, Uuid::nil());

    assert!(has_recent_scoped_alert_in_table(
        fx.db.pool(),
        &fx.alert_events,
        SecurityAlertType::LoginFailuresForAccount,
        &scope,
        Duration::minutes(30),
        now,
    )
    .await
    .expect("scoped cooldown"));

    // A different scope key is not in cooldown.
    assert!(!has_recent_scoped_alert_in_table(
        fx.db.pool(),
        &fx.alert_events,
        SecurityAlertType::LoginFailuresForAccount,
        "account:other",
        Duration::minutes(30),
        now,
    )
    .await
    .expect("scoped cooldown"));
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn alert_inserts_in_tx_share_commit_and_rollback_with_notifications() {
    let fx = setup().await;
    let pool = fx.db.pool();
    let table = &fx.alert_events;
    let table_sql = table.quoted();
    fx.db
        .load_fixture(&format!(
            "CREATE TABLE pending_notifications (alert_id uuid PRIMARY KEY REFERENCES {table_sql}(id))"
        ))
        .await
        .unwrap();

    let now = Utc::now();
    let cooldown = Duration::minutes(30);
    let ip_input = SecurityAlertEventInput {
        alert_type: SecurityAlertType::LoginFailuresFromIp,
        ip_address: "203.0.113.55".into(),
        window_started_at: now - Duration::minutes(5),
        window_ended_at: now,
        counts: LoginAttemptSignalCounts {
            failed_attempts: 10,
            distinct_users: 2,
            lockouts: 0,
        },
        details: json!({"source": "test"}),
    };
    let scoped_input = ScopedSecurityAlertEventInput {
        alert_type: SecurityAlertType::LoginFailuresForAccount,
        scope_key: "account:cooldown".into(),
        ip_address: None,
        window_started_at: ip_input.window_started_at,
        window_ended_at: now,
        failed_attempts: 12,
        details: json!({"source": "test"}),
    };

    for commit in [false, true] {
        let mut tx = pool.begin().await.unwrap();
        let ip_locked =
            insert_alert_event_if_not_in_cooldown_in_tx(&mut tx, table, &ip_input, cooldown, now)
                .await
                .unwrap()
                .expect("first IP alert is eligible");
        let scoped_locked = insert_scoped_alert_event_if_not_in_cooldown_in_tx(
            &mut tx,
            table,
            &scoped_input,
            cooldown,
            now,
        )
        .await
        .unwrap()
        .expect("first scoped alert is eligible");
        assert_eq!(
            insert_alert_event_if_not_in_cooldown_in_tx(&mut tx, table, &ip_input, cooldown, now)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            insert_scoped_alert_event_if_not_in_cooldown_in_tx(
                &mut tx,
                table,
                &scoped_input,
                cooldown,
                now
            )
            .await
            .unwrap(),
            None
        );
        let locks: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE pid = pg_backend_pid() AND locktype = 'advisory' AND granted"
        ).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(
            locks, 2,
            "both cooldown locks must stay held after the calls"
        );

        let ip = insert_alert_event_into_table_in_tx(&mut tx, table, &ip_input)
            .await
            .unwrap();
        let scoped = insert_scoped_alert_event_into_table_in_tx(&mut tx, table, &scoped_input)
            .await
            .unwrap();
        let ids = [ip_locked, scoped_locked, ip, scoped];
        sqlx::query("INSERT INTO pending_notifications SELECT unnest($1::uuid[])")
            .bind(ids)
            .execute(&mut *tx)
            .await
            .expect("caller can link notifications to every uncommitted alert");

        if commit {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        let stored: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table_sql} WHERE id = ANY($1)"
        )))
        .bind(ids)
        .fetch_one(pool)
        .await
        .unwrap();
        let notifications: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pending_notifications WHERE alert_id = ANY($1)",
        )
        .bind(ids)
        .fetch_one(pool)
        .await
        .unwrap();
        let expected = if commit { 4 } else { 0 };
        assert_eq!(stored, expected);
        assert_eq!(notifications, expected);
    }
    fx.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn atomic_cooldown_insert_deduplicates_concurrent_requests() {
    let fx = setup().await;
    let now = Utc::now();
    let input = SecurityAlertEventInput {
        alert_type: SecurityAlertType::LoginFailuresFromIp,
        ip_address: "203.0.113.99".to_string(),
        window_started_at: now - Duration::minutes(5),
        window_ended_at: now,
        counts: LoginAttemptSignalCounts {
            failed_attempts: 10,
            distinct_users: 2,
            lockouts: 0,
        },
        details: json!({}),
    };

    let (first, second) = tokio::join!(
        insert_alert_event_if_not_in_cooldown(
            fx.db.pool(),
            &fx.alert_events,
            &input,
            Duration::minutes(30),
            now,
        ),
        insert_alert_event_if_not_in_cooldown(
            fx.db.pool(),
            &fx.alert_events,
            &input,
            Duration::minutes(30),
            now,
        ),
    );

    let inserted = [first.expect("first"), second.expect("second")]
        .into_iter()
        .flatten()
        .count();
    assert_eq!(inserted, 1, "exactly one concurrent IP alert should insert");

    let scoped_input = ScopedSecurityAlertEventInput {
        alert_type: SecurityAlertType::LoginFailuresForAccount,
        scope_key: format!("account:{}", Uuid::now_v7()),
        ip_address: None,
        window_started_at: now - Duration::minutes(5),
        window_ended_at: now,
        failed_attempts: 15,
        details: json!({}),
    };

    let (s1, s2) = tokio::join!(
        insert_scoped_alert_event_if_not_in_cooldown(
            fx.db.pool(),
            &fx.alert_events,
            &scoped_input,
            Duration::minutes(30),
            now,
        ),
        insert_scoped_alert_event_if_not_in_cooldown(
            fx.db.pool(),
            &fx.alert_events,
            &scoped_input,
            Duration::minutes(30),
            now,
        ),
    );

    let scoped_inserted = [s1.expect("first scoped"), s2.expect("second scoped")]
        .into_iter()
        .flatten()
        .count();
    assert_eq!(
        scoped_inserted, 1,
        "exactly one concurrent scoped alert should insert"
    );
}

fn ip_input(now: chrono::DateTime<Utc>, ip: &str) -> SecurityAlertEventInput {
    SecurityAlertEventInput {
        alert_type: SecurityAlertType::LoginFailuresFromIp,
        ip_address: ip.to_string(),
        window_started_at: now - Duration::minutes(5),
        window_ended_at: now,
        counts: LoginAttemptSignalCounts {
            failed_attempts: 10,
            distinct_users: 2,
            lockouts: 0,
        },
        details: json!({}),
    }
}

fn scoped_input(now: chrono::DateTime<Utc>, scope_key: &str) -> ScopedSecurityAlertEventInput {
    ScopedSecurityAlertEventInput {
        alert_type: SecurityAlertType::LoginFailuresForAccount,
        scope_key: scope_key.to_string(),
        ip_address: None,
        window_started_at: now - Duration::minutes(5),
        window_ended_at: now,
        failed_attempts: 15,
        details: json!({}),
    }
}

/// The fixture's schema is first on the search path, so these name one table.
fn spellings(fx: &Fixture) -> (SecurityAlertEventsTable, SecurityAlertEventsTable) {
    (
        fx.alert_events.clone(),
        SecurityAlertEventsTable::parse("security_alert_events").expect("unqualified table"),
    )
}

async fn assert_blocks_until_commit<T: std::fmt::Debug + Send + 'static>(
    contender: tokio::task::JoinHandle<T>,
    holder: sqlx::Transaction<'static, sqlx::Postgres>,
) -> T {
    tokio::pin!(contender);
    let early = tokio::time::timeout(std::time::Duration::from_millis(400), &mut contender).await;
    assert!(
        early.is_err(),
        "a differently spelled name for the same table must wait on the same lock, got {early:?}"
    );
    holder.commit().await.expect("commit holder");
    contender.await.expect("contender task")
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn ip_cooldown_lock_is_shared_across_table_spellings() {
    let fx = setup().await;
    let (qualified, unqualified) = spellings(&fx);
    let now = Utc::now();
    let input = ip_input(now, "203.0.113.77");
    let cooldown = Duration::minutes(30);

    let mut holder = fx.db.pool().begin().await.unwrap();
    insert_alert_event_if_not_in_cooldown_in_tx(&mut holder, &qualified, &input, cooldown, now)
        .await
        .unwrap()
        .expect("holder inserts");

    let pool = fx.db.pool().clone();
    let contender_input = input.clone();
    let contender = tokio::spawn(async move {
        insert_alert_event_if_not_in_cooldown(&pool, &unqualified, &contender_input, cooldown, now)
            .await
            .unwrap()
    });
    let result = assert_blocks_until_commit(contender, holder).await;
    assert_eq!(result, None, "the waiter sees the committed alert");
    fx.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn scoped_cooldown_lock_is_shared_across_table_spellings() {
    let fx = setup().await;
    let (qualified, unqualified) = spellings(&fx);
    let now = Utc::now();
    let input = scoped_input(now, "account:spelling");
    let cooldown = Duration::minutes(30);

    let mut holder = fx.db.pool().begin().await.unwrap();
    insert_scoped_alert_event_if_not_in_cooldown_in_tx(
        &mut holder,
        &unqualified,
        &input,
        cooldown,
        now,
    )
    .await
    .unwrap()
    .expect("holder inserts");

    let pool = fx.db.pool().clone();
    let contender_input = input.clone();
    let contender = tokio::spawn(async move {
        insert_scoped_alert_event_if_not_in_cooldown(
            &pool,
            &qualified,
            &contender_input,
            cooldown,
            now,
        )
        .await
        .unwrap()
    });
    let result = assert_blocks_until_commit(contender, holder).await;
    assert_eq!(result, None, "the waiter sees the committed alert");
    fx.db.cleanup().await.unwrap();
}

/// Pool wrappers must not inherit a stricter database default: under Repeatable
/// Read the waiter's snapshot predates the holder's commit and it would insert
/// a duplicate.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn cooldown_wrappers_run_at_read_committed_under_a_stricter_default() {
    let fx = setup().await;
    let schema = fx.db.schema_name().to_string();
    let strict_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _meta| {
            let schema = schema.clone();
            Box::pin(async move {
                sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                    "SET default_transaction_isolation TO 'repeatable read'; \
                     SET search_path TO {schema}, public"
                )))
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        })
        .connect_with((*fx.db.pool().connect_options()).clone())
        .await
        .expect("strict-default pool");
    let now = Utc::now();
    let cooldown = Duration::minutes(30);
    let table = fx.alert_events.clone();

    let ip = ip_input(now, "203.0.113.88");
    let scoped = scoped_input(now, "account:isolation");

    let mut holder = strict_pool.begin().await.unwrap();
    insert_alert_event_if_not_in_cooldown_in_tx(&mut holder, &table, &ip, cooldown, now)
        .await
        .unwrap()
        .expect("holder inserts ip alert");
    insert_scoped_alert_event_if_not_in_cooldown_in_tx(&mut holder, &table, &scoped, cooldown, now)
        .await
        .unwrap()
        .expect("holder inserts scoped alert");

    let (ip_pool, ip_table, ip_in) = (strict_pool.clone(), table.clone(), ip.clone());
    let ip_waiter = tokio::spawn(async move {
        insert_alert_event_if_not_in_cooldown(&ip_pool, &ip_table, &ip_in, cooldown, now)
            .await
            .unwrap()
    });
    let (sc_pool, sc_table, sc_in) = (strict_pool.clone(), table.clone(), scoped.clone());
    let scoped_waiter = tokio::spawn(async move {
        insert_scoped_alert_event_if_not_in_cooldown(&sc_pool, &sc_table, &sc_in, cooldown, now)
            .await
            .unwrap()
    });
    // Let both waiters take their snapshot position and block on the locks.
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    holder.commit().await.unwrap();

    assert_eq!(ip_waiter.await.unwrap(), None, "no duplicate IP alert");
    assert_eq!(
        scoped_waiter.await.unwrap(),
        None,
        "no duplicate scoped alert"
    );
    let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM {}",
        table.quoted()
    )))
    .fetch_one(fx.db.pool())
    .await
    .unwrap();
    assert_eq!(rows, 2);
    strict_pool.close().await;
    fx.db.cleanup().await.unwrap();
}
