//! SMTP email adapter using lettre.

use std::collections::BTreeMap;
use std::error::Error as _;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use chrono::DateTime;
use lettre::message::{
    header::{ContentType, HeaderName, HeaderValue},
    Mailbox, MultiPart, SinglePart,
};
use lettre::transport::smtp::authentication::{Credentials, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Tls, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use lettre::transport::smtp::Error as SmtpError;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::adapter::EmailAdapter;
use crate::deliver::{
    AdapterSupport, DeliveryOutcome, OutcomeReason, OutgoingEmail, MESSAGE_ID_FIELD,
    PROVIDER_CALL_TIME,
};
use crate::error::{EmailError, EmailResult};
use crate::manager::{SmtpConfig, TlsMode};
use crate::types::{Email, EmailAddress, SendResult};

/// SMTP email adapter using the lettre library.
pub struct SmtpAdapter {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    timeout: Duration,
    direct: DirectSmtp,
    refuses_duplicates: bool,
}

/// Resend's header, and how long it remembers one.
const DUPLICATE_HEADER: &str = "Resend-Idempotency-Key";
const DUPLICATES_REFUSED_FOR: Duration = Duration::from_secs(24 * 60 * 60);

impl SmtpAdapter {
    /// Create a new SMTP adapter with the given configuration.
    pub fn new(config: &SmtpConfig) -> EmailResult<Self> {
        let builder = match config.tls_mode() {
            TlsMode::Required if config.port() == 465 => {
                AsyncSmtpTransport::<Tokio1Executor>::relay(config.host())
                    .map_err(|e| EmailError::ConfigError(format!("SMTP relay error: {e}")))?
            }
            TlsMode::Required => {
                AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(config.host())
                    .map_err(|e| EmailError::ConfigError(format!("SMTP relay error: {}", e)))?
            }
            TlsMode::Opportunistic => {
                let tls = TlsParameters::new(config.host().to_string())
                    .map_err(|e| EmailError::ConfigError(format!("SMTP relay error: {}", e)))?;
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(config.host())
                    .tls(Tls::Opportunistic(tls))
            }
            TlsMode::None => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(config.host()),
        };

        let mut builder = builder.port(config.port()).timeout(Some(config.timeout()));

        // Add credentials if provided
        if let (Some(username), Some(password)) = (config.username(), config.password()) {
            let credentials = Credentials::new(username.to_string(), password.to_string());
            builder = builder.credentials(credentials);
        }

        let timeout = config.timeout();
        let transport = builder.build();

        Ok(Self {
            transport,
            timeout,
            direct: DirectSmtp::new(config)?,
            refuses_duplicates: config.resend_refuses_duplicates(),
        })
    }

    /// Convert an EmailAddress to a lettre Mailbox.
    fn to_mailbox(addr: &EmailAddress) -> EmailResult<Mailbox> {
        let email = addr
            .email
            .parse()
            .map_err(|e| EmailError::InvalidAddress(format!("{}: {}", addr.email, e)))?;

        Ok(Mailbox::new(addr.name.clone(), email))
    }

    /// Build a lettre Message from our Email type. With `same_bytes`, the same email
    /// always gives the same message.
    fn build_message(email: &Email, same_bytes: bool) -> EmailResult<Message> {
        email.validate_headers()?;
        let from = Self::to_mailbox(&email.from)?;

        // Build the To header
        let to_mailboxes: Vec<Mailbox> = email
            .to
            .iter()
            .map(Self::to_mailbox)
            .collect::<EmailResult<Vec<_>>>()?;

        let mut builder = Message::builder()
            .from(from)
            .subject(&email.subject)
            .message_id(Some(format!("<{}@underlay>", email.id)));

        let mut parts = MultiPart::alternative();
        if same_bytes {
            builder = builder.date(email.created_at.into());
            parts = parts.boundary(email.id.simple().to_string());
        }

        // Sorted, because a map gives another order each time.
        for (name, value) in email.headers.iter().collect::<BTreeMap<_, _>>() {
            let name = HeaderName::new_from_ascii(name.clone())
                .map_err(|e| EmailError::ConfigError(e.to_string()))?;
            builder = builder.raw_header(HeaderValue::new(name, value.clone()));
        }

        // Add recipients
        for mailbox in to_mailboxes {
            builder = builder.to(mailbox);
        }

        // Add CC recipients
        for addr in &email.cc {
            builder = builder.cc(Self::to_mailbox(addr)?);
        }

        // Add BCC recipients
        for addr in &email.bcc {
            builder = builder.bcc(Self::to_mailbox(addr)?);
        }

        // Add Reply-To if present
        if let Some(reply_to) = &email.reply_to {
            builder = builder.reply_to(Self::to_mailbox(reply_to)?);
        }

        // Build the message body
        let message = match (&email.text_body, &email.html_body) {
            (Some(text), Some(html)) => {
                // Multipart message with both text and HTML
                builder
                    .multipart(
                        parts
                            .singlepart(
                                SinglePart::builder()
                                    .header(ContentType::TEXT_PLAIN)
                                    .body(text.clone()),
                            )
                            .singlepart(
                                SinglePart::builder()
                                    .header(ContentType::TEXT_HTML)
                                    .body(html.clone()),
                            ),
                    )
                    .map_err(|e| {
                        EmailError::ConfigError(format!("Failed to build message: {}", e))
                    })?
            }
            (Some(text), None) => {
                // Text only
                builder
                    .header(ContentType::TEXT_PLAIN)
                    .body(text.clone())
                    .map_err(|e| {
                        EmailError::ConfigError(format!("Failed to build message: {}", e))
                    })?
            }
            (None, Some(html)) => {
                // HTML only
                builder
                    .header(ContentType::TEXT_HTML)
                    .body(html.clone())
                    .map_err(|e| {
                        EmailError::ConfigError(format!("Failed to build message: {}", e))
                    })?
            }
            (None, None) => {
                return Err(EmailError::MissingField("text_body or html_body"));
            }
        };

        Ok(message)
    }
}

#[async_trait]
impl EmailAdapter for SmtpAdapter {
    async fn send(&self, email: &Email) -> EmailResult<SendResult> {
        let message = Self::build_message(email, false)?;

        match tokio::time::timeout(self.timeout, self.transport.send(message)).await {
            Ok(Ok(response)) => {
                // response.message() returns an iterator of response lines
                let message_id = response.message().next().map(|s| s.to_string());
                Ok(SendResult::success(email.id, message_id))
            }
            Ok(Err(e)) => Err(classify_send_error(&e)),
            Err(_) => Err(EmailError::ConnectionFailed(format!(
                "SMTP send timed out after {:?}",
                self.timeout
            ))),
        }
    }

    fn name(&self) -> &'static str {
        "smtp"
    }

    async fn health_check(&self) -> EmailResult<()> {
        // Test the connection by checking if we can connect within the configured timeout.
        match tokio::time::timeout(self.timeout, self.transport.test_connection()).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(EmailError::ConnectionFailed(e.to_string())),
            Err(_) => Err(EmailError::ConnectionFailed(format!(
                "SMTP health check timed out after {:?}",
                self.timeout
            ))),
        }
    }

    fn supports(&self) -> AdapterSupport {
        AdapterSupport {
            refuses_duplicates_for: self.refuses_duplicates.then_some(DUPLICATES_REFUSED_FOR),
            lookup: false,
        }
    }

    async fn deliver(&self, from: &EmailAddress, message: &OutgoingEmail) -> DeliveryOutcome {
        let Ok(mut email) = message.to_email(from) else {
            return DeliveryOutcome::not_ready(OutcomeReason::Sender);
        };
        email
            .headers
            .insert(MESSAGE_ID_FIELD.into(), message.message_id().to_string());
        // Lettre is stricter than our own check.
        if email.from.email.parse::<lettre::Address>().is_err() {
            return DeliveryOutcome::not_ready(OutcomeReason::Sender);
        }
        if self.refuses_duplicates {
            let key = message.message_id();
            email
                .headers
                .insert(DUPLICATE_HEADER.into(), key.to_string());
            // The ID says when the message was made, which every try has in common.
            let made = key
                .get_timestamp()
                .map(|at| at.to_unix())
                .unwrap_or_default();
            let made = DateTime::from_timestamp(i64::try_from(made.0).unwrap_or_default(), 0);
            email.created_at = made.unwrap_or_default();
        }
        let Ok(message) = Self::build_message(&email, self.refuses_duplicates) else {
            return DeliveryOutcome::refused(OutcomeReason::InvalidMessage);
        };
        self.direct.deliver(&message).await
    }
}

