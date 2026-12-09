//! [`WebAuthnConfig`] from `[auth]` and `[app.urls]` (feature `config`).

use underlay_config::{AppUrlsSection, AuthSection, SectionError};
use url::Url;

use crate::webauthn::WebAuthnConfig;

impl WebAuthnConfig {
    /// `webauthn_rp_origins`, or when empty the `front_url` and `admin_url`
    /// origins. The first is the primary origin and the rest are additional.
    /// The RP name falls back to the RP ID; `ConfigLoader` fills it from
    /// `app.name`.
    pub fn from_section(auth: &AuthSection, urls: &AppUrlsSection) -> Result<Self, SectionError> {
        let rp_id = auth
            .webauthn_rp_id
            .as_deref()
            .ok_or(SectionError::new("auth.webauthn_rp_id", "required"))?;

        let mut origins = auth.webauthn_rp_origins.clone();
        if origins.is_empty() {
            for url in [&urls.front_url, &urls.admin_url] {
                let Some(url) = url.as_deref().and_then(|url| Url::parse(url).ok()) else {
                    continue;
                };
                let origin = url.origin().ascii_serialization();
                if !origins.contains(&origin) {
                    origins.push(origin);
                }
            }
        }
        let mut origins = origins.into_iter();
        let primary = origins.next().ok_or(SectionError::new(
            "auth.webauthn_rp_origins",
            "set it, or app.urls.front_url or admin_url",
        ))?;

        let name = auth.webauthn_rp_name.as_deref().unwrap_or(rp_id);
        Ok(Self::new(rp_id, primary, name).with_additional_rp_origins(origins))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webauthn::WebAuthnService;

    fn urls() -> AppUrlsSection {
        let mut urls = AppUrlsSection::default();
        urls.front_url = Some("https://acme.example/app".to_owned());
        urls.admin_url = Some("https://admin.acme.example".to_owned());
        urls
    }

    #[test]
    fn empty_origins_use_the_front_and_admin_urls() {
        let mut auth = AuthSection::default();
        auth.webauthn_rp_id = Some("acme.example".to_owned());

        let config = WebAuthnConfig::from_section(&auth, &urls()).expect("config");
        assert_eq!(config.rp_id(), "acme.example");
        assert_eq!(config.rp_origin(), "https://acme.example");
        assert_eq!(
            config.additional_rp_origins(),
            ["https://admin.acme.example"]
        );
        assert_eq!(config.rp_name(), "acme.example");
        WebAuthnService::new(config).expect("the service accepts it");
    }

    #[test]
    fn listed_origins_win() {
        let mut auth = AuthSection::default();
        auth.webauthn_rp_id = Some("admin.acme.example".to_owned());
        auth.webauthn_rp_origins = vec!["https://admin.acme.example".to_owned()];
        auth.webauthn_rp_name = Some("Acme".to_owned());

        let config = WebAuthnConfig::from_section(&auth, &urls()).expect("config");
        assert_eq!(config.rp_origin(), "https://admin.acme.example");
        assert!(config.additional_rp_origins().is_empty());
        assert_eq!(config.rp_name(), "Acme");
    }

    #[test]
    fn rp_id_and_an_origin_are_required() {
        let mut auth = AuthSection::default();
        let error = WebAuthnConfig::from_section(&auth, &urls()).expect_err("no rp id");
        assert_eq!(error.key(), "auth.webauthn_rp_id");

        auth.webauthn_rp_id = Some("acme.example".to_owned());
        let error = WebAuthnConfig::from_section(&auth, &AppUrlsSection::default())
            .expect_err("no origins");
        assert_eq!(error.key(), "auth.webauthn_rp_origins");
    }
}
