//! AWS SES email adapter.

use std::error::Error as StdError;
use std::time::Duration;

use async_trait::async_trait;
use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::provider::{future, ProvideCredentials, SharedCredentialsProvider};
use aws_credential_types::Credentials;
use aws_sdk_sesv2::config::retry::RetryConfig;
use aws_sdk_sesv2::config::timeout::TimeoutConfig;
use aws_sdk_sesv2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_sesv2::operation::send_email::SendEmailError;
use aws_sdk_sesv2::types::{
    Body, Content, Destination, EmailContent, Message as SesMessage, MessageHeader, MessageTag,
    SuppressionListReason,
};
use aws_sdk_sesv2::Client;
use chrono::{DateTime, Utc};
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::adapter::EmailAdapter;
use crate::deliver::{
    DeliveryOutcome, MessageKind, OutcomeReason, OutgoingEmail, StreamCheck, MESSAGE_ID_FIELD,
    PROVIDER_CALL_TIME,
};
use crate::error::{EmailError, EmailResult};
use crate::events::{
    clean_provider_id, recipient, ProviderStop, ProviderStopReason, ProviderStops,
};
use crate::manager::SesConfig;
use crate::types::{Email, EmailAddress, SendResult};

/// AWS SES email adapter.
pub struct SesAdapter {
    client: Client,
    /// Makes one call and never retries, unlike the SDK's default.
    single_call: Client,
    configuration_set: Option<String>,
}

impl SesAdapter {
    /// Create a new SES adapter with the given configuration.
    ///
    /// This uses the default AWS credential chain (environment variables,
    /// IAM role, shared credentials file, etc.).
    pub async fn new(config: &SesConfig) -> EmailResult<Self> {
        let aws_config = underlay_core::aws::AwsConfig::new(config.region())
            .load()
            .await;

        Ok(Self::from_aws_config(
            &aws_config,
            config.configuration_set().map(str::to_string),
        ))
    }

    /// Create a new SES adapter from an existing AWS SDK config.
    pub fn from_aws_config(
        aws_config: &underlay_core::aws::SdkConfig,
        configuration_set: Option<String>,
    ) -> Self {
        let credentials = aws_config
            .credentials_provider()
            .map(|provider| SharedCredentialsProvider::new(QuickCredentials(provider)));
        let single_call = aws_sdk_sesv2::config::Builder::from(aws_config)
            .retry_config(RetryConfig::disabled())
            .timeout_config(
                TimeoutConfig::builder()
                    // Shorter than the whole call, so a connection that never
                    // opened is told apart from a reply that never came.
                    .connect_timeout(PROVIDER_CALL_TIME / 2)
                    .operation_timeout(PROVIDER_CALL_TIME)
                    .build(),
            );
        let single_call = match credentials {
            Some(credentials) => single_call.credentials_provider(credentials),
            None => single_call,
        }
        .build();
        Self {
            client: Client::new(aws_config),
            single_call: Client::from_conf(single_call),
            configuration_set,
        }
    }

    /// Build the SES email content from our Email type.
    fn build_content(email: &Email) -> EmailResult<EmailContent> {
        email.validate_headers()?;
        if email.text_body.is_none() && email.html_body.is_none() {
            return Err(EmailError::MissingField("text_body or html_body"));
        }
        let subject = Content::builder()
            .data(&email.subject)
            .charset("UTF-8")
            .build()
            .map_err(|e| EmailError::ConfigError(format!("Failed to build subject: {}", e)))?;

        let mut body_builder = Body::builder();

        if let Some(text) = &email.text_body {
            let text_content = Content::builder()
                .data(text)
                .charset("UTF-8")
                .build()
                .map_err(|e| {
                    EmailError::ConfigError(format!("Failed to build text body: {}", e))
                })?;
            body_builder = body_builder.text(text_content);
        }

        if let Some(html) = &email.html_body {
            let html_content = Content::builder()
                .data(html)
                .charset("UTF-8")
                .build()
                .map_err(|e| {
                    EmailError::ConfigError(format!("Failed to build HTML body: {}", e))
                })?;
            body_builder = body_builder.html(html_content);
        }

        let body = body_builder.build();

        let mut message = SesMessage::builder().subject(subject).body(body);
        for (name, value) in &email.headers {
            let header = MessageHeader::builder()
                .name(name)
                .value(value)
                .build()
                .map_err(|e| {
                    EmailError::ConfigError(format!("Failed to build email header: {e}"))
                })?;
            message = message.headers(header);
        }

        Ok(EmailContent::builder().simple(message.build()).build())
    }

