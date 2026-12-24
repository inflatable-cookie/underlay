//! Listing and ending sessions.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use underlay_core::{RawUuid, Uuid};

use super::live::{live, over, stored_session, StoredSession};
use super::product::AccountProduct;
use super::refusal::{refused, with_retry, Stop};
use super::security::{change_security, security_changed, SecurityChange, SessionEffect};
use super::service::{lock_rows, Accounts};
use super::types::{AccountChange, AccountEvent, Caller, DeviceKind, FlowError, SessionProof};
use crate::jwt::{token_fingerprint, RefreshTokenClaims};
use crate::session::replay::classify_previous_refresh_token;
use crate::{AuthError, AuthResult};

const SIGNED_OUT: &str = "logout";
const ENDED_BY_OWNER: &str = "ended_by_owner";
const SIGNED_OUT_EVERYWHERE: &str = "signed_out_everywhere";
const ROLES_CHANGED: &str = "roles_changed";

/// A live session, for the person's own list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub session: Uuid,
    pub device: DeviceKind,
    pub proofs: Vec<SessionProof>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
    /// The latest it can go on, however often it is refreshed.
    pub latest_end: DateTime<Utc>,
}

/// The session a sign-out ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndedSession {
    pub account: Uuid,
    pub session: Uuid,
}

impl<P: AccountProduct> Accounts<P> {
    /// End the session a refresh token belongs to. It locks only that session.
    ///
    /// It takes the current token, or the previous one inside the replay window. A
    /// token it refuses ends nothing.
    ///
    /// # Errors
    ///
    /// The session and token refusals, or [`FlowError::Unavailable`].
    pub async fn sign_out(
        &self,
        caller: &Caller,
        refresh_token: &str,
    ) -> Result<EndedSession, FlowError> {
        let claims = self
            .jwt
            .verify_refresh_token(refresh_token)
            .map_err(|e| FlowError::from(Stop::from(AuthError::from(e))))?;
        with_retry!(self.try_sign_out(caller, refresh_token, &claims))
    }

    async fn try_sign_out(
        &self,
        caller: &Caller,
        refresh_token: &str,
        claims: &RefreshTokenClaims,
    ) -> Result<EndedSession, Stop> {
        let presented = i32::try_from(claims.version).map_err(|_| AuthError::TokenInvalid)?;
        let mut tx = self.open().await?;
        let session = StoredSession::lock(&mut tx, claims.session_id, &self.settings)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        session.check_live(claims.common.subject)?;
        if session.refresh_token_version == presented {
            if session.refresh_token_fingerprint != token_fingerprint(refresh_token) {
                return Err(AuthError::TokenFingerprintMismatch.into());
            }
            if session.refresh_token_id() != claims.common.token_id {
                return Err(AuthError::TokenInvalid.into());
            }
        } else {
            classify_previous_refresh_token(
                &self.jwt,
                self.settings.session().refresh_replay_window(),
                &session.refresh_token(),
                claims,
                presented,
            )?
            .ok_or(AuthError::TokenInvalid)?;
        }

        let ended = EndedSession {
            account: session.account(),
            session: session.id(),
        };
        end_one(&mut tx, ended.session, "revoked", SIGNED_OUT).await?;
        self.sessions_ended(
            &mut tx,
            caller,
            ended.account,
            vec![ended.session],
            SIGNED_OUT,
        )
        .await?;
        tx.commit().await?;
        Ok(ended)
    }

    /// End one of an account's own sessions. It locks only that session.
    ///
    /// # Errors
    ///
    /// `auth.session_not_found` if it is not live or not theirs, or
    /// [`FlowError::Unavailable`].
    pub async fn end_session(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
    ) -> Result<(), FlowError> {
        with_retry!(self.try_end_session(caller, account, session))
    }

