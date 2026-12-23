//! Postmark webhooks.

use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::{Choice, ConstantTimeEq};
use uuid::Uuid;

use crate::deliver::MESSAGE_ID_FIELD;
use crate::error::{EmailError, EmailResult};
use crate::events::{recipient, time, EventKind, EventRefused, ProviderEvent};

const MIN_PASSWORD: usize = 24;

/// Checks and translates Postmark webhooks.
///
/// Postmark does not sign them, so the webhook's URL must be HTTPS and carry a
/// name and password, which Postmark sends as HTTP basic authentication.
#[derive(Clone)]
pub struct PostmarkEvents(Vec<[u8; 32]>);

impl PostmarkEvents {
    /// # Errors
    ///
    /// Refuses a password shorter than 24 characters, without quoting it.
    pub fn new(name: &str, password: &str) -> EmailResult<Self> {
        Self(Vec::new()).also_accept(name, password)
    }

    /// Accept a second pair while the webhook is being changed from one to the
    /// other.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn also_accept(mut self, name: &str, password: &str) -> EmailResult<Self> {
        if password.len() < MIN_PASSWORD {
            return Err(EmailError::ConfigError(
                "the Postmark webhook password must be at least 24 characters".into(),
            ));
        }
        self.0.push(digest(&format!("{name}:{password}")));
        Ok(self)
    }

    /// `authorization` is the request's `Authorization` header.
    ///
    /// A kind we do not use gives no events.
    ///
    /// # Errors
    ///
    /// Answer with [`EventRefused::status`].
    pub fn read(
        &self,
        authorization: Option<&str>,
        body: &[u8],
    ) -> Result<Vec<ProviderEvent>, EventRefused> {
        if !self.genuine(authorization) {
            return Err(EventRefused::NotGenuine);
        }
        let event: Value = serde_json::from_slice(body).map_err(|_| EventRefused::Unreadable)?;
        let text = |name: &str| event[name].as_str();
        let missing = EventRefused::Unreadable;

        let (kind, key, address, at) = match text("RecordType") {
            Some("Bounce" | "SpamComplaint") => {
                let kind = match text("Type").ok_or(missing)? {
                    "HardBounce" | "BadEmailAddress" => EventKind::HardBounce,
                    "SpamComplaint" => EventKind::Complaint,
                    "Unsubscribe" => EventKind::Unsubscribed,
                    "ManuallyDeactivated" => EventKind::ProviderBlocked,
                    _ => EventKind::SoftBounce,
                };
                let id = event["ID"].as_i64().ok_or(missing)?;
                (kind, format!("bounce\0{id}"), "Email", "BouncedAt")
            }
            Some("Delivery") => {
                let parts = ["MessageID", "Recipient", "DeliveredAt"].map(text);
                let [Some(id), Some(to), Some(at)] = parts else {
                    return Err(missing);
                };
                (
                    EventKind::Delivered,
                    format!("delivery\0{id}\0{to}\0{at}"),
                    "Recipient",
                    "DeliveredAt",
                )
            }
            Some("SubscriptionChange") => {
                let parts = ["MessageStream", "Recipient", "ChangedAt"].map(text);
                let [Some(stream), Some(to), Some(at)] = parts else {
                    return Err(missing);
                };
                let stopped = event["SuppressSending"].as_bool().ok_or(missing)?;
                let kind = match (stopped, text("SuppressionReason")) {
                    (false, _) => EventKind::ProviderUnblocked,
                    (true, Some("HardBounce")) => EventKind::HardBounce,
                    (true, Some("SpamComplaint")) => EventKind::Complaint,
                    (true, _) => EventKind::Unsubscribed,
                };
                (
                    kind,
                    format!("subscription\0{stream}\0{to}\0{at}\0{stopped}"),
                    "Recipient",
                    "ChangedAt",
                )
            }
            Some(_) => return Ok(Vec::new()),
            None => return Err(missing),
        };

        let ours = event["Metadata"][MESSAGE_ID_FIELD]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok());
        Ok(vec![ProviderEvent::new("postmark", kind, key, body)
            .with_message_id(ours)
            .with_provider_message_id(text("MessageID").map(str::to_owned))
            .with_recipient(text(address).and_then(recipient))
            .with_occurred_at(time(&event[at]))])
    }

    fn genuine(&self, authorization: Option<&str>) -> bool {
        let Some((scheme, encoded)) = authorization.and_then(|value| value.split_once(' ')) else {
            return false;
        };
        let Ok(given) = STANDARD.decode(encoded.trim()) else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("basic") {
            return false;
        }
        let given: [u8; 32] = Sha256::digest(&given).into();
        // Look at every pair, so the time taken says nothing about which matched.
        let matched = self.0.iter().fold(Choice::from(0), |matched, pair| {
            matched | pair[..].ct_eq(&given[..])
        });
        matched.into()
    }
}

fn digest(pair: &str) -> [u8; 32] {
    Sha256::digest(pair.as_bytes()).into()
}

impl fmt::Debug for PostmarkEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PostmarkEvents([REDACTED])")
    }
}

#[cfg(test)]
#[path = "../tests/adapters/postmark_events_tests.rs"]
mod tests;
