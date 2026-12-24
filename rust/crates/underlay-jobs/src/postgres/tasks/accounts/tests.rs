//! Postgres tests for the account clean-up jobs. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-jobs tasks::accounts::
//! ```

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, SqlSafeStr};
use underlay_core::{RawUuid, Uuid};
use underlay_db::{DeleteGuard, DeleteRefused};
use underlay_testing::{TestDatabase, TestDbServer};

use super::*;
use crate::{Job, JobHandler, JobHandlerError, JobStatus};

const STORED_SHAPES: &str =
    include_str!("../../../../../underlay-auth/migrations/0004_account_stored_shapes.sql");

async fn database() -> TestDatabase {
    TestDbServer::new()
        .await
        .expect("test database server")
        .create_database(&Migrator::with_migrations(vec![Migration::new(
            1,
            "account stored shapes".into(),
            MigrationType::Simple,
            STORED_SHAPES.into_sql_str(),
            false,
        )]))
        .await
        .expect("database")
}

async fn exec(pool: &PgPool, sql: impl Into<String>) {
    sqlx::raw_sql(AssertSqlSafe(sql.into()))
        .execute(pool)
        .await
        .unwrap();
}

async fn ids(pool: &PgPool, sql: &str) -> Vec<String> {
    sqlx::query_scalar(AssertSqlSafe(sql.to_string()))
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn handle(job: &dyn JobHandler) -> Result<(), JobHandlerError> {
    let now = Utc::now();
    job.handle(Job {
        id: Uuid::new_v7(),
        job_type: job.job_type().to_string(),
        status: JobStatus::Running,
        payload: json!({}),
        attempts: 1,
        max_attempts: 1,
        scheduled_for: None,
        priority: 0,
        claimed_at: Some(now),
        claimed_by: None,
        started_at: Some(now),
        finished_at: None,
        heartbeat_at: None,
        progress: None,
        last_error: None,
        created_at: now,
        updated_at: now,
    })
    .await
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn purge_jobs_delete_only_what_is_over() {
    let db = database().await;
    let pool = db.pool();
    exec(
        pool,
        "INSERT INTO auth.users (id, email) VALUES (gen_random_uuid(), 'robin@acme.example');
         INSERT INTO auth.session (id, user_id, roles, is_active, status, user_agent,
             access_token_fingerprint, refresh_token_fingerprint, refresh_token_id,
             refresh_token_version, access_token_expires_at, refresh_token_expires_at)
         SELECT gen_random_uuid(), u.id, '[]', v.live, v.status, v.label, 'a', 'r', u.id, 1, now(),
                now() + v.expires
         FROM auth.users u, (VALUES
             (TRUE, 'active', 'live', interval '1 day'),
             (FALSE, 'revoked', 'ended', interval '1 day'),
             (TRUE, 'active', 'over', interval '-1 minute')
         ) AS v (live, status, label, expires);
         INSERT INTO auth.state (id, state_type, state, expires_at) VALUES
             (gen_random_uuid(), 'live', '{}', now() + interval '1 minute'),
             (gen_random_uuid(), 'over', '{}', now() - interval '1 minute');
         INSERT INTO auth.verification_session (user_id, purpose, method, expires_at, used_at)
         SELECT u.id, v.label, 'totp', now() + v.expires, v.used
         FROM auth.users u, (VALUES
             ('live', interval '1 minute', NULL::timestamptz),
             ('over', interval '-1 minute', NULL),
             ('used', interval '1 minute', now())
         ) AS v (label, expires, used);
         INSERT INTO auth.email_code (email, purpose, target_id, code_hash, max_attempts,
             expires_at, used_at)
         SELECT 'robin@acme.example', 'entry', v.label, 'x', 5, now() + v.expires, v.used
         FROM (VALUES
             ('live', interval '1 minute', NULL::timestamptz),
             ('used', interval '1 minute', now()),
             ('just over', interval '-59 minutes', NULL),
             ('over', interval '-61 minutes', NULL),
             ('used and over', interval '-61 minutes', now())
         ) AS v (label, expires, used);
         INSERT INTO auth.rate_limit_counters (key, window_started_at, count) VALUES
             ('recent', now() - interval '23 hours', 1), ('old', now() - interval '25 hours', 1);
         INSERT INTO auth.login_attempt (failure_reason, attempted_at) VALUES
             ('recent', now() - interval '29 days'), ('locked', now() - interval '31 days');
         INSERT INTO auth.login_attempt (failure_reason, attempted_at)
         SELECT 'old', now() - interval '31 days' FROM generate_series(1, 2100);",
    )
    .await;

    // A row someone holds is left for the next run instead of waited for.
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM auth.login_attempt WHERE failure_reason = 'locked' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();

    handle(&PurgeSessionsJob::new(pool.clone())).await.unwrap();
    handle(&PurgeSignInStatesJob::new(pool.clone()))
        .await
        .unwrap();
    handle(&PurgeActionProofsJob::new(pool.clone()))
        .await
        .unwrap();
    handle(&PurgeEmailCodesJob::new(pool.clone()))
        .await
        .unwrap();
    let counters = PurgeRateLimitCountersJob::new(pool.clone());
    handle(&counters.clone().with_retention_days(2))
        .await
        .unwrap();
    let keys = "SELECT key FROM auth.rate_limit_counters ORDER BY 1";
    assert_eq!(ids(pool, keys).await, ["old", "recent"]);
    handle(&counters).await.unwrap();
    handle(&PurgeLoginAttemptsJob::new(pool.clone()))
        .await
        .unwrap();
    holder.rollback().await.unwrap();

    for (sql, left) in [
        (
            "SELECT user_agent FROM auth.session ORDER BY 1",
            vec!["ended", "live"],
        ),
        ("SELECT state_type FROM auth.state", vec!["live"]),
        (
            "SELECT purpose FROM auth.verification_session",
            vec!["live"],
        ),
        (
            "SELECT target_id FROM auth.email_code ORDER BY 1",
            vec!["just over", "live", "used"],
        ),
        (keys, vec!["recent"]),
        (
            "SELECT failure_reason FROM auth.login_attempt ORDER BY 1",
            vec!["locked", "recent"],
        ),
    ] {
        assert_eq!(ids(pool, sql).await, left, "{sql}");
    }
    db.cleanup().await.unwrap();
}

/// Answers this for `auth.records`.
#[derive(Debug)]
struct Says(fn() -> Result<(), DeleteRefused>);

#[async_trait]
impl DeleteGuard for Says {
    async fn may_delete(
        &self,
        _: &mut PgConnection,
        class: &str,
        person: Option<RawUuid>,
    ) -> Result<(), DeleteRefused> {
        assert_eq!((class, person), ("auth.records", None));
        (self.0)()
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn sessions_and_attempts_stay_while_a_hold_covers_them() {
    let db = database().await;
    let pool = db.pool();
    exec(
        pool,
        "INSERT INTO auth.users (id, email) VALUES (gen_random_uuid(), 'robin@acme.example');
         INSERT INTO auth.session (id, user_id, roles, is_active, access_token_fingerprint,
             refresh_token_fingerprint, refresh_token_id, refresh_token_version,
             access_token_expires_at, refresh_token_expires_at)
         SELECT id, id, '[]', FALSE, 'a', 'r', id, 1, now(), now() - interval '1 day'
         FROM auth.users;
         INSERT INTO auth.login_attempt (attempted_at) VALUES (now() - interval '31 days');",
    )
    .await;
    let run = async |guard: Option<fn() -> Result<(), DeleteRefused>>| {
        let mut sessions = PurgeSessionsJob::new(pool.clone());
        let mut attempts = PurgeLoginAttemptsJob::new(pool.clone());
        if let Some(says) = guard {
            sessions = sessions.with_delete_guard(Arc::new(Says(says)));
            attempts = attempts.with_delete_guard(Arc::new(Says(says)));
        }
        let results = [handle(&sessions).await, handle(&attempts).await];
        let left =
            "SELECT id::text FROM auth.session UNION ALL SELECT id::text FROM auth.login_attempt";
        (
            results.iter().all(Result::is_ok),
            ids(pool, left).await.len(),
        )
    };
    // A hold is no fault. Not knowing is.
    assert_eq!(run(Some(|| Err(DeleteRefused::Held))).await, (true, 2));
    assert_eq!(
        run(Some(|| Err(DeleteRefused::LogUnread))).await,
        (false, 2)
    );
    // Holds are in use, and nobody passed the guard.
    exec(
        pool,
        "CREATE SCHEMA privacy; CREATE TABLE privacy.restore_mark (seen_at TIMESTAMPTZ);
         INSERT INTO privacy.restore_mark VALUES (now());",
    )
    .await;
    assert_eq!(run(None).await, (false, 2));
    assert_eq!(run(Some(|| Ok(()))).await, (true, 0));
    db.cleanup().await.unwrap();
}

/// Refuses staff, as the product knows them.
struct NoStaff;

#[async_trait]
impl InactiveAccountPolicy for NoStaff {
    async fn may_suspend(
        &self,
        conn: &mut PgConnection,
        candidates: &[Uuid],
    ) -> Result<Vec<Uuid>, JobHandlerError> {
        let candidates: Vec<RawUuid> = candidates.iter().map(|id| id.into_inner()).collect();
        let allowed: Vec<RawUuid> = sqlx::query_scalar(
            "SELECT id FROM auth.users WHERE id = ANY ($1) AND email NOT LIKE 'staff%'",
        )
        .bind(candidates)
        .fetch_all(conn)
        .await
        .map_err(|e| JobHandlerError::new(e.to_string()))?;
        Ok(allowed.into_iter().map(Uuid::from).collect())
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn quiet_accounts_are_suspended_only_where_the_product_agrees() {
    let db = database().await;
    let pool = db.pool();
    // More staff than one page, all before the others by ID.
    exec(
        pool,
        "INSERT INTO auth.users (id, email, created_at)
         SELECT ('00000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid,
                'staff' || n || '@acme.example', now() - interval '5 years'
         FROM generate_series(1, 150) AS n;
         INSERT INTO auth.users (id, email, created_at)
         SELECT ('10000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid,
                name || '@acme.example', now() - age
         FROM (VALUES
             (1, 'quiet', interval '5 years'), (2, 'session', interval '5 years'),
             (3, 'passkey', interval '5 years'), (4, 'attempt', interval '5 years'),
             (5, 'new', interval '1 day'), (6, 'quiet2', interval '5 years'),
             (7, 'quiet3', interval '5 years')
         ) AS v (n, name, age);
         INSERT INTO auth.session (id, user_id, roles, is_active, last_used_at,
             access_token_fingerprint, refresh_token_fingerprint, refresh_token_id,
             refresh_token_version, access_token_expires_at, refresh_token_expires_at)
         SELECT u.id, u.id, '[]', TRUE,
                now() - CASE WHEN u.email LIKE 'quiet%' THEN interval '4 years' ELSE interval '1 day' END,
                'a', 'r', u.id, 1, now(), now() + interval '1 day'
         FROM auth.users u WHERE u.email IN ('quiet@acme.example', 'session@acme.example');
         INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata, last_used_at)
         SELECT u.id, u.id, 'passkey', 'x', '{\"credential_id\": \"c\"}', now() - interval '1 day'
         FROM auth.users u WHERE u.email = 'passkey@acme.example';
         INSERT INTO auth.login_attempt (user_id, success, attempted_at)
         SELECT u.id, u.email LIKE 'attempt%', now() - interval '1 day'
         FROM auth.users u WHERE u.email IN ('attempt@acme.example', 'quiet@acme.example');",
    )
    .await;

    let job = SuspendInactiveAccountsJob::new(pool.clone(), Arc::new(NoStaff)).with_batch_limit(2);
    handle(&job).await.unwrap();
    let suspended = "SELECT split_part(email, '@', 1) FROM auth.users \
                     WHERE status = 'suspended' AND security_version = 1 \
                       AND suspension_reason = 'inactive_account_auto_suspend' ORDER BY 1";
    assert_eq!(ids(pool, suspended).await, ["quiet", "quiet2"]);
    assert_eq!(
        ids(
            pool,
            "SELECT split_part(u.email, '@', 1) FROM auth.session s \
             JOIN auth.users u ON u.id = s.user_id WHERE s.is_active"
        )
        .await,
        ["session"]
    );

    // An account in the middle of a sign-in is skipped, not waited for.
    let mut sign_in = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM auth.users WHERE email = 'quiet3@acme.example' FOR NO KEY UPDATE")
        .execute(&mut *sign_in)
        .await
        .unwrap();
    handle(&job).await.unwrap();
    assert_eq!(ids(pool, suspended).await, ["quiet", "quiet2"]);
    sign_in.rollback().await.unwrap();

    handle(&job).await.unwrap();
    assert_eq!(ids(pool, suspended).await, ["quiet", "quiet2", "quiet3"]);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn sessions_that_are_over_are_marked_ended_and_kept() {
    let db = database().await;
    let pool = db.pool();
    exec(
        pool,
        "INSERT INTO auth.users (id, email) VALUES (gen_random_uuid(), 'robin@acme.example');
         INSERT INTO auth.session (id, user_id, roles, is_active, status, user_agent,
             access_token_fingerprint, refresh_token_fingerprint, refresh_token_id,
             refresh_token_version, access_token_expires_at, refresh_token_expires_at, created_at)
         SELECT gen_random_uuid(), u.id, '[]', TRUE, 'active', v.label, 'a', 'r', u.id, 1, now(),
                now() + interval '1 day', now() - v.age
         FROM auth.users u, (VALUES
             ('live', interval '1 day'), ('held', interval '31 days')
         ) AS v (label, age);
         INSERT INTO auth.session (id, user_id, roles, is_active, status, user_agent,
             access_token_fingerprint, refresh_token_fingerprint, refresh_token_id,
             refresh_token_version, access_token_expires_at, refresh_token_expires_at, created_at)
         SELECT gen_random_uuid(), u.id, '[]', TRUE, 'active', 'over', 'a', 'r', u.id, 1, now(),
                now() + interval '1 day', now() - interval '31 days'
         FROM auth.users u, generate_series(1, 2100);",
    )
    .await;
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM auth.session WHERE user_agent = 'held' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();

    let month = std::time::Duration::from_secs(30 * 24 * 60 * 60);
    handle(&SettleSessionsJob::new(pool.clone(), month))
        .await
        .unwrap();
    holder.rollback().await.unwrap();

    assert_eq!(
        ids(
            pool,
            "SELECT concat_ws(' ', user_agent, is_active, status, revocation_reason, count(*)) \
             FROM auth.session GROUP BY user_agent, is_active, status, revocation_reason \
             ORDER BY 1",
        )
        .await,
        [
            "held t active 1",
            "live t active 1",
            "over f expired absolute_timeout 2100",
        ]
    );
}