/// One conversation with the server for one message.
///
/// Lettre's transport reports an error without saying how far it got, so
/// `deliver` takes the steps itself.
struct DirectSmtp {
    host: String,
    port: u16,
    tls: Tls,
    credentials: Option<Credentials>,
    hello: ClientId,
    call_time: Duration,
}

/// How far a conversation got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Connect,
    SignIn,
    Sender,
    Recipient,
    Data,
    /// The message itself. From here a lost reply can hide an accepted message.
    Content,
}

impl DirectSmtp {
    fn new(config: &SmtpConfig) -> EmailResult<Self> {
        let parameters = || {
            TlsParameters::new(config.host().to_owned())
                .map_err(|e| EmailError::ConfigError(format!("SMTP relay error: {e}")))
        };
        Ok(Self {
            host: config.host().to_owned(),
            port: config.port(),
            tls: match config.tls_mode() {
                TlsMode::Required if config.port() == 465 => Tls::Wrapper(parameters()?),
                TlsMode::Required => Tls::Required(parameters()?),
                TlsMode::Opportunistic => Tls::Opportunistic(parameters()?),
                TlsMode::None => Tls::None,
            },
            credentials: config
                .username()
                .zip(config.password())
                .map(|(name, password)| Credentials::new(name.to_owned(), password.to_owned())),
            hello: ClientId::default(),
            call_time: config.timeout().min(PROVIDER_CALL_TIME),
        })
    }

