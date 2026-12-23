//! Delivering one message to one recipient, and saying exactly what happened.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#adapters).

use std::fmt;
use std::time::Duration;

use uuid::Uuid;

use crate::error::{EmailError, EmailResult};
#[cfg(any(feature = "smtp", feature = "ses", feature = "postmark"))]
use crate::types::Email;
use crate::types::{contains_control, EmailAddress};

/// The longest one provider call may take, from connecting to reading the reply.
///
/// An adapter configured with a longer timeout is held to this in
/// [`deliver`](crate::EmailAdapter::deliver), so a call always ends well before
/// the lease on its attempt.
pub const PROVIDER_CALL_TIME: Duration = Duration::from_secs(10);

/// Name under which our message ID travels to the provider and back in events.
///
/// Postmark limits a metadata name to 20 characters.
pub const MESSAGE_ID_FIELD: &str = "underlay-message-id";

/// Whether a message is needed to run the service or can be turned off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageKind {
    /// Codes, receipts and account notices.
    Service,
    /// News, offers and nudges.
    Optional,
}

impl MessageKind {
    /// The stored word.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Service => "service",
            Self::Optional => "optional",
        }
    }
}

impl fmt::Display for MessageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Finished content. It cannot set recipients or headers.
#[derive(Clone)]
pub struct EmailContent {
    subject: String,
    text: String,
    html: Option<String>,
    reply_to: Option<EmailAddress>,
}

impl EmailContent {
    /// Create content from a subject and a plain text body.
    ///
    /// # Errors
    ///
    /// Refuses a subject holding control characters.
    pub fn new(subject: impl Into<String>, text: impl Into<String>) -> EmailResult<Self> {
        let subject = subject.into();
        if contains_control(&subject) {
            return Err(EmailError::ConfigError(
                "email subject cannot contain control characters".into(),
            ));
        }
        Ok(Self {
            subject,
            text: text.into(),
            html: None,
            reply_to: None,
        })
    }

    /// Add an HTML body.
    pub fn with_html(mut self, html: impl Into<String>) -> Self {
        self.html = Some(html.into());
        self
    }

    /// Set the reply address.
    pub fn with_reply_to(mut self, reply_to: EmailAddress) -> Self {
        self.reply_to = Some(reply_to);
        self
    }
}

impl fmt::Debug for EmailContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EmailContent([REDACTED])")
    }
}

/// The HTTPS address behind the one-click unsubscribe headers.
#[derive(Clone)]
pub struct UnsubscribeUrl(String);

impl UnsubscribeUrl {
    /// # Errors
    ///
    /// Refuses anything but an HTTPS URL that is safe inside a mail header. The
    /// error never quotes the URL, because it holds a token.
    pub fn new(url: impl Into<String>) -> EmailResult<Self> {
        let url = url.into();
        let safe = url.len() <= 900
            && url
                .strip_prefix("https://")
                .is_some_and(|rest| !rest.is_empty())
            && url
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'<' | b'>' | b',' | b'"'));
        if !safe {
            return Err(EmailError::ConfigError(
                "the unsubscribe link must be an HTTPS URL without spaces, commas or brackets"
                    .into(),
            ));
        }
        Ok(Self(url))
    }
}

impl fmt::Debug for UnsubscribeUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UnsubscribeUrl([REDACTED])")
    }
}

/// One message for one recipient.
///
/// An optional message always carries an unsubscribe link and a service message
/// never does, because each has its own constructor.
#[derive(Clone)]
pub struct OutgoingEmail {
    message_id: Uuid,
    to: EmailAddress,
    content: EmailContent,
    unsubscribe: Option<UnsubscribeUrl>,
}

impl OutgoingEmail {
    /// A message needed to run the service.
    ///
    /// # Errors
    ///
    /// Refuses an address a provider could read as anything but one plain mailbox.
    pub fn service(message_id: Uuid, to: EmailAddress, content: EmailContent) -> EmailResult<Self> {
        Self::build(message_id, to, content, None)
    }

    /// A message the person can turn off.
    ///
    /// # Errors
    ///
    /// As [`service`](Self::service).
    pub fn optional(
        message_id: Uuid,
        to: EmailAddress,
        content: EmailContent,
        unsubscribe: UnsubscribeUrl,
    ) -> EmailResult<Self> {
        Self::build(message_id, to, content, Some(unsubscribe))
    }

