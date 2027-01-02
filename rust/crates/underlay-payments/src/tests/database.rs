//! The migration and the schema check, on real Postgres.

use serde_json::json;
use sqlx::PgPool;
use underlay_jobs::postgres::JobRepository;
use underlay_jobs::JobConfig;
use uuid::Uuid;

use super::{count, database, migrator, TABLES};
use crate::{check_schema, SchemaCheckError};

/// The migrations a product already has from the previous build.
const PREVIOUS: [&str; 9] = [
    include_str!("../../../underlay-auth/migrations/0001_create_auth_tables.sql"),
    include_str!("../../../underlay-auth/migrations/0002_create_account_user_profile.sql"),
    include_str!("../../../underlay-auth/migrations/0003_repair_passkey_credential_id_unique.sql"),
    include_str!("../../../underlay-jobs/migrations/0001_create_job_tables.sql"),
    include_str!("../../../underlay-jobs/migrations/0002_add_job_notify.sql"),
    include_str!("../../../underlay-jobs/migrations/0004_add_job_dead_letters.sql"),
    include_str!("../../../underlay-jobs/migrations/0005_add_shutdown_resolution.sql"),
    include_str!("../../../underlay-jobs/migrations/0006_add_job_scheduled_task.sql"),
    include_str!("../../../underlay-delivery/migrations/0001_create_delivery_tables.sql"),
];

async fn run(pool: &PgPool, sql: &'static str) {
    sqlx::raw_sql(sql).execute(pool).await.expect(sql);
}