    /// Build the SES destination from our Email type.
    fn build_destination(email: &Email) -> Destination {
        let mut builder = Destination::builder();

        for addr in &email.to {
            builder = builder.to_addresses(addr.formatted());
        }

        for addr in &email.cc {
            builder = builder.cc_addresses(addr.formatted());
        }

        for addr in &email.bcc {
            builder = builder.bcc_addresses(addr.formatted());
        }

        builder.build()
    }
}

#[async_trait]
impl EmailAdapter for SesAdapter {
    async fn send(&self, email: &Email) -> EmailResult<SendResult> {
        let content = Self::build_content(email)?;
        let destination = Self::build_destination(email);

        let mut request = self
            .client
            .send_email()
            .from_email_address(email.from.formatted())
            .destination(destination)
            .content(content);

        // Add reply-to if present
        if let Some(reply_to) = &email.reply_to {
            request = request.reply_to_addresses(reply_to.formatted());
        }

        // Add configuration set if configured
        if let Some(config_set) = &self.configuration_set {
            request = request.configuration_set_name(config_set);
        }

        match request.send().await {
            Ok(output) => {
                let message_id = output.message_id;
                Ok(SendResult::success(email.id, message_id))
            }
            Err(e) => {
                let error_msg = e.to_string();

                Err(match e.code() {
                    Some("MessageRejected") => EmailError::Rejected(error_msg),
                    Some("Throttling" | "ThrottlingException" | "TooManyRequestsException") => {
                        EmailError::RateLimited(error_msg)
                    }
                    Some("AccessDenied" | "AccessDeniedException" | "InvalidClientTokenId") => {
                        EmailError::AuthenticationFailed(error_msg)
                    }
                    _ => EmailError::TransportError(error_msg),
                })
            }
        }
    }