    fn build(
        message_id: Uuid,
        to: EmailAddress,
        content: EmailContent,
        unsubscribe: Option<UnsubscribeUrl>,
    ) -> EmailResult<Self> {
        let to = plain_mailbox(&to)?;
        let mut content = content;
        if let Some(reply_to) = &mut content.reply_to {
            *reply_to = plain_mailbox(reply_to)?;
        }
        Ok(Self {
            message_id,
            to,
            content,
            unsubscribe,
        })
    }

    /// Our own ID for the message.
    pub fn message_id(&self) -> Uuid {
        self.message_id
    }

    /// Service or optional.
    pub fn kind(&self) -> MessageKind {
        match self.unsubscribe {
            Some(_) => MessageKind::Optional,
            None => MessageKind::Service,
        }
    }

    /// The one recipient.
    pub fn to(&self) -> &EmailAddress {
        &self.to
    }

    /// The subject line.
    pub fn subject(&self) -> &str {
        &self.content.subject
    }

    /// The plain text body.
    pub fn text(&self) -> &str {
        &self.content.text
    }

    /// The HTML body.
    pub fn html(&self) -> Option<&str> {
        self.content.html.as_deref()
    }

    /// The reply address.
    pub fn reply_to(&self) -> Option<&EmailAddress> {
        self.content.reply_to.as_ref()
    }

    /// Every header the message needs beyond the provider's own.
    pub fn headers(&self) -> Vec<(&'static str, String)> {
        match &self.unsubscribe {
            Some(UnsubscribeUrl(url)) => vec![
                ("List-Unsubscribe", format!("<{url}>")),
                ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click".into()),
            ],
            None => Vec::new(),
        }
    }

    /// The shape the adapters already know how to encode. Everything but `from`
    /// was checked on the way in, so an error here means a bad sender.
    #[cfg(any(feature = "smtp", feature = "ses", feature = "postmark"))]
    pub(crate) fn to_email(&self, from: &EmailAddress) -> EmailResult<Email> {
        let from = plain_sender(from)?;
        let email = Email {
            id: self.message_id,
            to: vec![self.to.clone()],
            from,
            reply_to: self.content.reply_to.clone(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: self.content.subject.clone(),
            text_body: Some(self.content.text.clone()),
            html_body: self.content.html.clone(),
            headers: self
                .headers()
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
            created_at: chrono::Utc::now(),
        };
        email.validate_headers()?;
        Ok(email)
    }
}

impl fmt::Debug for OutgoingEmail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutgoingEmail")
            .field("message_id", &self.message_id)
            .field("kind", &self.kind())
            .finish_non_exhaustive()
    }
}

/// One mailbox that every provider reads the same way, with its domain in the
/// ASCII form that stops are checked under.
fn plain_mailbox(address: &EmailAddress) -> EmailResult<EmailAddress> {
    // `name<other@example.com>` would be sent to an address nobody checked for
    // stops, and a comma would make a second recipient.
    if address.email.contains([
        ',', ';', ':', '<', '>', '(', ')', '[', ']', '"', '\\', '\u{feff}',
    ]) {
        return Err(EmailError::InvalidAddress(
            "the address must be one plain mailbox".into(),
        ));
    }
    address.with_ascii_domain()
}

/// A sender must also be ASCII throughout. Not every provider takes more, and a
/// provider's refusal would look like a fault in the message.
pub(crate) fn plain_sender(from: &EmailAddress) -> EmailResult<EmailAddress> {
    let from = plain_mailbox(from)?;
    if from.email.is_ascii() {
        Ok(from)
    } else {
        Err(EmailError::InvalidAddress(
            "the sender must be an ASCII address".into(),
        ))
    }
}

/// What happened to one attempt.
///
/// Only [`TryLater`](Self::TryLater) and [`NotReady`](Self::NotReady) mean the
/// message may be sent again. Both promise that the provider did not take it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// The provider took the message.
    Accepted {
        /// The provider's ID, where it gives one.
        provider_message_id: Option<String>,
    },
    /// The provider will never take this message.
    Refused { reason: OutcomeReason },
    /// Definitely not taken. The same message may work later.
    TryLater {
        reason: OutcomeReason,
        /// How long the provider asked us to wait.
        wait: Option<Duration>,
    },
    /// Definitely not taken, because our credentials or settings are wrong.
    NotReady { reason: OutcomeReason },
    /// We cannot tell. Sending again could deliver the message twice.
    Unknown { reason: OutcomeReason },
}

