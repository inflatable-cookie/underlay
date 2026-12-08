use serde::{Deserialize, Deserializer};

/// `[server]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct ServerSection {
    pub host: String,
    pub port: u16,
    pub shutdown_timeout_secs: u64,
    pub trusted_proxy: TrustedProxyMode,
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_owned(),
            port: 3000,
            shutdown_timeout_secs: 15,
            trusted_proxy: TrustedProxyMode::None,
        }
    }
}

/// `server.trusted_proxy`: `none | cloudflare | real-ip | forwarded-for[:hops]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize))]
pub enum TrustedProxyMode {
    #[default]
    None,
    Cloudflare,
    RealIp,
    ForwardedFor {
        hops: usize,
    },
}

impl TrustedProxyMode {
    pub(crate) const EXPECTED: &'static str =
        "expected none, cloudflare, real-ip or forwarded-for[:hops] with hops of at least 1";

    /// Parse the canonical spellings and the aliases `underlay-http` accepts.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        let (mode, hops) = match value.split_once(':') {
            Some((mode, hops)) => (mode, Some(hops.parse::<usize>().ok().filter(|h| *h > 0)?)),
            None => (value.as_str(), None),
        };
        let parsed = match mode {
            "none" | "off" => Self::None,
            "cloudflare" | "cf" => Self::Cloudflare,
            "real-ip" | "x-real-ip" | "realip" => Self::RealIp,
            "forwarded-for" | "x-forwarded-for" | "xff" => {
                return Some(Self::ForwardedFor {
                    hops: hops.unwrap_or(1),
                })
            }
            _ => return None,
        };
        hops.is_none().then_some(parsed)
    }
}

impl<'de> Deserialize<'de> for TrustedProxyMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom(Self::EXPECTED))
    }
}

/// `[logging]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct LoggingSection {
    /// Fallback filter; `RUST_LOG` wins.
    pub level: String,
}

impl Default for LoggingSection {
    fn default() -> Self {
        Self {
            level: "info".to_owned(),
        }
    }
}
