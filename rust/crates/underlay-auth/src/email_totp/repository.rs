//! Repository traits for email TOTP storage.
//!
//! These traits define the storage operations needed by the email TOTP service.
//! Applications implement these traits for their specific storage backend.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::email_totp::error::EmailTotpResult;

/// A stored verification code ready for verification.
#[derive(Clone)]
pub struct StoredCode {
    /// Unique identifier for the code.
    pub id: String,
    /// Argon2 hash of the code.
    pub code_hash: String,
    /// When the code expires.
    pub expires_at: DateTime<Utc>,
    /// Number of verification attempts made.
    pub attempts: i32,
    /// Maximum allowed attempts.
    pub max_attempts: i32,
}

impl std::fmt::Debug for StoredCode {
    /// `code_hash` is the stored Argon2 verifier for a live verification code.
    /// Publishing it hands an attacker an offline target, so only its presence
    /// and length are rendered.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredCode")
            .field("id", &self.id)
            .field(
                "code_hash",
                &format_args!("[REDACTED; {} bytes]", self.code_hash.len()),
            )
            .field("expires_at", &self.expires_at)
            .field("attempts", &self.attempts)
            .field("max_attempts", &self.max_attempts)
            .finish()
    }
}

/// Result of checking rate limits.
#[derive(Debug, Clone)]
pub struct RateLimitStatus {
    /// Number of codes sent in the current window.
    pub send_count: i32,
    /// Number of rate limit check attempts in the current window.
    pub attempt_count: i32,
    /// Whether the user is rate limited.
    pub is_limited: bool,
}

/// A verification session created after successful code verification.
#[derive(Debug, Clone)]
pub struct VerificationSession {
    /// Unique session identifier.
    pub id: String,
    /// User who completed verification.
    pub user_id: String,
    /// Purpose the session was created for.
    pub purpose: String,
    /// Method used for verification.
    pub method: String,
    /// When the session was created.
    pub created_at: DateTime<Utc>,
    /// When the session expires.
    pub expires_at: DateTime<Utc>,
}

/// Repository trait for email TOTP code storage.
///
/// Implement this trait to provide storage for verification codes.
/// The implementation is responsible for:
/// - Storing and retrieving codes
/// - Tracking verification attempts
/// - Enforcing rate limits
#[async_trait]
pub trait EmailTotpCodeRepository: Send + Sync {
    /// Check the rate limit for a user and record an attempt.
    ///
    /// This should:
    /// 1. Record that an attempt was made (for rate limit tracking)
    /// 2. Return whether the user is currently rate limited
    ///
    /// The send count is recorded by `reserve_code_send`, before the email is sent.
    async fn check_rate_limit(
        &self,
        user_id: &str,
        purpose: &str,
        max_per_hour: i32,
    ) -> EmailTotpResult<RateLimitStatus>;

    /// Record one code send in the current window.
    ///
    /// The service does not call this directly. `reserve_code_send` calls it
    /// before the email goes out.
    async fn increment_send_count(&self, user_id: &str, purpose: &str) -> EmailTotpResult<()>;

    /// Reserve one code-send slot before a code is sent.
    ///
    /// Returns `Ok(true)` when the slot is granted and `Ok(false)` when the user
    /// has reached `max_per_hour`. The slot counts whether or not the email is
    /// delivered, so a failed send still uses it.
    ///
    /// The default increments the send count, then reads it back through
    /// `check_rate_limit`. It is correct only when `check_rate_limit` reports
    /// the live `send_count` and `is_limited` after that increment. Concurrent
    /// callers then cannot all pass the cap, but the default takes two round
    /// trips. Implementations should override it with a single atomic statement,
    /// such as an `UPDATE ... WHERE send_count < $max RETURNING`.
    async fn reserve_code_send(
        &self,
        user_id: &str,
        purpose: &str,
        max_per_hour: i32,
    ) -> EmailTotpResult<bool> {
        self.increment_send_count(user_id, purpose).await?;
        let status = self
            .check_rate_limit(user_id, purpose, max_per_hour)
            .await?;
        Ok(!status.is_limited && status.send_count <= max_per_hour)
    }

    /// Store a new verification code.
    ///
    /// This should:
    /// 1. Invalidate any existing unused codes for this user/purpose
    /// 2. Store the new code with its hash and expiry
    async fn store_code(
        &self,
        user_id: &str,
        email: &str,
        code_hash: &str,
        purpose: &str,
        expires_at: DateTime<Utc>,
        max_attempts: i32,
    ) -> EmailTotpResult<String>;

    /// Get the active code for verification.
    ///
    /// Returns the most recent unused, unexpired code for the user/purpose.
    async fn get_active_code(
        &self,
        user_id: &str,
        purpose: &str,
    ) -> EmailTotpResult<Option<StoredCode>>;

    /// Increment the verification attempt count for a code.
    ///
    /// Returns the new attempt count.
    async fn increment_attempts(&self, code_id: &str) -> EmailTotpResult<i32>;

    /// Atomically mark the active, unused code with this ID as used.
    ///
    /// Return true only when this call transitions the row to used. Return
    /// false if the code was consumed, superseded, expired, or no longer exists.
    async fn mark_code_used(&self, code_id: &str) -> EmailTotpResult<bool>;
}

/// Repository trait for verification sessions.
///
/// Verification sessions are created after successful code verification
/// and can be consumed once to authorize sensitive operations.
#[async_trait]
pub trait VerificationSessionRepository: Send + Sync {
    /// Create a new verification session.
    ///
    /// Returns the session ID.
    async fn create_session(
        &self,
        user_id: &str,
        purpose: &str,
        method: &str,
        expires_at: DateTime<Utc>,
    ) -> EmailTotpResult<VerificationSession>;

    /// Consume a verification session.
    ///
    /// This is a one-time operation - the session is marked as used and
    /// cannot be consumed again.
    ///
    /// Returns the session if it was valid and successfully consumed.
    async fn consume_session(
        &self,
        session_id: &str,
        user_id: &str,
        purpose: &str,
    ) -> EmailTotpResult<VerificationSession>;

    /// Get a session without consuming it.
    ///
    /// Returns None if the session doesn't exist, is expired, or already used.
    async fn get_session(
        &self,
        session_id: &str,
        user_id: &str,
        purpose: &str,
    ) -> EmailTotpResult<Option<VerificationSession>>;
}

/// Combined repository trait for convenience.
///
/// Implement this if your storage backend handles both codes and sessions.
pub trait EmailTotpRepository: EmailTotpCodeRepository + VerificationSessionRepository {}

// Blanket implementation
impl<T> EmailTotpRepository for T where T: EmailTotpCodeRepository + VerificationSessionRepository {}

#[cfg(test)]
mod stored_code_debug_tests {
    use super::StoredCode;
    use chrono::Utc;

    #[test]
    fn debug_redacts_the_stored_code_verifier() {
        let rendered = format!(
            "{:?}",
            StoredCode {
                id: "code-1".to_string(),
                code_hash: "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA".to_string(),
                expires_at: Utc::now(),
                attempts: 1,
                max_attempts: 5,
            }
        );

        assert!(!rendered.contains("$argon2id$"));
        assert!(rendered.contains("[REDACTED;"));
        assert!(rendered.contains("code-1"));
    }
}
