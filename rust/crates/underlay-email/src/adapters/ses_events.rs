//! SES events, which arrive through an SNS topic.
//!
//! Anyone with an AWS account can publish a validly signed message from a topic
//! of their own, so a signature alone proves nothing. The topic must be ours.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use reqwest::redirect;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;
use webpki::{aws_lc_rs as algorithms, EndEntityCert, KeyUsage};
use x509_parser::extensions::{GeneralName, ParsedExtension};
use x509_parser::prelude::FromDer;

use crate::deliver::MESSAGE_ID_FIELD;
use crate::error::{EmailError, EmailResult};
use crate::events::{recipient, time, EventKind, EventRefused, ProviderEvent};

/// SNS retries a delivery for an hour, with the time it was first published.
const MAX_AGE_SECONDS: i64 = 75 * 60;
/// How far ahead of ours AWS's clock may be.
const MAX_AHEAD_SECONDS: i64 = 5 * 60;
const FETCH_TIME: Duration = Duration::from_secs(5);
const MAX_CERTIFICATE_BYTES: usize = 64 * 1024;
const MAX_CACHED: usize = 16;
/// Certificates between SNS's own and a root.
const MAX_ISSUERS: usize = 3;

/// Checks and translates the events SES publishes to our own SNS topics.
///
/// Each topic must use `SignatureVersion` 2. Version 1 signs with SHA-1, for
/// which someone can make two messages that share a signature.
pub struct SesEvents {
    topics: Vec<String>,
    roots: Vec<TrustAnchor<'static>>,
    fetch: Arc<dyn Fetch>,
    certificates: Mutex<HashMap<String, Arc<Vec<CertificateDer<'static>>>>>,
}

/// A genuine message from one of our topics.
#[derive(Debug)]
pub enum SesNotice {
    /// None, for a kind we do not use.
    Events(Vec<ProviderEvent>),
    /// AWS asks us to confirm the topic. Pass it to [`SesEvents::confirm`].
    Subscribe(SnsSubscription),
}

/// A genuine request to confirm one of our own topics.
pub struct SnsSubscription(String);

impl fmt::Debug for SnsSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The URL holds a token.
        f.write_str("SnsSubscription([REDACTED])")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Envelope {
    #[serde(rename = "Type")]
    kind: String,
    message_id: String,
    topic_arn: String,
    message: String,
    timestamp: String,
    signature_version: String,
    signature: String,
    #[serde(rename = "SigningCertURL")]
    signing_cert_url: String,
    subject: Option<String>,
    token: Option<String>,
    #[serde(rename = "SubscribeURL")]
    subscribe_url: Option<String>,
}

impl Envelope {
    /// The text AWS signs: names and values, each on a line, in this order.
    fn signed_text(&self) -> Option<String> {
        let mut parts = vec![("Message", &self.message), ("MessageId", &self.message_id)];
        match self.kind.as_str() {
            "Notification" => {
                parts.extend(self.subject.as_ref().map(|subject| ("Subject", subject)));
                parts.push(("Timestamp", &self.timestamp));
            }
            "SubscriptionConfirmation" | "UnsubscribeConfirmation" => {
                parts.push(("SubscribeURL", self.subscribe_url.as_ref()?));
                parts.push(("Timestamp", &self.timestamp));
                parts.push(("Token", self.token.as_ref()?));
            }
            _ => return None,
        }
        parts.extend([("TopicArn", &self.topic_arn), ("Type", &self.kind)]);
        Some(
            parts
                .into_iter()
                .map(|(name, value)| format!("{name}\n{value}\n"))
                .collect(),
        )
    }
}