    async fn deliver(&self, message: &Message) -> DeliveryOutcome {
        match tokio::time::timeout(self.call_time, self.converse(message)).await {
            Ok((mut connection, Ok(()))) => {
                // The message is accepted whatever the goodbye does.
                if let Some(connection) = &mut connection {
                    let _ =
                        tokio::time::timeout(Duration::from_millis(500), connection.quit()).await;
                }
                DeliveryOutcome::Accepted {
                    // A server's reply is free text, so there is no ID to keep.
                    provider_message_id: None,
                }
            }
            Ok((_, Err(outcome))) => outcome,
            Err(_) => DeliveryOutcome::unknown(OutcomeReason::TimedOut),
        }
    }

    async fn converse(
        &self,
        message: &Message,
    ) -> (Option<AsyncSmtpConnection>, Result<(), DeliveryOutcome>) {
        let mut connection = match self.connect().await {
            Ok(connection) => connection,
            Err(outcome) => return (None, Err(outcome)),
        };
        let result = hand_over(&mut connection, message).await;
        (Some(connection), result)
    }

    /// Name lookup and opening the connection share half the call time, so a
    /// server that cannot be reached is told apart from one that went quiet.
    async fn connect(&self) -> Result<AsyncSmtpConnection, DeliveryOutcome> {
        let never_opened = DeliveryOutcome::try_later(OutcomeReason::ConnectFailed);
        let lookup = tokio::net::lookup_host((self.host.as_str(), self.port));
        let Ok(Ok(addresses)) = tokio::time::timeout(self.call_time / 4, lookup).await else {
            return Err(never_opened);
        };
        let addresses: Vec<_> = addresses.collect();
        if addresses.is_empty() {
            return Err(never_opened);
        }
        self.open(&addresses).await
    }

    async fn open(&self, addresses: &[SocketAddr]) -> Result<AsyncSmtpConnection, DeliveryOutcome> {
        let tries = u32::try_from(addresses.len()).unwrap_or(u32::MAX).max(1);
        let wrapper = match &self.tls {
            Tls::Wrapper(parameters) => Some(parameters.clone()),
            _ => None,
        };
        let mut connection = AsyncSmtpConnection::connect_tokio1(
            addresses,
            // Lettre allows this long for each address.
            Some(self.call_time / 4 / tries),
            &self.hello,
            wrapper,
            None,
        )
        .await
        .map_err(|error| outcome_at(Step::Connect, &error))?;
        let upgrade = match &self.tls {
            Tls::Required(parameters) => Some(parameters),
            Tls::Opportunistic(parameters) if connection.can_starttls() => Some(parameters),
            _ => None,
        };
        if let Some(parameters) = upgrade {
            connection
                .starttls(parameters.clone(), &self.hello)
                .await
                .map_err(|error| outcome_at(Step::Connect, &error))?;
        }
        if let Some(credentials) = &self.credentials {
            connection
                .auth(DEFAULT_MECHANISMS, credentials)
                .await
                .map_err(|error| outcome_at(Step::SignIn, &error))?;
        }
        Ok(connection)
    }
}

