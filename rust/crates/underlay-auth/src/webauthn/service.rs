mod core;
mod encoding;
mod http;
mod storage;

use crate::AuthResult;
use url::Url;
use webauthn_rs::prelude::{Webauthn, WebauthnBuilder};

use crate::webauthn::{WebAuthnConfig, WebAuthnError};

#[derive(Debug, Clone)]
pub struct WebAuthnService {
    pub(crate) inner: Webauthn,
}

impl WebAuthnService {
    pub fn new(config: WebAuthnConfig) -> AuthResult<Self> {
        let origin = Url::parse(config.rp_origin()).map_err(|_| WebAuthnError::InvalidConfig)?;

        let mut builder = WebauthnBuilder::new(config.rp_id(), &origin)
            .map_err(|_| WebAuthnError::InvalidConfig)?
            .rp_name(config.rp_name());

        let mut origins = vec![origin.clone()];
        for additional in config.additional_rp_origins() {
            let additional = Url::parse(additional).map_err(|_| WebAuthnError::InvalidConfig)?;
            let host = additional.host_str().ok_or(WebAuthnError::InvalidConfig)?;
            let on_rp = host == config.rp_id()
                || host
                    .strip_suffix(config.rp_id())
                    .is_some_and(|prefix| prefix.ends_with('.'));
            let local = host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback());
            if !on_rp || !(additional.scheme() == "https" || additional.scheme() == "http" && local)
            {
                return Err(WebAuthnError::InvalidConfig.into());
            }
            if !origins.contains(&additional) {
                builder = builder.append_allowed_origin(&additional);
                origins.push(additional);
            }
        }

        let inner = builder.build().map_err(|_| WebAuthnError::InvalidConfig)?;

        Ok(Self { inner })
    }
}
