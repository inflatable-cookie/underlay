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
pub use crate::password::service::{
    CompromisedPasswordStrategy, FailedLoginAttempt, PasswordAuthRepository, PasswordAuthService,
    PasswordConfig,
};
pub use crate::password::strength::{
    PasswordAnalysis, PasswordRequirements, PasswordStrength, PasswordStrengthAnalyzer,
};
