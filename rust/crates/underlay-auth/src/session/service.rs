use crate::jwt::{token_fingerprint, JwtService};
use crate::{AuthError, AuthResult};
use chrono::Utc;
use underlay_core::Uuid;

use crate::session::config::SessionServiceConfig;
use crate::session::repository::{AccountProvider, AccountStatus, SessionRepository};
use crate::session::types::{SessionFingerprint, SessionRecord, Tokens};

const MAX_CAS_RETRIES: usize = 2;

/// Result of a successful refresh: the session and its answer tokens.
///
/// A real rotation returns the new refresh token; a previous-token replay
/// inside the replay window returns the stored current refresh token and a
/// fresh access token without writing to the session.
#[derive(Debug, Clone)]
pub struct RefreshOutcome {
    pub session: SessionRecord,
    pub tokens: Tokens,
    /// Roles issued into the new access token (fresh from the account
    /// provider, not the pre-rotation session snapshot).
    pub roles: Vec<String>,
}

/// Canonical session service: create, refresh, logout, revoke.
///
/// Security properties are enforced by the flow itself and cannot be
/// skipped by callers; see the crate-level docs for the list.
#[derive(Clone)]
pub struct SessionService<R, A> {
    jwt: JwtService,
    repo: R,
    accounts: A,
    config: SessionServiceConfig,
}

