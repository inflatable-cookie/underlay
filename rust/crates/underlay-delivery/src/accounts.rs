//! The account flows' codes and notices.
//!
//! A code goes by [`Delivery::send_code`], from memory. A notice goes by
//! [`Delivery::queue`], in the transaction of the change it reports.
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#account-notices).
//!
//! It is here and not in `underlay-auth`, so that an app with only one of the two
//! crates does not need the other.

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use underlay_auth::accounts::{
    AccountCode, AccountMailer, AccountNotice, MailError, NoticeContent,
};
use underlay_auth::{AuthError, AuthResult};
use underlay_email::{EmailAddress, EmailContent};
use uuid::Uuid;

use crate::error::{DeliveryError, DeliveryResult};
use crate::{CodeMessage, CodeOutcome, Delivery, Recipient, ServiceMessage, Template};

/// Long enough for a paused stream or stopped workers to be noticed and put right over a
/// weekend, and soon enough for the owner to act on it.
const NOTICE_LASTS: TimeDelta = TimeDelta::days(3);

/// A notice as it is stored, for your [`has_template`](crate::DeliveryProduct::has_template)
/// and [`render`](crate::DeliveryProduct::render).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedNotice {
    /// When it happened. The message can arrive days later, so say this in it.
    pub at: DateTime<Utc>,
    #[serde(flatten)]
    pub content: NoticeContent,
}

impl SavedNotice {
    const TEMPLATE: &str = "account_notice";
    const VERSION: &str = "1";

    /// `None` if the template is another one, or a notice that only a newer build knows.
    pub fn read(template: &Template) -> Option<Self> {
        if template.key != Self::TEMPLATE || template.version != Self::VERSION {
            return None;
        }
        Self::deserialize(&template.inputs).ok()
    }

    fn template(&self) -> DeliveryResult<Template> {
        let inputs = serde_json::to_value(self).map_err(DeliveryError::product)?;
        Ok(Template::new(Self::TEMPLATE, Self::VERSION, inputs))
    }
}

/// Give this to `Accounts::with_mailer`. A code stays in memory. A notice is queued as
/// service mail, and your [`DeliveryProduct`](crate::DeliveryProduct) renders it.
pub struct CodeMailer<R> {
    delivery: Delivery,
    purpose: String,
    render: R,
}

impl<R> CodeMailer<R>
where
    R: Fn(&AccountCode) -> DeliveryResult<EmailContent> + Send + Sync + 'static,
{
    /// `purpose` is the service purpose in your list that codes and notices are sent
    /// for. `render` writes the message for a code. It must not store or log it.
    ///
    /// # Errors
    ///
    /// [`TemplateUnknown`](DeliveryError::TemplateUnknown) if your `has_template` does not
    /// take a [`SavedNotice`]. Every change that sends one would fail.
    pub fn new(delivery: Delivery, purpose: impl Into<String>, render: R) -> DeliveryResult<Self> {
        let sample = SavedNotice {
            at: Utc::now(),
            content: NoticeContent::AddressChanged,
        };
        delivery.knows(&sample.template()?)?;
        Ok(Self {
            delivery,
            purpose: purpose.into(),
            render,
        })
    }

    fn prepare(&self, code: &AccountCode) -> DeliveryResult<CodeMessage> {
        let to = EmailAddress::new(&code.address).map_err(|_| crate::AddressError)?;
        let account = code.account.map(underlay_core::Uuid::into_inner);
        let content = (self.render)(code)?;
        let purpose = self.purpose.as_str();
        Ok(CodeMessage::new(
            purpose,
            account,
            to,
            content,
            code.expires_at,
        ))
    }

    async fn queue(&self, conn: &mut PgConnection, notice: &AccountNotice) -> DeliveryResult<()> {
        let to = EmailAddress::new(&notice.address).map_err(|_| crate::AddressError)?;
        // The database's clock, because the expiry is compared with it. Ours may be wrong.
        let at: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *conn)
            .await?;
        let content = notice.content.clone();
        let template = SavedNotice { at, content }.template()?;
        let who = Recipient::person(notice.account.into_inner(), Some(to));
        // A new key each time: a change that is tried again was rolled back with its notice.
        let key = Uuid::now_v7().to_string();
        let message = ServiceMessage::new(key, &self.purpose, who, at, template);
        self.delivery
            .queue(conn, &message.until(at + NOTICE_LASTS))
            .await?;
        Ok(())
    }
}

#[async_trait]
impl<R> AccountMailer for CodeMailer<R>
where
    R: Fn(&AccountCode) -> DeliveryResult<EmailContent> + Send + Sync + 'static,
{
    async fn send_code(&self, code: AccountCode) -> Result<(), MailError> {
        let sent = match self.prepare(&code) {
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

    async fn save_notice(&self, conn: &mut PgConnection, notice: &AccountNotice) -> AuthResult<()> {
        match self.queue(conn, notice).await {
            Ok(()) => Ok(()),
            // No mail can ever go there. Refusing would leave an account that nobody, not
            // even support, could change.
            Err(DeliveryError::Address(_)) => {
                tracing::warn!("an account notice has an address that mail cannot go to");
                Ok(())
            }
            // Its owner is leaving, and nothing of theirs has changed. Whoever asked must
            // not be able to tell.
            Err(DeliveryError::PersonErased) if notice.content == NoticeContent::AddressTaken => {
                Ok(())
            }
            Err(error) => Err(AuthError::Internal(format!(
                "an account notice was not saved: {}",
                error.code()
            ))),
        }
    }
}
