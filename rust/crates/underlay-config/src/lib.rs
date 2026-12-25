//! Typed, layered configuration for Underlay applications.
//!
//! [`ConfigLoader`] reads the canonical schema (Contract 031) into typed
//! shared sections plus one app-owned [`AppSection`], applies the shared
//! environment bindings and refuses unsafe deployments with one report. An app
//! needs no `std::env::var`.
//!
//! [`ConfigStack`] is the lower-level file merger for apps that still own
//! their whole schema.

mod app_table;
mod bindings;
mod constants;
mod decode;
mod discovery;
mod env_authority;
mod env_key;
mod env_reader;
mod error;
mod files;
mod loader;
mod merge;
mod profile;
mod report;
mod retired;
mod secret;
mod section_error;
mod sections;
mod stack;
mod url_shape;
mod validate;

pub use constants::{DEFAULT_CONFIG_DIR, DEFAULT_ENVIRONMENT, DEFAULT_ENV_VAR};
pub use discovery::discover_config_dir;
pub use env_authority::{
    assert_env_keys_declared, check_env_keys_declared, EnvAuthorityParityError,
};
pub use env_key::{EnvKey, EnvKeyKind};
pub use error::ConfigError;
pub use loader::{AppSection, ConfigLoader, Context, Loaded, Service, UndeclaredEnvKey};
pub use report::{ConfigIssue, ConfigReport, Report};
pub use secret::Secret;
pub use section_error::SectionError;
pub use sections::{
    AppInfoSection, AppUrlsSection, AuthSection, CookiesSection, CorsSection, EmailAdapterKind,
    EmailSection, ErrorTrackingSection, LoggingSection, ObservabilitySection, PostgresPooling,
    PostgresSection, S3Section, SameSitePolicy, ServerSection, ServicesSection, SharedConfig,
    SmtpTlsMode, TrustedProxyMode, WebSection,
};
pub use stack::ConfigStack;
pub use underlay_core::{Environment, LogFormat};

#[cfg(test)]
mod tests;
