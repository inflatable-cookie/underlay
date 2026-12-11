//! [`DbConfig`] from `[services.postgres]` (feature `config`).

use underlay_config::{PostgresPooling, PostgresSection, SectionError};

use crate::{DbConfig, PoolingMode};

impl DbConfig {
    /// Fails when no database URL is configured.
    pub fn from_section(section: &PostgresSection) -> Result<Self, SectionError> {
        let url = section.url.as_ref().ok_or(SectionError::new(
            "services.postgres.url",
            "required; set DATABASE_URL",
        ))?;
        if section.pooling == PostgresPooling::Transaction
            && section.statement_cache_capacity == Some(0)
        {
            return Err(SectionError::new(
                "services.postgres.statement_cache_capacity",
                "must be greater than 0 with transaction pooling",
            ));
        }
        let mut config = Self::new(url.expose())
            .with_pooling(match section.pooling {
                PostgresPooling::Session => PoolingMode::Session,
                PostgresPooling::Transaction => PoolingMode::Transaction,
            })
            .with_max_connections(section.max_connections)
            .with_min_connections(section.min_connections)
            .with_acquire_timeout_secs(section.acquire_timeout_secs)
            .with_idle_timeout_secs(section.idle_timeout_secs);
        if let Some(url) = &section.migration_url {
            config = config.with_migration_url(url.expose());
        }
        if let Some(capacity) = section.statement_cache_capacity {
            config = config.with_statement_cache_capacity(capacity);
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_the_url_and_pool_bounds() {
        let mut section = PostgresSection::default();
        section.url = Some("postgres://db/acme".into());
        section.migration_url = Some("postgres://direct/acme".into());
        section.pooling = PostgresPooling::Transaction;
        section.statement_cache_capacity = Some(42);
        section.max_connections = 20;
        section.min_connections = 2;
        section.acquire_timeout_secs = 5;
        section.idle_timeout_secs = 50;

        let config = DbConfig::from_section(&section).expect("config");
        assert_eq!(config.database_url(), "postgres://db/acme");
        assert_eq!(config.migration_url(), "postgres://direct/acme");
        assert_eq!(config.pooling(), PoolingMode::Transaction);
        assert_eq!(config.statement_cache_capacity(), Some(42));
        assert_eq!(config.max_connections(), 20);
        assert_eq!(config.min_connections(), 2);
        assert_eq!(config.acquire_timeout_secs(), 5);
        assert_eq!(config.idle_timeout_secs(), 50);
    }

    #[test]
    fn a_zero_cache_with_transaction_pooling_is_a_secret_free_error() {
        let mut section = PostgresSection::default();
        section.url = Some("postgres://user:hunter2@db/acme".into());
        section.pooling = PostgresPooling::Transaction;
        section.statement_cache_capacity = Some(0);

        let error = DbConfig::from_section(&section).expect_err("zero cache");
        assert_eq!(error.key(), "services.postgres.statement_cache_capacity");
        assert!(!format!("{error:?} {error}").contains("hunter2"));

        section.pooling = PostgresPooling::Session;
        DbConfig::from_section(&section).expect("session pooling allows zero");
        section.pooling = PostgresPooling::Transaction;
        section.statement_cache_capacity = Some(1);
        DbConfig::from_section(&section).expect("positive cache");
    }

    #[test]
    fn a_missing_url_is_an_error() {
        let error = DbConfig::from_section(&PostgresSection::default()).expect_err("no url");
        assert_eq!(error.key(), "services.postgres.url");
    }
}
