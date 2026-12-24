//! Sending a code from memory, now.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#code-messages).

use std::fmt;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use underlay_email::{DeliveryOutcome, EmailAddress, EmailContent, MessageKind};
use uuid::Uuid;

use crate::delivery::{begin, once_more, Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::locks::{enter, Isolation};
use crate::queue::{NewMessage, Sent};
use crate::send::Next;
use crate::stops::erasure_of;
use crate::words::{Channel, MessageStatus};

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
    ends: Ends,
    content: EmailContent,
}

/// When a code or notice is no longer worth sending.
#[derive(Clone, Copy)]
pub(crate) enum Ends {
    At(DateTime<Utc>),
    /// This long after it is stored, by the database's clock. Ours may be wrong.
    #[cfg_attr(
        not(feature = "accounts"),
        expect(dead_code, reason = "only account notices end this way")
    )]
    In(TimeDelta),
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
        Self::ending(purpose, person, address, content, Ends::At(ends_at))
    }

    pub(crate) fn ending(
        purpose: impl Into<String>,
        person: Option<Uuid>,
        address: EmailAddress,
        content: EmailContent,
        ends: Ends,
    ) -> Self {
        let who = match person {
            Some(person) => Recipient::person(person, Some(address)),
            None => Recipient::contact(address),
        };
        Self {
            sent: Sent::new(purpose, who, Utc::now()),
            ends,
            content,
        }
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
        let id = once_more!(self.add_code(&message.sent, message.ends))?;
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

    async fn add_code(&self, sent: &Sent, ends: Ends) -> DeliveryResult<Uuid> {
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        let (channel, kind) = (Channel::Email, MessageKind::Service);
        let (keys, canonical, kind) = self.lock_sent(&mut tx, sent, channel, Some(kind)).await?;
        if let Some(person) = sent.who.person {
            if erasure_of(&mut tx, person).await?.is_some() {
                return Err(DeliveryError::PersonErased);
            }
        }
        let expires_at = match ends {
            Ends::At(at) => at,
            Ends::In(time) => {
                let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
                    .fetch_one(&mut *tx)
                    .await?;
                now + time
            }
        };
        let new = NewMessage {
            key: None,
            channel,
            kind,
            group: None,
            sent,
            expires_at,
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
        if let Err(error) = self.close(id, Some("gave_up")).await {
            tracing::warn!(message_id = %id, %error, "a code was not closed");
        }
    }
}
