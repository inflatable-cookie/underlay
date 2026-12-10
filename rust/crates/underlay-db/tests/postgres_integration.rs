use underlay_core::Uuid;
use underlay_db::{
    create_pool, drop_schemas, reorder_scoped_in_tx, run_sql_dir_with_options,
    validate_schema_name, DbConfig, DestructiveGuard, QualifiedTableName, ReorderScope,
    SqlDirOptions, SqlIdentifier,
};

// These tests require a Docker-compatible runtime.
// On macOS, Colima works well:
//   brew install colima docker
//   colima start
//
// Run with:
//   effigy rust:test:db -- -p underlay-db --test postgres_integration

use testcontainers::runners::AsyncRunner;
use testcontainers::ContainerAsync;
use testcontainers_modules::postgres::Postgres;

fn skip_container_tests(external_url_set: bool, docker_available: bool) -> bool {
    external_url_set && !docker_available
}

fn skip_without_docker() -> bool {
    let external_url_set = std::env::var_os("UNDERLAY_TEST_DATABASE_URL").is_some();
    let docker_available = std::process::Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .output()
        .is_ok_and(|output| output.status.success());
    if skip_container_tests(external_url_set, docker_available) {
        eprintln!("Skipping container-only test: external Postgres is configured and Docker is unavailable");
        return true;
    }
    false
}

#[test]
fn container_tests_skip_only_for_external_postgres_without_docker() {
    assert!(skip_container_tests(true, false));
    assert!(!skip_container_tests(true, true));
    assert!(!skip_container_tests(false, false));
    assert!(!skip_container_tests(false, true));
}

fn assert_docker_available() {
    // `testcontainers` uses the `docker` CLI. We check it exists up front so
    // failures are actionable.
    match std::process::Command::new("docker").arg("version").output() {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            panic!(
                "docker CLI not found. Install Colima + docker CLI and run `colima start`.\n\n\
macOS (Homebrew):\n\
  brew install colima docker\n\
  colima start\n\
  docker ps\n"
            );
        }
        Err(err) => {
            panic!("failed to run `docker version`: {err}");
        }
    }
}

/// Start one Postgres container for a test.
///
/// These tests run inside `#[tokio::test]`, so they use `testcontainers`'
/// async runner. The sync `Container` blocks and cleans up on its own runtime,
/// which panics when it is dropped inside a foreign tokio runtime. The returned
/// container must stay alive for the duration of the test.
async fn postgres_fixture() -> (ContainerAsync<Postgres>, String) {
    assert_docker_available();

    // Using testcontainers so we don't require any preinstalled Postgres.
    // The Docker runtime can be Docker Desktop, Colima, OrbStack, etc.
    //
    // IMPORTANT: We intentionally keep these tests `#[ignore]` by default.
    let node = Postgres::default()
        .start()
        .await
        .expect("failed to start postgres test container");

    // e.g. postgres://postgres:postgres@127.0.0.1:<port>/postgres
    let port = node
        .get_host_port_ipv4(5432)
        .await
        .expect("postgres port 5432 should be mapped");
    let database_url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    (node, database_url)
}

#[tokio::test]
#[ignore]
async fn create_pool_connects() {
    if skip_without_docker() {
        return;
    }
    let (_node, database_url) = postgres_fixture().await;
    let config = DbConfig::new(database_url).with_max_connections(5);

    let pool = create_pool(&config).await.expect("create_pool");
    let (one,): (i64,) = sqlx::query_as("SELECT 1::BIGINT")
        .fetch_one(&pool)
        .await
        .expect("SELECT 1");
    assert_eq!(one, 1);
}

