//! The migration and the schema check, on real Postgres.

use super::{database, run};
use crate::{check_schema, SchemaCheckError, PRIVACY_TABLES_SQL};

async fn catalog(conn: &mut sqlx::PgConnection) -> Vec<String> {
    underlay_db::describe_schema(conn, "privacy").await.unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_migration_builds_the_expected_schema_may_run_twice_and_touches_nothing_else() {
    let db = database(&["CREATE TABLE public.before (id UUID)"]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    run(db.pool(), PRIVACY_TABLES_SQL).await;
    let built = catalog(&mut conn).await;
    let mut expected: Vec<_> = include_str!("../schema.txt").lines().collect();
    expected.sort_unstable();
    assert_eq!(built, expected, "\n{}\n", built.join("\n"));
    check_schema(&mut conn).await.unwrap();

    run(
        db.pool(),
        "UPDATE privacy.restore_mark SET number = 3, seen_at = now()",
    )
    .await;
    run(db.pool(), PRIVACY_TABLES_SQL).await;
    assert_eq!(catalog(&mut conn).await, built);
    let marks: Vec<(i32, bool)> =
        sqlx::query_as("SELECT number, seen_at IS NULL FROM privacy.restore_mark")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    assert_eq!(marks, [(3, false)]);

    let elsewhere: Vec<String> = sqlx::query_scalar(
        "SELECT c.oid::regclass::text FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname NOT IN ('privacy', 'information_schema') AND n.nspname !~ '^pg_'",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    assert_eq!(elsewhere, ["before"]);
    drop(conn);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_new_database_has_never_been_restored() {
    let db = database(&[PRIVACY_TABLES_SQL]).await;
    let marks: Vec<(i32, bool)> =
        sqlx::query_as("SELECT number, ready_at IS NULL FROM privacy.restore_mark")
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(marks, [(0, true)]);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_schema_check_names_what_is_missing_and_allows_extras() {
    let db = database(&[PRIVACY_TABLES_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    run(
        db.pool(),
        "ALTER TABLE privacy.hold ADD COLUMN later TEXT;
         CREATE TABLE privacy.later (id UUID)",
    )
    .await;
    check_schema(&mut conn).await.unwrap();
    run(
        db.pool(),
        "ALTER TABLE privacy.hold DROP CONSTRAINT hold_on_somebody;
         DROP INDEX privacy.request_open_idx",
    )
    .await;
    let Err(SchemaCheckError::Missing(mut missing)) = check_schema(&mut conn).await else {
        panic!("it passed");
    };
    missing.sort();
    assert_eq!(
        missing,
        [
            "check hold_on_somebody on hold",
            "unique index request (person_id, kind) partial"
        ]
    );
    drop(conn);
    db.cleanup().await.unwrap();
}
