//! Turning an authenticator on and off.
//!
//! The secret waits, encrypted, in the challenge of whoever started: a session, or a
//! sign-in that may not finish without a second factor. The first correct code stores it
//! as an authenticator. Until then there is none.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use sqlx::types::Json;
use underlay_core::{RawUuid, Uuid};

use super::action_proofs::Action;
use super::factor_setup::{FactorAdded, Grounds, NewFactor};
use super::live::Enrolled;
use super::mailer::{AccountMessage, MessageContent, SecretCode};
use super::product::AccountProduct;
use super::refusal::{refused, with_retry, Stop};
use super::removed::move_authenticator;
use super::second_step::{invalid, Kept, NewChallenge, Owner, Waiting};
use super::security::{change_security, SessionEffect};
use super::service::{AccountTx, Accounts};
use super::types::{
    AccountChange, AccountEvent, Caller, FlowError, Method, Purpose, SecondFactor, SignInPolicy,
};
use crate::totp::TotpError;
use crate::AuthError;

const RECOVERY_CODES: usize = 10;
const AUTHENTICATOR: NewFactor = NewFactor::Authenticator;

/// An authenticator being set up. Show the secret once, and never store or log it.
#[derive(Debug)]
pub struct AuthenticatorSetup {
    /// Send it back with the first code.
    pub setup_state_id: Uuid,
    /// Base32, to type in by hand.
    pub secret: SecretCode,
    pub otpauth_uri: SecretCode,
    /// The same as a QR code.
    pub qr_svg: SecretCode,
    pub expires_at: DateTime<Utc>,
}

/// An authenticator that is now on.
#[derive(Debug)]
pub struct AuthenticatorOn {
    /// Show these once. Only their hashes are stored.
    pub recovery_codes: Vec<SecretCode>,
    /// The session, with new tokens. It is never [`FactorAdded::Kept`].
    pub added: FactorAdded,
}

impl<P: AccountProduct> Accounts<P> {
    /// Start setting up an authenticator in a session. It replaces a set-up that this
    /// session did not finish.
    ///
    /// The address must be verified, and the sign-in fresh, unless an action proof for
    /// `authenticator_add` comes with it. That is used up here.
    ///
    /// # Errors
    ///
    /// Those of [`add_factor_in_session`](Self::add_factor_in_session).
    pub async fn start_authenticator(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Option<Uuid>,
    ) -> Result<AuthenticatorSetup, FlowError> {
        with_retry!(self.try_start(caller, account, session, proof))
    }

    async fn try_start(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Option<Uuid>,
    ) -> Result<AuthenticatorSetup, Stop> {
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        let owner = Owner::Session(session);
        self.forget_challenges(&mut tx, owner, account, Waiting::AuthenticatorSetup)
            .await?;
        let grounds = proof.map_or(Grounds::FreshSignIn, Grounds::Proof);
        let by = self
            .may_add(&mut tx, caller, account, session, AUTHENTICATOR, grounds)
            .await?;
        let id = RawUuid::new_v4().into();
        let (secret, encrypted) = self.new_secret()?;
        let challenge = NewChallenge {
            id,
            waiting: Waiting::AuthenticatorSetup,
            kept: Kept {
                secret: Some(encrypted),
                by,
                ..Kept::default()
            },
            expires_at: None,
        };
        let expires_at = self
            .insert_challenge(&mut tx, owner, locked.version(), &challenge)
            .await?;
        let setup = self.to_show(id, secret, &locked.address, expires_at)?;
        tx.commit().await?;
        Ok(setup)
    }

    /// Turn the authenticator on with its first code. It raises the session, closes the
    /// set-up window and sends the person a message.
    ///
    /// # Errors
    ///
    /// `auth.2fa_invalid`, which leaves the set-up usable. `auth.rate_limited` after 5
    /// tries. `auth.challenge_invalid` if the set-up is missing, old, used, replaced or
    /// from another session, an authenticator is on, or the account changed since.
    /// `auth.mfa_required` if a second factor was added since that asks for more.
    /// Otherwise as [`start_authenticator`](Self::start_authenticator).
    pub async fn finish_authenticator(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        setup_state_id: Uuid,
        typed: &str,
    ) -> Result<AuthenticatorOn, FlowError> {
        let waiting = &[Waiting::AuthenticatorSetup];
        self.count_try(Owner::Session(session), setup_state_id, waiting, 1)
            .await?;
        with_retry!(self.try_finish(caller, account, session, setup_state_id, typed))
    }

    async fn try_finish(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        id: Uuid,
        typed: &str,
    ) -> Result<AuthenticatorOn, Stop> {
        let mut tx = self.open().await?;
        let owner = Owner::Session(session);
        let kept = self
            .claim_challenge(&mut tx, owner, id, account, &[Waiting::AuthenticatorSetup])
            .await?
            .kept;
        let grounds = Grounds::Started(kept.by);
        self.may_add(&mut tx, caller, account, session, AUTHENTICATOR, grounds)
            .await?;
        self.turn_on(tx, account, kept, typed).await
    }