    fn name(&self) -> &'static str {
        "ses"
    }

    async fn health_check(&self) -> EmailResult<()> {
        // Use get_account to verify credentials and connectivity
        self.client
            .get_account()
            .send()
            .await
            .map_err(|e| EmailError::ConnectionFailed(e.to_string()))?;

        Ok(())
    }

    async fn deliver(&self, from: &EmailAddress, message: &OutgoingEmail) -> DeliveryOutcome {
        // The configuration set is the stream. Without one, bounces would not
        // come back and a newsletter complaint could hold up codes.
        let Some(configuration_set) = &self.configuration_set else {
            return DeliveryOutcome::not_ready(OutcomeReason::Settings);
        };
        let Ok(email) = message.to_email(from) else {
            return DeliveryOutcome::not_ready(OutcomeReason::Sender);
        };
        let (Ok(content), Ok(tag)) = (
            Self::build_content(&email),
            MessageTag::builder()
                .name(MESSAGE_ID_FIELD)
                .value(message.message_id().to_string())
                .build(),
        ) else {
            return DeliveryOutcome::refused(OutcomeReason::InvalidMessage);
        };
        let sent = self
            .single_call
            .send_email()
            .from_email_address(email.from.formatted())
            .destination(Self::build_destination(&email))
            .set_reply_to_addresses(email.reply_to.map(|address| vec![address.formatted()]))
            .content(content)
            .email_tags(tag)
            .configuration_set_name(configuration_set)
            .send()
            // At trace level the SDK prints the whole request, address and body.
            .with_subscriber(NoSubscriber::default())
            .await;
        match sent {
            Ok(output) => match clean_provider_id(output.message_id) {
                Some(id) => DeliveryOutcome::Accepted {
                    provider_message_id: Some(id),
                },
                None => DeliveryOutcome::unknown(OutcomeReason::UnclearReply),
            },
            Err(error) => failed_call(&error, &email.from.email),
        }
    }

    fn stream(&self) -> Option<&str> {
        self.configuration_set.as_deref()
    }

    /// The configuration set must exist. For service mail it must hold back
    /// bounces only, or a newsletter complaint would hold back codes.
    async fn check_stream(&self, kind: MessageKind) -> StreamCheck {
        let Some(name) = &self.configuration_set else {
            return StreamCheck::Wrong("SES needs a configuration set for each stream");
        };
        match self
            .single_call
            .get_configuration_set()
            .configuration_set_name(name)
            .send()
            .await
        {
            Ok(_) if kind == MessageKind::Optional => StreamCheck::Ready,
            Ok(set) => {
                let reasons = set
                    .suppression_options()
                    .map(|options| options.suppressed_reasons());
                if reasons == Some(&[SuppressionListReason::Bounce]) {
                    StreamCheck::Ready
                } else {
                    StreamCheck::Wrong(
                        "the configuration set for service mail must set its own suppression \
                         reasons to BOUNCE only",
                    )
                }
            }
            Err(error) if error.code() == Some("NotFoundException") => {
                StreamCheck::Wrong("the configuration set does not exist")
            }
            Err(_) => StreamCheck::Unread,
        }
    }

    /// The account's own list. It is shared by every configuration set.
    async fn stops_since(&self, since: DateTime<Utc>) -> ProviderStops {
        let mut stops = Vec::new();
        let mut next = None;
        loop {
            let page = self
                .client
                .list_suppressed_destinations()
                .start_date(aws_sdk_sesv2::primitives::DateTime::from_secs(
                    since.timestamp(),
                ))
                .page_size(1000)
                .set_next_token(next)
                .send()
                // The reply holds addresses, and the SDK can print it.
                .with_subscriber(NoSubscriber::default())
                .await;
            let Ok(page) = page else {
                return ProviderStops::Unavailable;
            };
            for listed in page.suppressed_destination_summaries() {
                let at = listed.last_update_time();
                let reason = match listed.reason() {
                    SuppressionListReason::Bounce => ProviderStopReason::HardBounce,
                    // A reason we do not know stops as little as a complaint.
                    _ => ProviderStopReason::Complaint,
                };
                match (
                    recipient(listed.email_address()),
                    DateTime::from_timestamp(at.secs(), at.subsec_nanos()),
                ) {
                    (Some(address), Some(at)) => stops.push(ProviderStop {
                        address,
                        reason,
                        at,
                    }),
                    // A list with a hole in it must not look complete.
                    _ => return ProviderStops::Unavailable,
                }
            }
            next = page.next_token;
            if next.is_none() {
                return ProviderStops::Listed(stops);
            }
        }
    }
}

/// With connecting, this leaves time for the call itself.
const CREDENTIALS_TIME: Duration = Duration::from_secs(3);

/// Finds credentials well inside the call time. The SDK may take longer than the
/// whole call, and a call that never started would look like a lost reply.
#[derive(Debug)]
struct QuickCredentials(SharedCredentialsProvider);

impl ProvideCredentials for QuickCredentials {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        future::ProvideCredentials::new(async {
            match tokio::time::timeout(CREDENTIALS_TIME, self.0.provide_credentials()).await {
                Ok(found) => found,
                Err(_) => self
                    .0
                    .fallback_on_interrupt()
                    .ok_or_else(|| CredentialsError::provider_timed_out(CREDENTIALS_TIME)),
            }
        })
    }

    fn fallback_on_interrupt(&self) -> Option<Credentials> {
        self.0.fallback_on_interrupt()
    }
}

