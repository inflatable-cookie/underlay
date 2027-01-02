//! Rotating a session's tokens, by a refresh or a raise.

use chrono::{DateTime, Utc};
use sqlx::{types::Json, PgConnection};
use underlay_core::Uuid;

use super::ending::end_one;
use super::live::{Enrolled, StoredSession};
use super::product::AccountProduct;
use super::refusal::{refused, with_retry, Stop};
use super::service::{account_status, note_active, refuse_status, Accounts};
use super::start::Issued;
use super::types::{
    AccountEmail, Caller, DeviceKind, FlowError, SecondFactorState, SessionProof, SignInPolicy,
};
use crate::jwt::{token_fingerprint, RefreshTokenClaims};
use crate::session::replay::classify_previous_refresh_token;
use crate::session::{SessionFingerprint, Tokens};
use crate::AuthError;

/// A session after a refresh or a raise. `tokens` is redacted when printed.
#[derive(Debug, Clone)]
pub struct RenewedSession {
    pub account: Uuid,
    pub email: AccountEmail,
    pub session: Uuid,
    pub tokens: Tokens,
    pub access_token_expires_at: DateTime<Utc>,
    /// When the session ends if nobody refreshes it.
    pub refresh_token_expires_at: DateTime<Utc>,
    pub roles: Vec<String>,
    pub device: DeviceKind,
    pub second_factor: SecondFactorState,
}

/// What a try of [`Accounts::refresh`] settled. A refusal that also ended the
/// session has to be committed.
enum Refreshed {
    Renewed(RenewedSession),
    Ended(FlowError),
}

impl<P: AccountProduct> Accounts<P> {
    /// Exchange a refresh token for new tokens.
    ///
    /// It waits only for that session. Inside the replay window, the previous token
    /// gets the current one back and nothing is written. An older token ends the
    /// session. A refresh never changes when the session was raised, or its
    /// latest end.
    ///
    /// # Errors
    ///
    /// The session and token refusals, those for an account that is no longer
    /// active, or [`FlowError::Unavailable`].
    pub async fn refresh(
        &self,
        caller: &Caller,
        refresh_token: &str,
    ) -> Result<RenewedSession, FlowError> {
        let claims = self
            .jwt
            .verify_refresh_token(refresh_token)
            .map_err(|e| FlowError::from(Stop::from(AuthError::from(e))))?;
        with_retry!(self.try_refresh(caller, refresh_token, &claims))
    }

    async fn try_refresh(
        &self,
        caller: &Caller,
        refresh_token: &str,
        claims: &RefreshTokenClaims,
    ) -> Result<RenewedSession, Stop> {
        let mut tx = self.open().await?;
        let refreshed = self
            .refresh_in(&mut tx, caller, refresh_token, claims)
            .await?;
        tx.commit().await?;
        match refreshed {
            Refreshed::Renewed(session) => Ok(session),
            Refreshed::Ended(refusal) => Err(refusal.into()),
        }
    }