impl DeliveryOutcome {
    /// The stored word.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Accepted { .. } => "accepted",
            Self::Refused { .. } => "refused",
            Self::TryLater { .. } => "try_later",
            Self::NotReady { .. } => "not_ready",
            Self::Unknown { .. } => "unknown",
        }
    }

    /// Why, unless it was accepted.
    pub const fn reason(&self) -> Option<OutcomeReason> {
        match self {
            Self::Accepted { .. } => None,
            Self::Refused { reason }
            | Self::TryLater { reason, .. }
            | Self::NotReady { reason }
            | Self::Unknown { reason } => Some(*reason),
        }
    }

    pub(crate) const fn not_ready(reason: OutcomeReason) -> Self {
        Self::NotReady { reason }
    }
}

#[cfg(any(feature = "smtp", feature = "ses", feature = "postmark"))]
impl DeliveryOutcome {
    pub(crate) const fn refused(reason: OutcomeReason) -> Self {
        Self::Refused { reason }
    }

    pub(crate) const fn try_later(reason: OutcomeReason) -> Self {
        Self::TryLater { reason, wait: None }
    }

    pub(crate) const fn unknown(reason: OutcomeReason) -> Self {
        Self::Unknown { reason }
    }
}

macro_rules! outcome_reasons {
    ($($(#[$doc:meta])* $variant:ident => $word:literal,)+) => {
        /// Why an attempt ended as it did: a fixed word, never the provider's text,
        /// which can quote the address.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum OutcomeReason {
            $($(#[$doc])* $variant,)+
        }

        impl OutcomeReason {
            /// The stored word.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $word,)+
                }
            }
        }
    };
}

outcome_reasons! {
    /// The adapter has no `deliver` of its own, or there is no stream for this kind.
    NotSupported => "not_supported",
    /// The provider refused our credentials.
    Credentials => "credentials",
    /// The provider refused our sender or its domain.
    Sender => "sender",
    /// Another setting is wrong, such as the stream or TLS.
    Settings => "settings",
    /// The provider has paused, or not approved, our account.
    Account => "account",
    /// The provider refused the content or a field.
    InvalidMessage => "invalid_message",
    /// The message is too large.
    TooLarge => "too_large",
    /// The provider refused the recipient.
    Recipient => "recipient",
    /// The recipient is on the provider's own list.
    ProviderBlocked => "provider_blocked",
    /// We are sending too fast.
    RateLimited => "rate_limited",
    /// The provider said it cannot take mail now.
    ProviderBusy => "provider_busy",
    /// The connection failed before the message was handed over.
    ConnectFailed => "connect_failed",
    /// Time ran out once connected.
    TimedOut => "timed_out",
    /// The connection was lost after the message may have been handed over.
    ConnectionLost => "connection_lost",
    /// The reply could not be read, or is not one we know.
    UnclearReply => "unclear_reply",
}

impl fmt::Display for OutcomeReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a provider can do beyond accepting a message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AdapterSupport {
    /// How long the provider refuses a duplicate, if it does.
    pub refuses_duplicates_for: Option<Duration>,
    /// Whether [`lookup`](crate::EmailAdapter::lookup) can find a message by our ID.
    pub lookup: bool,
}

/// The answer to looking a message up by our ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageLookup {
    /// The provider has it, so it was accepted.
    Found { provider_message_id: String },
    /// The provider does not list it. That proves nothing.
    NotFound,
    /// The provider cannot look messages up, or did not answer.
    Unavailable,
}

/// What a provider says its account is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailAccount {
    /// The provider confirmed that it delivers to nobody.
    Test,
    /// The provider confirmed that it delivers.
    Live,
    /// The provider cannot say, or did not answer.
    Unknown,
}

/// The result of checking an adapter's stream before it is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamCheck {
    /// Nothing is known to be wrong.
    Ready,
    /// A setting is wrong. Names it, without a secret.
    Wrong(&'static str),
    /// The provider did not answer.
    Unread,
}

/// A provider's ID, if it is one we can safely store and log.
#[cfg(any(feature = "ses", feature = "postmark"))]
pub(crate) fn clean_provider_id(id: Option<String>) -> Option<String> {
    id.filter(|id| {
        !id.is_empty()
            && id.len() <= 200
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.@".contains(&byte))
    })
}

#[cfg(test)]
#[path = "tests/deliver_tests.rs"]
mod tests;
