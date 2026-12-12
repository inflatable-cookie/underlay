use super::*;
use sqlx::migrate::{Migration, MigrationType};
use sqlx::SqlSafeStr;
use tokio::sync::Barrier;

fn fixed_schema_migrator(seed: i32) -> Migrator {
    Migrator::with_migrations(vec![
        Migration::new(
            1,
            "fixed schema".into(),
            MigrationType::Simple,
            "CREATE SCHEMA app".into_sql_str(),
            false,
        ),
        Migration::new(
            2,
            "fixed table".into(),
            MigrationType::Simple,
            AssertSqlSafe(format!(
                "CREATE TABLE app.entries AS SELECT {seed} AS value, gen_random_uuid() AS marker"
            ))
            .into_sql_str(),
            false,
        ),
    ])
}

// These tests need their own server to verify template catalog state safely.
fn skip_without_docker(test: &str) -> bool {
    let external_url_set =
        std::env::var(TEST_DATABASE_URL_ENV).is_ok_and(|url| !url.trim().is_empty());
    let require_containers = std::env::var_os("UNDERLAY_REQUIRE_CONTAINER_TESTS")
        .is_some_and(|value| !value.is_empty() && value != "0");
    if external_url_set && !require_containers {
        let docker_available = std::process::Command::new("docker")
            .arg("version")
            .output()
            .is_ok_and(|output| output.status.success());
        if !docker_available {
            println!("::warning title=Container-only Postgres test skipped::{test} needs Docker.");
            return true;
        }
    }
    false
}

#[tokio::test]
#[ignore]
async fn concurrent_databases_share_a_template_and_isolate_fixed_schemas() {
    if skip_without_docker("concurrent_databases_share_a_template_and_isolate_fixed_schemas") {
        return;
    }
    let server = TestDbServer::start_container().await.unwrap();
    // Each caller opens its own maintenance session and takes the same
    // server-side lock, just as separate test binaries would.
    let other_server = server.clone();
    let migrator = fixed_schema_migrator(0);
    let (first, second) = tokio::try_join!(
        server.create_database(&migrator),
        other_server.create_database(&migrator),
    )
    .unwrap();
    assert_ne!(first.database_name(), second.database_name());

    let barrier = Barrier::new(2);
    let (first_rows, second_rows) = tokio::try_join!(
        insert_and_read(&first, 1, &barrier),
        insert_and_read(&second, 2, &barrier),
    )
    .unwrap();
    assert_eq!(first_rows.len(), 2);
    assert_eq!(second_rows.len(), 2);
    // Random seed data matches only if both databases were cloned from the
    // same migrated template.
    assert_eq!(first_rows[0], second_rows[0]);
    assert_eq!(first_rows[1].0, 1);
    assert_eq!(second_rows[1].0, 2);
    assert_eq!(database_names(&server, TEMPLATE_PREFIX).await.len(), 1);
}

async fn insert_and_read(
    db: &TestDatabase,
    value: i32,
    barrier: &Barrier,
) -> Result<Vec<(i32, Uuid)>, sqlx::Error> {
    sqlx::query("INSERT INTO app.entries VALUES ($1, gen_random_uuid())")
        .bind(value)
        .execute(db.pool())
        .await?;
    // Both writes must complete before either test checks its own rows.
    barrier.wait().await;
    sqlx::query_as("SELECT value, marker FROM app.entries ORDER BY value")
        .fetch_all(db.pool())
        .await
}

#[tokio::test]
#[ignore]
async fn changed_migration_content_builds_a_new_template() {
    if skip_without_docker("changed_migration_content_builds_a_new_template") {
        return;
    }
    let server = TestDbServer::start_container().await.unwrap();
    let original = fixed_schema_migrator(10);
    let changed = fixed_schema_migrator(20);
    let first = server.create_database(&original).await.unwrap();
    let second = server.create_database(&changed).await.unwrap();
    let third = server.create_database(&original).await.unwrap();

    assert_eq!(entries(&first).await[0].0, 10);
    assert_eq!(entries(&second).await[0].0, 20);
    assert_eq!(entries(&third).await, entries(&first).await);
    assert_eq!(database_names(&server, TEMPLATE_PREFIX).await.len(), 2);
}

#[tokio::test]
#[ignore]
async fn external_cleanup_drops_clones_and_clears_cached_templates() {
    if skip_without_docker("external_cleanup_drops_clones_and_clears_cached_templates") {
        return;
    }
    let (url, _container) = start_postgres().await;
    let server = TestDbServer::from_url(&url).unwrap();
    let mut admin = PgConnection::connect_with(&server.options).await.unwrap();
    let existing = SqlIdentifier::parse("underlay_template_unrelated").unwrap();
    let template0 = SqlIdentifier::parse("template0").unwrap();
    create_database(&mut admin, &existing, &template0)
        .await
        .unwrap();

    let original = fixed_schema_migrator(10);
    let changed = fixed_schema_migrator(20);
    let first = server.create_database(&original).await.unwrap();
    let second = server.create_database(&changed).await.unwrap();
    let first_database = first.database_name().to_owned();
    let second_database = second.database_name().to_owned();
    assert_eq!(2, database_names(&server, "underlay_test_").await.len(),);
    // Open a pooled connection so cleanup exercises closing the pool.
    assert_eq!(entries(&first).await[0].0, 10);
    first.cleanup().await.unwrap();
    first.cleanup().await.unwrap();
    let remaining = database_names(&server, "underlay_test_").await;
    assert!(!remaining.contains(&first_database));
    assert!(remaining.contains(&second_database));
    assert_eq!(database_names(&server, TEMPLATE_PREFIX).await.len(), 3);

    server.clear_templates().await.unwrap();
    assert_eq!(entries(&second).await[0].0, 20);
    second.cleanup().await.unwrap();
    assert!(database_names(&server, "underlay_test_").await.is_empty());
    assert_eq!(
        database_names(&server, TEMPLATE_PREFIX).await,
        [existing.as_str()]
    );
}

#[tokio::test]
#[ignore]
async fn recovers_an_incomplete_template_build() {
    if skip_without_docker("recovers_an_incomplete_template_build") {
        return;
    }
    let server = TestDbServer::start_container().await.unwrap();
    let migrator = fixed_schema_migrator(10);
    let mut admin = PgConnection::connect_with(&server.options).await.unwrap();
    let role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&mut admin)
        .await
        .unwrap();
    let incomplete = template_name(&migrator, &role);
    let template0 = SqlIdentifier::parse("template0").unwrap();
    create_database(&mut admin, &incomplete, &template0)
        .await
        .unwrap();
    let mut leftover =
        PgConnection::connect_with(&server.options.clone().database(incomplete.as_str()))
            .await
            .unwrap();
    sqlx::query("CREATE SCHEMA app")
        .execute(&mut leftover)
        .await
        .unwrap();

    let db = server.create_database(&migrator).await.unwrap();
    assert_eq!(entries(&db).await[0].0, 10);
    assert_eq!(database_names(&server, TEMPLATE_PREFIX).await.len(), 1);
}

async fn entries(db: &TestDatabase) -> Vec<(i32, Uuid)> {
    sqlx::query_as("SELECT value, marker FROM app.entries ORDER BY value")
        .fetch_all(db.pool())
        .await
        .unwrap()
}

async fn database_names(server: &TestDbServer, prefix: &str) -> Vec<String> {
    let mut admin = PgConnection::connect_with(&server.options).await.unwrap();
    sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE starts_with(datname::text, $1)")
        .bind(prefix)
        .fetch_all(&mut admin)
        .await
        .unwrap()
}