impl SesEvents {
    /// `topics` are the ARNs of our own topics. Nothing else is read.
    ///
    /// # Errors
    ///
    /// Refuses an empty list, and anything that is not an SNS topic's ARN.
    pub fn new(topics: Vec<String>) -> EmailResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(FETCH_TIME)
            .redirect(redirect::Policy::none())
            .build()
            .map_err(|_| EmailError::ConfigError("could not build the HTTP client".into()))?;
        Self::build(
            topics,
            webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            Arc::new(Http(client)),
        )
    }

    fn build(
        topics: Vec<String>,
        roots: Vec<TrustAnchor<'static>>,
        fetch: Arc<dyn Fetch>,
    ) -> EmailResult<Self> {
        let topic = |arn: &String| {
            let parts: Vec<_> = arn.split(':').collect();
            parts.len() == 6
                && parts[0] == "arn"
                && parts[2] == "sns"
                && parts.iter().all(|part| !part.is_empty())
        };
        if topics.is_empty() || !topics.iter().all(topic) {
            return Err(EmailError::ConfigError(
                "SES events need the ARN of each of your own SNS topics".into(),
            ));
        }
        Ok(Self {
            topics,
            roots,
            fetch,
            certificates: Mutex::default(),
        })
    }

    /// Check a request body from SNS and read what is in it.
    ///
    /// # Errors
    ///
    /// Answer with [`EventRefused::status`].
    pub async fn read(&self, body: &[u8]) -> Result<SesNotice, EventRefused> {
        self.read_at(body, Utc::now()).await
    }

    async fn read_at(&self, body: &[u8], now: DateTime<Utc>) -> Result<SesNotice, EventRefused> {
        let refused = EventRefused::NotGenuine;
        let envelope: Envelope = serde_json::from_slice(body).map_err(|_| refused)?;
        // Before fetching anything, so a stranger cannot make us fetch.
        if envelope.signature_version != "2" || !self.topics.contains(&envelope.topic_arn) {
            return Err(refused);
        }
        let signed = envelope.signed_text().ok_or(refused)?;
        let signature = STANDARD.decode(&envelope.signature).map_err(|_| refused)?;
        let host = certificate_host(&envelope.signing_cert_url).ok_or(refused)?;
        let chain = self
            .certificates(&envelope.signing_cert_url, host, now)
            .await?;
        self.verify(&chain, host, now)
            .and_then(|certificate| {
                certificate
                    .verify_signature(
                        algorithms::RSA_PKCS1_2048_8192_SHA256,
                        signed.as_bytes(),
                        &signature,
                    )
                    .ok()
            })
            .ok_or(refused)?;

        let sent: DateTime<Utc> = envelope.timestamp.parse().map_err(|_| refused)?;
        let age = (now - sent).num_seconds();
        if !(-MAX_AHEAD_SECONDS..=MAX_AGE_SECONDS).contains(&age) {
            return Err(EventRefused::TooOld);
        }

        match envelope.kind.as_str() {
            "Notification" => events(&envelope.message).map(SesNotice::Events),
            "SubscriptionConfirmation" => {
                let url = envelope.subscribe_url.ok_or(refused)?;
                sns_host(&url).ok_or(refused)?;
                Ok(SesNotice::Subscribe(SnsSubscription(url)))
            }
            _ => Ok(SesNotice::Events(Vec::new())),
        }
    }

    /// Tell AWS that this topic may send to us.
    ///
    /// # Errors
    ///
    /// [`EventRefused::Unavailable`] if AWS did not answer. It asks again.
    pub async fn confirm(&self, subscription: SnsSubscription) -> Result<(), EventRefused> {
        self.fetch
            .get(&subscription.0)
            .await
            .map(drop)
            .map_err(|_| EventRefused::Unavailable)
    }

    /// The signing certificate and its issuers, checked when they are fetched and
    /// again each time they are used.
    async fn certificates(
        &self,
        url: &str,
        host: &str,
        now: DateTime<Utc>,
    ) -> Result<Arc<Vec<CertificateDer<'static>>>, EventRefused> {
        let kept = self.kept().get(url).cloned();
        if let Some(chain) = kept {
            if self.verify(&chain, host, now).is_some() {
                return Ok(chain);
            }
        }
        let pem = self.fetch.get(url).await?;
        let mut chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&pem)
            .collect::<Result<_, _>>()
            .map_err(|_| EventRefused::NotGenuine)?;
        // The file may hold only the certificate itself. It then says where its
        // issuer is, and the check below decides whether to believe it.
        for _ in 0..MAX_ISSUERS {
            if self.verify(&chain, host, now).is_some() {
                break;
            }
            let Some(issuer) = chain.last().and_then(issuer_url) else {
                break;
            };
            let der = self.fetch.get(&issuer).await?;
            chain.push(CertificateDer::from(der));
        }
        if self.verify(&chain, host, now).is_none() {
            return Err(EventRefused::NotGenuine);
        }
        let chain = Arc::new(chain);
        let mut kept = self.kept();
        if kept.len() >= MAX_CACHED {
            kept.clear();
        }
        kept.insert(url.to_owned(), chain.clone());
        Ok(chain)
    }

    fn kept(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Vec<CertificateDer<'static>>>>> {
        // Nothing panics while holding it, and a cache is safe to go on using.
        self.certificates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The certificate, if it leads to a root we trust, is in date and is SNS's.
    fn verify<'a>(
        &self,
        chain: &'a [CertificateDer<'static>],
        host: &str,
        now: DateTime<Utc>,
    ) -> Option<EndEntityCert<'a>> {
        let (own, issuers) = chain.split_first()?;
        let certificate = EndEntityCert::try_from(own).ok()?;
        let now = Duration::from_secs(u64::try_from(now.timestamp()).ok()?);
        certificate
            .verify_for_usage(
                &[
                    algorithms::RSA_PKCS1_2048_8192_SHA256,
                    algorithms::RSA_PKCS1_2048_8192_SHA384,
                    algorithms::RSA_PKCS1_3072_8192_SHA384,
                    algorithms::ECDSA_P256_SHA256,
                    algorithms::ECDSA_P384_SHA384,
                ],
                &self.roots,
                issuers,
                UnixTime::since_unix_epoch(now),
                KeyUsage::server_auth(),
                None,
                None,
            )
            .ok()?;
        ["sns.amazonaws.com", host]
            .into_iter()
            .filter_map(|name| ServerName::try_from(name).ok())
            .any(|name| certificate.verify_is_valid_for_subject_name(&name).is_ok())
            .then_some(certificate)
    }
}

