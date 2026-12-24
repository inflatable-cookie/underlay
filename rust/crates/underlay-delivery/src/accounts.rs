//! The account flows' codes and notices, sent by [`Delivery::send_code`].
//!
//! A notice has no code, but it goes the same way: from memory, now, with every check
//! other service mail gets. It is not queued, so a crash loses it, as it loses a code.
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#code-messages).
//!
//! It is here and not in `underlay-auth`, so that an app with only one of the two
//! crates does not need the other.

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta};
use underlay_auth::accounts::{AccountMailer, AccountMessage, MailError, MessageContent};
use underlay_email::{EmailAddress, EmailContent};

use crate::error::DeliveryResult;
use crate::{CodeMessage, CodeOutcome, Delivery};

/// A notice has no expiry of its own. It is no use long after the change it reports,
/// and a row left by a crash is closed by the sweep once this has passed.
const NOTICE_LASTS: TimeDelta = TimeDelta::minutes(10);

/// Give this to `Accounts::with_mailer`. Codes and notices stay in memory.
pub struct CodeMailer<R> {
    delivery: Delivery,
    purpose: String,
    render: R,
}

impl<R> CodeMailer<R>
where
    R: Fn(&AccountMessage) -> DeliveryResult<EmailContent> + Send + Sync + 'static,
{
    /// `purpose` is the service purpose in your list that codes and notices are sent
    /// for. `render` writes the message, whichever [`MessageContent`] it holds. It must
    /// not store or log it.
    pub fn new(delivery: Delivery, purpose: impl Into<String>, render: R) -> Self {
        Self {
            delivery,
            purpose: purpose.into(),
            render,
        }
    }

    fn prepare(&self, message: &AccountMessage) -> DeliveryResult<CodeMessage> {
        // No catch-all: a new kind of message must be decided here, not dropped.
        let ends_at = match &message.content {
            MessageContent::Code { expires_at, .. } => Some(*expires_at),
            MessageContent::AddressVerified { .. }
            | MessageContent::MethodAdded { .. }
            | MessageContent::MethodRemoved { .. }
            | MessageContent::RecoveryCodeUsed { .. } => None,
        };
        let to = EmailAddress::new(&message.address).map_err(|_| crate::AddressError)?;
        let account = message.account.map(underlay_core::Uuid::into_inner);
        let content = (self.render)(message)?;
        let purpose = self.purpose.as_str();
        // A notice's end is set by the database's clock, which it is compared with.
        let code = |ends_at| CodeMessage::new(purpose, account, to, content, ends_at);
        Ok(match ends_at {
            Some(ends_at) => code(ends_at),
            None => code(DateTime::UNIX_EPOCH).lasting(NOTICE_LASTS),
        })
    }
}

#[async_trait]
impl<R> AccountMailer for CodeMailer<R>
where
    R: Fn(&AccountMessage) -> DeliveryResult<EmailContent> + Send + Sync + 'static,
{
    async fn send(&self, message: AccountMessage) -> Result<(), MailError> {
        let sent = match self.prepare(&message) {
            Ok(code) => self.delivery.send_code(code).await,
            Err(error) => Err(error),
        };
        match sent {
            Ok(CodeOutcome::Accepted) => Ok(()),
            Ok(CodeOutcome::NotSent) => Err(MailError::NotSent),
            Ok(CodeOutcome::Unknown) => Err(MailError::Unknown),
            // An error from `send_code` means that nothing went.
            Err(error) => {
                tracing::warn!(code = error.code(), "an account message was not sent");
                Err(MailError::NotSent)
            }
        }
    }
}
