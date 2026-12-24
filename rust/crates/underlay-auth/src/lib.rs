//! Shared auth contracts and opt-in authentication workflows and rate limiting.

mod errors;
#[cfg(feature = "axum")]
mod extractors;
mod principal;
mod provider;
mod repository;
mod role_hierarchy;
mod secret_cipher;
mod types;

#[cfg(feature = "hashing")]
pub mod hashing;

#[cfg(feature = "accounts")]
pub mod accounts;
#[cfg(feature = "email-totp")]
pub mod email_totp;
#[cfg(feature = "jwt")]
pub mod jwt;
#[cfg(feature = "oauth")]
pub mod oauth;
#[cfg(feature = "password")]
pub mod password;
#[cfg(feature = "ratelimit")]
pub mod ratelimit;
#[cfg(feature = "session")]
pub mod session;
#[cfg(feature = "state-postgres")]
pub mod state_postgres;
#[cfg(all(feature = "accounts", any(test, feature = "testing")))]
pub mod testing;
#[cfg(feature = "totp")]
pub mod totp;
#[cfg(feature = "webauthn")]
pub mod webauthn;

#[cfg(all(test, feature = "axum"))]
#[path = "tests/extractors_tests.rs"]
mod extractors_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/migrations_tests.rs"]
mod migrations_tests;

pub use crate::errors::{AuthError, AuthResult};
#[cfg(feature = "axum")]
pub use crate::extractors::{Authenticated, HasAuthProvider, OptionalAuthenticated};
pub use crate::principal::{Principal, RoleSet};
pub use crate::provider::AuthProvider;
pub use crate::repository::{
    AuditLogRepository, AuthRepository, CredentialRepository, NewSession, RepoResult,
    SessionRepository, UserRepository,
};
pub use crate::role_hierarchy::{RoleHierarchy, RoleHierarchyError};
pub use crate::secret_cipher::SecretCipher;
pub use crate::types::{
    AuthEvent, AuthEventBuilder, AuthEventType, BackupCode, Credential, CredentialMetadata,
    CredentialType, Session, SessionStatus, User, UserStatus,
};

#[cfg(feature = "hashing")]
pub use crate::hashing::{Argon2Hasher, PasswordHasherExt, PasswordVerifierExt};
