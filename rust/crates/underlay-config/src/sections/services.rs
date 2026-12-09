use serde::Deserialize;

use crate::Secret;

/// `[services]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct ServicesSection {
    pub postgres: PostgresSection,
    pub email: EmailSection,
    pub s3: S3Section,
}

/// `[services.postgres]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct PostgresSection {
    /// A file may set this only in local-dev; otherwise `DATABASE_URL`.
    pub url: Option<Secret>,
    pub test_url: Option<Secret>,
    /// Environment only: `MIGRATION_DATABASE_URL`.
    #[serde(skip)]
    pub migration_url: Option<Secret>,
    pub pooling: PostgresPooling,
    pub statement_cache_capacity: Option<usize>,
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout_secs: u64,
    pub idle_timeout_secs: u64,
}

impl Default for PostgresSection {
    fn default() -> Self {
        Self {
            url: None,
            test_url: None,
            migration_url: None,
            pooling: PostgresPooling::Session,
            statement_cache_capacity: None,
            max_connections: 10,
            min_connections: 1,
            acquire_timeout_secs: 30,
            idle_timeout_secs: 600,
        }
    }
}

/// PostgreSQL connection pooling mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(rename_all = "lowercase")]
pub enum PostgresPooling {
    #[default]
    Session,
    Transaction,
}

/// `[services.email]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct EmailSection {
    pub adapter: EmailAdapterKind,
    pub default_from: Option<String>,
    pub support_email: Option<String>,
    /// Unset means `app.name`.
    pub app_name: Option<String>,
    /// Unset means `app.urls.front_url`.
    pub app_url: Option<String>,
    pub templates_dir: String,
    pub smtp_host: Option<String>,
    pub smtp_port: u16,
    pub smtp_username: Option<String>,
    pub smtp_tls: SmtpTlsMode,
    pub ses_region: Option<String>,
    pub ses_configuration_set: Option<String>,
    /// Environment only: `SMTP_PASSWORD`.
    #[serde(skip)]
    pub smtp_password: Option<Secret>,
}

impl Default for EmailSection {
    fn default() -> Self {
        Self {
            adapter: EmailAdapterKind::Noop,
            default_from: None,
            support_email: None,
            app_name: None,
            app_url: None,
            templates_dir: "templates/emails".to_owned(),
            smtp_host: None,
            smtp_port: 587,
            smtp_username: None,
            smtp_tls: SmtpTlsMode::Required,
            ses_region: None,
            ses_configuration_set: None,
            smtp_password: None,
        }
    }
}

/// `services.email.adapter`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(rename_all = "lowercase")]
pub enum EmailAdapterKind {
    #[default]
    Noop,
    Smtp,
    Ses,
}

/// `services.email.smtp_tls`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(rename_all = "lowercase")]
pub enum SmtpTlsMode {
    #[default]
    Required,
    Opportunistic,
    None,
}

/// `[services.s3]`: the default bucket. Extra buckets are app-owned.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct S3Section {
    pub bucket: Option<String>,
    pub region: String,
    pub endpoint_url: Option<String>,
    /// Object keys are appended to this, so include the bucket for path style.
    pub public_base_url: Option<String>,
    pub presign_url_base: Option<String>,
    pub path_style: bool,
    pub public_read: bool,
    pub allow_noop: bool,
    /// A file may set this only in local-dev; otherwise env or the SDK chain.
    pub access_key_id: Option<Secret>,
    pub secret_access_key: Option<Secret>,
    /// Environment only: `AWS_SESSION_TOKEN`.
    #[serde(skip)]
    pub session_token: Option<Secret>,
}

impl Default for S3Section {
    fn default() -> Self {
        Self {
            bucket: None,
            region: "us-east-1".to_owned(),
            endpoint_url: None,
            public_base_url: None,
            presign_url_base: None,
            path_style: false,
            public_read: false,
            allow_noop: false,
            access_key_id: None,
            secret_access_key: None,
            session_token: None,
        }
    }
}

impl underlay_core::AwsConfigSource for S3Section {
    fn aws_region(&self) -> &str {
        &self.region
    }

    fn aws_endpoint_url(&self) -> Option<&str> {
        self.endpoint_url.as_deref()
    }

    fn aws_static_credentials(&self) -> Option<(&str, &str, Option<&str>)> {
        Some((
            self.access_key_id.as_ref()?.expose(),
            self.secret_access_key.as_ref()?.expose(),
            self.session_token.as_ref().map(Secret::expose),
        ))
    }
}