    /// Start setting up an authenticator for a sign-in that waits for a first second
    /// factor. Called again, it replaces the secret. The time does not start again.
    ///
    /// # Errors
    ///
    /// Those of [`add_factor_at_sign_in`](Self::add_factor_at_sign_in).
    pub async fn start_authenticator_at_sign_in(
        &self,
        caller: &Caller,
        setup_state_id: Uuid,
    ) -> Result<AuthenticatorSetup, FlowError> {
        with_retry!(self.try_start_at_sign_in(caller, setup_state_id))
    }

    async fn try_start_at_sign_in(
        &self,
        caller: &Caller,
        id: Uuid,
    ) -> Result<AuthenticatorSetup, Stop> {
        let mut tx = self.open().await?;
        let claimed = self
            .may_add_first(&mut tx, caller, id, AUTHENTICATOR)
            .await?;
        let (secret, encrypted) = self.new_secret()?;
        // The same challenge again, with the secret in it.
        let challenge = NewChallenge {
            id,
            waiting: Waiting::FactorSetup,
            kept: Kept {
                secret: Some(encrypted),
                ..claimed.kept
            },
            expires_at: Some(claimed.expires_at),
        };
        let owner = Owner::Browser(caller);
        let expires_at = self
            .insert_challenge(&mut tx, owner, claimed.locked.version(), &challenge)
            .await?;
        let setup = self.to_show(id, secret, &claimed.locked.address, expires_at)?;
        tx.commit().await?;
        Ok(setup)
    }

    /// Turn the authenticator on with its first code, and finish the sign-in.
    ///
    /// # Errors
    ///
    /// `auth.2fa_invalid`, which leaves the set-up usable. `auth.rate_limited` after 5
    /// tries. Otherwise as
    /// [`start_authenticator_at_sign_in`](Self::start_authenticator_at_sign_in).
    pub async fn finish_authenticator_at_sign_in(
        &self,
        caller: &Caller,
        setup_state_id: Uuid,
        typed: &str,
    ) -> Result<AuthenticatorOn, FlowError> {
        let waiting = &[Waiting::FactorSetup];
        self.count_try(Owner::Browser(caller), setup_state_id, waiting, 1)
            .await?;
        with_retry!(self.try_finish_at_sign_in(caller, setup_state_id, typed))
    }

    async fn try_finish_at_sign_in(
        &self,
        caller: &Caller,
        id: Uuid,
        typed: &str,
    ) -> Result<AuthenticatorOn, Stop> {
        let mut tx = self.open().await?;
        let claimed = self
            .may_add_first(&mut tx, caller, id, AUTHENTICATOR)
            .await?;
        self.turn_on(tx, claimed.locked.id, claimed.kept, typed)
            .await
    }

    /// A new secret, and what to store of it.
    fn new_secret(&self) -> Result<(String, String), AuthError> {
        let parts = self.authenticator()?;
        let secret = parts.totp.generate_secret().base32;
        let encrypted = parts.cipher.encrypt(&secret)?;
        Ok((secret, encrypted))
    }

