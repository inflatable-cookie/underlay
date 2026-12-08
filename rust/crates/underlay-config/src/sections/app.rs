use serde::Deserialize;

/// `[app]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct AppInfoSection {
    pub name: Option<String>,
    /// App-owned top-level tables.
    pub namespaces: Vec<String>,
    /// Dev-profile URL roles (`api`, `front`, `admin`) that must arrive together.
    pub profile_roles: Vec<String>,
    pub urls: AppUrlsSection,
}

/// `[app.urls]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct AppUrlsSection {
    /// Absolute URL, or root-relative such as `/api`.
    pub api_base_url: Option<String>,
    pub front_url: Option<String>,
    pub admin_url: Option<String>,
    pub api_version: Option<String>,
    /// Empty means `[api_version]`.
    pub supported_versions: Vec<String>,
}
