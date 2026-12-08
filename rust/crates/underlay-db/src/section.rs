//! [`DbConfig`] from `[services.postgres]` (feature `config`).

use underlay_config::{PostgresSection, SectionError};

use crate::DbConfig;

impl DbConfig {
    /// Fails when no database URL is configured.
    pub fn from_section(section: &PostgresSection) -> Result<Self, SectionError> {
        let url = section.url.as_ref().ok_or(SectionError::new(
            "services.postgres.url",
            "required; set DATABASE_URL",
        ))?;
        Ok(Self::new(url.expose())
            .with_max_connections(section.max_connections)
            .with_min_connections(section.min_connections)
            .with_acquire_timeout_secs(section.acquire_timeout_secs)
            .with_idle_timeout_secs(section.idle_timeout_secs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_the_url_and_pool_bounds() {
        let mut section = PostgresSection::default();
        section.url = Some("postgres://db/acme".into());
        section.max_connections = 20;
        section.min_connections = 2;
        section.acquire_timeout_secs = 5;
        section.idle_timeout_secs = 50;

        let config = DbConfig::from_section(&section).expect("config");
        assert_eq!(config.database_url(), "postgres://db/acme");
        assert_eq!(config.max_connections(), 20);
        assert_eq!(config.min_connections(), 2);
        assert_eq!(config.acquire_timeout_secs(), 5);
        assert_eq!(config.idle_timeout_secs(), 50);
    }

    #[test]
    fn a_missing_url_is_an_error() {
        let error = DbConfig::from_section(&PostgresSection::default()).expect_err("no url");
        assert_eq!(error.key(), "services.postgres.url");
    }
}