#[tokio::test]
#[ignore = "requires Docker and PostgreSQL"]
async fn scoped_reorder_in_tx_shares_commit_and_rollback_with_new_item() {
    if skip_without_docker() {
        return;
    }
    let (_node, database_url) = postgres_fixture().await;
    let pool = create_pool(&DbConfig::new(database_url)).await.unwrap();
    sqlx::query("CREATE TABLE public.items (id uuid PRIMARY KEY, parent_id uuid NOT NULL, weight int NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();

    let table = QualifiedTableName::parse("public.items").unwrap();
    let id_column = SqlIdentifier::parse("id").unwrap();
    let weight_column = SqlIdentifier::parse("weight").unwrap();
    let parent_column = SqlIdentifier::parse("parent_id").unwrap();
    let parent = uuid::Uuid::now_v7();
    let existing = uuid::Uuid::now_v7();
    let inserted = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO public.items VALUES ($1, $2, 1)")
        .bind(existing)
        .bind(parent)
        .execute(&pool)
        .await
        .unwrap();

    for commit in [false, true] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO public.items VALUES ($1, $2, 90)")
            .bind(inserted)
            .bind(parent)
            .execute(&mut *tx)
            .await
            .unwrap();
        let rows = reorder_scoped_in_tx(
            &mut tx,
            &table,
            &id_column,
            &weight_column,
            ReorderScope::parent(&parent_column, parent),
            &[inserted, existing],
        )
        .await
        .unwrap();
        assert_eq!(
            rows, 2,
            "the reorder must see the caller's uncommitted item"
        );

        if commit {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        let weights: Vec<(uuid::Uuid, i32)> =
            sqlx::query_as("SELECT id, weight FROM public.items ORDER BY weight")
                .fetch_all(&pool)
                .await
                .unwrap();
        let expected = if commit {
            vec![(inserted, 1), (existing, 2)]
        } else {
            vec![(existing, 1)]
        };
        assert_eq!(weights, expected);
    }
}

#[tokio::test]
#[ignore]
async fn drop_schemas_requires_guard() {
    if skip_without_docker() {
        return;
    }
    let (_node, database_url) = postgres_fixture().await;
    let config = DbConfig::new(database_url).with_max_connections(5);

    let pool = create_pool(&config).await.expect("create_pool");

    let schema_id = Uuid::new_v7().to_string().replace('-', "");
    let schema = format!("test_{schema_id}");
    assert!(validate_schema_name(&schema));

    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&pool)
        .await
        .expect("create schema");

    let err = drop_schemas(&pool, DestructiveGuard::disallow(), [&schema])
        .await
        .expect_err("expected destructive guard error");

    assert!(err.to_string().to_ascii_lowercase().contains("destructive"));
}

#[tokio::test]
#[ignore]
async fn drop_schemas_drops_schema() {
    if skip_without_docker() {
        return;
    }
    let (_node, database_url) = postgres_fixture().await;
    let config = DbConfig::new(database_url).with_max_connections(5);

    let pool = create_pool(&config).await.expect("create_pool");

    let schema_id = Uuid::new_v7().to_string().replace('-', "");
    let schema = format!("test_{schema_id}");
    assert!(validate_schema_name(&schema));

    // Create schema + a table to ensure CASCADE behavior.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&pool)
        .await
        .expect("create schema");

    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TABLE {schema}.items(id INT PRIMARY KEY)"
    )))
    .execute(&pool)
    .await
    .expect("create table");

    drop_schemas(&pool, DestructiveGuard::allow(), [&schema])
        .await
        .expect("drop schemas");

    let (exists,): (bool,) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM information_schema.schemata WHERE schema_name = $1)",
    )
    .bind(&schema)
    .fetch_one(&pool)
    .await
    .expect("check schema exists");

    assert!(!exists);
}

#[tokio::test]
#[ignore]
async fn drop_schemas_rejects_invalid_schema_name() {
    if skip_without_docker() {
        return;
    }
    let (_node, database_url) = postgres_fixture().await;
    let config = DbConfig::new(database_url).with_max_connections(5);

    let pool = create_pool(&config).await.expect("create_pool");

    let invalid_schema = "public; drop schema public";
    assert!(!validate_schema_name(invalid_schema));

    let err = drop_schemas(&pool, DestructiveGuard::allow(), [invalid_schema])
        .await
        .expect_err("expected invalid schema error");

    assert!(err
        .to_string()
        .to_ascii_lowercase()
        .contains("invalid schema name"));
}