    async fn refresh_in(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        refresh_token: &str,
        claims: &RefreshTokenClaims,
    ) -> Result<Refreshed, Stop> {
        let presented = i32::try_from(claims.version).map_err(|_| AuthError::TokenInvalid)?;
        // Whether the token was current when it arrived. If it is not once the
        // lock is held, another refresh went first, which is not reuse.
        let version_on_arrival: Option<i32> =
            sqlx::query_scalar("SELECT refresh_token_version FROM auth.session WHERE id = $1")
                .bind(claims.session_id.into_inner())
                .fetch_optional(&mut *conn)
                .await?;
        let was_current = version_on_arrival == Some(presented);

        let session = StoredSession::lock(conn, claims.session_id, &self.settings)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        let account = claims.common.subject;
        if let Err(error) = session.check_live(account) {
            // Settle a session that time has ended, so both columns say so.
            if let (true, true, Some(reason)) = (
                session.account() == account,
                session.is_open(),
                &session.over,
            ) {
                end_one(conn, session.id(), "expired", reason).await?;
                return Ok(Refreshed::Ended(refused(error.code(), "session_over")));
            }
            return Err(error.into());
        }

        let client = SessionFingerprint::new(
            caller.ip.map(|ip| ip.to_string()),
            caller.user_agent.clone(),
        );
        if let Some(mismatch) = session.fingerprint().mismatch_description(&client) {
            let strict = self.settings.session().refresh_fingerprint_strict();
            tracing::warn!(
                session_id = %session.id(),
                user_id = %account,
                %mismatch,
                strict,
                "session fingerprint mismatch on token refresh"
            );
            if strict {
                return Err(AuthError::TokenFingerprintMismatch.into());
            }
        }

        let status: String = sqlx::query_scalar("SELECT status FROM auth.users WHERE id = $1")
            .bind(account.into_inner())
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        if let Err(refusal) = account_status(&status) {
            end_one(conn, session.id(), "revoked", refusal.1).await?;
            return Ok(Refreshed::Ended(refuse_status(refusal)));
        }

        if session.refresh_token_version == presented {
            let same_text = session.refresh_token_fingerprint == token_fingerprint(refresh_token);
            if session.refresh_token_id() != claims.common.token_id || !same_text {
                let error = if same_text {
                    AuthError::TokenInvalid
                } else {
                    AuthError::TokenFingerprintMismatch
                };
                return end_on_reuse(conn, &session, error).await;
            }
            let (roles, policy) = self.policy(conn, account).await?;
            let proofs = session.proofs();
            let renewed = self
                .rotate(conn, session, roles, &policy, client, &proofs)
                .await?;
            return Ok(Refreshed::Renewed(renewed));
        }

        let replayed = classify_previous_refresh_token(
            &self.jwt,
            self.settings.session().refresh_replay_window(),
            &session.refresh_token(),
            claims,
            presented,
        );
        match replayed {
            Ok(Some(current)) => {
                tracing::info!(
                    session_id = %session.id(),
                    user_id = %account,
                    "accepted previous refresh token within replay window"
                );
                // Nothing is written, so the reply says what the row holds.
                let policy = self.policy_of(&session.roles.0);
                let (access_token, access_token_expires_at) =
                    self.issue_access(account, session.id(), &session.roles.0, session.latest_end)?;
                let issued = Issued {
                    tokens: Tokens {
                        access_token,
                        refresh_token: current,
                    },
                    refresh_token_id: session.refresh_token_id(),
                    access_token_expires_at,
                    refresh_token_expires_at: session.refresh_token_expires_at(),
                };
                let roles = session.roles.0.clone();
                let proofs = session.proofs();
                let renewed = self
                    .renewed(conn, &session, issued, roles, &policy, &proofs)
                    .await?;
                Ok(Refreshed::Renewed(renewed))
            }
            Ok(None) | Err(AuthError::TokenInvalid) if was_current => {
                Err(AuthError::TokenInvalid.into())
            }
            Ok(None) | Err(AuthError::TokenInvalid) => {
                end_on_reuse(conn, &session, AuthError::TokenInvalid).await
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Write new tokens to a locked, live session. `proofs` is what it holds after
    /// this; only a raise passes anything it did not already hold.
    pub(super) async fn rotate(
        &self,
        conn: &mut PgConnection,
        session: StoredSession,
        roles: Vec<String>,
        policy: &SignInPolicy,
        client: SessionFingerprint,
        proofs: &[SessionProof],
    ) -> Result<RenewedSession, Stop> {
        let version = session
            .refresh_token_version
            .checked_add(1)
            .ok_or(AuthError::TokenInvalid)?;
        let issued = self.issue(
            session.account(),
            session.id(),
            &roles,
            Some(session.refresh_token_id()),
            version,
            session.latest_end,
        )?;
        sqlx::query(
            r#"
            UPDATE auth.session
            SET roles = $2,
                access_token_fingerprint = $3,
                refresh_token_fingerprint = $4,
                refresh_token_id = $5,
                refresh_token_version = $6,
                access_token_expires_at = $7,
                refresh_token_expires_at = $8,
                ip_address = COALESCE($9, ip_address),
                user_agent = COALESCE($10, user_agent),
                last_used_at = $11,
                updated_at = $11
            WHERE id = $1
            "#,
        )
        .bind(session.id().into_inner())
        .bind(Json(&roles))
        .bind(token_fingerprint(&issued.tokens.access_token))
        .bind(token_fingerprint(&issued.tokens.refresh_token))
        .bind(issued.refresh_token_id.into_inner())
        .bind(version)
        .bind(issued.access_token_expires_at)
        .bind(issued.refresh_token_expires_at)
        .bind(client.ip_address)
        .bind(client.user_agent)
        .bind(session.now)
        .execute(&mut *conn)
        .await?;
        note_active(conn, session.account(), session.now).await?;
        self.renewed(conn, &session, issued, roles, policy, proofs)
            .await
    }

    async fn renewed(
        &self,
        conn: &mut PgConnection,
        session: &StoredSession,
        issued: Issued,
        roles: Vec<String>,
        policy: &SignInPolicy,
        proofs: &[SessionProof],
    ) -> Result<RenewedSession, Stop> {
        let email = AccountEmail::read(conn, session.account()).await?;
        let enrolled = Enrolled::read(conn, session.account()).await?;
        Ok(RenewedSession {
            account: session.account(),
            email,
            session: session.id(),
            tokens: issued.tokens,
            access_token_expires_at: issued.access_token_expires_at,
            refresh_token_expires_at: issued.refresh_token_expires_at.min(session.latest_end),
            roles,
            device: session.device(),
            second_factor: enrolled.second_factor(
                policy,
                proofs,
                self.settings.raise_lifetime(),
                session.latest_end,
                session.now,
            ),
        })
    }
}

/// Reuse of a superseded token ends the session, for the thief and the owner.
async fn end_on_reuse(
    conn: &mut PgConnection,
    session: &StoredSession,
    error: AuthError,
) -> Result<Refreshed, Stop> {
    tracing::warn!(session_id = %session.id(), "refresh token reuse ended a session");
    end_one(conn, session.id(), "revoked", "refresh_reuse_detected").await?;
    Ok(Refreshed::Ended(refused(error.code(), "refresh_reuse")))
}