/// Codes from the [SendEmail reference](https://docs.aws.amazon.com/ses/latest/APIReference-V2/API_SendEmail.html)
/// and the [errors every action shares](https://docs.aws.amazon.com/ses/latest/APIReference-V2/CommonErrors.html).
fn failed_call(error: &SdkError<SendEmailError>, sender: &str) -> DeliveryOutcome {
    use OutcomeReason as Why;

    let status = error
        .raw_response()
        .map(|response| response.status().as_u16());
    match (error, status, error.code()) {
        // A reply counts as a refusal only with a 4xx and a code we know. A
        // 5xx can follow a message that was taken.
        (SdkError::ServiceError(_), Some(400..=499), Some(code)) => match code {
            "TooManyRequestsException"
            | "LimitExceededException"
            | "Throttling"
            | "ThrottlingException" => DeliveryOutcome::try_later(Why::RateLimited),
            // SES sends the same code for an identity we have not verified. In
            // its sandbox that can be the recipient, and then the account is what
            // needs fixing.
            "MessageRejected"
                if error
                    .message()
                    .is_some_and(|text| text.starts_with("Email address is not verified")) =>
            {
                if error.message().is_some_and(|text| names(text, sender)) {
                    DeliveryOutcome::not_ready(Why::Sender)
                } else {
                    DeliveryOutcome::not_ready(Why::Account)
                }
            }
            "MessageRejected" | "BadRequestException" | "ValidationError" => {
                DeliveryOutcome::refused(Why::InvalidMessage)
            }
            "AccountSuspendedException" | "SendingPausedException" => {
                DeliveryOutcome::not_ready(Why::Account)
            }
            "MailFromDomainNotVerifiedException" => DeliveryOutcome::not_ready(Why::Sender),
            "NotFoundException" => DeliveryOutcome::not_ready(Why::Settings),
            "AccessDenied"
            | "AccessDeniedException"
            | "ExpiredToken"
            | "ExpiredTokenException"
            | "IncompleteSignature"
            | "InvalidClientTokenId"
            | "InvalidSignatureException"
            | "MissingAuthenticationToken"
            | "MissingAuthenticationTokenException"
            | "NotAuthorized"
            | "OptInRequired"
            | "RequestExpired"
            | "SignatureDoesNotMatch"
            | "UnrecognizedClientException" => DeliveryOutcome::not_ready(Why::Credentials),
            _ => DeliveryOutcome::unknown(Why::UnclearReply),
        },
        (SdkError::ServiceError(_) | SdkError::ResponseError(_), ..) => {
            DeliveryOutcome::unknown(Why::UnclearReply)
        }
        // No request is built or signed without credentials.
        _ if caused_by::<CredentialsError>(error).is_some() => {
            DeliveryOutcome::not_ready(Why::Credentials)
        }
        (SdkError::ConstructionFailure(_), ..) => DeliveryOutcome::not_ready(Why::Settings),
        _ if caused_by::<hyper_util::client::legacy::Error>(error)
            .is_some_and(hyper_util::client::legacy::Error::is_connect) =>
        {
            DeliveryOutcome::try_later(Why::ConnectFailed)
        }
        (SdkError::TimeoutError(_), ..) => DeliveryOutcome::unknown(Why::TimedOut),
        (SdkError::DispatchFailure(failure), ..) if failure.is_timeout() => {
            DeliveryOutcome::unknown(Why::TimedOut)
        }
        _ => DeliveryOutcome::unknown(Why::ConnectionLost),
    }
}

/// Whether SES's list of unverified identities holds this address or its domain.
fn names(text: &str, sender: &str) -> bool {
    let domain = sender.rsplit('@').next().unwrap_or(sender);
    text.split(|c: char| c.is_whitespace() || matches!(c, ',' | '<' | '>' | '"' | ':'))
        .any(|word| word.eq_ignore_ascii_case(sender) || word.eq_ignore_ascii_case(domain))
}

fn caused_by<'a, T: StdError + 'static>(error: &'a (dyn StdError + 'static)) -> Option<&'a T> {
    let mut next = Some(error);
    while let Some(error) = next {
        if let Some(found) = error.downcast_ref::<T>() {
            return Some(found);
        }
        next = error.source();
    }
    None
}

impl std::fmt::Debug for SesAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SesAdapter")
            .field("client", &"aws_sdk_sesv2::Client<...>")
            .field("configuration_set", &self.configuration_set)
            .finish()
    }
}

#[cfg(test)]
#[path = "../tests/adapters/ses_tests.rs"]
mod tests;
