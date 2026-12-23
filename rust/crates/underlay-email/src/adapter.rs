use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::deliver::{
    AdapterSupport, DeliveryOutcome, MailAccount, MessageKind, MessageLookup, OutcomeReason,
    OutgoingEmail, StreamCheck,
};
use crate::error::EmailResult;
use crate::events::ProviderStops;
use crate::types::{Email, EmailAddress, SendResult};

/// Trait for email sending backends.
///
/// Implementations provide different ways to send emails:
/// - SMTP (via lettre)
/// - AWS SES
/// - Development capture (saves to database)
/// - etc.
#[async_trait]
pub trait EmailAdapter: Send + Sync {
    /// Send an email.
    ///
    /// Returns a `SendResult` indicating success or failure.
    /// The implementation should not panic on failure; instead,
    /// it should return an error via `EmailResult`.
    async fn send(&self, email: &Email) -> EmailResult<SendResult>;

    /// Get the name of this adapter (for logging/debugging).
    fn name(&self) -> &'static str;

    /// Check if the adapter is healthy/connected.
    ///
    /// Default implementation returns true. Adapters that maintain
    /// connections should override this to perform actual health checks.
    async fn health_check(&self) -> EmailResult<()> {
        Ok(())
    }

    /// Make exactly one call for one message and say what happened.
    ///
    /// An adapter never retries, follows a redirect or outlasts
    /// [`PROVIDER_CALL_TIME`](crate::PROVIDER_CALL_TIME) here. Anything it does
    /// not recognise is [`Unknown`](DeliveryOutcome::Unknown).
    ///
    /// The default makes no call. It does not use [`send`](Self::send), whose
    /// errors cannot tell a failure after handing the message over from one before.
    async fn deliver(&self, _from: &EmailAddress, _message: &OutgoingEmail) -> DeliveryOutcome {
        DeliveryOutcome::not_ready(OutcomeReason::NotSupported)
    }

    /// The provider's name for the stream this adapter sends on, if it has one.
    fn stream(&self) -> Option<&str> {
        None
    }

    /// What the provider can do beyond accepting a message.
    fn supports(&self) -> AdapterSupport {
        AdapterSupport::default()
    }

    /// Look for a message by our own ID.
    async fn lookup(&self, _message_id: Uuid) -> MessageLookup {
        MessageLookup::Unavailable
    }

    /// Ask the provider whether its account delivers to anyone.
    ///
    /// A setting, host name or token prefix is not proof.
    async fn account(&self) -> MailAccount {
        MailAccount::Unknown
    }

    /// Check at the provider that the stream suits this kind of message.
    async fn check_stream(&self, _kind: MessageKind) -> StreamCheck {
        StreamCheck::Ready
    }

    /// List the addresses the provider has stopped since `since`, with dates.
    ///
    /// Used after a restore, when our own record of them is gone.
    async fn stops_since(&self, _since: DateTime<Utc>) -> ProviderStops {
        ProviderStops::NotSupported
    }
}

/// A no-op adapter that does nothing (useful for testing).
#[derive(Debug, Default)]
pub struct NoopAdapter;

impl NoopAdapter {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl EmailAdapter for NoopAdapter {
    async fn send(&self, email: &Email) -> EmailResult<SendResult> {
        Ok(SendResult::success(email.id, Some("noop".to_string())))
    }

    fn name(&self) -> &'static str {
        "noop"
    }

    async fn deliver(&self, _from: &EmailAddress, message: &OutgoingEmail) -> DeliveryOutcome {
        DeliveryOutcome::Accepted {
            provider_message_id: Some(format!("noop-{}", message.message_id())),
        }
    }

    async fn account(&self) -> MailAccount {
        MailAccount::Test
    }
}

#[cfg(test)]
#[path = "tests/adapter_tests.rs"]
mod tests;
