//! Resend webhooks. Resend sends through the SMTP adapter.

use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha2::Sha256;
use uuid::Uuid;

use crate::deliver::MESSAGE_ID_FIELD;
use crate::error::{EmailError, EmailResult};
use crate::events::{recipient, time, EventKind, EventRefused, ProviderEvent};

/// How far the signed time may be from ours, either way. Each delivery is signed
/// when it is made, so a late retry is not old.
const TOLERANCE_SECONDS: i64 = 300;

/// Checks and translates Resend webhooks.
#[derive(Clone)]
pub struct ResendEvents(Vec<Vec<u8>>);

impl ResendEvents {
    /// `secret` is the webhook's signing secret, starting `whsec_`.
    ///
    /// # Errors
    ///
    /// Refuses anything else, without quoting it.
    pub fn new(secret: &str) -> EmailResult<Self> {
        Self(Vec::new()).also_accept(secret)
    }

    /// Accept a second secret while it is being changed.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn also_accept(mut self, secret: &str) -> EmailResult<Self> {
        let key = secret
            .trim()
            .strip_prefix("whsec_")
            .and_then(|key| STANDARD.decode(key).ok())
            .filter(|key| key.len() >= 24)
            .ok_or_else(|| {
                EmailError::ConfigError("the Resend signing secret is not valid".into())
            })?;
        self.0.push(key);
        Ok(self)
    }

    /// The three headers are `svix-id`, `svix-timestamp` and `svix-signature`.
    /// `body` must be the bytes as they came.
    ///
    /// A kind we do not use gives no events.
    ///
    /// # Errors
    ///
    /// Answer with [`EventRefused::status`].
    pub fn read(
        &self,
        id: Option<&str>,
        timestamp: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<Vec<ProviderEvent>, EventRefused> {
        self.read_at(id, timestamp, signature, body, Utc::now())
    }

    fn read_at(
        &self,
        id: Option<&str>,
        timestamp: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> Result<Vec<ProviderEvent>, EventRefused> {
        let (Some(id), Some(timestamp), Some(signature)) = (id, timestamp, signature) else {
            return Err(EventRefused::NotGenuine);
        };
        if id.is_empty() || !self.genuine(id, timestamp, signature, body) {
            return Err(EventRefused::NotGenuine);
        }
        let signed: i64 = timestamp.parse().map_err(|_| EventRefused::NotGenuine)?;
        if (now.timestamp() - signed).abs() > TOLERANCE_SECONDS {
            return Err(EventRefused::TooOld);
        }

        let event: Value = serde_json::from_slice(body).map_err(|_| EventRefused::Unreadable)?;
        let data = &event["data"];
        let kind = match event["type"].as_str() {
            Some("email.delivered") => EventKind::Delivered,
            Some("email.complained") => EventKind::Complaint,
            Some("email.suppressed") => EventKind::ProviderBlocked,
            Some("email.bounced") => {
                match (
                    data["bounce"]["type"].as_str(),
                    data["bounce"]["subType"].as_str(),
                ) {
                    (Some("Permanent"), Some("Suppressed" | "OnAccountSuppressionList")) => {
                        EventKind::ProviderBlocked
                    }
                    (Some("Permanent"), _) => EventKind::HardBounce,
                    _ => EventKind::SoftBounce,
                }
            }
            Some(_) => return Ok(Vec::new()),
            None => return Err(EventRefused::Unreadable),
        };
        let ours = our_message_id(data);
        let to = data["to"].as_array().ok_or(EventRefused::Unreadable)?;
        Ok(to
            .iter()
            .filter_map(Value::as_str)
            .map(|to| {
                ProviderEvent::new("smtp", kind, format!("{id}\0{to}"), body)
                    .with_message_id(ours)
                    .with_provider_message_id(data["email_id"].as_str().map(str::to_owned))
                    .with_recipient(recipient(to))
                    .with_occurred_at(time(&event["created_at"]))
            })
            .collect())
    }

    fn genuine(&self, id: &str, timestamp: &str, signature: &str, body: &[u8]) -> bool {
        signature
            .split(' ')
            .filter_map(|part| part.strip_prefix("v1,"))
            .filter_map(|part| STANDARD.decode(part).ok())
            .any(|given| {
                self.0.iter().any(|key| {
                    let mut mac = Hmac::<Sha256>::new_from_slice(key)
                        .expect("HMAC takes a key of any length");
                    for part in [id.as_bytes(), b".", timestamp.as_bytes(), b".", body] {
                        mac.update(part);
                    }
                    mac.verify_slice(&given).is_ok()
                })
            })
    }
}

/// Our ID, from the header we set or the Message-ID made from it.
fn our_message_id(data: &Value) -> Option<Uuid> {
    let header = data["headers"].as_array().and_then(|headers| {
        headers
            .iter()
            .find(|header| {
                header["name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(MESSAGE_ID_FIELD))
            })
            .and_then(|header| header["value"].as_str())
    });
    header
        .or_else(|| {
            data["message_id"]
                .as_str()
                .map(|id| id.trim_matches(['<', '>']))
                .and_then(|id| id.strip_suffix("@underlay"))
        })
        .and_then(|id| Uuid::parse_str(id).ok())
}

impl fmt::Debug for ResendEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResendEvents([REDACTED])")
    }
}

#[cfg(test)]
#[path = "../tests/adapters/resend_events_tests.rs"]
mod tests;
