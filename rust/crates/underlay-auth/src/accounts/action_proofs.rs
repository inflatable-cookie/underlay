//! One-use permission for one sensitive action.
//!
//! A proof is earned with something the person just showed, and spent in the
//! transaction of the action it allows. Each names its account, purpose, target and
//! session, and works for nothing else.

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::authenticator::{log_refused, needs_authenticator};
use super::codes::{check_target, claim_locked, needs_transaction, CheckedCode};
use super::live::{Enrolled, StoredSession};
use super::product::AccountProduct;
use super::proofs::AuthenticatorProof;
use super::refusal::{refused, with_retry, Stop};
use super::service::{refuse_status, Accounts, LockedAccount};
use super::types::{Caller, FlowError, Method, Purpose, SecondFactor, SignInPolicy};
use crate::AuthError;

/// One sensitive action, in the session that asks for it. A proof is earned and
/// spent with the same four values.
#[derive(Debug, Clone, Copy)]
pub struct Action<'a> {
    pub account: Uuid,
    pub session: Uuid,
    pub purpose: &'a Purpose,
    /// What the action is on. `passkey_remove` names the passkey, a `product.*`
    /// purpose may have one, and no other purpose has.
    pub target: Option<&'a str>,
}

/// An action proof, for the page to send back with the action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionProof {
    pub id: Uuid,
    pub expires_at: DateTime<Utc>,
}

/// A proof checked by a product that has not moved to Underlay's own calls yet.
/// An emailed code is not one: use [`Accounts::prove_by_code`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatedProof {
    Password,
    Authenticator(AuthenticatorProof),
    /// `credential` is the ID of the row in `auth.credential`.
    Passkey {
        credential: Uuid,
    },
}

/// The account and address a reset may set a password for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvedReset {
    pub account: Uuid,
    /// Where the code was sent. It is still the account's address.
    pub address: String,
}

/// A row for `auth.verification_session`.
pub(super) struct Earned<'a> {
    pub account: Uuid,
    /// `None` only for a reset.
    pub session: Option<Uuid>,
    pub purpose: &'a Purpose,
    pub target: Option<&'a str>,
    pub method: Method,
    /// If an emailed code earned it.
    pub address: Option<&'a str>,
    pub security_version: i32,
}

pub(super) fn invalid(reason: &'static str) -> FlowError {
    refused("auth.sensitive_action.proof_invalid", reason)
}

/// Whether a proof by this method counts for a change to the account's methods.
/// Once there is a second factor, only that, a passkey, or an emailed code the
/// policy accepts in its place does.
///
/// A product decides for itself which methods its own actions accept.
pub(super) fn method_counts(
    method: Method,
    purpose: &Purpose,
    policy: &SignInPolicy,
    enrolled: &Enrolled,
) -> bool {
    match method {
        _ if matches!(purpose, Purpose::Product(_)) || !enrolled.has_second_factor(policy) => true,
        Method::Passkey | Method::Authenticator | Method::RecoveryCode => true,
        Method::EmailCode => enrolled.accepts_email(policy),
        Method::Password | Method::Google => false,
    }
}

/// Refuse to send a code that could not count.
pub(super) fn email_counts(
    purpose: &Purpose,
    policy: &SignInPolicy,
    enrolled: &Enrolled,
) -> Result<(), FlowError> {
    if method_counts(Method::EmailCode, purpose, policy, enrolled) {
        Ok(())
    } else {
        Err(refused("auth.forbidden", "method_does_not_count"))
    }
}

pub(super) fn check_action(action: &Action<'_>) -> Result<(), FlowError> {
    if !action.purpose.is_action() {
        return Err(refused("auth.bad_request", "purpose_gives_no_proof"));
    }
    check_target(action.purpose, action.target)
}

impl<P: AccountProduct> Accounts<P> {
    /// Exchange an emailed code for an action proof. Ask for the code with
    /// [`request_code`](Self::request_code), with the same purpose and target.
    ///
    /// # Errors
    ///
    /// The one-time code refusals. `auth.forbidden` if a code does not count for this
    /// account, and `auth.mfa_required` from a session that has to be raised first;
    /// both leave the code usable. The session refusals, those for an account that is
    /// not active, or [`FlowError::Unavailable`].
    pub async fn prove_by_code(
        &self,
        caller: &Caller,
        action: &Action<'_>,
        typed: &str,
    ) -> Result<ActionProof, FlowError> {
        check_action(action)?;
        // Before the guess is counted: a session that is gone, or a code that does not
        // count for this account, gets nothing to guess at.
        with_retry!(self.may_prove(action, Method::EmailCode))?;
        let checked = self
            .check_account_code(caller, action.account, action.purpose, action.target, typed)
            .await?;
        with_retry!(self.try_prove_by_code(action, &checked))
    }

