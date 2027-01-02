//! The one function that starts a session.

use std::num::NonZeroU32;

use chrono::{DateTime, Utc};
use sqlx::{types::Json, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::live::{live, Enrolled};
use super::product::AccountProduct;
use super::proofs::SignInProofs;
use super::refusal::Stop;
use super::service::{note_active, AccountTx, Accounts, LockedAccount};
use super::types::{
    AccountEmail, AuthOutcome, Caller, FlowError, SessionProof, SignedIn, SignedInEvent,
};
use crate::jwt::token_fingerprint;
use crate::session::Tokens;
use crate::AuthError;

/// A sign-in whose proofs have been checked.
#[derive(Debug, Clone)]
pub struct NewSession {
    pub caller: Caller,
    pub account: Uuid,
    /// The account's `security_version` as read when the sign-in began: in the
    /// same query as the password hash, or as stored with the challenge. `None`
    /// is refused, so pass on a null instead of a guess. An account created in
    /// this transaction has 0.
    pub security_version: Option<i32>,
    pub proofs: SignInProofs,
    /// The request asked for a second factor. This only ever asks for more.
    pub second_factor_requested: bool,
    pub auth_outcome: AuthOutcome,
}

/// Tokens issued together, and when they end.
pub(super) struct Issued {
    pub tokens: Tokens,
    pub refresh_token_id: Uuid,
    pub access_token_expires_at: DateTime<Utc>,
    pub refresh_token_expires_at: DateTime<Utc>,
}

impl<P: AccountProduct> Accounts<P> {
    /// Start a session. Every sign-in ends here, and nothing else starts one.
    ///
    /// `tx` is the transaction that claims the code or challenge just used, so a
    /// refusal gives it back. In it, call [`lock_accounts`](super::lock_accounts)
    /// before claiming anything. This commits it: the tokens returned are for a
    /// session that is stored.
    ///
    /// With the account locked, it checks the status, that the proofs still count,
    /// and that they satisfy the policy of the roles stored now. Over the policy's
    /// limit, the oldest live session ends with `session_cap_exceeded`.
    ///
    /// It trusts `new.proofs`. State only what was checked.
    ///
    /// # Errors
    ///
    /// [`FlowError::Refused`] with the refusal the way of signing in already has,
    /// or [`FlowError::Unavailable`]. Both roll `tx` back.
    pub async fn start_session(
        &self,
        mut tx: AccountTx,
        new: NewSession,
    ) -> Result<SignedIn, FlowError> {
        tx.check_not_adding()?;
        let signed_in = self.start(&mut tx, new, false).await?;
        tx.commit().await?;
        Ok(signed_in)
    }

    /// [`start_session`](Self::start_session) without the commit. `proves_address` is
    /// for a sign-in that used an emailed code: it verifies an address that nobody had
    /// proved.
    pub(super) async fn start(
        &self,
        tx: &mut PgConnection,
        new: NewSession,
        proves_address: bool,
    ) -> Result<SignedIn, Stop> {
        let NewSession {
            caller,
            account,
            security_version,
            proofs,
            second_factor_requested,
            auth_outcome,
        } = new;

        let Some(locked) = LockedAccount::lock(tx, account).await? else {
            return Err(proofs.not_good("account_missing").into());
        };
        // Before the status, so an old proof learns nothing about the account.
        if security_version != Some(locked.security_version) {
            return Err(proofs.not_good("proof_out_of_date").into());
        }
        locked
            .check_status()
            .map_err(|(code, reason)| proofs.account_refused(code, reason))?;

        let (roles, policy) = self.policy(tx, account).await?;
        let enrolled = Enrolled::read(tx, account).await?;
        proofs.check_still_there(&enrolled, &locked.address)?;
        proofs.check_policy(&policy, &enrolled, second_factor_requested)?;
        let first_proof = if proves_address && !locked.address_verified {
            let proved = self
                .proved_by_entry(
                    tx,
                    &caller,
                    &locked,
                    &policy,
                    &enrolled,
                    proofs.shows_more_than_the_mailbox(),
                )
                .await?;
            Some(proved)
        } else {
            None
        };

        if let Some(limit) = policy.session_limit {
            self.make_room(tx, account, limit).await?;
        }

        let session = Uuid::new_v7();
        let now = locked.now;
        let latest_end = now
            + chrono::Duration::from_std(self.settings.latest_end(caller.device))
                .unwrap_or_default();
        let issued = self.issue(account, session, &roles, None, 1, latest_end)?;
        let methods = proofs.methods();
        let stored_proofs: Vec<SessionProof> = methods
            .iter()
            .map(|method| SessionProof {
                method: *method,
                at: now,
            })
            .collect();

        sqlx::query(
            r#"
            INSERT INTO auth.session (
                id, user_id, roles, is_active, status,
                access_token_fingerprint, refresh_token_fingerprint,
                refresh_token_id, refresh_token_version,
                access_token_expires_at, refresh_token_expires_at,
                ip_address, user_agent, auth_methods, authenticated_at,
                absolute_expires_at, idle_timeout_secs, device_kind,
                created_at, updated_at, last_used_at
            )
            VALUES ($1, $2, $3, TRUE, 'active', $4, $5, $6, 1, $7, $8, $9, $10, $11, $12, $13,
                    $14, $15, $12, $12, $12)
            "#,
        )
        .bind(session.into_inner())
        .bind(account.into_inner())
        .bind(Json(&roles))
        .bind(token_fingerprint(&issued.tokens.access_token))
        .bind(token_fingerprint(&issued.tokens.refresh_token))
        .bind(issued.refresh_token_id.into_inner())
        .bind(issued.access_token_expires_at)
        .bind(issued.refresh_token_expires_at)
        .bind(caller.ip.map(|ip| ip.to_string()))
        .bind(&caller.user_agent)
        .bind(Json(&stored_proofs))
        .bind(now)
        .bind(latest_end)
        .bind(
            self.settings
                .idle_time(caller.device)
                .and_then(|idle| i32::try_from(idle.as_secs()).ok()),
        )
        .bind(caller.device.as_str())
        .execute(&mut *tx)
        .await?;

        note_active(tx, account, now).await?;

        let email = AccountEmail::read(tx, account).await?;
        let email_code = proofs.email_code();
        let device = caller.device;
        self.product
            .signed_in(
                tx,
                &SignedInEvent {
                    caller,
                    account,
                    session,
                    methods: methods.clone(),
                    auth_outcome,
                    email_code,
                },
            )
            .await
            .map_err(FlowError::Unavailable)?;

        Ok(SignedIn {
            account,
            email,
            session,
            tokens: issued.tokens,
            access_token_expires_at: issued.access_token_expires_at,
            refresh_token_expires_at: issued.refresh_token_expires_at.min(latest_end),
            roles,
            device,
            second_factor: enrolled.second_factor(
                &policy,
                &stored_proofs,
                self.settings.raise_lifetime(),
                latest_end,
                now,
            ),
            methods,
            auth_outcome,
            email_code,
            first_proof,
        })
    }

    /// End the oldest live sessions until one more fits. The account lock keeps
    /// another sign-in from counting at the same time.
    async fn make_room(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        limit: NonZeroU32,
    ) -> Result<(), Stop> {
        let ended: Vec<RawUuid> = sqlx::query_scalar(concat!(
            "WITH extra AS (SELECT s.id FROM auth.session AS s WHERE s.user_id = $1 AND ",
            live!("$2"),
            " ORDER BY s.created_at DESC, s.id DESC OFFSET $3), ",
            "locked AS (SELECT s.id FROM auth.session AS s ",
            "WHERE s.id IN (SELECT id FROM extra) ORDER BY s.id FOR UPDATE) ",
            "UPDATE auth.session AS s SET is_active = FALSE, status = 'revoked', ",
            "revoked_at = COALESCE(s.revoked_at, now()), ",
            "revocation_reason = COALESCE(s.revocation_reason, 'session_cap_exceeded'), ",
            "updated_at = now() FROM locked ",
            "WHERE s.id = locked.id AND s.is_active AND s.status = 'active' RETURNING s.id"
        ))
        .bind(account.into_inner())
        .bind(self.settings.default_latest_end().as_secs_f64())
        .bind(i64::from(limit.get()) - 1)
        .fetch_all(conn)
        .await?;
        if !ended.is_empty() {
            tracing::info!(user_id = %account, ended = ended.len(), "session limit reached");
        }
        Ok(())
    }

    /// Issue both tokens. The access token never outlives the session.
    pub(super) fn issue(
        &self,
        account: Uuid,
        session: Uuid,
        roles: &[String],
        previous_token_id: Option<Uuid>,
        version: i32,
        latest_end: DateTime<Utc>,
    ) -> Result<Issued, AuthError> {
        let (access_token, access_token_expires_at) =
            self.issue_access(account, session, roles, latest_end)?;
        let version = u32::try_from(version).map_err(|_| AuthError::TokenInvalid)?;
        let (refresh_token, claims) =
            self.jwt
                .issue_refresh_token(account, session, previous_token_id, version)?;
        Ok(Issued {
            tokens: Tokens {
                access_token,
                refresh_token,
            },
            refresh_token_id: claims.common.token_id,
            access_token_expires_at,
            // Kept whole when it passes the latest end: a replay rebuilds the
            // token from it. The latest end is checked on its own.
            refresh_token_expires_at: from_timestamp(claims.common.expires_at)?,
        })
    }

    pub(super) fn issue_access(
        &self,
        account: Uuid,
        session: Uuid,
        roles: &[String],
        latest_end: DateTime<Utc>,
    ) -> Result<(String, DateTime<Utc>), AuthError> {
        let expires_at = (Utc::now() + self.jwt.config().access_token_lifetime()).min(latest_end);
        let (token, claims) =
            self.jwt
                .issue_access_token_until(account, session, roles.to_vec(), expires_at)?;
        Ok((token, from_timestamp(claims.common.expires_at)?))
    }
}

fn from_timestamp(seconds: u64) -> Result<DateTime<Utc>, AuthError> {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .ok_or_else(|| AuthError::Internal("token end is out of range".into()))
}