async fn catalog(pool: &PgPool) -> Vec<String> {
    let mut conn = pool.acquire().await.unwrap();
    underlay_db::describe_schema(&mut conn, "payment")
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

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_migration_builds_the_expected_schema_from_empty_and_may_run_twice() {
    let db = database(&[]).await;
    let expected: Vec<_> = crate::schema::EXPECTED.lines().collect();
    assert_eq!(missing(db.pool()).await, expected);

    run(db.pool(), TABLES).await;
    let built = catalog(db.pool()).await;
    let mut sorted = expected.clone();
    sorted.sort_unstable();
    assert_eq!(built, sorted, "\n{}\n", built.join("\n"));
    assert_eq!(missing(db.pool()).await, Vec::<String>::new());

    run(
        db.pool(),
        "INSERT INTO payment.erasure (id) VALUES (gen_random_uuid())",
    )
    .await;
    run(db.pool(), TABLES).await;
    assert_eq!(catalog(db.pool()).await, built);
    assert_eq!(count(db.pool(), "payment.erasure").await, 1);
    db.cleanup().await.unwrap();
}

/// Every object outside `payment`, and the rows the test made.
async fn everything_else(pool: &PgPool) -> Vec<String> {
    let mut seen: Vec<String> = sqlx::query_scalar(
        "SELECT format('%s.%s %s %s', table_schema, table_name, column_name, data_type)
         FROM information_schema.columns
         WHERE table_schema NOT IN ('payment', 'pg_catalog', 'information_schema')
         UNION ALL
         SELECT schemaname || ' ' || indexdef FROM pg_indexes
         WHERE schemaname NOT IN ('payment', 'pg_catalog')
         UNION ALL
         SELECT conrelid::regclass::text || pg_get_constraintdef(oid) FROM pg_constraint
         WHERE connamespace NOT IN (
             SELECT oid FROM pg_namespace WHERE nspname IN ('payment', 'pg_catalog',
             'information_schema')
         )
         UNION ALL
         SELECT proname::text || prosrc FROM pg_proc
         WHERE pronamespace IN (SELECT oid FROM pg_namespace WHERE nspname IN
             ('auth', 'account', 'delivery', 'platform', 'public'))
         UNION ALL
         SELECT to_jsonb(u)::text FROM auth.users u
         UNION ALL
         SELECT to_jsonb(j)::text FROM platform.job j
         UNION ALL
         SELECT to_jsonb(m)::text FROM delivery.marker m",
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
    let user = Uuid::now_v7();
    sqlx::query("INSERT INTO auth.users (id, email) VALUES ($1, 'person@example.com')")
        .bind(user)
        .execute(db.pool())
        .await
        .unwrap();
    run(
        db.pool(),
        "INSERT INTO delivery.marker VALUES ('restore:service', '0', now())",
    )
    .await;
    let jobs = JobRepository::new(db.pool().clone());
    let config = JobConfig::default();
    jobs.create("before", json!({ "n": 1 }), &config)
        .await
        .unwrap();

    let before = everything_else(db.pool()).await;
    let next: Vec<_> = PREVIOUS.into_iter().chain([TABLES]).collect();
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

    // Deleting a user deletes no payment row.
    run(
        db.pool(),
        "INSERT INTO payment.account
             (id, name, provider_account_id, mode, api_key_fingerprint, checked_at, caught_up_to)
         VALUES (gen_random_uuid(), 'main', 'acct_1', 'test', '\\x01', now(), now());",
    )
    .await;
    sqlx::query(
        "INSERT INTO payment.payment (id, account_id, source, status, person_id)
         SELECT gen_random_uuid(), id, 'found', 'open', $1 FROM payment.account",
    )
    .bind(user)
    .execute(db.pool())
    .await
    .unwrap();
    run(db.pool(), "DELETE FROM auth.users").await;
    assert_eq!(count(db.pool(), "payment.payment").await, 1);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_schema_check_names_what_is_missing_and_allows_extras() {
    let db = database(&[TABLES]).await;
    run(
        db.pool(),
        "ALTER TABLE payment.provider_event ADD COLUMN extra UUID;
         CREATE INDEX extra_idx ON payment.payment (created_at);
         CREATE TABLE payment.extra (id UUID PRIMARY KEY);",
    )
    .await;
    // A build without subscriptions starts beside their tables.
    let subscriptions = include_str!("../../migrations/0002_create_subscription_tables.sql");
    run(db.pool(), subscriptions).await;
    assert_eq!(missing(db.pool()).await, Vec::<String>::new());

    run(
        db.pool(),
        "DROP INDEX payment.payment_live_record_idx;
         CREATE UNIQUE INDEX payment_live_record_idx
             ON payment.payment (record_kind, record_id, purpose);
         ALTER TABLE payment.payment DROP CONSTRAINT payment_paid_with_time;
         ALTER TABLE payment.refund DROP CONSTRAINT refund_payment_fkey;
         ALTER TABLE payment.refund ADD CONSTRAINT refund_payment_fkey
             FOREIGN KEY (account_id, payment_id)
             REFERENCES payment.payment (account_id, id) ON DELETE CASCADE NOT VALID;
         ALTER TABLE payment.dispute DROP CONSTRAINT dispute_account_id_fkey;
         ALTER TABLE payment.dispute ADD CONSTRAINT dispute_account_id_fkey
             FOREIGN KEY (account_id) REFERENCES payment.account (id) ON DELETE CASCADE;
         ALTER TABLE payment.payment ALTER COLUMN amount_paid TYPE INTEGER;",
    )
    .await;
    let mut found = missing(db.pool()).await;
    found.sort();
    assert_eq!(
        found,
        [
            "check payment_paid_with_time on payment",
            "column payment.amount_paid bigint not null default",
            "foreign key dispute (account_id) to payment.account (id) on delete restrict",
            "foreign key refund (account_id, payment_id) to payment.payment (account_id, id) \
             on delete cascade",
            "unique index payment (record_kind, record_id, purpose) partial",
        ]
    );
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_uncollectible_migration_defaults_existing_rows_to_false_and_may_run_twice() {
    let db = database(&[crate::PAYMENT_TABLES_SQL]).await;
    run(
        db.pool(),
        "INSERT INTO payment.account
             (id, name, provider_account_id, mode, api_key_fingerprint, checked_at, caught_up_to)
         VALUES (gen_random_uuid(), 'main', 'acct_1', 'test', '\\x01', now(), now());",
    )
    .await;
    let payment_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO payment.payment (id, account_id, source, status)
         SELECT $1, id, 'found', 'open' FROM payment.account",
    )
    .bind(payment_id)
    .execute(db.pool())
    .await
    .unwrap();

    assert!(missing(db.pool())
        .await
        .iter()
        .any(|line| line == "column payment.uncollectible boolean not null default"));

    run(db.pool(), crate::PAYMENT_UNCOLLECTIBLE_SQL).await;
    run(db.pool(), crate::PAYMENT_UNCOLLECTIBLE_SQL).await;
    let uncollectible: bool =
        sqlx::query_scalar("SELECT uncollectible FROM payment.payment WHERE id = $1")
            .bind(payment_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(!uncollectible);
    assert!(!missing(db.pool())
        .await
        .iter()
        .any(|line| line.contains("uncollectible")));
    db.cleanup().await.unwrap();
}
