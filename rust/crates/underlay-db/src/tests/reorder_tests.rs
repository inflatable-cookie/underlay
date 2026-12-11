//! Integration tests for `reorder_scoped`. These run against a real
//! Postgres (TestDb) and are `#[ignore]`d by default,
//! matching the other DB-backed suites in this workspace.

use std::time::Duration;

use tokio::time::{sleep, timeout};
use underlay_testing::TestDb;

use super::*;

async fn test_db() -> TestDb {
    let db = TestDb::new().await;
    db.load_fixture(
        "CREATE TABLE test_reorder_items (
            id uuid PRIMARY KEY,
            parent_id uuid NOT NULL,
            weight int NOT NULL,
            deleted_at timestamptz
        )",
    )
    .await
    .expect("create reorder fixture table");
    db
}

fn table(db: &TestDb) -> QualifiedTableName {
    QualifiedTableName::from_schema_table(db.schema_name(), "test_reorder_items").unwrap()
}

fn col(name: &str) -> SqlIdentifier {
    SqlIdentifier::parse(name).unwrap()
}

async fn insert<'e>(executor: impl sqlx::PgExecutor<'e>, parent: Uuid, weight: i32) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO test_reorder_items (id, parent_id, weight) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(parent)
        .bind(weight)
        .execute(executor)
        .await
        .unwrap();
    id
}

#[tokio::test]
#[ignore]
async fn scoped_reorder_rewrites_weights_in_one_statement() {
    let db = test_db().await;
    let pool = db.pool();
    let parent = Uuid::now_v7();
    let a = insert(pool, parent, 1).await;
    let b = insert(pool, parent, 2).await;
    let c = insert(pool, parent, 3).await;

    let table = table(&db);
    let id_col = col("id");
    let weight_col = col("weight");
    let parent_col = col("parent_id");
    let deleted_col = col("deleted_at");

    let rows = reorder_scoped(
        pool,
        &table,
        &id_col,
        &weight_col,
        ReorderScope::parent(&parent_col, parent).exclude_deleted(&deleted_col),
        &[c, a, b],
    )
    .await
    .unwrap();
    assert_eq!(rows, 3);

    let ordered: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT id, weight FROM test_reorder_items WHERE parent_id = $1 ORDER BY weight ASC",
    )
    .bind(parent)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(ordered, vec![(c, 1), (a, 2), (b, 3)]);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore]
async fn set_mismatch_returns_conflict_with_added_and_removed() {
    let db = test_db().await;
    let pool = db.pool();
    let parent = Uuid::now_v7();
    let a = insert(pool, parent, 1).await;
    let b = insert(pool, parent, 2).await;
    let stranger = Uuid::now_v7();

    let table = table(&db);
    let id_col = col("id");
    let weight_col = col("weight");
    let parent_col = col("parent_id");

    let err = reorder_scoped(
        pool,
        &table,
        &id_col,
        &weight_col,
        ReorderScope::parent(&parent_col, parent),
        &[a, stranger],
    )
    .await
    .unwrap_err();

    match err {
        ReorderError::Conflict(conflict) => {
            assert_eq!(conflict.added_ids, vec![stranger]);
            assert_eq!(conflict.removed_ids, vec![b]);
        }
        other => panic!("expected conflict, got {other:?}"),
    }

    // No weights were touched.
    let weights: Vec<i32> = sqlx::query_scalar(
        "SELECT weight FROM test_reorder_items WHERE parent_id = $1 ORDER BY weight ASC",
    )
    .bind(parent)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(weights, vec![1, 2]);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore]
async fn duplicates_are_rejected_before_writing() {
    let db = test_db().await;
    let pool = db.pool();
    let parent = Uuid::now_v7();
    let a = insert(pool, parent, 1).await;

    let table = table(&db);
    let id_col = col("id");
    let weight_col = col("weight");
    let parent_col = col("parent_id");

    let err = reorder_scoped(
        pool,
        &table,
        &id_col,
        &weight_col,
        ReorderScope::parent(&parent_col, parent),
        &[a, a],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ReorderError::DuplicateIds));
    db.cleanup().await.unwrap();
}

