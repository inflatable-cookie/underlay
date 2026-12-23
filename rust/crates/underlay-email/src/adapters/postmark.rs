//! Postmark HTTP adapter.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, RETRY_AFTER};
use reqwest::{redirect, retry, Client, StatusCode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::adapter::EmailAdapter;
use crate::deliver::{
    AdapterSupport, DeliveryOutcome, MailAccount, MessageKind, MessageLookup,
    OutcomeReason, OutgoingEmail, StreamCheck, MESSAGE_ID_FIELD, PROVIDER_CALL_TIME,
};
use crate::error::{EmailError, EmailResult};
use crate::events::{clean_provider_id, recipient, ProviderStop, ProviderStopReason, ProviderStops};
use crate::types::{Email, EmailAddress, SendResult};

const DEFAULT_BASE_URL: &str = "https://api.postmarkapp.com";
const TOKEN_HEADER: &str = "x-postmark-server-token";

const MAX_REPLY_BYTES: usize = 64 * 1024;
/// The list of stopped addresses comes back whole, and only after a restore.
const MAX_DUMP_BYTES: usize = 64 * 1024 * 1024;
const DUMP_TIME: Duration = Duration::from_secs(60);

/// Default limit on one Postmark request, from connecting to reading the reply.
pub const DEFAULT_POSTMARK_TIMEOUT: Duration = PROVIDER_CALL_TIME;

/// Postmark adapter configuration. One config sends on one message stream.
#[derive(Clone, PartialEq, Eq)]
pub struct PostmarkConfig {
    server_token: String,
    message_stream: String,
    base_url: String,
    timeout: Duration,
}

impl PostmarkConfig {
    /// Create configuration for a Postmark server token and message stream ID.
    pub fn new(server_token: impl Into<String>, message_stream: impl Into<String>) -> Self {
        Self {
            server_token: server_token.into(),
            message_stream: message_stream.into(),
            base_url: DEFAULT_BASE_URL.into(),
            timeout: DEFAULT_POSTMARK_TIMEOUT,
        }
    }

    /// Set the API origin, for example a mock server in tests.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Set the whole-request timeout. [`EmailAdapter::deliver`] uses at most
    /// [`PROVIDER_CALL_TIME`].
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Return the message stream ID.
    pub fn message_stream(&self) -> &str {
        &self.message_stream
    }

    /// Return the whole-request timeout.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

impl fmt::Debug for PostmarkConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostmarkConfig")
            .field("server_token", &"[REDACTED]")
            .field("message_stream", &self.message_stream)
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Sends email through Postmark's HTTP API. It never retries.
pub struct PostmarkAdapter {
    client: Client,
    base_url: String,
    message_stream: String,
    call_time: Duration,
}

impl PostmarkAdapter {
    /// Create an adapter.
    ///
    /// # Errors
    ///
    /// Returns [`EmailError::ConfigError`] for a blank token or stream, or a
    /// token that cannot be an HTTP header. The error never quotes the token.
    pub fn new(config: &PostmarkConfig) -> EmailResult<Self> {
        if config.server_token.trim().is_empty() {
            return Err(EmailError::ConfigError(
                "Postmark server token is required".into(),
            ));
        }
        if config.message_stream.trim().is_empty() {
            return Err(EmailError::ConfigError(
                "Postmark message stream is required".into(),
            ));
        }
        let mut token = HeaderValue::from_str(config.server_token.trim()).map_err(|_| {
            EmailError::ConfigError("Postmark server token is not a valid header value".into())
        })?;
        token.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(TOKEN_HEADER, token);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let call_time = config.timeout.min(PROVIDER_CALL_TIME);
        let client = Client::builder()
            .default_headers(headers)
            .timeout(config.timeout)
            // Shorter than the whole call, so a connection that never opened
            // is told apart from a reply that never came.
            .connect_timeout(call_time / 2)
            // A redirect would forward the token header to another host.
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .build()
            .map_err(|_| EmailError::ConfigError("could not build the HTTP client".into()))?;
        Ok(Self {
            client,
            base_url: config.base_url.trim_end_matches('/').to_owned(),
            message_stream: config.message_stream.trim().to_owned(),
            call_time,
        })
    }

    async fn get<T: for<'de> Deserialize<'de>>(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
        answers: &[u16],
        limit: usize,
        time: Duration,
    ) -> Option<T> {
        let mut url = reqwest::Url::parse(&self.base_url).ok()?;
        url.path_segments_mut().ok()?.pop_if_empty().extend(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let response = self
            .client
            .get(url)
            .timeout(time)
            .send()
            .await
            .ok()?;
        if !answers.contains(&response.status().as_u16()) {
            return None;
        }
        serde_json::from_slice(&read(response, limit).await.ok()??).ok()
    }
}

impl fmt::Debug for PostmarkAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostmarkAdapter")
            .field("server_token", &"[REDACTED]")
            .field("base_url", &self.base_url)
            .field("message_stream", &self.message_stream)
            .finish()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Request<'a> {
    from: String,
    to: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    cc: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    bcc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<String>,
    subject: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_body: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    html_body: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    headers: Vec<Header<'a>>,
    message_stream: &'a str,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    delivery: Option<DeliveryFields>,
}

/// What `deliver` adds to a request. Tracking is off whatever the server's default.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct DeliveryFields {
    metadata: serde_json::Map<String, serde_json::Value>,
    track_opens: bool,
    track_links: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Header<'a> {
    name: &'a str,
    value: &'a str,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reply {
    error_code: i64,
    #[serde(rename = "MessageID")]
    message_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Server {
    delivery_type: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Stream {
    message_stream_type: Option<String>,
    error_code: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Search {
    messages: Vec<Listed>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    #[serde(rename = "MessageID")]
    message_id: String,
    #[serde(default)]
    metadata: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Dump {
    suppressions: Vec<Suppressed>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Suppressed {
    email_address: String,
    suppression_reason: String,
    created_at: DateTime<Utc>,
}

#[async_trait]
impl EmailAdapter for PostmarkAdapter {
    /// A timeout returns [`EmailError::TransportError`], and Postmark may still
    /// have accepted the message.
    async fn send(&self, email: &Email) -> EmailResult<SendResult> {
        validate(email)?;
        let response = self
            .client
            .post(format!("{}/email", self.base_url))
            .json(&request(email, &self.message_stream))
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status();
        let body = read(response, MAX_REPLY_BYTES)
            .await
            .map_err(transport_error)?
            .unwrap_or_default();
        // Proxies and outages can answer with something other than JSON.
        let reply: Option<Reply> = serde_json::from_slice(&body).ok();
        if status.is_success() {
            return match reply {
                Some(Reply {
                    error_code: 0,
                    message_id: Some(id),
                }) if !id.is_empty() => Ok(SendResult::success(email.id, Some(id))),
                Some(reply) if reply.error_code != 0 => Err(api_error(status, reply)),
                _ => Err(EmailError::TransportError(
                    "Postmark accepted the request without a message ID".into(),
                )),
            };
        }
        Err(api_error(status, reply.unwrap_or_default()))
    }

    fn name(&self) -> &'static str {
        "postmark"
    }

    async fn deliver(&self, from: &EmailAddress, message: &OutgoingEmail) -> DeliveryOutcome {
        let Ok(email) = message.to_email(from) else {
            return DeliveryOutcome::not_ready(OutcomeReason::Sender);
        };
        let mut body = request(&email, &self.message_stream);
        body.delivery = Some(DeliveryFields {
            metadata: [(
                MESSAGE_ID_FIELD.to_owned(),
                message.message_id().to_string().into(),
            )]
            .into_iter()
            .collect(),
            track_opens: false,
            track_links: "None",
        });
        let response = match self
            .client
            .post(format!("{}/email", self.base_url))
            .timeout(self.call_time)
            .json(&body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => return failed_call(&error),
        };
        let status = response.status();
        let wait = retry_after(response.headers());
        let reply = match read(response, MAX_REPLY_BYTES).await {
            Ok(Some(body)) => serde_json::from_slice(&body).ok(),
            Ok(None) | Err(_) => None,
        };
        outcome(status, reply, wait)
    }

    fn stream(&self) -> Option<&str> {
        Some(&self.message_stream)
    }

    fn supports(&self) -> AdapterSupport {
        AdapterSupport {
            refuses_duplicates_for: None,
            lookup: true,
        }
    }

    /// Postmark keeps messages for 45 days unless the server says otherwise.
    async fn lookup(&self, message_id: Uuid) -> MessageLookup {
        let message_id = message_id.to_string();
        let filter = format!("metadata_{MESSAGE_ID_FIELD}");
        let found: Option<Search> = self
            .get(
                &["messages", "outbound"],
                &[
                    ("count", "1"),
                    ("offset", "0"),
                    ("messagestream", &self.message_stream),
                    (&filter, &message_id),
                ],
                &[200],
                MAX_REPLY_BYTES,
                self.call_time,
            )
            .await;
        let Some(found) = found else {
            return MessageLookup::Unavailable;
        };
        // An ignored filter would list somebody else's message, so look again.
        found
            .messages
            .into_iter()
            .find(|listed| {
                listed
                    .metadata
                    .get(MESSAGE_ID_FIELD)
                    .and_then(|value| value.as_str())
                    == Some(message_id.as_str())
            })
            .and_then(|listed| clean_provider_id(Some(listed.message_id)))
            .map_or(MessageLookup::NotFound, |provider_message_id| {
                MessageLookup::Found {
                    provider_message_id,
                }
            })
    }

    /// On a broadcast stream a person can unsubscribe at Postmark, which would
    /// then hold back their codes.
    async fn check_stream(&self, kind: MessageKind) -> StreamCheck {
        let stream: Option<Stream> = self
            .get(
                &["message-streams", &self.message_stream],
                &[],
                // A refusal with its code is an answer here, and nowhere else.
                &[200, 404, 422],
                MAX_REPLY_BYTES,
                self.call_time,
            )
            .await;
        let Some(stream) = stream else {
            return StreamCheck::Unread;
        };
        match (kind, stream.message_stream_type.as_deref()) {
            (_, None) if stream.error_code == Some(1226) => {
                StreamCheck::Wrong("the message stream does not exist")
            }
            (_, Some("Transactional")) | (MessageKind::Optional, Some("Broadcasts")) => {
                StreamCheck::Ready
            }
            (MessageKind::Service, Some("Broadcasts")) => {
                StreamCheck::Wrong("service mail needs a transactional stream, not a broadcast one")
            }
            (_, Some("Inbound")) => StreamCheck::Wrong("the message stream is for inbound mail"),
            _ => StreamCheck::Unread,
        }
    }

    /// Read the server's delivery type, which cannot change once it is created.
    async fn account(&self) -> MailAccount {
        match self
            .get::<Server>(&["server"], &[], &[200], MAX_REPLY_BYTES, self.call_time)
            .await
        {
            Some(server) if server.delivery_type == "Sandbox" => MailAccount::Test,
            Some(server) if server.delivery_type == "Live" => MailAccount::Live,
            _ => MailAccount::Unknown,
        }
    }

    async fn stops_since(&self, since: DateTime<Utc>) -> ProviderStops {
        // Postmark filters by day in its own time zone, so ask for a day more.
        let from = (since - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let dump: Option<Dump> = self
            .get(
                &[
                    "message-streams",
                    &self.message_stream,
                    "suppressions",
                    "dump",
                ],
                &[("fromdate", &from)],
                &[200],
                MAX_DUMP_BYTES,
                DUMP_TIME,
            )
            .await;
        let Some(dump) = dump else {
            return ProviderStops::Unavailable;
        };
        let mut stops = Vec::new();
        for listed in dump.suppressions {
            let Some(address) = recipient(&listed.email_address) else {
                // A list with a hole in it must not look complete.
                return ProviderStops::Unavailable;
            };
            if listed.created_at >= since {
                stops.push(ProviderStop {
                    address,
                    reason: match listed.suppression_reason.as_str() {
                        "HardBounce" => ProviderStopReason::HardBounce,
                        "SpamComplaint" => ProviderStopReason::Complaint,
                        _ => ProviderStopReason::Unsubscribed,
                    },
                    at: listed.created_at,
                });
            }
        }
        ProviderStops::Listed(stops)
    }
}

fn request<'a>(email: &'a Email, message_stream: &'a str) -> Request<'a> {
    let join = |addresses: &[EmailAddress]| {
        addresses
            .iter()
            .map(EmailAddress::formatted)
            .collect::<Vec<_>>()
            .join(", ")
    };
    Request {
        from: email.from.formatted(),
        to: join(&email.to),
        cc: join(&email.cc),
        bcc: join(&email.bcc),
        reply_to: email.reply_to.as_ref().map(EmailAddress::formatted),
        subject: &email.subject,
        text_body: email.text_body.as_deref(),
        html_body: email.html_body.as_deref(),
        headers: email
            .headers
            .iter()
            .map(|(name, value)| Header { name, value })
            .collect(),
        message_stream,
        delivery: None,
    }
}

/// Codes from <https://postmarkapp.com/developer/api/overview#error-codes>.
///
/// A refusal counts only with the HTTP status Postmark documents for it. Any
/// other pair may have come from something between us, after Postmark took the
/// message, so it is unknown.
fn outcome(status: StatusCode, reply: Option<Reply>, wait: Option<Duration>) -> DeliveryOutcome {
    use OutcomeReason as Why;

    match (
        status.as_u16(),
        reply.as_ref().map(|reply| reply.error_code),
    ) {
        (200, Some(0)) => {
            let id = clean_provider_id(reply.and_then(|reply| reply.message_id));
            match id {
                Some(id) => DeliveryOutcome::Accepted {
                    provider_message_id: Some(id),
                },
                None => DeliveryOutcome::unknown(Why::UnclearReply),
            }
        }
        // These statuses say the request was turned away, whatever the body.
        (401, _) => DeliveryOutcome::not_ready(Why::Credentials),
        (413, _) => DeliveryOutcome::refused(Why::TooLarge),
        (429, _) => DeliveryOutcome::TryLater {
            reason: Why::RateLimited,
            wait,
        },
        // A bare 503 is not enough: a gateway can send one after passing the
        // message on. Code 100 is Postmark saying it is closed for maintenance.
        (503, Some(100)) => DeliveryOutcome::TryLater {
            reason: Why::ProviderBusy,
            wait,
        },
        (422, Some(406)) => DeliveryOutcome::refused(Why::ProviderBlocked),
        (422, Some(11 | 300 | 402 | 403)) => DeliveryOutcome::refused(Why::InvalidMessage),
        // 400 and 401 are missing or unconfirmed sender signatures. Postmark no
        // longer lists them, but older servers sent them.
        (422, Some(400 | 401)) => DeliveryOutcome::not_ready(Why::Sender),
        // Not approved, pending approval, out of credit, or the wrong server.
        (422, Some(405 | 412 | 413 | 422)) => DeliveryOutcome::not_ready(Why::Account),
        // No such stream, a stream that cannot send, or an IP not allowed.
        (422, Some(1235 | 1236 | 1480)) => DeliveryOutcome::not_ready(Why::Settings),
        _ => DeliveryOutcome::unknown(Why::UnclearReply),
    }
}

/// The whole reply, or `None` if it is larger than any Postmark sends us.
async fn read(
    mut response: reqwest::Response,
    limit: usize,
) -> reqwest::Result<Option<Vec<u8>>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > limit {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// Only a connection that never opened is certain not to have delivered.
fn failed_call(error: &reqwest::Error) -> DeliveryOutcome {
    if error.is_connect() {
        DeliveryOutcome::try_later(OutcomeReason::ConnectFailed)
    } else if error.is_builder() {
        DeliveryOutcome::not_ready(OutcomeReason::Settings)
    } else if error.is_timeout() {
        DeliveryOutcome::unknown(OutcomeReason::TimedOut)
    } else {
        DeliveryOutcome::unknown(OutcomeReason::ConnectionLost)
    }
}

/// The wait in seconds. A date, or more than a day, is ignored.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let seconds: u64 = headers.get(RETRY_AFTER)?.to_str().ok()?.parse().ok()?;
    (seconds <= 86_400).then(|| Duration::from_secs(seconds))
}

/// The error for `send`. It leaves out Postmark's message, which can quote the
/// recipient.
fn api_error(status: StatusCode, reply: Reply) -> EmailError {
    let detail = format!(
        "Postmark error {} (HTTP {})",
        reply.error_code,
        status.as_u16()
    );
    match (status, reply.error_code) {
        (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, _) | (_, 10) => {
            EmailError::AuthenticationFailed(detail)
        }
        (StatusCode::TOO_MANY_REQUESTS, _) => EmailError::RateLimited(detail),
        (StatusCode::SERVICE_UNAVAILABLE, _) | (_, 100) => EmailError::AdapterUnavailable(detail),
        // 300: malformed message or address. 406: inactive recipient.
        (_, 300 | 406) | (StatusCode::PAYLOAD_TOO_LARGE, _) => EmailError::Rejected(detail),
        (status, _) if status.is_server_error() => EmailError::TransportError(detail),
        // What is left concerns the account: sender signature, credits, stream.
        _ => EmailError::ConfigError(detail),
    }
}

fn transport_error(error: reqwest::Error) -> EmailError {
    if error.is_connect() {
        EmailError::ConnectionFailed("could not connect to Postmark".into())
    } else if error.is_timeout() {
        EmailError::TransportError(
            "Postmark request timed out; the message may have been accepted".into(),
        )
    } else {
        EmailError::TransportError(error.without_url().to_string())
    }
}

/// `Email` has public fields, so a hand-built message can reach `send` unchecked.
fn validate(email: &Email) -> EmailResult<()> {
    if email.to.is_empty() {
        return Err(EmailError::MissingField("at least one recipient"));
    }
    if email.text_body.is_none() && email.html_body.is_none() {
        return Err(EmailError::MissingField("text_body or html_body"));
    }
    if email
        .headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("x-pm-message-stream"))
    {
        return Err(EmailError::ConfigError(
            "custom email header conflicts with a generated header: x-pm-message-stream".into(),
        ));
    }
    email.validate_headers()
}

#[cfg(test)]
#[path = "../tests/adapters/postmark_tests.rs"]
mod tests;
