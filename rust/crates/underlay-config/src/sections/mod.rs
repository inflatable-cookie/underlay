//! Typed shared sections of the canonical config schema (Contract 031).
//!
//! Every section is read-only data decoded from the config stack: all fields
//! have defaults, unknown keys are errors, an empty string means unset, and
//! the structs are `non_exhaustive` so fields can be added without a break.
//! Secret fields marked "environment only" have no file field.

mod app;
mod auth;
mod server;
mod services;
mod web;

pub use app::{AppInfoSection, AppUrlsSection};
pub use auth::AuthSection;
pub use server::{LoggingSection, ServerSection, TrustedProxyMode};
pub use services::{
    EmailAdapterKind, EmailSection, PostgresPooling, PostgresSection, S3Section, ServicesSection,
    SmtpTlsMode,
};
pub use web::{
    CookiesSection, CorsSection, ErrorTrackingSection, ObservabilitySection, SameSitePolicy,
    WebSection,
};

/// Every table Underlay owns. Anything else belongs to an app namespace.
#[derive(Debug, Clone, Default)]
#[cfg_attr(test, derive(serde::Serialize))]
#[non_exhaustive]
pub struct SharedConfig {
    pub app: AppInfoSection,
    pub server: ServerSection,
    pub logging: LoggingSection,
    pub web: WebSection,
    pub services: ServicesSection,
    pub auth: AuthSection,
    pub observability: ObservabilitySection,
}