    async fn try_end_session(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
    ) -> Result<(), Stop> {
        let not_found = || refused("auth.session_not_found", "session_not_found");
        let mut tx = self.open().await?;
        // By account and session together, so another person's row is not locked.
        let theirs: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM auth.session WHERE id = $1 AND user_id = $2")
                .bind(session.into_inner())
                .bind(account.into_inner())
                .fetch_optional(&mut *tx)
                .await?;
        if theirs.is_none() {
            return Err(not_found().into());
        }
        let stored = StoredSession::lock(&mut tx, session, &self.settings)
            .await?
            .ok_or_else(not_found)?;
        stored.check_live(account).map_err(|_| not_found())?;
        end_one(&mut tx, session, "revoked", ENDED_BY_OWNER).await?;
        self.sessions_ended(&mut tx, caller, account, vec![session], ENDED_BY_OWNER)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// End all of an account's sessions, except `keep`. It also puts every
    /// unfinished proof out of date, so a sign-in in progress has to start again.
    ///
    /// Returns the sessions ended.
    ///
    /// # Errors
    ///
    /// `auth.user_not_found`, or [`FlowError::Unavailable`].
    pub async fn sign_out_everywhere(
        &self,
        caller: &Caller,
        account: Uuid,
        keep: Option<Uuid>,
    ) -> Result<Vec<Uuid>, FlowError> {
        with_retry!(self.try_sign_out_everywhere(caller, account, keep))
    }

    async fn try_sign_out_everywhere(
        &self,
        caller: &Caller,
        account: Uuid,
        keep: Option<Uuid>,
    ) -> Result<Vec<Uuid>, Stop> {
        let mut tx = self.open().await?;
        // Locked first, so no sign-in can add a session after the list is read.
        lock_rows(&mut tx, &[account]).await?;
        let ending: Vec<RawUuid> = sqlx::query_scalar(
            "SELECT id FROM auth.session \
             WHERE user_id = $1 AND id IS DISTINCT FROM $2 AND (is_active OR status = 'active')",
        )
        .bind(account.into_inner())
        .bind(keep.map(Uuid::into_inner))
        .fetch_all(&mut *tx)
        .await?;
        let ending: Vec<Uuid> = ending.into_iter().map(Uuid::from).collect();
        let change = change_security(
            &mut tx,
            account,
            SessionEffect::End {
                sessions: &ending,
                reason: SIGNED_OUT_EVERYWHERE,
            },
        )
        .await?
        .ok_or(AuthError::UserNotFound)?;
        let ended = change.sessions_ended;
        if !ended.is_empty() {
            self.sessions_ended(
                &mut tx,
                caller,
                account,
                ended.clone(),
                SIGNED_OUT_EVERYWHERE,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(ended)
    }

    /// An account's live sessions, newest first.
    ///
    /// # Errors
    ///
    /// [`FlowError::Unavailable`] if storage fails.
    pub async fn sessions(&self, account: Uuid) -> Result<Vec<SessionSummary>, FlowError> {
        let stored: Vec<StoredSession> = sqlx::query_as(concat!(
            stored_session!("WHERE s.user_id = $1 AND "),
            live!("$2"),
            " ORDER BY s.created_at DESC, s.id DESC"
        ))
        .bind(account.into_inner())
        .bind(self.settings.default_latest_end().as_secs_f64())
        .fetch_all(&self.pool)
        .await
        .map_err(Stop::from)?;
        Ok(stored
            .into_iter()
            .map(|session| {
                let (id, device, proofs) = (session.id(), session.device(), session.proofs());
                let (created_at, last_used_at) = (session.created_at, session.last_used_at);
                let latest_end = session.latest_end;
                let (ip_address, user_agent) = session.into_client();
                SessionSummary {
                    session: id,
                    device,
                    proofs,
                    ip_address,
                    user_agent,
                    created_at,
                    last_used_at,
                    latest_end,
                }
            })
            .collect())
    }

    /// End every session of an account whose roles have just changed.
    ///
    /// Call it in the product's own transaction, after
    /// [`lock_accounts`](super::lock_accounts) and the change. A limit on a role,
    /// such as one club, is part of the role.
    ///
    /// # Errors
    ///
    /// As for [`security_changed`](super::security_changed).
    pub async fn roles_changed(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> AuthResult<SecurityChange> {
        security_changed(
            conn,
            account,
            SessionEffect::EndAll {
                reason: ROLES_CHANGED,
            },
        )
        .await
    }

    pub(super) async fn sessions_ended(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        account: Uuid,
        sessions: Vec<Uuid>,
        reason: &str,
    ) -> Result<(), FlowError> {
        let change = AccountChange::SessionsEnded {
            sessions,
            reason: reason.to_string(),
        };
        self.report(conn, caller, account, change).await
    }

    /// Tell the product what changed, in the transaction that changes it.
    pub(super) async fn report(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        account: Uuid,
        change: AccountChange,
    ) -> Result<(), FlowError> {
        let event = AccountEvent {
            caller: caller.clone(),
            account,
            change,
        };
        self.product
            .changed(conn, &event)
            .await
            .map_err(FlowError::Unavailable)
    }
}

/// End a session the caller has locked. Both columns are set.
pub(super) async fn end_one(
    conn: &mut PgConnection,
    session: Uuid,
    status: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE auth.session
        SET is_active = FALSE, status = $2,
            revoked_at = COALESCE(revoked_at, now()),
            revocation_reason = COALESCE(revocation_reason, $3),
            updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(session.into_inner())
    .bind(status)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

/// Mark up to `batch` sessions that are no longer live as ended, in both columns.
/// Returns how many.
///
/// Nothing depends on this: a session past its end is already refused. It keeps
/// code that reads only `is_active` or `status` right. `latest_end` is the setting
/// for sessions that store none. Rows a flow has locked are left for the next run.
///
/// # Errors
///
/// [`AuthError::Internal`] if storage fails.
pub async fn settle_ended_sessions(
    pool: &PgPool,
    latest_end: Duration,
    batch: u32,
) -> AuthResult<u64> {
    let settled = sqlx::query(concat!(
        "WITH done AS (SELECT s.id FROM auth.session AS s ",
        "WHERE (s.is_active OR s.status = 'active') AND NOT ",
        live!("$1"),
        " ORDER BY s.id LIMIT $2 FOR UPDATE SKIP LOCKED) ",
        "UPDATE auth.session AS s SET is_active = FALSE, ",
        "status = CASE WHEN s.is_active AND s.status = 'active' OR s.status = 'expired' ",
        "THEN 'expired' ELSE 'revoked' END, ",
        "revoked_at = COALESCE(s.revoked_at, now()), ",
        "revocation_reason = COALESCE(s.revocation_reason, CASE WHEN s.is_active AND s.status = 'active' THEN ",
        over!("$1"),
        " END, 'session_state_mismatch'), updated_at = now() ",
        "FROM done WHERE s.id = done.id"
    ))
    .bind(latest_end.as_secs_f64())
    .bind(i64::from(batch))
    .execute(pool)
    .await
    .map_err(|e| AuthError::Internal(format!("could not settle sessions: {e}")))?;
    Ok(settled.rows_affected())
}