impl fmt::Debug for SesEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SesEvents")
            .field("topics", &self.topics)
            .finish_non_exhaustive()
    }
}

/// The host of an HTTPS URL at AWS SNS, such as `sns.eu-west-1.amazonaws.com`.
///
/// A bucket named `sns` has a host that looks close to this, so the region must
/// look like a region.
fn sns_host(url: &str) -> Option<&str> {
    let (host, _) = url.strip_prefix("https://")?.split_once('/')?;
    let region = host.strip_prefix("sns.").and_then(|rest| {
        rest.strip_suffix(".amazonaws.com")
            .or_else(|| rest.strip_suffix(".amazonaws.com.cn"))
    })?;
    let mut parts: Vec<_> = region.split('-').collect();
    let number = parts.pop()?;
    let words = parts.len() >= 2
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase()));
    let number = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
    (words && number).then_some(host)
}

fn certificate_host(url: &str) -> Option<&str> {
    let host = sns_host(url)?;
    let file = url
        .strip_prefix("https://")?
        .strip_prefix(host)?
        .strip_prefix("/SimpleNotificationService-")?
        .strip_suffix(".pem")?;
    (!file.is_empty() && file.bytes().all(|byte| byte.is_ascii_alphanumeric())).then_some(host)
}

/// Where a certificate says its issuer's certificate is, if Amazon serves it.
fn issuer_url(certificate: &CertificateDer<'_>) -> Option<String> {
    let (_, certificate) = x509_parser::certificate::X509Certificate::from_der(certificate).ok()?;
    certificate.extensions().iter().find_map(|extension| {
        let ParsedExtension::AuthorityInfoAccess(access) = extension.parsed_extension() else {
            return None;
        };
        access.accessdescs.iter().find_map(|description| {
            // Object 1.3.6.1.5.5.7.48.2 is "CA issuers".
            let GeneralName::URI(url) = description.access_location else {
                return None;
            };
            let host = url
                .strip_prefix("http://")
                .or_else(|| url.strip_prefix("https://"))?
                .split_once('/')?
                .0;
            (description.access_method.to_id_string() == "1.3.6.1.5.5.7.48.2"
                && host.ends_with(".amazontrust.com")
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')))
            .then(|| url.to_owned())
        })
    })
}

/// A plain GET, so tests can stand in for AWS.
#[async_trait]
trait Fetch: Send + Sync {
    async fn get(&self, url: &str) -> Result<Vec<u8>, EventRefused>;
}

struct Http(reqwest::Client);

#[async_trait]
impl Fetch for Http {
    async fn get(&self, url: &str) -> Result<Vec<u8>, EventRefused> {
        let unavailable = |_| EventRefused::Unavailable;
        let mut response = self.0.get(url).send().await.map_err(unavailable)?;
        match response.status().as_u16() {
            200 => {}
            // AWS has no such file, so whoever named it was not AWS.
            400 | 403 | 404 | 410 => return Err(EventRefused::NotGenuine),
            _ => return Err(EventRefused::Unavailable),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unavailable)? {
            if body.len() + chunk.len() > MAX_CERTIFICATE_BYTES {
                return Err(EventRefused::NotGenuine);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// SES calls the field `eventType` when a configuration set publishes the event,
/// and `notificationType` when the sender's own feedback setting does.
fn events(message: &str) -> Result<Vec<ProviderEvent>, EventRefused> {
    let unreadable = EventRefused::Unreadable;
    // AWS sends a line of plain text when the topic is first connected.
    if message.starts_with("Successfully validated SNS topic") {
        return Ok(Vec::new());
    }
    let event: Value = serde_json::from_str(message).map_err(|_| unreadable)?;
    let kind = event["eventType"]
        .as_str()
        .or_else(|| event["notificationType"].as_str())
        .ok_or(unreadable)?;
    let mail = &event["mail"];
    let id = mail["messageId"].as_str().ok_or(unreadable)?;

    let on_a_list = |subtype: &Value| {
        matches!(
            subtype.as_str(),
            Some(
                "Suppressed"
                    | "OnAccountSuppressionList"
                    | "OnTenantSuppressionList"
                    | "EmailValidationSuppressed"
            )
        )
    };
    let (kind, key, recipients, at) = match kind {
        "Bounce" => {
            let bounce = &event["bounce"];
            let kind = match bounce["bounceType"].as_str() {
                Some("Permanent") if on_a_list(&bounce["bounceSubType"]) => {
                    EventKind::ProviderBlocked
                }
                Some("Permanent") => EventKind::HardBounce,
                _ => EventKind::SoftBounce,
            };
            let feedback = bounce["feedbackId"].as_str().ok_or(unreadable)?;
            (
                kind,
                format!("bounce\0{feedback}"),
                &bounce["bouncedRecipients"],
                &bounce["timestamp"],
            )
        }
        "Complaint" => {
            let complaint = &event["complaint"];
            if complaint["complaintFeedbackType"].as_str() == Some("not-spam") {
                return Ok(Vec::new());
            }
            let kind = if on_a_list(&complaint["complaintSubType"]) {
                EventKind::ProviderBlocked
            } else {
                EventKind::Complaint
            };
            let feedback = complaint["feedbackId"].as_str().ok_or(unreadable)?;
            (
                kind,
                format!("complaint\0{feedback}"),
                &complaint["complainedRecipients"],
                &complaint["timestamp"],
            )
        }
        "Delivery" => (
            EventKind::Delivered,
            format!("delivery\0{id}"),
            &event["delivery"]["recipients"],
            &event["delivery"]["timestamp"],
        ),
        // SES took the message, then found a virus in it and dropped it.
        "Reject" => (
            EventKind::ProviderBlocked,
            format!("reject\0{id}"),
            &mail["destination"],
            &mail["timestamp"],
        ),
        _ => return Ok(Vec::new()),
    };

    let ours = mail["tags"][MESSAGE_ID_FIELD][0]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok());
    let recipients = recipients.as_array().ok_or(unreadable)?;
    Ok(recipients
        .iter()
        .filter_map(|entry| entry.as_str().or_else(|| entry["emailAddress"].as_str()))
        .map(|to| {
            ProviderEvent::new("ses", kind, format!("{key}\0{to}"), message)
                .with_message_id(ours)
                .with_provider_message_id(Some(id.to_owned()))
                .with_recipient(recipient(to))
                .with_occurred_at(time(at))
        })
        .collect())
}

#[cfg(test)]
#[path = "../tests/adapters/ses_events_tests.rs"]
mod tests;
