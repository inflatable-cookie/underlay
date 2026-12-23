//! Email infrastructure for Underlay applications.
//!
//! The crate exposes an adapter-based email manager with no-op, SMTP, SES,
//! and Postmark backends. All backends implement `EmailAdapter`; use `AdapterType` and the
//! adapter-specific config types to select one.
//!
//! [`EmailAdapter::deliver`] sends one message to one recipient and reports one
//! of five outcomes. [`MailStreams`] keeps service and optional mail apart and
//! checks each provider account before anything is sent.
//!
//! `PostmarkEvents`, `SesEvents` and `ResendEvents` check that a webhook is
//! genuine and translate it into [`ProviderEvent`]s.

mod adapter;
pub mod adapters;
mod deliver;
mod error;
mod events;
mod manager;
#[cfg(feature = "config")]
mod section;
mod streams;
#[cfg(feature = "templates")]
mod templates;
mod types;

#[cfg(test)]
#[path = "tests/support.rs"]
mod tests_support;

pub use adapter::{EmailAdapter, NoopAdapter};
pub use deliver::{
    AdapterSupport, DeliveryOutcome, EmailContent, MailAccount, MessageKind, MessageLookup,
    OutcomeReason, OutgoingEmail, StreamCheck, UnsubscribeUrl, MESSAGE_ID_FIELD,
    PROVIDER_CALL_TIME,
};
pub use error::{EmailError, EmailResult};
pub use events::{
    EventKind, EventRefused, ProviderEvent, ProviderStop, ProviderStopReason, ProviderStops,
};
pub use manager::{AdapterType, EmailManager, EmailManagerConfig, SesConfig, SmtpConfig, TlsMode};
pub use streams::{
    AccountCheck, MailAlert, MailProblem, MailSetupError, MailStream, MailStreams, StartedMail,
    UnknownAccountCheck,
};
pub use types::{Email, EmailAddress, EmailBuilder, SendResult};

#[cfg(feature = "smtp")]
pub use adapters::SmtpAdapter;

#[cfg(feature = "ses")]
pub use adapters::{SesAdapter, SesEvents, SesNotice, SnsSubscription};

#[cfg(feature = "postmark")]
pub use adapters::{PostmarkAdapter, PostmarkConfig, PostmarkEvents, DEFAULT_POSTMARK_TIMEOUT};

#[cfg(feature = "resend")]
pub use adapters::ResendEvents;

#[cfg(feature = "templates")]
pub use templates::{EmailContext, EmailTemplateEngine};

#[cfg(feature = "templates")]
pub use tera;
