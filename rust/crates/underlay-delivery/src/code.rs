//! Sending a code from memory, now.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#code-messages).

use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use underlay_email::{DeliveryOutcome, EmailAddress, EmailContent};
use uuid::Uuid;

use crate::delivery::{begin, once_more, Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::locks::{enter, Isolation};
use crate::queue::{NewMessage, Sent};
use crate::send::{Next, Stored};
use crate::stops::erasure_of;
use crate::words::MessageStatus;

/// How long to wait before each further try.
const TRY_AGAIN: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];
/// A provider that asks for longer than this gets no further try, because someone
/// is waiting for the code.
const LONGEST_WAIT: Duration = Duration::from_secs(10);

/// A message holding a code, or a link that signs someone in. It exists only in
/// memory, and cannot be printed.
#[derive(Clone)]
pub struct CodeMessage {
    sent: Sent,
    content: EmailContent,
}

impl CodeMessage {
    /// `person` is given when the flow is for a known account, so that their export
    /// and erasure find it. A code asked for by someone not signed in names nobody.
    ///
    /// `ends_at` is when the code stops working. It is never sent after that.
    pub fn new(
        purpose: impl Into<String>,
        person: Option<Uuid>,
        address: EmailAddress,
        content: EmailContent,
        ends_at: DateTime<Utc>,
    ) -> Self {
        let who = match person {
            Some(person) => Recipient::person(person, Some(address)),
            None => Recipient::contact(address),
        };
        let mut sent = Sent::new(purpose, who, Utc::now());
        sent.expires_at = ends_at;
        Self { sent, content }
    }
}

impl fmt::Debug for CodeMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeMessage")
            .field("purpose", &self.sent.purpose)
            .finish_non_exhaustive()
    }
}

/// Whether a code went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "tell the person if the code did not go"]
pub enum CodeOutcome {
    /// The provider took it.
    Accepted,
    /// It did not go, and never will.
    NotSent,
    /// It may have gone. Say so where the flow allows it, and offer another.
    Unknown,
}

impl Delivery {
    /// Send a code now, with every check a queued message gets. Not in a
    /// transaction: call it after the code itself is committed.
    ///
    /// It can take half a minute. A public page must reply without waiting for it,
    /// or the wait shows which addresses have an account. Count it as work in hand
    /// at shutdown.
    ///
    /// # Errors
    ///
    /// Nothing was sent. `Busy` means that another change to the same person or
    /// address did not finish in time.
    pub async fn send_code(&self, message: CodeMessage) -> DeliveryResult<CodeOutcome> {
        let id = once_more!(self.add_code(&message.sent))?;
        let mut waits = TRY_AGAIN.into_iter();
        loop {
            let again = waits.next();
            let next = if again.is_some() {
                Next::Retry
            } else {
                Next::Fail
            };
            let asked = match self.attempt(id, &message.content, next).await {
                Ok(None) => return Ok(CodeOutcome::NotSent),
                Ok(Some(DeliveryOutcome::Accepted { .. })) => return Ok(CodeOutcome::Accepted),
                Ok(Some(DeliveryOutcome::Unknown { .. })) => return Ok(CodeOutcome::Unknown),
                Ok(Some(DeliveryOutcome::TryLater { wait, .. })) => wait,
                Ok(Some(DeliveryOutcome::Refused { .. } | DeliveryOutcome::NotReady { .. })) => {
                    return Ok(CodeOutcome::NotSent)
                }
                Err(DeliveryError::Busy) => None,
                Err(error) => {
                    self.give_up(id).await;
                    return Err(error);
                }
            };
            let wait = again
                .map(|standard| asked.unwrap_or_default().max(standard))
                .filter(|wait| *wait <= LONGEST_WAIT);
            let Some(wait) = wait else {
                self.give_up(id).await;
                return Ok(CodeOutcome::NotSent);
            };
            tokio::time::sleep(wait).await;
        }
    }

    async fn add_code(&self, sent: &Sent) -> DeliveryResult<Uuid> {
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        let (keys, canonical) = self.lock_sent(&mut tx, sent).await?;
        if let Some(person) = sent.who.person {
            if erasure_of(&mut tx, person).await?.is_some() {
                return Err(DeliveryError::PersonErased);
            }
        }
        let new = NewMessage {
            key: None,
            sent,
            canonical: canonical.as_ref(),
            template: None,
            status: MessageStatus::Sending,
            reason: None,
            erasure: None,
        };
        let id = new.insert(&mut tx, &keys).await?;
        tx.commit().await?;
        id.ok_or(DeliveryError::Busy)
    }

    /// Close a code that gets no further try. If this fails, the sweep does it.
    async fn give_up(&self, id: Uuid) {
        let close = async {
            let mut tx = begin(&self.pool).await?;
            let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
            let open: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM delivery.message m
                 WHERE id = $1 AND status = 'sending' AND NOT EXISTS (
                     SELECT FROM delivery.attempt a
                     WHERE a.message_id = m.id AND a.outcome IS NULL)
                 FOR NO KEY UPDATE",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            if open.is_some() {
                if let Some(message) = Stored::read(&mut tx, id).await? {
                    let status = MessageStatus::Failed;
                    self.end(&mut tx, &message, status, Some("gave_up")).await?;
                }
            }
            tx.commit().await?;
            DeliveryResult::Ok(())
        };
        if let Err(error) = close.await {
            tracing::warn!(message_id = %id, %error, "a code was not closed");
        }
    }
}
