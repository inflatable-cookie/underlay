//! The account flows' codes, sent by [`Delivery::send_code`].
//!
//! It is here and not in `underlay-auth`, so that an app with only one of the two
//! crates does not need the other.

use async_trait::async_trait;
use underlay_auth::accounts::{AccountMailer, AccountMessage, MailError, MessageContent};
use underlay_email::{EmailAddress, EmailContent};

use crate::error::{DeliveryError, DeliveryResult};
use crate::{CodeMessage, CodeOutcome, Delivery};

/// Give this to `Accounts::with_mailer`. The code stays in memory.
pub struct CodeMailer<R> {
    delivery: Delivery,
    purpose: String,
    render: R,
}

impl<R> CodeMailer<R>
where
    R: Fn(&AccountMessage) -> DeliveryResult<EmailContent> + Send + Sync + 'static,
{
    /// `purpose` is the service purpose in your list that codes are sent for.
    /// `render` writes the message. It must not store or log it.
    pub fn new(delivery: Delivery, purpose: impl Into<String>, render: R) -> Self {
        Self {
            delivery,
            purpose: purpose.into(),
            render,
        }
    }

    fn code(&self, message: &AccountMessage) -> DeliveryResult<CodeMessage> {
        let MessageContent::Code { expires_at, .. } = &message.content else {
            return Err(DeliveryError::product("only codes are sent this way"));
        };
        let to = EmailAddress::new(&message.address).map_err(|_| crate::AddressError)?;
        let account = message.account.map(underlay_core::Uuid::into_inner);
        let content = (self.render)(message)?;
        let purpose = self.purpose.as_str();
        Ok(CodeMessage::new(purpose, account, to, content, *expires_at))
    }
}

#[async_trait]
impl<R> AccountMailer for CodeMailer<R>
where
    R: Fn(&AccountMessage) -> DeliveryResult<EmailContent> + Send + Sync + 'static,
{
    async fn send(&self, message: AccountMessage) -> Result<(), MailError> {
        let sent = match self.code(&message) {
            Ok(code) => self.delivery.send_code(code).await,
            Err(error) => Err(error),
        };
        match sent {
            Ok(CodeOutcome::Accepted) => Ok(()),
            Ok(CodeOutcome::NotSent) => Err(MailError::NotSent),
            Ok(CodeOutcome::Unknown) => Err(MailError::Unknown),
            // An error from `send_code` means that nothing went.
            Err(error) => {
                tracing::warn!(code = error.code(), "an account code was not sent");
                Err(MailError::NotSent)
            }
        }
    }
}