async fn backend_pid(conn: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

async fn wait_for_blocker(pool: &PgPool, waiting: i32, holding: i32) {
    timeout(Duration::from_secs(5), async {
        loop {
            let blocked: bool = sqlx::query_scalar("SELECT $2 = ANY(pg_blocking_pids($1))")
                .bind(waiting)
                .bind(holding)
                .fetch_one(pool)
                .await
                .unwrap();
            if blocked {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("waiting session must block on the lock holder");
}

enum MembershipChange {
    Insert,
    Restore,
    Move,
}

#[tokio::test]
#[ignore]
async fn reorder_waits_for_membership_writers_and_checks_the_committed_set() {
    let db = test_db().await;
    let pool = db.pool();
    let table = table(&db);
    let unqualified = QualifiedTableName::parse("test_reorder_items").unwrap();
    let parent_col = col("parent_id");
    let deleted_col = col("deleted_at");
    let id_col = col("id");
    let weight_col = col("weight");

    for change in [
        MembershipChange::Insert,
        MembershipChange::Restore,
        MembershipChange::Move,
    ] {
        let source = Uuid::now_v7();
        let target = Uuid::now_v7();
        let scope = ReorderScope::parent(&parent_col, target);
        // The insert case targets an empty collection. The other submissions
        // include the existing active row, but omit the row entering the scope.
        let mut submitted = Vec::new();
        let entering = match change {
            MembershipChange::Insert => Uuid::now_v7(),
            MembershipChange::Restore => {
                submitted.push(insert(pool, target, 7).await);
                let id = Uuid::now_v7();
                sqlx::query("INSERT INTO test_reorder_items (id, parent_id, weight, deleted_at) VALUES ($1, $2, 9, now())")
                    .bind(id)
                    .bind(target)
                    .execute(pool)
                    .await
                    .unwrap();
                id
            }
            MembershipChange::Move => {
                submitted.push(insert(pool, target, 7).await);
                insert(pool, source, 9).await
            }
        };

        let mut writer = pool.begin().await.unwrap();
        let writer_pid = backend_pid(&mut writer).await;
        if matches!(change, MembershipChange::Move) {
            lock_reorder_scope_in_tx(
                &mut writer,
                &unqualified,
                ReorderScope::parent(&parent_col, source),
            )
            .await
            .unwrap();
        }
        lock_reorder_scope_in_tx(&mut writer, &unqualified, scope)
            .await
            .unwrap();

        match change {
            MembershipChange::Insert => {
                sqlx::query(
                    "INSERT INTO test_reorder_items (id, parent_id, weight) VALUES ($1, $2, 9)",
                )
                .bind(entering)
                .bind(target)
                .execute(&mut *writer)
                .await
                .unwrap();
            }
            MembershipChange::Restore => {
                sqlx::query("UPDATE test_reorder_items SET deleted_at = NULL WHERE id = $1")
                    .bind(entering)
                    .execute(&mut *writer)
                    .await
                    .unwrap();
            }
            MembershipChange::Move => {
                sqlx::query("UPDATE test_reorder_items SET parent_id = $1 WHERE id = $2")
                    .bind(target)
                    .bind(entering)
                    .execute(&mut *writer)
                    .await
                    .unwrap();
            }
        }

        let mut reorder = pool.begin().await.unwrap();
        let reorder_pid = backend_pid(&mut reorder).await;
        let mut pending = Box::pin(reorder_scoped_in_tx(
            &mut reorder,
            &table,
            &id_col,
            &weight_col,
            scope.exclude_deleted(&deleted_col),
            &submitted,
        ));
        tokio::select! {
            result = &mut pending => panic!("reorder finished before the membership writer committed: {result:?}"),
            () = wait_for_blocker(pool, reorder_pid, writer_pid) => {}
        }
        writer.commit().await.unwrap();
        let result = timeout(Duration::from_secs(5), pending).await.unwrap();
        assert!(
            matches!(result, Err(ReorderError::Conflict(conflict)) if conflict.added_ids.is_empty() && conflict.removed_ids == [entering])
        );
        reorder.rollback().await.unwrap();
    }
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore]
async fn empty_reorder_holds_the_scope_lock_until_the_caller_commits() {
    let db = test_db().await;
    let pool = db.pool();
    let table = table(&db);
    let parent_col = col("parent_id");
    let parent = Uuid::now_v7();
    let scope = ReorderScope::parent(&parent_col, parent);
    let mut reorder = pool.begin().await.unwrap();
    let reorder_pid = backend_pid(&mut reorder).await;
    // A whole-table reorder also covers writes that take a parent scope lock.
    let rows = reorder_scoped_in_tx(
        &mut reorder,
        &table,
        &col("id"),
        &col("weight"),
        ReorderScope::none(),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(rows, 0);

    let mut writer = pool.begin().await.unwrap();
    let writer_pid = backend_pid(&mut writer).await;
    let mut pending = Box::pin(lock_reorder_scope_in_tx(&mut writer, &table, scope));
    tokio::select! {
        result = &mut pending => panic!("membership writer acquired the lock before reorder committed: {result:?}"),
        () = wait_for_blocker(pool, writer_pid, reorder_pid) => {}
    }
    reorder.commit().await.unwrap();
    timeout(Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap();
    insert(&mut *writer, parent, 1).await;
    writer.commit().await.unwrap();
    db.cleanup().await.unwrap();
}

#[test]
fn recovery_context_serializes_server_membership_changes() {
    let submitted_only = Uuid::from_u128(1);
    let persisted_only = Uuid::from_u128(2);
    let conflict = ReorderConflict {
        added_ids: vec![submitted_only],
        removed_ids: vec![persisted_only],
    };
    assert_eq!(
        serde_json::to_value(&conflict).unwrap(),
        serde_json::json!({
            "added_ids": [submitted_only], "removed_ids": [persisted_only],
        })
    );
    assert_eq!(
        serde_json::to_value(conflict.into_recovery_context()).unwrap(),
        serde_json::json!({
            "added_ids": [persisted_only], "removed_ids": [submitted_only],
        })
    );
}

#[test]
fn scope_sql_qualifies_columns_to_avoid_unnest_alias_collision() {
    let id_col = col("id");
    let ord_col = col("ord");
    let parent_id = Uuid::nil();

    let scope_sql = build_scope_sql(
        "\"public\".\"items\"",
        ReorderScope::parent(&id_col, parent_id).exclude_deleted(&ord_col),
    );
    assert_eq!(
        scope_sql,
        "\"public\".\"items\".\"id\" = $1 AND \"public\".\"items\".\"ord\" IS NULL"
    );
}

#[tokio::test]
async fn pool_reorder_rejects_duplicate_ids_before_acquiring_a_connection() {
    let pool = PgPool::connect_lazy("postgres://localhost/unused").unwrap();
    pool.close().await;
    let table = QualifiedTableName::parse("public.items").unwrap();
    let a = Uuid::now_v7();
    let error = reorder_scoped(
        &pool,
        &table,
        &col("id"),
        &col("weight"),
        ReorderScope::none(),
        &[a, a],
    )
    .await
    .unwrap_err();
    assert!(matches!(error, ReorderError::DuplicateIds));
}
