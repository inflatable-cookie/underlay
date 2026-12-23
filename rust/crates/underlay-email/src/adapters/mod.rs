//! Email adapter implementations.
//!
//! This module contains implementations of the `EmailAdapter` trait
//! for various email backends.

#[cfg(feature = "postmark")]
mod postmark;

#[cfg(feature = "postmark")]
mod postmark_events;

#[cfg(feature = "resend")]
mod resend_events;

#[cfg(feature = "smtp")]
mod smtp;

#[cfg(feature = "ses")]
mod ses;

#[cfg(feature = "ses")]
mod ses_events;

#[cfg(feature = "postmark")]
pub use postmark::{PostmarkAdapter, PostmarkConfig, DEFAULT_POSTMARK_TIMEOUT};

#[cfg(feature = "postmark")]
pub use postmark_events::PostmarkEvents;

#[cfg(feature = "resend")]
pub use resend_events::ResendEvents;

#[cfg(feature = "smtp")]
pub use smtp::SmtpAdapter;

#[cfg(feature = "ses")]
pub use ses::SesAdapter;

#[cfg(feature = "ses")]
pub use ses_events::{SesEvents, SesNotice, SnsSubscription};
