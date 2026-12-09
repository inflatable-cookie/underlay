//! HTTP configs from `[server]`, `[app.urls]` and `[web]` (feature `config`).

use underlay_config::{
    AppUrlsSection, AuthSection, CookiesSection, CorsSection, SameSitePolicy, ServerSection,
    TrustedProxyMode,
};
use underlay_observability::Environment;

use crate::cors::try_admin_cors_config;
use crate::{
    AuthCookieConfig, AuthCookieError, CorsConfig, CorsConfigError, HttpServerConfig,
    HttpServerConfigError, SameSite, TrustedProxyConfig,
};

impl HttpServerConfig {
    /// Bind to `server.host` and `server.port`. The public host is that of an
    /// absolute `app.urls.api_base_url`, otherwise `localhost`.
    ///
    /// Unlike `from_env`, the bind address does not change with the
    /// environment: a container needs `HOST` or `server.host` set to
    /// `0.0.0.0`.
    pub fn from_section(
        server: &ServerSection,
        urls: &AppUrlsSection,
    ) -> Result<Self, HttpServerConfigError> {
        let public_host = urls
            .api_base_url
            .as_deref()
            .and_then(|url| url.parse::<http::Uri>().ok())
            .and_then(|uri| uri.host().map(str::to_owned))
            .unwrap_or_else(|| "localhost".to_owned());
        Self::try_new(server.host.clone(), server.port, public_host)
    }
}

impl TrustedProxyConfig {
    /// `server.trusted_proxy`.
    pub fn from_section(server: &ServerSection) -> Self {
        match server.trusted_proxy {
            TrustedProxyMode::None => Self::None,
            TrustedProxyMode::Cloudflare => Self::CloudflareHeader,
            TrustedProxyMode::RealIp => Self::RealIpHeader,
            TrustedProxyMode::ForwardedFor { hops } => Self::ForwardedFor { trusted_hops: hops },
        }
    }
}

impl CorsConfig {
    /// The listed origins with credentials, for cookie-based browser clients.
    /// A lone `*` (local-dev only) allows any origin without credentials.
    pub fn from_section(cors: &CorsSection) -> Result<Self, CorsConfigError> {
        if cors.allowed_origins.iter().any(|origin| origin == "*") {
            return Ok(Self::new().with_any_origin());
        }
        Ok(Self::new()
            .try_with_origins(&cors.allowed_origins)?
            .with_credentials(true))
    }

    /// Canonical admin CORS config from `[web.cors]`.
    ///
    /// Includes the standard admin preflight headers (`x-api-version`,
    /// `x-csrf-token`, `x-auth-token-mode`, `if-match`, `if-none-match`) and
    /// credentials. In local dev, an empty origin list (or `*`) mirrors the
    /// requesting origin.
    pub fn admin_from_section(
        environment: Environment,
        cors: &CorsSection,
    ) -> Result<Self, CorsConfigError> {
        let origins: &[String] =
            if environment.is_local_dev() && cors.allowed_origins.iter().any(|o| o == "*") {
                &[]
            } else {
                &cors.allowed_origins
            };
        try_admin_cors_config(environment, origins)
    }
}

const SECS_PER_DAY: u64 = 24 * 60 * 60;