async fn hand_over(
    connection: &mut AsyncSmtpConnection,
    message: &Message,
) -> Result<(), DeliveryOutcome> {
    let envelope = message.envelope();
    let content = message.formatted();
    let mut options = Vec::new();
    let ascii = |address: &lettre::Address| AsRef::<str>::as_ref(address).is_ascii();
    // The sender is always ASCII, so this can only be the recipient.
    if !envelope.from().into_iter().chain(envelope.to()).all(ascii) {
        if !connection
            .server_info()
            .supports_feature(Extension::SmtpUtfEight)
        {
            return Err(DeliveryOutcome::refused(OutcomeReason::Recipient));
        }
        options.push(MailParameter::SmtpUtfEight);
    }
    if !content.is_ascii() {
        if !connection
            .server_info()
            .supports_feature(Extension::EightBitMime)
        {
            return Err(DeliveryOutcome::refused(OutcomeReason::InvalidMessage));
        }
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }

    connection
        .command(Mail::new(envelope.from().cloned(), options))
        .await
        .map_err(|error| outcome_at(Step::Sender, &error))?;
    for recipient in envelope.to() {
        connection
            .command(Rcpt::new(recipient.clone(), Vec::new()))
            .await
            .map_err(|error| outcome_at(Step::Recipient, &error))?;
    }
    let ready = connection
        .command(Data)
        .await
        .map_err(|error| outcome_at(Step::Data, &error))?;
    if !ready.has_code(354) {
        // Nothing was handed over, so this is a server we cannot talk to.
        return Err(DeliveryOutcome::not_ready(OutcomeReason::Settings));
    }
    let reply = connection
        .message(&content)
        .await
        .map_err(|error| outcome_at(Step::Content, &error))?;
    if matches!(u16::from(reply.code()), 200..=299) {
        Ok(())
    } else {
        Err(DeliveryOutcome::unknown(OutcomeReason::UnclearReply))
    }
}

fn outcome_at(step: Step, error: &SmtpError) -> DeliveryOutcome {
    use OutcomeReason as Why;

    // A 4xx or 5xx reply is the server saying it did not take the message, at
    // every step.
    if let Some(code) = error.status().map(u16::from) {
        return match (step, code) {
            (_, 432 | 530 | 534 | 535 | 538) => DeliveryOutcome::not_ready(Why::Credentials),
            (_, 400..=499) => DeliveryOutcome::try_later(Why::ProviderBusy),
            (Step::Connect, _) => DeliveryOutcome::not_ready(Why::Settings),
            (Step::SignIn, _) => DeliveryOutcome::not_ready(Why::Credentials),
            (Step::Sender, _) => DeliveryOutcome::not_ready(Why::Sender),
            (Step::Recipient, _) => DeliveryOutcome::refused(Why::Recipient),
            (Step::Data | Step::Content, 552) => DeliveryOutcome::refused(Why::TooLarge),
            (Step::Data | Step::Content, _) => DeliveryOutcome::refused(Why::InvalidMessage),
        };
    }
    if step == Step::Content {
        return DeliveryOutcome::unknown(if error.is_response() {
            Why::UnclearReply
        } else {
            Why::ConnectionLost
        });
    }
    // Before that nothing was handed over. A broken socket may work next time.
    // A certificate or a missing feature will not.
    let mut source = error.source();
    while let Some(cause) = source {
        if cause.is::<io::Error>() {
            return DeliveryOutcome::try_later(Why::ConnectFailed);
        }
        source = cause.source();
    }
    if error.is_tls() || error.is_client() {
        DeliveryOutcome::not_ready(Why::Settings)
    } else {
        DeliveryOutcome::try_later(Why::ConnectFailed)
    }
}

fn classify_send_error(error: &SmtpError) -> EmailError {
    let message = error.to_string();
    match error.status().map(u16::from) {
        // RFC 4954 authentication replies. 530 can also require STARTTLS,
        // so leave it among SMTP rejections without access to the command.
        Some(432 | 534 | 535 | 538) => EmailError::AuthenticationFailed(message),
        Some(421) => EmailError::ConnectionFailed(message),
        _ if error.is_transient() || error.is_permanent() => EmailError::Rejected(message),
        _ if error.is_timeout() || error.is_tls() || error.is_transport_shutdown() => {
            EmailError::ConnectionFailed(message)
        }
        _ => {
            // Lettre exposes connection and socket errors through their sources.
            let mut source = error.source();
            while let Some(cause) = source {
                if cause.is::<io::Error>() {
                    return EmailError::ConnectionFailed(message);
                }
                source = cause.source();
            }
            EmailError::TransportError(message)
        }
    }
}

impl std::fmt::Debug for SmtpAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpAdapter")
            .field("transport", &"AsyncSmtpTransport<...>")
            .finish()
    }
}

#[cfg(test)]
#[path = "../tests/adapters/smtp_tests.rs"]
mod tests;
