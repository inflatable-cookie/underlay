//! Time-based One-Time Password (TOTP) primitives.
//!
//! This crate provides app-agnostic helpers for:
//! - generating secrets
//! - generating otpauth provisioning URIs + QR SVG
//! - verifying TOTP codes with a time window
//! - generating and verifying backup codes (hashed)
//!
//! `accounts` stores and encrypts what these make. An app that uses only these helpers
//! does that itself.

mod algorithm;
mod backup_codes;
mod codes;
mod config;
mod error;
mod provisioning;
mod service;
mod types;

pub use algorithm::TotpAlgorithm;
pub use config::TotpConfig;
pub use error::TotpError;
pub use service::TotpService;
pub use types::{TotpSecret, TotpSetup, TwoFactorCode, TwoFactorVerified, VerifiedTotp};

#[cfg(test)]
pub(crate) use codes::totp_code;

#[cfg(test)]
#[path = "tests/lib_tests.rs"]
mod tests;