impl<R, A> SessionService<R, A>
where
    R: SessionRepository,
    A: AccountProvider,
{
    pub fn new(jwt: JwtService, repo: R, accounts: A) -> Self {
        Self {
            jwt,
            repo,
            accounts,
            config: SessionServiceConfig::default(),
        }
    }

    pub fn with_config(mut self, config: SessionServiceConfig) -> Self {
        self.config = config;
        self
    }

    pub fn jwt(&self) -> &JwtService {
        &self.jwt
    }

    /// Create a new session for `user_id` and return the first token pair.
    pub async fn create_session(
        &self,
        user_id: Uuid,
        roles: Vec<String>,
        fingerprint: Option<SessionFingerprint>,
    ) -> AuthResult<(Tokens, SessionRecord)> {
        let session_id = Uuid::new_v7();
        let fingerprint = fingerprint.unwrap_or_default();

        let (access_token, access_claims) = self
            .jwt
            .issue_access_token(user_id, session_id, roles.clone())
            .map_err(AuthError::from)?;
        let (refresh_token, refresh_claims) = self
            .jwt
            .issue_refresh_token(user_id, session_id, None, 1)
            .map_err(AuthError::from)?;

        let now = Utc::now();
        let record = SessionRecord {
            id: session_id,
            user_id,
            roles,
            is_active: true,
            access_token_fingerprint: token_fingerprint(&access_token),
            refresh_token_fingerprint: token_fingerprint(&refresh_token),
            refresh_token_id: refresh_claims.common.token_id,
            refresh_token_version: refresh_claims.version as i32,
            access_token_expires_at: timestamp_to_datetime(access_claims.common.expires_at),
            refresh_token_expires_at: timestamp_to_datetime(refresh_claims.common.expires_at),
            created_at: now,
            updated_at: now,
            last_used_at: now,
            ip_address: fingerprint.ip_address,
            user_agent: fingerprint.user_agent,
            revoked_reason: None,
            revoked_at: None,
        };

        self.repo.insert_session(&record).await?;

        Ok((
            Tokens {
                access_token,
                refresh_token,
            },
            record,
        ))
    }

    /// Rotate a session via its refresh token, or answer a benign replay of
    /// the immediately previous token inside the configured replay window with
    /// the current token.
    pub async fn refresh(
        &self,
        refresh_token: &str,
        current_fingerprint: Option<SessionFingerprint>,
    ) -> AuthResult<RefreshOutcome> {
        let claims = self
            .jwt
            .verify_refresh_token(refresh_token)
            .map_err(AuthError::from)?;
        let expected_version =
            i32::try_from(claims.version).map_err(|_| AuthError::TokenInvalid)?;

        // A lost rotation CAS is a benign concurrent-refresh race. Re-read the
        // session and take the same path instead of failing the loser.
        let mut cas_retries = 0usize;

        loop {
            let mut session = self
                .repo
                .get_session(claims.session_id)
                .await?
                .ok_or(AuthError::SessionRevoked)?;

            if !session.is_active || session.user_id != claims.common.subject {
                return Err(AuthError::SessionRevoked);
            }

            // Absolute session lifetime cap.
            let session_age = Utc::now() - session.created_at;
            if session_age
                > chrono::Duration::from_std(self.config.absolute_session_timeout())
                    .unwrap_or(chrono::Duration::days(30))
            {
                tracing::info!(
                    session_id = %session.id,
                    user_id = %session.user_id,
                    session_age_days = session_age.num_days(),
                    "session exceeded absolute timeout, revoking"
                );
                self.repo
                    .revoke_session(session.id, "absolute_timeout")
                    .await?;
                return Err(AuthError::SessionExpired);
            }

            // Client fingerprint validation (advisory by default).
            if let Some(ref current) = current_fingerprint {
                if let Some(mismatch) = session.fingerprint().mismatch_description(current) {
                    tracing::warn!(
                        session_id = %session.id,
                        user_id = %session.user_id,
                        %mismatch,
                        strict = self.config.refresh_fingerprint_strict(),
                        "session fingerprint mismatch on token refresh"
                    );
                    if self.config.refresh_fingerprint_strict() {
                        return Err(AuthError::TokenFingerprintMismatch);
                    }
                }
            }

            // Account re-check on every refresh: a missing/suspended/deleted
            // account must not keep a session alive, and role changes take
            // effect on rotation instead of waiting for re-login.
            let Some(account) = self.accounts.account_state(session.user_id).await? else {
                self.repo
                    .revoke_session(session.id, "account_not_found")
                    .await?;
                return Err(AuthError::UserNotFound);
            };
            match account.status {
                AccountStatus::Active => {}
                AccountStatus::Suspended => {
                    self.repo
                        .revoke_session(session.id, "account_suspended")
                        .await?;
                    return Err(AuthError::AccountSuspended);
                }
                AccountStatus::Deleted => {
                    self.repo
                        .revoke_session(session.id, "account_deleted")
                        .await?;
                    return Err(AuthError::AccountDeleted);
                }
            }
            if session.refresh_token_version == expected_version {
                // The current token must match both its id and stored
                // fingerprint. Anything else is reuse.
                let fingerprint_matches =
                    session.refresh_token_fingerprint == token_fingerprint(refresh_token);
                if session.refresh_token_id != claims.common.token_id || !fingerprint_matches {
                    self.revoke_family_on_reuse(session.id).await;
                    return Err(if fingerprint_matches {
                        AuthError::TokenInvalid
                    } else {
                        AuthError::TokenFingerprintMismatch
                    });
                }

                // Only a real rotation persists the account's current roles.
                session.roles = account.roles.clone();

                // Issue the new token pair.
                let next_version = claims
                    .version
                    .checked_add(1)
                    .ok_or(AuthError::TokenInvalid)?;
                let stored_next_version =
                    i32::try_from(next_version).map_err(|_| AuthError::TokenInvalid)?;
                let (new_access_token, access_claims) = self
                    .jwt
                    .issue_access_token(session.user_id, session.id, account.roles.clone())
                    .map_err(AuthError::from)?;
                let (new_refresh_token, refresh_claims) = self
                    .jwt
                    .issue_refresh_token(
                        session.user_id,
                        session.id,
                        Some(session.refresh_token_id),
                        next_version,
                    )
                    .map_err(AuthError::from)?;

                session.access_token_fingerprint = token_fingerprint(&new_access_token);
                session.refresh_token_fingerprint = token_fingerprint(&new_refresh_token);
                session.refresh_token_id = refresh_claims.common.token_id;
                session.refresh_token_version = stored_next_version;
                session.access_token_expires_at =
                    timestamp_to_datetime(access_claims.common.expires_at);
                session.refresh_token_expires_at =
                    timestamp_to_datetime(refresh_claims.common.expires_at);
                session.updated_at = Utc::now();
                session.last_used_at = Utc::now();

                // Track fingerprint migration when provided.
                if let Some(ref fp) = current_fingerprint {
                    if fp.ip_address.is_some() {
                        session.ip_address = fp.ip_address.clone();
                    }
                    if fp.user_agent.is_some() {
                        session.user_agent = fp.user_agent.clone();
                    }
                }

                // Atomic compare-and-swap rotation: writes the new token state
                // only if the row still carries the id/version we read.
                let rotated = self
                    .repo
                    .rotate_session_if_current(&session, claims.common.token_id, expected_version)
                    .await?;
                if !rotated {
                    cas_retries += 1;
                    if cas_retries > MAX_CAS_RETRIES {
                        return Err(AuthError::TokenInvalid);
                    }
                    continue;
                }

                return Ok(RefreshOutcome {
                    session,
                    tokens: Tokens {
                        access_token: new_access_token,
                        refresh_token: new_refresh_token,
                    },
                    roles: account.roles,
                });
            }

            // The immediately previous token follows the same bounded
            // classification in refresh and logout.
            match self.classify_previous_refresh_token(&session, &claims, expected_version) {
                Ok(Some(current_refresh_token)) => {
                    tracing::info!(
                        session_id = %session.id,
                        user_id = %session.user_id,
                        "accepted previous refresh token within replay window"
                    );

                    // A replay writes nothing to the session, so keep the reply
                    // aligned with the stored session roles until the next real
                    // rotation.
                    let roles = session.roles.clone();
                    let (new_access_token, _) = self
                        .jwt
                        .issue_access_token(session.user_id, session.id, roles.clone())
                        .map_err(AuthError::from)?;

                    return Ok(RefreshOutcome {
                        session,
                        tokens: Tokens {
                            access_token: new_access_token,
                            refresh_token: current_refresh_token,
                        },
                        roles,
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    if matches!(&error, AuthError::TokenInvalid) && cas_retries == 0 {
                        self.revoke_family_on_reuse(session.id).await;
                    }
                    return Err(error);
                }
            }

            // Anything older, newer, or otherwise mismatched is reuse unless
            // this request already lost the rotation CAS, which is a benign
            // concurrent-refresh race rather than reuse.
            if cas_retries == 0 {
                self.revoke_family_on_reuse(session.id).await;
            }
            return Err(AuthError::TokenInvalid);
        }
    }

    /// Rebuild the stored current refresh token from the session record.
    ///
    /// EdDSA signing is deterministic, so the stored token can be
    /// reconstructed from its persisted id/version/expiry and configured
    /// lifetime. Tokens are issued with two clock reads, so the issued-at time
    /// can be one second before `expiry - lifetime` when a second boundary is
    /// crossed; both candidates are checked.
    fn rebuild_current_refresh_token(
        &self,
        session: &SessionRecord,
        previous_token_id: Uuid,
    ) -> AuthResult<Option<(String, chrono::DateTime<Utc>)>> {
        let Ok(version) = u32::try_from(session.refresh_token_version) else {
            return Ok(None);
        };
        let Ok(expires_at) = u64::try_from(session.refresh_token_expires_at.timestamp()) else {
            return Ok(None);
        };
        let lifetime_secs =
            u64::try_from(self.jwt.config().refresh_token_lifetime().num_seconds()).unwrap_or(0);
        let estimate = expires_at.saturating_sub(lifetime_secs);

        let mut candidates = Vec::with_capacity(2);
        candidates.push(estimate);
        if estimate > 0 {
            candidates.push(estimate - 1);
        }

        for issued_at in candidates {
            let encoded = self
                .jwt
                .encode_refresh_token_with_values(
                    session.user_id,
                    session.id,
                    session.refresh_token_id,
                    Some(previous_token_id),
                    version,
                    issued_at,
                    expires_at,
                )
                .map_err(AuthError::from)?;
            if token_fingerprint(&encoded) == session.refresh_token_fingerprint {
                let issued_at = chrono::DateTime::from_timestamp(issued_at as i64, 0)
                    .ok_or(AuthError::TokenInvalid)?;
                return Ok(Some((encoded, issued_at)));
            }
        }

        Ok(None)
    }

    /// Classify the immediately previous refresh token using the same window
    /// and fingerprint checks for refresh and logout.
    fn classify_previous_refresh_token(
        &self,
        session: &SessionRecord,
        claims: &crate::jwt::RefreshTokenClaims,
        expected_version: i32,
    ) -> AuthResult<Option<String>> {
        if expected_version.checked_add(1) != Some(session.refresh_token_version) {
            return Ok(None);
        }

        let window = self.config.refresh_replay_window();
        if window.is_zero() {
            return Err(AuthError::TokenInvalid);
        }

        // Rebuild the current token from the stored session. If the
        // fingerprint does not match (key or lifetime change), refuse without
        // ending the session.
        let Some((current_refresh_token, issued_at)) =
            self.rebuild_current_refresh_token(session, claims.common.token_id)?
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

    /// Verify an access token against the live session.
    ///
    /// A token stays valid until it expires or its session ends; a later
    /// refresh does not invalidate older access tokens. Roles come from the
    /// session record, not the token claims, so a role change picked up on any
    /// refresh reaches every tab.
    pub async fn verify_access_principal(
        &self,
        access_token: &str,
    ) -> AuthResult<(Uuid, Vec<String>)> {
        let claims = self
            .jwt
            .verify_access_token(access_token)
            .map_err(AuthError::from)?;

        let session = self
            .repo
            .get_session(claims.session_id)
            .await?
            .ok_or(AuthError::SessionRevoked)?;

        if !session.is_active || session.user_id != claims.common.subject {
            return Err(AuthError::SessionRevoked);
        }

        Ok((session.user_id, session.roles))
    }

    /// Revoke the session the refresh token belongs to.
    pub async fn logout(&self, refresh_token: &str) -> AuthResult<()> {
        let claims = self
            .jwt
            .verify_refresh_token(refresh_token)
            .map_err(AuthError::from)?;
        let expected_version =
            i32::try_from(claims.version).map_err(|_| AuthError::TokenInvalid)?;
        let mut cas_retries = 0usize;

        loop {
            let session = self
                .repo
                .get_session(claims.session_id)
                .await?
                .ok_or(AuthError::SessionRevoked)?;

            if !session.is_active || session.user_id != claims.common.subject {
                return Err(AuthError::SessionRevoked);
            }

            if session.refresh_token_version == expected_version {
                if session.refresh_token_fingerprint != token_fingerprint(refresh_token) {
                    return Err(AuthError::TokenFingerprintMismatch);
                }
                if session.refresh_token_id != claims.common.token_id {
                    return Err(AuthError::TokenInvalid);
                }
            } else {
                self.classify_previous_refresh_token(&session, &claims, expected_version)?
                    .ok_or(AuthError::TokenInvalid)?;
            }

            if self
                .repo
                .revoke_session_if_current(&session, "logout")
                .await?
            {
                return Ok(());
            }

            cas_retries += 1;
            if cas_retries > MAX_CAS_RETRIES {
                return Err(AuthError::TokenInvalid);
            }
        }
    }

    pub async fn list_sessions_for_user(&self, user_id: Uuid) -> AuthResult<Vec<SessionRecord>> {
        self.repo.list_sessions_for_user(user_id).await
    }

    /// Revoke a specific session, only if it belongs to `user_id`.
    pub async fn revoke_session_for_user(
        &self,
        user_id: Uuid,
        session_id: Uuid,
        reason: &str,
    ) -> AuthResult<()> {
        let session = self.repo.get_session(session_id).await?;

        match session {
            Some(s) if s.user_id == user_id => self.repo.revoke_session(session_id, reason).await,
            Some(_) => Err(AuthError::Forbidden),
            None => Err(AuthError::BadRequest("Session not found".into())),
        }
    }

    /// Revoke all active sessions for a user.
    pub async fn revoke_all_sessions_for_user(
        &self,
        user_id: Uuid,
        reason: &str,
    ) -> AuthResult<u64> {
        self.repo
            .revoke_all_sessions_for_user(user_id, reason)
            .await
    }

    /// Revoke a whole session family after refresh-token reuse detection.
    /// Best-effort: a revoke failure is logged but does not mask the auth
    /// error returned to the caller (the reused token is rejected
    /// regardless).
    async fn revoke_family_on_reuse(&self, session_id: Uuid) {
        if let Err(e) = self
            .repo
            .revoke_session(session_id, "refresh_reuse_detected")
            .await
        {
            tracing::error!(
                %session_id,
                "failed to revoke session family after refresh reuse detection: {e:?}"
            );
        }
    }
}

fn timestamp_to_datetime(ts: u64) -> chrono::DateTime<Utc> {
    chrono::DateTime::from_timestamp(ts as i64, 0).unwrap_or_else(Utc::now)
}
