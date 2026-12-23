//! What the product supplies.

use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_email::{EmailAddress, EventKind, MessageKind};
use uuid::Uuid;

use crate::error::DeliveryResult;
use crate::purposes::PurposeList;
use crate::words::{MessageStatus, SuppressionReason, SuppressionScope, SuppressionSource};

/// What the product supplies. `conn` is the open transaction: do not commit it
/// or call the network. Add rows, and update only rows the product never locks
/// before calling Underlay.
#[async_trait]
pub trait DeliveryProduct: Send + Sync + 'static {
    /// Every purpose, with the list's version. Read once at start-up.
    fn purposes(&self) -> PurposeList;

    /// A provider told us about a message, or a message changed status.
    ///
    /// Called once for each new event, even if the status stays the same. Until
    /// consent lives here, record a complaint's or an unsubscribe's withdrawal in
    /// the product's own tables.
    async fn changed(
        &self,
        _conn: &mut PgConnection,
        _change: &MessageChange,
    ) -> DeliveryResult<()> {
        Ok(())
    }

    /// A stop was added, or asked for again. While the product still has a stop
    /// table of its own, write it there too and return that row's key.
    ///
    /// Keep one old row for each stop. If the row belongs to another live stop, the
    /// stop is still added here, and staff are alerted. The same key given to [`Delivery::copy_stops`](crate::Delivery::copy_stops)
    /// is then known. Return `None` to write nothing.
    async fn stop_added(
        &self,
        _conn: &mut PgConnection,
        _stop: &StopAdded,
    ) -> DeliveryResult<Option<String>> {
        Ok(None)
    }

    /// Something staff should look at. It names nobody.
    fn alert(&self, alert: &DeliveryAlert) {
        tracing::error!(code = alert.code(), "{alert}");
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

/// A stop that was just added, or moved forward because it was asked for again.
#[derive(Clone)]
#[non_exhaustive]
pub struct StopAdded {
    pub id: Uuid,
    /// `None` if the stop may be kept only as a hash, because the person may have
    /// been deleted. Do not store an address for it from anywhere else.
    pub address: Option<EmailAddress>,
    pub scope: SuppressionScope,
    pub reason: SuppressionReason,
    pub source: SuppressionSource,
    pub person_id: Option<Uuid>,
    pub stopped_at: DateTime<Utc>,
    /// The product's own row for this stop, if it is known. Move that one forward
    /// instead of adding another.
    pub old_key: Option<String>,
    /// It was already there, and was asked for again.
    pub repeated: bool,
}

impl fmt::Debug for StopAdded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StopAdded")
            .field("id", &self.id)
            .field("scope", &self.scope)
            .field("reason", &self.reason)
            .field("source", &self.source)
            .field("repeated", &self.repeated)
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
    /// The product's old table has one row for two stops, so lifting one of them
    /// there may leave the wrong one. Staff should compare the two tables.
    #[error("stop {stop} shares its row in the old table with another stop")]
    OldRowShared { stop: Uuid },
    /// Lifting our stop does not lift theirs. Staff do that at the provider.
    #[error("{provider} held back message {message_id} because of its own list")]
    ProviderBlocked {
        provider: &'static str,
        message_id: Uuid,
    },
}

impl DeliveryAlert {
    /// A fixed code to route on.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::KeysWrong { .. } => "delivery.keys_wrong",
            Self::EventConflict { .. } => "delivery.event_conflict",
            Self::OldRowShared { .. } => "delivery.old_row_shared",
            Self::ProviderBlocked { .. } => "delivery.provider_blocked",
        }
    }
}
