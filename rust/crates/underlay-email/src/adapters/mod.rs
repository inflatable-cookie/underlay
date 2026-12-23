//! Email adapter implementations.
//!
//! This module contains implementations of the `EmailAdapter` trait
//! for various email backends.

#[cfg(feature = "postmark")]
mod postmark;

#[cfg(feature = "smtp")]
mod smtp;

#[cfg(feature = "ses")]
mod ses;

#[cfg(feature = "postmark")]
pub use postmark::{PostmarkAdapter, PostmarkConfig, DEFAULT_POSTMARK_TIMEOUT};

#[cfg(feature = "smtp")]
pub use smtp::SmtpAdapter;

#[cfg(feature = "ses")]
pub use ses::SesAdapter;