    /// Exchange a code from the authenticator, or a recovery code, for an action proof.
    ///
    /// # Errors
    ///
    /// `auth.2fa_not_set_up` if no authenticator is on. `auth.2fa_invalid`.
    /// `auth.rate_limited` after the account's hourly authenticator guesses. Otherwise as
    /// [`prove_by_code`](Self::prove_by_code).
    pub async fn prove_by_authenticator(
        &self,
        caller: &Caller,
        action: &Action<'_>,
        typed: &str,
    ) -> Result<ActionProof, FlowError> {
        check_action(action)?;
        with_retry!(self.may_prove(action, Method::Authenticator))?;
        self.count_authenticator_guess(action.account).await?;
        let proved = with_retry!(self.try_prove_by_authenticator(action, typed));
        log_refused(caller, action.account, &proved);
        proved
    }

    async fn try_prove_by_authenticator(
        &self,
        action: &Action<'_>,
        typed: &str,
    ) -> Result<ActionProof, Stop> {
        let mut tx = self.open().await?;
        let locked = self
            .lock_with_session(&mut tx, action.account, action.session)
            .await?;
        let used = self
            .use_authenticator(&mut tx, action.account, typed)
            .await?;
        let method = used.proof().method();
        let proof = self.earn(&mut tx, action, &locked, method, None).await?;
        self.tell_of_recovery_code(&mut tx, &locked, used).await?;
        tx.commit().await?;
        Ok(proof)
    }

    /// The refusals that proving by this method would give for the account and session,
    /// without a code. It holds nothing afterwards.
    pub(super) async fn may_prove(&self, action: &Action<'_>, method: Method) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        self.lock_with_session(&mut tx, action.account, action.session)
            .await?;
        if method == Method::Authenticator {
            needs_authenticator(&mut tx, action.account).await?;
        }
        self.check_counts(&mut tx, action, method).await
    }

    async fn try_prove_by_code(
        &self,
        action: &Action<'_>,
        checked: &CheckedCode,
    ) -> Result<ActionProof, Stop> {
        let mut tx = self.open().await?;
        let locked = self
            .lock_with_session(&mut tx, action.account, action.session)
            .await?;
        claim_locked(&mut tx, &locked, checked).await?;
        let proof = self
            .earn(
                &mut tx,
                action,
                &locked,
                Method::EmailCode,
                Some(&checked.address),
            )
            .await?;
        tx.commit().await?;
        Ok(proof)
    }

    /// Give an action proof for something the product's own code has checked. Call
    /// [`prove_by_password`](Self::prove_by_password),
    /// [`prove_by_authenticator`](Self::prove_by_authenticator) or
    /// [`prove_by_passkey_start`](Self::prove_by_passkey_start) instead, which check it.
    ///
    /// Call it in the transaction that claims the challenge or authenticator step,
    /// and call [`lock_accounts`](super::lock_accounts) in that first. Otherwise a
    /// change to the account can deadlock with it.
    /// `security_version` is the account's as read when the check began: in the same
    /// query as the password hash, or as stored with the challenge. `None` is
    /// refused. It trusts `proof`, so state only what was checked.
    ///
    /// # Errors
    ///
    /// `auth.sensitive_action.proof_invalid` if the account changed since, or no
    /// longer has that method. Otherwise as [`prove_by_code`](Self::prove_by_code).
    pub async fn give_proof(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        security_version: Option<i32>,
        proof: StatedProof,
    ) -> Result<ActionProof, FlowError> {
        check_action(action)?;
        needs_transaction(conn).map_err(FlowError::Unavailable)?;
        let locked = self
            .lock_with_session(conn, action.account, action.session)
            .await?;
        if security_version != Some(locked.security_version) {
            return Err(invalid("proof_out_of_date"));
        }
        let enrolled = Enrolled::read(conn, action.account)
            .await
            .map_err(Stop::from)?;
        let (method, there) = match proof {
            StatedProof::Password => (Method::Password, enrolled.password),
            StatedProof::Authenticator(AuthenticatorProof::Code) => {
                (Method::Authenticator, enrolled.authenticator)
            }
            StatedProof::Authenticator(AuthenticatorProof::RecoveryCode) => {
                (Method::RecoveryCode, enrolled.authenticator)
            }
            StatedProof::Passkey { credential } => {
                (Method::Passkey, enrolled.passkeys.contains(&credential))
            }
        };
        if !there {
            return Err(invalid("proof_not_on_account"));
        }
        Ok(self.earn(conn, action, &locked, method, None).await?)
    }

