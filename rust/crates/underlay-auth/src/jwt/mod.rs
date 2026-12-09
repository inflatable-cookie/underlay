//! JWT-based token issuance and verification for Underlay.
//!
//! This crate intentionally uses `jsonwebtoken` for JWT encoding/decoding.
//! It provides Underlay-specific claims, key loading, and token fingerprinting.
//! For session lifecycle management, enable `session` and use `underlay_auth::session`.

mod claims;
mod config;
mod error;
mod fingerprint;
mod keys;
mod service;

pub use crate::jwt::claims::{AccessTokenClaims, RefreshTokenClaims, TokenUse};
pub use crate::jwt::config::{JwtBehaviorDefaults, JwtConfig};
pub use crate::jwt::error::{JwtError, JwtResult};
pub use crate::jwt::fingerprint::token_fingerprint;
pub use crate::jwt::keys::KeyPair;
pub use crate::jwt::service::JwtService;
