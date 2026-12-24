//! Password authentication for Underlay.
//!
//! This module provides secure password hashing using Argon2id and
//! password strength validation.

mod errors;
#[cfg(feature = "password-hibp")]
pub(crate) mod hibp;
mod service;
mod strength;

pub use crate::hashing::{Argon2Hasher, PasswordHasherExt, PasswordVerifierExt};
pub use crate::password::errors::{PasswordAuthError, PasswordAuthResult};
#[cfg(all(feature = "accounts", feature = "password-hibp"))]
pub(crate) use crate::password::hibp::{
    hibp_k_anonymity_check_with_client, HibpRangeClient, HttpHibpRangeClient,
};
#[cfg(feature = "accounts")]
pub(crate) use crate::password::service::MAX_PASSWORD_BYTES;
pub use crate::password::service::{
    CompromisedPasswordStrategy, FailedLoginAttempt, PasswordAuthRepository, PasswordAuthService,
    PasswordConfig,
};
pub use crate::password::strength::{
    PasswordAnalysis, PasswordRequirements, PasswordStrength, PasswordStrengthAnalyzer,
};