#[tokio::test]
#[ignore]
async fn sql_dir_runs_multi_statement_scripts_unsplit() {
    if skip_without_docker() {
        return;
    }
    let (_node, database_url) = postgres_fixture().await;
    let config = DbConfig::new(database_url).with_max_connections(5);

    let pool = create_pool(&config).await.expect("create_pool");

    let schema_id = format!("test_{}", Uuid::new_v7().to_string().replace('-', ""));
    let script_dir = std::env::temp_dir().join(format!("underlay-sql-dir-{schema_id}"));
    std::fs::create_dir_all(&script_dir).expect("create script fixture dir");
    std::fs::write(
        script_dir.join("010_seed.sql"),
        format!(
            r#"
CREATE SCHEMA {schema_id};
CREATE TABLE {schema_id}.items (id INT PRIMARY KEY);
DO $$
BEGIN
    INSERT INTO {schema_id}.items (id) VALUES (1);
    INSERT INTO {schema_id}.items (id) VALUES (2);
END $$;
"#
        ),
    )
    .expect("write script fixture");

    run_sql_dir_with_options(
        &pool,
        &script_dir,
        SqlDirOptions::new().with_split_on_semicolon(false),
    )
    .await
    .expect("run unsplit script");

    let (count,): (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*)::BIGINT FROM {schema_id}.items"
    )))
    .fetch_one(&pool)
    .await
    .expect("count seeded rows");
    assert_eq!(count, 2);

    std::fs::remove_dir_all(&script_dir).expect("remove script fixture");
}

/// Exercise SQLx's prepare/describe/sync/bind flow through a transaction pool.
#[tokio::test]
#[ignore = "requires Docker and the PgBouncer image"]
async fn pgbouncer_transaction_pool_tracks_prepared_statements() {
    if skip_without_docker() {
        return;
    }
    use sqlx::Row;
    use testcontainers::{
        core::{IntoContainerPort, WaitFor},
        GenericImage, ImageExt,
    };
    use underlay_db::PoolingMode;

    let suffix = Uuid::new_v7().to_string();
    let network = format!("underlay-pgbouncer-{suffix}");
    let postgres_name = format!("underlay-postgres-{suffix}");
    let _postgres = Postgres::default()
        .with_init_sql(
            "CREATE TYPE pool_test_status AS ENUM ('ready');"
                .as_bytes()
                .to_vec(),
        )
        .with_network(&network)
        .with_container_name(&postgres_name)
        .start()
        .await
        .expect("start postgres");
    let proxy = GenericImage::new("edoburu/pgbouncer", "v1.26.1-p0")
        .with_exposed_port(5432.tcp())
        .with_wait_for(WaitFor::message_on_stderr("process up"))
        .with_network(&network)
        .with_env_var(
            "DATABASE_URL",
            format!("postgres://postgres:postgres@{postgres_name}:5432/postgres"),
        )
        .with_env_var("POOL_MODE", "transaction")
        .with_env_var("MAX_PREPARED_STATEMENTS", "100")
        .with_env_var("DEFAULT_POOL_SIZE", "2")
        .with_env_var("AUTH_TYPE", "plain")
        .start()
        .await
        .expect("start pgbouncer");
    let port = proxy.get_host_port_ipv4(5432).await.expect("mapped port");
    let config = DbConfig::new(format!(
        "postgres://postgres:postgres@127.0.0.1:{port}/postgres"
    ))
    .with_pooling(PoolingMode::Transaction)
    .with_max_connections(12);
    assert_eq!(config.statement_cache_capacity(), None);
    let pool = create_pool(&config)
        .await
        .expect("connect through pgbouncer");
    let mut tasks = tokio::task::JoinSet::new();
    for worker in 0..12_i32 {
        let pool = pool.clone();
        tasks.spawn(async move {
            for iteration in 0..100_i32 {
                let expected = worker * 100 + iteration;
                let row = sqlx::query("SELECT $1::int4 AS n, 'ready'::pool_test_status AS status")
                    .bind(expected)
                    .fetch_one(&pool)
                    .await
                    .expect("query through pgbouncer");
                assert_eq!(row.try_get::<i32, _>("n").expect("number"), expected);
                assert_eq!(
                    row.try_get_raw("status")
                        .expect("status")
                        .as_str()
                        .expect("enum value"),
                    "ready"
                );
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.expect("query task");
    }
    pool.close().await;
}