    /// Lock the account, and check that it is active and the session live.
    ///
    /// The session is read, not locked: a sign-out that commits later comes after this.
    pub(super) async fn lock_with_session(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        session: Uuid,
    ) -> Result<LockedAccount, Stop> {
        let locked = LockedAccount::lock(conn, account)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        locked.check_status().map_err(refuse_status)?;
        self.live_session(conn, account, session).await?;
        Ok(locked)
    }

    pub(super) async fn live_session(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        session: Uuid,
    ) -> Result<StoredSession, Stop> {
        let session = StoredSession::read(conn, session, &self.settings)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        session.check_live(account)?;
        Ok(session)
    }

    pub(super) async fn earn(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        locked: &LockedAccount,
        method: Method,
        address: Option<&str>,
    ) -> Result<ActionProof, Stop> {
        self.check_counts(conn, action, method).await?;
        let proof = self
            .store_proof(
                conn,
                &Earned {
                    account: action.account,
                    session: Some(action.session),
                    purpose: action.purpose,
                    target: action.target,
                    method,
                    address,
                    security_version: locked.security_version,
                },
            )
            .await?;
        Ok(proof)
    }

    /// The account's rules for changing its methods, as they stand now.
    pub(super) async fn check_counts(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        method: Method,
    ) -> Result<(), Stop> {
        let (_, policy) = self.policy(conn, action.account).await?;
        let enrolled = Enrolled::read(conn, action.account).await?;
        let allowed = match method {
            Method::Password => policy.password,
            Method::Passkey => policy.passkey,
            _ => true,
        };
        if !allowed || !method_counts(method, action.purpose, &policy, &enrolled) {
            return Err(refused("auth.forbidden", "method_does_not_count").into());
        }
        if matches!(action.purpose, Purpose::Product(_)) {
            return Ok(());
        }
        self.check_raised(conn, action.account, action.session, &policy, &enrolled)
            .await
    }

    /// Refuse a basic session under `ForAreas`, once there is a second factor.
    pub(super) async fn check_raised(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        session: Uuid,
        policy: &SignInPolicy,
        enrolled: &Enrolled,
    ) -> Result<(), Stop> {
        if policy.second_factor == SecondFactor::ForAreas && enrolled.has_second_factor(policy) {
            let session = self.live_session(conn, account, session).await?;
            let state = enrolled.second_factor(
                policy,
                &session.proofs(),
                self.settings.raise_lifetime(),
                session.latest_end,
                session.now,
            );
            if state.raised_until.is_none() {
                return Err(refused("auth.mfa_required", "session_is_basic").into());
            }
        }
        Ok(())
    }

    pub(super) async fn store_proof(
        &self,
        conn: &mut PgConnection,
        earned: &Earned<'_>,
    ) -> Result<ActionProof, sqlx::Error> {
        let (id, expires_at): (RawUuid, DateTime<Utc>) = sqlx::query_as(
            r#"
            INSERT INTO auth.verification_session (
                user_id, session_id, purpose, target_id, method, verified_email,
                security_version, created_at, expires_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, clock_timestamp(),
                    clock_timestamp() + make_interval(secs => $8))
            RETURNING id, expires_at
            "#,
        )
        .bind(earned.account.into_inner())
        .bind(earned.session.map(Uuid::into_inner))
        .bind(earned.purpose.as_str())
        .bind(earned.target)
        .bind(earned.method.as_str())
        .bind(earned.address)
        .bind(earned.security_version)
        .bind(self.settings.codes().action_proof_life.as_secs_f64())
        .fetch_one(conn)
        .await?;
        Ok(ActionProof {
            id: id.into(),
            expires_at,
        })
    }

    /// Spend an action proof, in the transaction of the action it allows. Returns
    /// how it was earned.
    ///
    /// Call it before the change and before
    /// [`security_changed`](super::security_changed), which closes every proof still
    /// open. It locks the account. If the transaction rolls back, the proof still
    /// works.
    ///
    /// What the account's rules accept is checked again here, except for `product.*`
    /// purposes. For those, look at the method returned if yours does not accept them
    /// all, and call [`require_second_factor`](Self::require_second_factor) first if
    /// the action belongs to an area.
    ///
    /// # Errors
    ///
    /// `auth.sensitive_action.proof_invalid` if it is missing, old, used, out of date,
    /// or for another account, session, purpose or target. `auth.mfa_required` from a
    /// session that has to be raised first. The refusals for an account that is not
    /// active. [`FlowError::Unavailable`], also outside a transaction. Roll back on
    /// all of them.
    pub async fn claim_proof(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        proof: Uuid,
    ) -> Result<Method, FlowError> {
        Ok(self.claim(conn, action, proof).await?)
    }

