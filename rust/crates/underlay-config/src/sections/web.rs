use serde::Deserialize;

use crate::Secret;

/// `[web]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct WebSection {
    pub cors: CorsSection,
    pub cookies: CookiesSection,
}

/// `[web.cors]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct CorsSection {
    pub allowed_origins: Vec<String>,
}

/// `[web.cookies]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct CookiesSection {
    pub domain: Option<String>,
    pub secure: bool,
    pub same_site: SameSitePolicy,
    pub prefix: Option<String>,
    pub csrf_protection: bool,
}

impl Default for CookiesSection {
    fn default() -> Self {
        Self {
            domain: None,
            secure: true,
            same_site: SameSitePolicy::Lax,
            prefix: None,
            csrf_protection: true,
        }
    }
}

/// `web.cookies.same_site`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(rename_all = "lowercase")]
pub enum SameSitePolicy {
    #[default]
    Lax,
    Strict,
}

/// `[observability]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct ObservabilitySection {
    pub error_tracking: ErrorTrackingSection,
}

/// `[observability.error_tracking]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct ErrorTrackingSection {
    /// The app validates adapter names.
    pub adapter: Option<String>,
    pub public_ingest: Option<String>,
    pub connect_origin: Option<String>,
    /// Browser-public by design.
    pub public_auth: Option<String>,
    pub release: Option<String>,
    /// Environment only: `ERROR_TRACKING_DSN`.
    #[serde(skip)]
    pub dsn: Option<Secret>,
    /// Environment only: `ERROR_TRACKING_AUTH`.
    #[serde(skip)]
    pub auth: Option<Secret>,
}
