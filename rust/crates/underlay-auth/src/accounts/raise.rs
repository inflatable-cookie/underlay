//! Raising a live session, and the check that guards an area.

use sqlx::{types::Json, PgConnection};
use underlay_core::Uuid;

use super::authenticator::{log_refused, needs_authenticator};
use super::codes::{claim_locked, CheckedCode, CodeSent};
use super::live::{began_with_password, Enrolled, StoredSession};
use super::product::AccountProduct;
use super::proofs::{EmailedCode, RaiseProof};
use super::refresh::RenewedSession;
use super::refusal::{refused, with_retry, Stop};
use super::service::{account_status, refuse_status, AccountTx, Accounts, LockedAccount};
use super::types::{
    AccountChange, AccountEvent, Caller, FlowError, Purpose, SecondFactorState, SessionProof,
};
use crate::session::SessionFingerprint;
use crate::AuthError;

/// A second factor that has been checked in a live session.
#[derive(Debug, Clone)]
pub struct Raise {
    pub caller: Caller,
    pub account: Uuid,
    pub session: Uuid,
    /// The account's `security_version` as read when the check began, or as stored
    /// with the challenge. `None` is refused.
    pub security_version: Option<i32>,
    pub proof: RaiseProof,
}

/// What [`Accounts::try_raise`] uses up.
#[derive(Clone, Copy)]
enum Typed<'a> {
    App(&'a str),
    Emailed(&'a CheckedCode),
}

impl<P: AccountProduct> Accounts<P> {
    /// Raise one live session, so it opens the product's areas for a time.
    ///
    /// `tx` works as in [`start_session`](Self::start_session): it holds the claim
    /// on the code or challenge, and this commits it. The refresh token rotates, so
    /// the session's older one stops working after the replay window. An action
    /// proof cannot raise a session.
    ///
    /// To raise the session that a second factor was added in, finish with
    /// [`second_factor_added`](Self::second_factor_added) instead.
    ///
    /// For a code, call [`raise_by_authenticator`](Self::raise_by_authenticator) or
    /// [`raise_by_email_finish`](Self::raise_by_email_finish), and for a passkey
    /// [`raise_by_passkey_finish`](Self::raise_by_passkey_finish). Until build step 9 this
    /// trusts `raise.proof`, so state only what was checked.
    ///
    /// # Errors
    ///
    /// [`FlowError::Refused`] or [`FlowError::Unavailable`]. Both roll `tx` back.
    pub async fn raise_session(
        &self,
        mut tx: AccountTx,
        raise: Raise,
    ) -> Result<RenewedSession, FlowError> {
        tx.check_not_adding()?;
        let renewed = self.raise(&mut tx, raise).await?;
        tx.commit().await?;
        Ok(renewed)
    }

    /// Raise a session with a code from the authenticator, or a recovery code.
    ///
    /// # Errors
    ///
    /// `auth.2fa_not_set_up` if no authenticator is on. `auth.2fa_invalid`.
    /// `auth.rate_limited` after the account's hourly authenticator guesses. The session
    /// refusals, those for an account that is not active, or [`FlowError::Unavailable`].
    pub async fn raise_by_authenticator(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        typed: &str,
    ) -> Result<RenewedSession, FlowError> {
        // Before the guess is counted, so a session that is gone gets none.
        with_retry!(self.may_raise(account, session, false))?;
        self.count_authenticator_guess(account).await?;
        let raised = with_retry!(self.try_raise(caller, account, session, Typed::App(typed)));
        log_refused(caller, account, &raised);
        raised
    }

    /// Send a code that raises this session, where the policy accepts email as the second
    /// factor and the session began with a password.
    ///
    /// # Errors
    ///
    /// `auth.forbidden` if it does not count here. The session refusals. Otherwise as for
    /// [`request_code`](Self::request_code).
    pub async fn raise_by_email_start(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
    ) -> Result<CodeSent, FlowError> {
        with_retry!(self.may_raise(account, session, true))?;
        // Tied to the session, so it does not pass for a sign-in.
        let target = session.to_string();
        let (message, expires_at) = self
            .account_code(caller, account, &Purpose::Login, Some(&target), None)
            .await?;
        self.send_now(message, expires_at).await
    }

    /// Raise the session with that code.
    ///
    /// # Errors
    ///
    /// `auth.2fa_invalid`. `auth.forbidden` if it does not count here, which leaves the
    /// code usable. The session refusals, those for an account that is not active, or
    /// [`FlowError::Unavailable`].
    pub async fn raise_by_email_finish(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        typed: &str,
    ) -> Result<RenewedSession, FlowError> {
        with_retry!(self.may_raise(account, session, true))?;
        let target = session.to_string();
        let checked = self
            .check_account_code(caller, account, &Purpose::Login, Some(&target), typed)
            .await?;
        with_retry!(self.try_raise(caller, account, session, Typed::Emailed(&checked)))
    }

    /// The refusals that raising would give for the account and session, without a code.
    async fn may_raise(&self, account: Uuid, session: Uuid, by_email: bool) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        if !by_email {
            return needs_authenticator(&mut tx, account).await;
        }
        let (_, policy) = self.policy(&mut tx, account).await?;
        let enrolled = Enrolled::read(&mut tx, account).await?;
        let stored = self.live_session(&mut tx, account, session).await?;
        let address = locked.address.clone();
        let proof = RaiseProof::EmailCode(EmailedCode { address, id: None });
        let password = began_with_password(&stored.proofs());
        Ok(proof.check(&policy, &enrolled, &locked.address, password)?)
    }

    async fn try_raise(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        typed: Typed<'_>,
    ) -> Result<RenewedSession, Stop> {
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        let (proof, used) = match typed {
            Typed::App(typed) => {
                let used = self.use_authenticator(&mut tx, account, typed).await?;
                (RaiseProof::Authenticator(used.proof()), Some(used))
            }
            Typed::Emailed(checked) => {
                claim_locked(&mut tx, &locked, checked).await?;
                let address = checked.address.clone();
                let id = Some(checked.id);
                (RaiseProof::EmailCode(EmailedCode { address, id }), None)
            }
        };
        let raise = Raise {
            caller: caller.clone(),
            account,
            session,
            security_version: Some(locked.security_version),
            proof,
        };
        let renewed = self.raise(&mut tx, raise).await?;
        tx.commit().await?;
        if let Some(used) = used {
            self.tell_of_recovery_code(&locked, used)?;
        }
        Ok(renewed)
    }

    pub(super) async fn raise(
        &self,
        tx: &mut PgConnection,
        raise: Raise,
    ) -> Result<RenewedSession, Stop> {
        let Raise {
            caller,
            account,
            session,
            security_version,
            proof,
        } = raise;

        let locked = LockedAccount::lock(tx, account)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        locked.check_status().map_err(refuse_status)?;
        let stored = StoredSession::lock(tx, session, &self.settings)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        stored.check_live(account)?;
        if security_version != Some(locked.security_version) {
            return Err(proof.not_good("proof_out_of_date").into());
        }

        let (roles, policy) = self.policy(tx, account).await?;
        let enrolled = Enrolled::read(tx, account).await?;
        let mut proofs = stored.proofs();
        let password = began_with_password(&proofs);
        proof.check(&policy, &enrolled, &locked.address, password)?;

        let method = proof.method();
        let added = SessionProof {
            method,
            at: stored.now,
        };
        sqlx::query(
            "UPDATE auth.session SET auth_methods = auth_methods || $2, authenticated_at = $3 \
             WHERE id = $1",
        )
        .bind(session.into_inner())
        .bind(Json([&added]))
        .bind(added.at)
        .execute(&mut *tx)
        .await?;
        proofs.push(added);
        let client = SessionFingerprint::new(
            caller.ip.map(|ip| ip.to_string()),
            caller.user_agent.clone(),
        );
        let renewed = self
            .rotate(tx, stored, roles, &policy, client, &proofs)
            .await?;

        self.product
            .changed(
                tx,
                &AccountEvent {
                    caller,
                    account,
                    change: AccountChange::Raised { session, method },
                },
            )
            .await
            .map_err(FlowError::Unavailable)?;
        Ok(renewed)
    }

    /// The guard for an area: refuse unless this session has proved a second
    /// factor recently enough.
    ///
    /// Call it on every request to the area, after [`authenticate`](Self::authenticate).
    /// It reads the stored session each time and trusts no token claim.
    ///
    /// # Errors
    ///
    /// `auth.mfa_required` if a second factor is enrolled and has to be proved,
    /// `auth.mfa_enrolment_required` if none is and one can be now,
    /// `auth.mfa_enrolment_closed` if the set-up window has to be opened first, the
    /// session refusals, those for an account that is no longer active, or
    /// [`FlowError::Unavailable`].
    pub async fn require_second_factor(
        &self,
        account: Uuid,
        session: Uuid,
    ) -> Result<SecondFactorState, FlowError> {
        self.second_factor_in(account, session)
            .await
            .map_err(FlowError::from)
    }

    async fn second_factor_in(
        &self,
        account: Uuid,
        session: Uuid,
    ) -> Result<SecondFactorState, Stop> {
        let mut conn = self.pool.acquire().await?;
        let stored = StoredSession::read(&mut conn, session, &self.settings)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        stored.check_live(account)?;
        let (status, setup_open): (String, bool) = sqlx::query_as(
            "SELECT status, COALESCE(factor_setup_until > clock_timestamp(), FALSE) \
             FROM auth.users WHERE id = $1",
        )
        .bind(account.into_inner())
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AuthError::SessionRevoked)?;
        account_status(&status).map_err(refuse_status)?;
        let (_, policy) = self.policy(&mut conn, account).await?;
        let enrolled = Enrolled::read(&mut conn, account).await?;
        let state = enrolled.second_factor(
            &policy,
            &stored.proofs(),
            self.settings.raise_lifetime(),
            stored.latest_end,
            stored.now,
        );
        if state.raised_until.is_some() {
            Ok(state)
        } else if state.enrolled {
            Err(refused("auth.mfa_required", "session_is_basic").into())
        } else if setup_open || !policy.keeps_window() {
            Err(refused("auth.mfa_enrolment_required", "no_second_factor").into())
        } else {
            Err(refused("auth.mfa_enrolment_closed", "setup_window_closed").into())
        }
    }
}