    pub(super) async fn claim(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        proof: Uuid,
    ) -> Result<Method, Stop> {
        if !action.purpose.is_action() {
            return Err(invalid("purpose_gives_no_proof").into());
        }
        needs_transaction(conn).map_err(FlowError::Unavailable)?;
        let locked = LockedAccount::lock(conn, action.account)
            .await?
            .ok_or_else(|| invalid("account_missing"))?;
        locked.check_status().map_err(refuse_status)?;
        let method = spend(
            conn,
            &locked,
            action.account,
            Some(action.session),
            action.purpose,
            action.target,
            proof,
        )
        .await?;
        match self
            .live_session(conn, action.account, action.session)
            .await
        {
            Err(Stop::Flow(FlowError::Refused(_))) => return Err(invalid("session_over").into()),
            session => session?,
        };
        match self.check_counts(conn, action, method).await {
            Err(Stop::Flow(FlowError::Refused(refusal))) if refusal.code == "auth.forbidden" => {
                Err(invalid("method_does_not_count").into())
            }
            checked => checked.map(|()| method),
        }
    }

    /// Spend the proof from [`reset_verify`](Self::reset_verify), in a transaction of the
    /// product's own that stores the new password.
    /// [`reset_finish`](Self::reset_finish) does all of this.
    ///
    /// It locks the account and says whose it is. Then store the password, clear any
    /// lockout or suspension the reset lifts, and call
    /// [`security_changed`](super::security_changed) to end every session.
    ///
    /// # Errors
    ///
    /// `auth.sensitive_action.proof_invalid` for a proof that does not work and an
    /// account that may not reset. [`FlowError::Unavailable`], also outside a
    /// transaction. Roll back on both.
    pub async fn claim_reset_proof(
        &self,
        conn: &mut PgConnection,
        proof: Uuid,
    ) -> Result<ProvedReset, FlowError> {
        needs_transaction(conn).map_err(FlowError::Unavailable)?;
        let locked = self.claim_reset(conn, proof).await?;
        Ok(ProvedReset {
            account: locked.id,
            address: locked.address,
        })
    }

    /// [`claim_reset_proof`](Self::claim_reset_proof), with the account it locked.
    pub(super) async fn claim_reset(
        &self,
        conn: &mut PgConnection,
        proof: Uuid,
    ) -> Result<LockedAccount, Stop> {
        let account: Option<RawUuid> =
            sqlx::query_scalar("SELECT user_id FROM auth.verification_session WHERE id = $1")
                .bind(proof.into_inner())
                .fetch_optional(&mut *conn)
                .await?;
        let account = Uuid::from(account.ok_or_else(|| invalid("proof_missing"))?);
        let locked = LockedAccount::lock(conn, account)
            .await?
            .ok_or_else(|| invalid("account_missing"))?;
        locked
            .check_may_reset(self.settings.codes())
            .map_err(|(_, reason)| invalid(reason))?;
        let purpose = Purpose::PasswordReset;
        let method = spend(conn, &locked, account, None, &purpose, None, proof).await?;
        if method != Method::EmailCode {
            return Err(invalid("proof_names_no_address").into());
        }
        Ok(locked)
    }
}

/// The one conditional claim. Everything a proof is tied to is part of it.
async fn spend(
    conn: &mut PgConnection,
    locked: &LockedAccount,
    account: Uuid,
    session: Option<Uuid>,
    purpose: &Purpose,
    target: Option<&str>,
    proof: Uuid,
) -> Result<Method, Stop> {
    let spent: Option<(String, Option<String>)> = sqlx::query_as(
        r#"
        UPDATE auth.verification_session SET used_at = clock_timestamp()
        WHERE id = $1 AND user_id = $2 AND purpose = $3
          AND session_id IS NOT DISTINCT FROM $4
          AND target_id IS NOT DISTINCT FROM $5
          AND security_version = $6
          AND used_at IS NULL AND expires_at > clock_timestamp()
        RETURNING method, verified_email
        "#,
    )
    .bind(proof.into_inner())
    .bind(account.into_inner())
    .bind(purpose.as_str())
    .bind(session.map(Uuid::into_inner))
    .bind(target)
    .bind(locked.security_version)
    .fetch_optional(conn)
    .await?;
    let (method, address) = spent.ok_or_else(|| invalid("proof_not_open"))?;
    let method: Method = method.parse().map_err(|_| invalid("method_unknown"))?;
    // A code counts only while its address is the account's.
    if method == Method::EmailCode && address.as_deref() != Some(&locked.address) {
        return Err(invalid("address_changed").into());
    }
    Ok(method)
}