    fn to_show(
        &self,
        setup_state_id: Uuid,
        secret: String,
        address: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<AuthenticatorSetup, AuthError> {
        let totp = &self.authenticator()?.totp;
        let uri = totp.provisioning_uri(address, &secret);
        Ok(AuthenticatorSetup {
            setup_state_id,
            qr_svg: SecretCode::new(totp.qr_svg(&uri)?),
            otpauth_uri: SecretCode::new(uri),
            secret: SecretCode::new(secret),
            expires_at,
        })
    }

    /// Check the first code, store the authenticator and finish. `tx` has used the
    /// challenge up, and knows what it is adding.
    async fn turn_on(
        &self,
        mut tx: AccountTx,
        account: Uuid,
        kept: Kept,
        typed: &str,
    ) -> Result<AuthenticatorOn, Stop> {
        let parts = self.authenticator()?;
        let encrypted = kept.secret.ok_or_else(|| invalid("set_up_not_started"))?;
        let secret = parts.cipher.decrypt(&encrypted)?;
        let first = parts
            .totp
            .verify_totp_at(&secret, typed, SystemTime::now())
            .map_err(|error| match error {
                TotpError::InvalidSecret => {
                    Stop::from(AuthError::Internal("a new secret is not valid".into()))
                }
                TotpError::InvalidCode | TotpError::Replay => {
                    refused("auth.2fa_invalid", "first_code_wrong").into()
                }
            })?;
        let (codes, hashes) = parts.totp.generate_backup_codes(RECOVERY_CODES);

        let credential = Uuid::new_v7();
        // One that older code left unfinished is not on, and holds the only place.
        move_authenticator(&mut tx, account, true).await?;
        sqlx::query(
            "INSERT INTO auth.credential \
                 (id, user_id, type, secret_encrypted, metadata, verified, last_used_at) \
             VALUES ($1, $2, 'totp', $3, $4, TRUE, now())",
        )
        .bind(credential.into_inner())
        .bind(account.into_inner())
        .bind(encrypted)
        .bind(Json(parts.totp.metadata()))
        .execute(&mut *tx)
        .await?;
        // The first code is used up as well.
        sqlx::query(
            "INSERT INTO auth.totp_credential (credential_id, last_counter, backup_code_hashes) \
             VALUES ($1, $2, $3)",
        )
        .bind(credential.into_inner())
        .bind(i64::try_from(first.counter).unwrap_or(i64::MAX))
        .bind(Json(hashes))
        .execute(&mut *tx)
        .await?;
        let added = self.added(tx, credential).await?;
        Ok(AuthenticatorOn {
            recovery_codes: codes.into_iter().map(SecretCode::new).collect(),
            added,
        })
    }

    /// Turn the authenticator off, with its recovery codes. `proof` is an action proof for
    /// `authenticator_remove`, which this uses up.
    ///
    /// It puts everything proved so far out of date, makes the other sessions basic, and
    /// sends the person a message. If no second factor is left where the policy asks for
    /// one at sign-in or in areas, this session becomes basic too.
    ///
    /// If none is on, it succeeds, changes nothing and leaves the proof usable.
    ///
    /// # Errors
    ///
    /// `auth.last_mfa_factor` if the policy needs a second factor and nothing else on the
    /// account can be it. It leaves the proof usable. Those of
    /// [`claim_proof`](Self::claim_proof), the session refusals, or
    /// [`FlowError::Unavailable`].
    pub async fn remove_authenticator(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Uuid,
    ) -> Result<(), FlowError> {
        // Before anything is committed: without a mailer the person would not be told.
        self.parts()?;
        let address = with_retry!(self.try_remove(caller, account, session, proof))?;
        self.tell_of_removal(account, address, Method::Authenticator)
    }

    /// Where to send the message, or `None` if there was nothing to remove.
    async fn try_remove(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Uuid,
    ) -> Result<Option<String>, Stop> {
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        let mut enrolled = Enrolled::read(&mut tx, account).await?;
        if !enrolled.authenticator {
            return Ok(None);
        }
        let action = Action {
            account,
            session,
            purpose: &Purpose::AuthenticatorRemove,
            target: None,
        };
        self.claim(&mut tx, &action, proof).await?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        enrolled.authenticator = false;
        if !may_be_without(&policy, &enrolled) {
            return Err(refused("auth.last_mfa_factor", "policy_needs_second_factor").into());
        }
        move_authenticator(&mut tx, account, false).await?;
        let effect = SessionEffect::Lower {
            except: keeps_raise(&policy, &enrolled).then_some(session),
        };
        self.removed(tx, caller, account, effect, Method::Authenticator)
            .await?;
        Ok(Some(locked.address))
    }

    /// Finish removing a method: put what was proved so far out of date, tell the product
    /// and commit.
    pub(super) async fn removed(
        &self,
        mut tx: AccountTx,
        caller: &Caller,
        account: Uuid,
        effect: SessionEffect<'_>,
        method: Method,
    ) -> Result<(), Stop> {
        change_security(&mut tx, account, effect)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        let event = AccountEvent {
            caller: caller.clone(),
            account,
            change: AccountChange::MethodRemoved(method),
        };
        self.product
            .changed(&mut tx, &event)
            .await
            .map_err(FlowError::Unavailable)?;
        tx.commit().await
    }

    /// Nothing if there is no address, because nothing was removed.
    pub(super) fn tell_of_removal(
        &self,
        account: Uuid,
        address: Option<String>,
        method: Method,
    ) -> Result<(), FlowError> {
        let Some(address) = address else {
            return Ok(());
        };
        self.send_behind_the_reply(AccountMessage {
            account: Some(account),
            address,
            content: MessageContent::MethodRemoved { method },
        })
    }
}

/// Whether the session a second factor was removed in stays raised. It does not if nothing
/// that is left could raise it, where the policy asks for a second factor.
pub(super) fn keeps_raise(policy: &SignInPolicy, left: &Enrolled) -> bool {
    policy.second_factor == SecondFactor::WhenEnrolled || left.can_prove_second_factor(policy)
}

/// Whether the policy can do without the second factor that is going, given what is left.
/// An emailed code takes its place only beside a password.
pub(super) fn may_be_without(policy: &SignInPolicy, left: &Enrolled) -> bool {
    let email = policy.password && left.password && left.accepts_email(policy);
    !policy.needs_second_factor() || left.can_prove_second_factor(policy) || email
}
