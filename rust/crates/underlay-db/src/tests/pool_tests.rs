use super::*;

#[test]
fn db_config_defaults() {
    let config = DbConfig::new("postgres://localhost/test");
    assert_eq!(config.max_connections(), DEFAULT_MAX_CONNECTIONS);
    assert_eq!(config.min_connections(), DEFAULT_MIN_CONNECTIONS);
    assert_eq!(config.acquire_timeout_secs(), DEFAULT_ACQUIRE_TIMEOUT_SECS);
    assert_eq!(config.idle_timeout_secs(), DEFAULT_IDLE_TIMEOUT_SECS);
}

#[test]
fn db_config_builder_pattern() {
    let config = DbConfig::new("postgres://localhost/test")
        .with_max_connections(50)
        .with_min_connections(5)
        .with_acquire_timeout_secs(60)
        .with_idle_timeout_secs(300);

    assert_eq!(config.max_connections(), 50);
    assert_eq!(config.min_connections(), 5);
    assert_eq!(config.acquire_timeout_secs(), 60);
    assert_eq!(config.idle_timeout_secs(), 300);
}

#[test]
fn db_config_stores_database_url() {
    let url = "postgres://localhost:5432/mydb";
    let config = DbConfig::new(url);
    assert_eq!(config.database_url(), url);
}

#[test]
fn db_config_debug_redacts_database_url() {
    let config = DbConfig::new("postgres://user:secretpassword@localhost/test");
    let debug_str = format!("{:?}", config);
    assert!(debug_str.contains("[REDACTED]"));
    assert!(!debug_str.contains("secretpassword"));
    assert!(!debug_str.contains("postgres://"));
    assert!(debug_str.contains("max_connections"));
}

#[test]
fn migration_url_falls_back_and_transaction_preserves_default_cache() {
    let config =
        DbConfig::new("postgres://localhost/app").with_pooling(crate::PoolingMode::Transaction);
    assert_eq!(config.migration_url(), config.database_url());
    assert_eq!(config.statement_cache_capacity(), None);
    let config = config.with_migration_url("postgres://user:secret@direct/app");
    assert_eq!(config.migration_url(), "postgres://user:secret@direct/app");
    assert!(!format!("{config:?}").contains("secret"));
}

// An unreachable address proves the zero-cache check runs before connecting: a
// config error is returned only when no connection was attempted.
const UNREACHABLE: &str = "postgres://user:secretpw@127.0.0.1:1/app";

/// Config that gives up on the dead address after one second.
fn dead(url: &str) -> DbConfig {
    DbConfig::new(url).with_acquire_timeout_secs(1)
}

fn is_cache_config_error(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Configuration(_))
        && error.to_string().contains("statement cache capacity")
        && !error.to_string().contains("secretpw")
}

#[tokio::test]
async fn transaction_pool_rejects_an_explicit_zero_cache_before_connecting() {
    let config = dead(UNREACHABLE)
        .with_pooling(PoolingMode::Transaction)
        .with_statement_cache_capacity(0);
    let error = create_pool(&config).await.expect_err("zero cache");
    assert!(is_cache_config_error(&error), "{error}");
}

#[tokio::test]
async fn transaction_pool_rejects_a_zero_cache_from_the_url() {
    let config = dead(&format!("{UNREACHABLE}?statement-cache-capacity=0"))
        .with_pooling(PoolingMode::Transaction);
    let error = create_pool(&config).await.expect_err("zero url cache");
    assert!(is_cache_config_error(&error), "{error}");
}

#[tokio::test]
async fn an_explicit_cache_overrides_a_zero_url_cache() {
    let config = dead(&format!("{UNREACHABLE}?statement-cache-capacity=0"))
        .with_pooling(PoolingMode::Transaction)
        .with_statement_cache_capacity(25);
    let error = create_pool(&config).await.expect_err("nothing listens");
    assert!(!is_cache_config_error(&error), "{error}");
}

#[tokio::test]
async fn transaction_pool_keeps_the_default_cache_and_session_pool_allows_zero() {
    for config in [
        dead(UNREACHABLE).with_pooling(PoolingMode::Transaction),
        dead(UNREACHABLE)
            .with_pooling(PoolingMode::Session)
            .with_statement_cache_capacity(0),
        dead(&format!("{UNREACHABLE}?statement-cache-capacity=0")),
    ] {
        let error = create_pool(&config).await.expect_err("nothing listens");
        assert!(!is_cache_config_error(&error), "{error}");
    }
}
