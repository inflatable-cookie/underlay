//! HTTP configs from `[server]`, `[app.urls]` and `[web]` (feature `config`).

use underlay_config::{
    AppUrlsSection, CookiesSection, CorsSection, SameSitePolicy, ServerSection, TrustedProxyMode,
};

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
}

impl AuthCookieConfig {
    /// `[web.cookies]`. The refresh-token lifetime keeps its default; set it
    /// with `with_refresh_token_max_age`. `csrf_protection` is the app's to
    /// wire up.
    pub fn from_section(cookies: &CookiesSection) -> Result<Self, AuthCookieError> {
        let mut config =
            Self::new()
                .with_secure(cookies.secure)
                .with_same_site(match cookies.same_site {
                    SameSitePolicy::Lax => SameSite::Lax,
                    SameSitePolicy::Strict => SameSite::Strict,
                });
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
    fn cookies_map_domain_flags_and_prefix() {
        let mut cookies = CookiesSection::default();
        cookies.domain = Some(".acme.example".to_owned());
        cookies.secure = false;
        cookies.same_site = SameSitePolicy::Strict;
        cookies.prefix = Some("acme_".to_owned());

        let config = AuthCookieConfig::from_section(&cookies).expect("config");
        assert_eq!(config.domain.as_deref(), Some(".acme.example"));
        assert!(!config.secure);
        assert_eq!(config.same_site, SameSite::Strict);
        assert_eq!(config.refresh_token_name(), "acme_refresh_token");

        cookies.domain = Some("bad domain".to_owned());
        assert!(AuthCookieConfig::from_section(&cookies).is_err());
    }
}
