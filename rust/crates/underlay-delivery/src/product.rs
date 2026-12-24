//! What the product supplies.

use std::fmt;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::PgConnection;
use underlay_email::{EmailAddress, EmailContent, EventKind, MessageKind};
use uuid::Uuid;

use crate::clicks::MessageLinks;
use crate::error::DeliveryResult;
use crate::purposes::PurposeList;
use crate::words::MessageStatus;

/// What the product supplies. `conn` is the open transaction: do not commit it
/// or call the network. Add rows, and update only rows the product never locks
/// before calling Underlay.
#[async_trait]
pub trait DeliveryProduct: Send + Sync + 'static {
    /// Every purpose, with the list's version. Read once at start-up.
    fn purposes(&self) -> PurposeList;

    /// Whether this build can render this version of a template. While old and new
    /// builds run together, one that cannot leaves the message to the others.
    fn has_template(&self, template: &Template) -> bool;

    /// The finished content. It may be asked for again, and the same message must
    /// give the same content. Nothing is locked and no transaction is open.
    ///
    /// Optional mail must show `links.unsubscribe()` in every body, or it is not sent.
    ///
    /// Never called for a code, whose content comes with it.
    async fn render(
        &self,
        message: &MessageRef,
        links: &MessageLinks<'_>,
    ) -> DeliveryResult<EmailContent>;

    /// Is it still wanted, and at what address? Reads only; takes no lock.
    ///
    /// Asked just before each attempt, codes included. If `message.address`
    /// is set, answer with that or skip, even for someone with an account: a code may go
    /// to an address they are changing to.
    async fn check(&self, conn: &mut PgConnection, message: &MessageRef) -> DeliveryResult<Check>;

    /// A provider told us about a message, or a message came to an end.
    ///
    /// Called once for each new event, even if the status stays the same. Not
    /// called when a message is queued, tried or put back for another try. A
    /// complaint about an optional message, or an unsubscribe from one, is recorded as
    /// a withdrawal here first.
    async fn changed(
        &self,
        _conn: &mut PgConnection,
        _change: &MessageChange,
    ) -> DeliveryResult<()> {
        Ok(())
    }

    /// Something staff should look at. It names nobody.
    fn alert(&self, alert: &DeliveryAlert) {
        tracing::error!(code = alert.code(), "{alert}");
    }
}

/// What to render, and what to put in it.
#[derive(Clone, PartialEq)]
pub struct Template {
    pub key: String,
    pub version: String,
    /// Stored as given. Never put a code, a link that signs someone in or any other
    /// secret here: send those with
    /// [`send_code`](crate::Delivery::send_code).
    pub inputs: Value,
}

impl Template {
    pub fn new(key: impl Into<String>, version: impl Into<String>, inputs: Value) -> Self {
        Self {
            key: key.into(),
            version: version.into(),
            inputs,
        }
    }
}

impl fmt::Debug for Template {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Template")
            .field("key", &self.key)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// A stored message, for the product to render or check.
#[derive(Clone)]
#[non_exhaustive]
pub struct MessageRef {
    pub id: Uuid,
    pub purpose: String,
    /// `None` for a contact, and for a code that names nobody.
    pub person_id: Option<Uuid>,
    /// Set only if it was fixed when the message was made.
    pub address: Option<EmailAddress>,
    /// `None` for a code.
    pub template: Option<Template>,
}

impl fmt::Debug for MessageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageRef")
            .field("id", &self.id)
            .field("purpose", &self.purpose)
            .field("template", &self.template)
            .finish_non_exhaustive()
    }
}

/// The product's answer just before an attempt.
#[derive(Clone)]
#[must_use]
pub struct Check(pub(crate) Result<EmailAddress, &'static str>);

impl Check {
    /// Still wanted, at this address.
    pub fn send(to: EmailAddress) -> Self {
        Self(Ok(to))
    }

    /// No longer wanted. `reason` is a short fixed word, and is stored.
    pub fn skip(reason: &'static str) -> Self {
        Self(Err(reason))
    }
}

impl fmt::Debug for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Ok(_) => f.write_str("Check::send([REDACTED])"),
            Err(reason) => write!(f, "Check::skip({reason:?})"),
        }
    }
}

/// What happened to a message.
#[derive(Clone)]
#[non_exhaustive]
pub struct MessageChange {
    pub message_id: Uuid,
    pub purpose: String,
    pub kind: MessageKind,
    /// `None` for a contact, and for anyone whose records are being deleted.
    pub person_id: Option<Uuid>,
    /// `None` once the records are being deleted.
    pub address: Option<EmailAddress>,
    /// The status now. `None` is one stored by a newer build.
    pub status: Option<MessageStatus>,
    pub status_changed: bool,
    /// The provider event behind it, if there was one.
    pub event: Option<EventKind>,
}

impl fmt::Debug for MessageChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageChange")
            .field("message_id", &self.message_id)
            .field("purpose", &self.purpose)
            .field("status", &self.status)
            .field("status_changed", &self.status_changed)
            .field("event", &self.event)
            .finish_non_exhaustive()
    }
}

/// Something staff should look at.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DeliveryAlert {
    /// Nothing is sent or changed by this process until its settings are right.
    #[error("this process does not hold the right hash keys: {problems}")]
    KeysWrong { problems: String },
    /// The same event came twice with different content. The second was ignored.
    #[error("{provider} sent an event again with different content")]
    EventConflict { provider: &'static str },
    /// The provider refuses our credentials or settings. Nothing is lost: messages
    /// wait, and one a minute goes through as a test. Codes fail until it passes.
    #[error("{provider} stream {stream:?} is paused: {reason}")]
    StreamPaused {
        provider: String,
        stream: String,
        reason: &'static str,
    },
    /// Lifting our stop does not lift theirs. Staff do that at the provider.
    #[error("{provider} held back message {message_id} because of its own list")]
    ProviderBlocked { provider: String, message_id: Uuid },
}

impl DeliveryAlert {
    /// A fixed code to route on.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::KeysWrong { .. } => "delivery.keys_wrong",
            Self::EventConflict { .. } => "delivery.event_conflict",
            Self::StreamPaused { .. } => "delivery.stream_paused",
            Self::ProviderBlocked { .. } => "delivery.provider_blocked",
        }
    }
}
