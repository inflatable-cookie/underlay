//! Counting sends and guesses before anything else happens.

use std::net::IpAddr;
use std::time::Duration;

use sqlx::PgConnection;
use underlay_core::secret::HmacSecret;

use super::refusal::{limited, Stop};
use super::types::{Caller, Purpose};
use crate::ratelimit::{PostgresBackend, RateLimitConfig};
use crate::AuthError;

const HOUR: Duration = Duration::from_secs(60 * 60);

/// The counters, and the secret that hides addresses and IPs in their keys.
pub(super) struct Limits {
    pub secret: HmacSecret,
    pub counters: PostgresBackend,
}

/// One hourly count, and the most it may reach.
pub(super) struct Count {
    key: String,
    most: u32,
}

impl Limits {
    /// `what` names the count. Every part of `whose` is hashed.
    pub(super) fn count(&self, what: &str, whose: &[&str], most: u32) -> Count {
        Count {
            key: format!("accounts:{what}:{}", self.hash(what, whose)),
            most,
        }
    }

    /// A keyed hash, as hex.
    pub(super) fn hash(&self, what: &str, whose: &[&str]) -> String {
        RawHex(&self.sign(what, whose)).to_string()
    }

    /// A keyed hash.
    pub(super) fn sign(&self, what: &str, whose: &[&str]) -> [u8; 32] {
        let lengths: Vec<[u8; 8]> = std::iter::once(&what)
            .chain(whose)
            .map(|part| (part.len() as u64).to_be_bytes())
            .collect();
        // Each part follows its length, so no two lists hash the same bytes.
        let parts: Vec<&[u8]> = std::iter::once(&what)
            .chain(whose)
            .zip(&lengths)
            .flat_map(|(part, length)| [length.as_slice(), part.as_bytes()])
            .collect();
        self.secret.sign(&parts)
    }

    /// Take one place in each count, in the order given. The first that is full
    /// stops it, and the ones after are left alone.
    ///
    /// The caller commits whatever this returns. Always give the counts in the
    /// order widest first, so two requests never wait for each other.
    pub(super) async fn take(
        &self,
        conn: &mut PgConnection,
        counts: &[Count],
    ) -> Result<Result<(), Stop>, Stop> {
        for count in counts {
            let limit = RateLimitConfig::new(u64::from(count.most), HOUR);
            let taken = self
                .counters
                .check_and_increment_on(&mut *conn, &count.key, &limit)
                .await
                .map_err(|e| AuthError::Internal(format!("could not count a request: {e}")))?;
            if taken.is_denied() {
                return Ok(Err(limited(taken.reset_after.unwrap_or(HOUR)).into()));
            }
        }
        Ok(Ok(()))
    }
}

struct RawHex<'a>(&'a [u8]);

impl std::fmt::Display for RawHex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// Which counts a public request shares. An optional mailing form has its own, so
/// it can never use up what signing in needs.
pub(super) fn group(purpose: &Purpose) -> &'static str {
    match purpose {
        Purpose::ContactConfirm => "contact",
        _ => "sign_in",
    }
}

/// Where a public request came from, as far as limits go. One IPv6 customer holds
/// at least a /64, so that is one source. Everyone without an IP shares one.
pub(super) fn source(caller: &Caller) -> String {
    match caller.ip.map(|ip| ip.to_canonical()) {
        Some(IpAddr::V4(ip)) => ip.to_string(),
        Some(IpAddr::V6(ip)) => {
            let [a, b, c, d, ..] = ip.segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
        }
        None => {
            tracing::warn!(
                request_id = %caller.request_id,
                "a public request has no IP address, so it shares one limit with all others like it"
            );
            "none".to_string()
        }
    }
}
