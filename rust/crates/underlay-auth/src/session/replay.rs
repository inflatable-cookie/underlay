//! Rebuilding and recognising refresh tokens, shared by every session flow.

use std::time::Duration;

use chrono::{DateTime, Utc};
use underlay_core::Uuid;

use crate::jwt::{token_fingerprint, JwtService, RefreshTokenClaims};
use crate::session::types::SessionRecord;
use crate::{AuthError, AuthResult};

/// The current refresh token of a session, as stored.
pub(crate) struct StoredRefreshToken<'a> {
    pub user_id: Uuid,
    pub session_id: Uuid,
    pub token_id: Uuid,
    pub version: i32,
    pub fingerprint: &'a str,
    pub expires_at: DateTime<Utc>,
}

impl<'a> From<&'a SessionRecord> for StoredRefreshToken<'a> {
    fn from(session: &'a SessionRecord) -> Self {
        Self {
            user_id: session.user_id,
            session_id: session.id,
            token_id: session.refresh_token_id,
            version: session.refresh_token_version,
            fingerprint: &session.refresh_token_fingerprint,
            expires_at: session.refresh_token_expires_at,
        }
    }
}

/// Rebuild the stored current refresh token.
///
/// EdDSA signing is deterministic, so the stored token can be
/// reconstructed from its persisted id/version/expiry and configured
/// lifetime. Tokens are issued with two clock reads, so the issued-at time
/// can be one second before `expiry - lifetime` when a second boundary is
/// crossed; both candidates are checked.
fn rebuild_current_refresh_token(
    jwt: &JwtService,
    stored: &StoredRefreshToken<'_>,
    previous_token_id: Uuid,
) -> AuthResult<Option<(String, DateTime<Utc>)>> {
    let Ok(version) = u32::try_from(stored.version) else {
        return Ok(None);
    };
    let Ok(expires_at) = u64::try_from(stored.expires_at.timestamp()) else {
        return Ok(None);
    };
    let lifetime_secs =
        u64::try_from(jwt.config().refresh_token_lifetime().num_seconds()).unwrap_or(0);
    let estimate = expires_at.saturating_sub(lifetime_secs);

    let mut candidates = Vec::with_capacity(2);
    candidates.push(estimate);
    if estimate > 0 {
        candidates.push(estimate - 1);
    }

    for issued_at in candidates {
        let encoded = jwt
            .encode_refresh_token_with_values(
                stored.user_id,
                stored.session_id,
                stored.token_id,
                Some(previous_token_id),
                version,
                issued_at,
                expires_at,
            )
            .map_err(AuthError::from)?;
        if token_fingerprint(&encoded) == stored.fingerprint {
            let issued_at =
                DateTime::from_timestamp(issued_at as i64, 0).ok_or(AuthError::TokenInvalid)?;
            return Ok(Some((encoded, issued_at)));
        }
    }

    Ok(None)
}

/// Classify the immediately previous refresh token using the same window
/// and fingerprint checks for refresh and logout. `Ok(Some)` is the current
/// token; `Ok(None)` means the token is not the previous one.
pub(crate) fn classify_previous_refresh_token(
    jwt: &JwtService,
    window: Duration,
    stored: &StoredRefreshToken<'_>,
    claims: &RefreshTokenClaims,
    expected_version: i32,
) -> AuthResult<Option<String>> {
    if expected_version.checked_add(1) != Some(stored.version) {
        return Ok(None);
    }

    if window.is_zero() {
        return Err(AuthError::TokenInvalid);
    }

    // Rebuild the current token from the stored session. If the
    // fingerprint does not match (key or lifetime change), refuse without
    // ending the session.
    let Some((current_refresh_token, issued_at)) =
        rebuild_current_refresh_token(jwt, stored, claims.common.token_id)?
    else {
        return Err(AuthError::TokenFingerprintMismatch);
    };

    let replay_window =
        chrono::Duration::from_std(window).unwrap_or_else(|_| chrono::Duration::zero());
    if Utc::now() - issued_at > replay_window {
        return Err(AuthError::TokenInvalid);
    }

    Ok(Some(current_refresh_token))
}
