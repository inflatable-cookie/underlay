use sqlx::PgPool;
use underlay_db::soft_delete::Uuid;
use underlay_db::{impl_purge_single, impl_restore_single};
use underlay_testing::TestDb;

struct Items;

impl Items {
    impl_restore_single!(restore, "items");
    impl_purge_single!(purge, "items");
}

async fn insert_deleted(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v7();
    sqlx::query("INSERT INTO items VALUES ($1, now(), $2)")
        .bind(id.into_inner())
        .bind(Uuid::new_v7().into_inner())
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn item_flags(pool: &PgPool, id: Uuid) -> Option<(bool, bool)> {
    sqlx::query_as(
        "SELECT deleted_at IS NOT NULL, delete_batch_id IS NOT NULL FROM items WHERE id = $1",
    )
    .bind(id.into_inner())
    .fetch_optional(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn restore_and_purge_in_tx_share_commit_and_rollback_with_history() {
    let db = TestDb::new().await;
    db.load_fixture(
        "CREATE TABLE items (id uuid PRIMARY KEY, deleted_at timestamptz, delete_batch_id uuid);
         CREATE TABLE history (restored_id uuid PRIMARY KEY REFERENCES items(id), purged_id uuid NOT NULL)",
    )
    .await
    .unwrap();
    let pool = db.pool();

    let restored = insert_deleted(pool).await;
    let purged = insert_deleted(pool).await;
    assert_eq!(Items::restore(pool, restored).await.unwrap(), 1);
    assert_eq!(Items::purge(pool, purged).await.unwrap(), 1);
    assert_eq!(item_flags(pool, restored).await, Some((false, false)));
    assert_eq!(item_flags(pool, purged).await, None);

    for commit in [false, true] {
        let to_restore = insert_deleted(pool).await;
        let to_purge = insert_deleted(pool).await;
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(Items::restore_in_tx(&mut tx, to_restore).await.unwrap(), 1);
        assert_eq!(Items::purge_in_tx(&mut tx, to_purge).await.unwrap(), 1);
        assert_eq!(Items::restore_in_tx(&mut tx, to_restore).await.unwrap(), 0);
        assert_eq!(Items::purge_in_tx(&mut tx, to_purge).await.unwrap(), 0);
        assert_eq!(Items::purge_in_tx(&mut tx, to_restore).await.unwrap(), 0);
        sqlx::query("INSERT INTO history (restored_id, purged_id) VALUES ($1, $2)")
            .bind(to_restore.into_inner())
            .bind(to_purge.into_inner())
            .execute(&mut *tx)
            .await
            .unwrap();

        if commit {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        assert_eq!(item_flags(pool, to_restore).await, Some((!commit, !commit)));
        assert_eq!(
            item_flags(pool, to_purge).await,
            (!commit).then_some((true, true))
        );
        let history: Option<sqlx::types::Uuid> =
            sqlx::query_scalar("SELECT purged_id FROM history WHERE restored_id = $1")
                .bind(to_restore.into_inner())
                .fetch_optional(pool)
                .await
                .unwrap();
        assert_eq!(history, commit.then_some(to_purge.into_inner()));
    }
    db.cleanup().await.unwrap();
}
