//! AWS SES email adapter.

use async_trait::async_trait;
use aws_sdk_sesv2::error::ProvideErrorMetadata;
use aws_sdk_sesv2::types::{
    Body, Content, Destination, EmailContent, Message as SesMessage, MessageHeader,
};
use aws_sdk_sesv2::Client;

use crate::adapter::EmailAdapter;
use crate::error::{EmailError, EmailResult};
use crate::manager::SesConfig;
use crate::types::{Email, SendResult};

/// AWS SES email adapter.
pub struct SesAdapter {
    client: Client,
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

        let client = Client::new(&aws_config);

        Ok(Self {
            client,
            configuration_set: config.configuration_set().map(str::to_string),
        })
    }

    /// Create a new SES adapter from an existing AWS SDK config.
    pub fn from_aws_config(
        aws_config: &underlay_core::aws::SdkConfig,
        configuration_set: Option<String>,
    ) -> Self {
        let client = Client::new(aws_config);
        Self {
            client,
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
