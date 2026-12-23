//! What a provider tells us later, checked and in one shape for every provider.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#provider-event).

use std::fmt;

use chrono::{DateTime, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::types::EmailAddress;

macro_rules! event_kinds {
    ($($(#[$doc:meta])* $variant:ident => $word:literal,)+) => {
        /// What a provider told us later.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum EventKind {
            $($(#[$doc])* $variant,)+
        }

        impl EventKind {
            /// Every known value.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The stored word.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $word,)+
                }
            }

            /// Read a stored word. `None` means this build does not know it.
            pub fn parse(word: &str) -> Option<Self> {
                match word {
                    $($word => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

event_kinds! {
    Delivered => "delivered",
    HardBounce => "hard_bounce",
    SoftBounce => "soft_bounce",
    Complaint => "complaint",
    Unsubscribed => "unsubscribed",
    /// The provider took the message and then held it back, for example because
    /// the address is on its own list. It is not a new bounce or complaint.
    ProviderBlocked => "provider_blocked",
    /// The provider lifted its own block. That lifts nothing of ours.
    ProviderUnblocked => "provider_unblocked",
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One genuine event about one recipient.
///
/// Only build one from a body that was proved genuine. A forged one can stop
/// somebody's codes.
#[derive(Clone)]
pub struct ProviderEvent {
    provider: &'static str,
    kind: EventKind,
    key: String,
    content: Vec<u8>,
    message_id: Option<Uuid>,
    provider_message_id: Option<String>,
    recipient: Option<EmailAddress>,
    occurred_at: Option<DateTime<Utc>>,
}

impl ProviderEvent {
    /// `provider` is the adapter's name. `key` is the same each time the provider
    /// sends this event, and differs for every other. `content` is the body it came in.
    pub fn new(
        provider: &'static str,
        kind: EventKind,
        key: impl Into<String>,
        content: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            provider,
            kind,
            key: key.into(),
            content: content.into(),
            message_id: None,
            provider_message_id: None,
            recipient: None,
            occurred_at: None,
        }
    }

    /// Our own message ID, as it came back.
    pub fn with_message_id(mut self, id: Option<Uuid>) -> Self {
        self.message_id = id;
        self
    }

    /// The provider's message ID. One that is not safe to store is left out.
    pub fn with_provider_message_id(mut self, id: Option<String>) -> Self {
        self.provider_message_id = clean_provider_id(id);
        self
    }

    /// The address the event is about.
    pub fn with_recipient(mut self, recipient: Option<EmailAddress>) -> Self {
        self.recipient = recipient;
        self
    }

    /// When the provider says it happened.
    pub fn with_occurred_at(mut self, at: Option<DateTime<Utc>>) -> Self {
        self.occurred_at = at;
        self
    }

    pub fn provider(&self) -> &'static str {
        self.provider
    }

    pub fn kind(&self) -> EventKind {
        self.kind
    }

    /// It can hold an address, so store only a keyed hash of it.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// It holds an address, so store only a keyed hash of it.
    pub fn content(&self) -> &[u8] {
        &self.content
    }

    pub fn message_id(&self) -> Option<Uuid> {
        self.message_id
    }

    pub fn provider_message_id(&self) -> Option<&str> {
        self.provider_message_id.as_deref()
    }

    pub fn recipient(&self) -> Option<&EmailAddress> {
        self.recipient.as_ref()
    }

    pub fn occurred_at(&self) -> Option<DateTime<Utc>> {
        self.occurred_at
    }
}

impl fmt::Debug for ProviderEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderEvent")
            .field("provider", &self.provider)
            .field("kind", &self.kind)
            .field("message_id", &self.message_id)
            .finish_non_exhaustive()
    }
}

/// Why a webhook body gave no events. It never quotes the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum EventRefused {
    /// Not proved to come from our own account at the provider.
    #[error("the event is not genuine")]
    NotGenuine,
    /// Genuine, and signed too long ago to be new.
    #[error("the event was signed too long ago")]
    TooOld,
    /// Genuine, but not in a shape we know. Sending it again cannot help, so
    /// raise an alert.
    #[error("the event could not be read")]
    Unreadable,
    /// It could not be checked now, so the provider should send it again.
    #[error("the event could not be checked")]
    Unavailable,
}

impl EventRefused {
    /// The HTTP status to answer with.
    pub const fn status(self) -> u16 {
        match self {
            Self::NotGenuine | Self::TooOld => 401,
            Self::Unreadable => 200,
            Self::Unavailable => 503,
        }
    }
}

/// What a provider answers when asked for the addresses it has stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderStops {
    /// Every one since the time asked for.
    Listed(Vec<ProviderStop>),
    /// The provider keeps no list we can read.
    NotSupported,
    /// The provider did not answer, or not in full.
    Unavailable,
}

/// One address on a provider's list.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderStop {
    pub address: EmailAddress,
    pub reason: ProviderStopReason,
    pub at: DateTime<Utc>,
}

impl fmt::Debug for ProviderStop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderStop")
            .field("reason", &self.reason)
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

/// Why a provider stopped an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderStopReason {
    HardBounce,
    Complaint,
    Unsubscribed,
}

/// A provider's ID, if it is one we can safely store and log.
pub(crate) fn clean_provider_id(id: Option<String>) -> Option<String> {
    id.filter(|id| {
        !id.is_empty()
            && id.len() <= 200
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.@".contains(&byte))
    })
}

/// A provider's recipient, which may come with a display name around it.
#[cfg(any(feature = "ses", feature = "postmark", feature = "resend"))]
pub(crate) fn recipient(text: &str) -> Option<EmailAddress> {
    let address = match text.rsplit_once('<') {
        Some((_, rest)) => rest.strip_suffix('>')?,
        None => text,
    };
    EmailAddress::new(address).ok()
}

/// A time as the providers write it.
#[cfg(any(feature = "ses", feature = "postmark", feature = "resend"))]
pub(crate) fn time(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    value.as_str()?.parse().ok()
}

#[cfg(test)]
#[path = "tests/events_tests.rs"]
mod tests;