impl AuthCookieConfig {
    /// `[web.cookies]` and `[auth]`. Derives the refresh-cookie max age from
    /// `auth.jwt_refresh_token_lifetime_days`. `csrf_protection` is the app's
    /// to wire up.
    pub fn from_section(
        cookies: &CookiesSection,
        auth: &AuthSection,
    ) -> Result<Self, AuthCookieError> {
        let refresh_max_age = u64::try_from(auth.jwt_refresh_token_lifetime_days)
            .ok()
            .filter(|days| *days > 0)
            .and_then(|days| days.checked_mul(SECS_PER_DAY))
            .ok_or(AuthCookieError::InvalidValue)?;
        let mut config = Self::new()
            .with_secure(cookies.secure)
            .with_same_site(match cookies.same_site {
                SameSitePolicy::Lax => SameSite::Lax,
                SameSitePolicy::Strict => SameSite::Strict,
            })
            .with_refresh_token_max_age(refresh_max_age);
        if let Some(domain) = &cookies.domain {
            config = config.try_with_domain(domain)?;
        }
        if let Some(prefix) = &cookies.prefix {
            config = config.try_with_cookie_prefix(prefix)?;
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_binds_the_section_and_takes_the_public_host_from_the_api_url() {
        let mut server = ServerSection::default();
        server.host = "0.0.0.0".to_owned();
        server.port = 4100;
        let mut urls = AppUrlsSection::default();

        let config = HttpServerConfig::from_section(&server, &urls).expect("config");
        assert_eq!(config.socket_addr(), "0.0.0.0:4100");
        assert_eq!(config.http_base_url(), "http://localhost:4100");

        urls.api_base_url = Some("https://api.acme.example/v1".to_owned());
        let config = HttpServerConfig::from_section(&server, &urls).expect("config");
        assert_eq!(config.http_base_url(), "http://api.acme.example:4100");

        server.host = "not-an-ip".to_owned();
        assert!(HttpServerConfig::from_section(&server, &urls).is_err());
    }

    #[test]
    fn trusted_proxy_modes_map_one_to_one() {
        let mut server = ServerSection::default();
        for (mode, expected) in [
            (TrustedProxyMode::None, TrustedProxyConfig::None),
            (
                TrustedProxyMode::Cloudflare,
                TrustedProxyConfig::CloudflareHeader,
            ),
            (TrustedProxyMode::RealIp, TrustedProxyConfig::RealIpHeader),
            (
                TrustedProxyMode::ForwardedFor { hops: 2 },
                TrustedProxyConfig::ForwardedFor { trusted_hops: 2 },
            ),
        ] {
            server.trusted_proxy = mode;
            assert_eq!(TrustedProxyConfig::from_section(&server), expected);
        }
    }

    #[test]
    fn cors_allows_listed_origins_with_credentials() {
        let mut cors = CorsSection::default();
        cors.allowed_origins = vec!["https://acme.example".to_owned()];
        let config = CorsConfig::from_section(&cors).expect("config");
        assert_eq!(config.allowed_origins(), ["https://acme.example"]);
        assert!(config.allow_credentials());
        assert!(!config.allow_any_origin());

        cors.allowed_origins = vec!["*".to_owned()];
        let config = CorsConfig::from_section(&cors).expect("config");
        assert!(config.allow_any_origin());
        assert!(!config.allow_credentials());
    }

    #[test]
    fn admin_cors_sets_headers_and_handles_local_dev_mirror() {
        let mut cors = CorsSection::default();
        let local = CorsConfig::admin_from_section(Environment::Local, &cors).expect("local");
        assert!(local.allow_credentials());
        assert!(local.mirror_origin());
        assert!(local
            .allowed_headers()
            .iter()
            .any(|h| h.as_str() == "x-csrf-token"));

        cors.allowed_origins = vec!["*".to_owned()];
        let local_wildcard =
            CorsConfig::admin_from_section(Environment::Local, &cors).expect("local wildcard");
        assert!(local_wildcard.allow_credentials());
        assert!(local_wildcard.mirror_origin());

        cors.allowed_origins = vec!["https://admin.acme.example".to_owned()];
        let prod = CorsConfig::admin_from_section(Environment::Prod, &cors).expect("prod");
        assert!(prod.allow_credentials());
        assert!(!prod.mirror_origin());
        assert_eq!(prod.allowed_origins(), ["https://admin.acme.example"]);
    }

    #[test]
    fn cookies_map_domain_flags_prefix_and_refresh_max_age() {
        let mut cookies = CookiesSection::default();
        cookies.domain = Some(".acme.example".to_owned());
        cookies.secure = false;
        cookies.same_site = SameSitePolicy::Strict;
        cookies.prefix = Some("acme_".to_owned());

        let mut auth = AuthSection::default();
        auth.jwt_refresh_token_lifetime_days = 14;

        let config = AuthCookieConfig::from_section(&cookies, &auth).expect("config");
        assert_eq!(config.domain.as_deref(), Some(".acme.example"));
        assert!(!config.secure);
        assert_eq!(config.same_site, SameSite::Strict);
        assert_eq!(config.refresh_token_name(), "acme_refresh_token");
        assert_eq!(config.refresh_token_max_age(), 14 * 24 * 60 * 60);

        auth.jwt_refresh_token_lifetime_days = 0;
        assert!(AuthCookieConfig::from_section(&cookies, &auth).is_err());

        auth.jwt_refresh_token_lifetime_days = 30;
        cookies.domain = Some("bad domain".to_owned());
        assert!(AuthCookieConfig::from_section(&cookies, &auth).is_err());
    }
}
