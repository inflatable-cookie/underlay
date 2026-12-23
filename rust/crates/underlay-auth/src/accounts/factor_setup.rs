//! The set-up window, and adding a second factor.
//!
//! Until someone has a second factor, their mailbox is all that protects adding the
//! first. So where one is needed, that works only for a limited time.

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::action_proofs::{method_counts, Action};
use super::codes::needs_transaction;
use super::live::{passkey_is_second_factor, Enrolled};
use super::mailer::{AccountMessage, MessageContent};
use super::product::AccountProduct;
use super::proofs::{AuthenticatorProof, PasswordSecond, RaiseProof, SignInProofs};
use super::raise::Raise;
use super::refresh::RenewedSession;
use super::refusal::{refused, with_retry, Stop};
use super::second_step::Waiting;
use super::service::{AccountTx, Accounts, LockedAccount};
use super::start::NewSession;
use super::types::{
    AccountChange, AccountEvent, AuthOutcome, Caller, FlowError, Method, Purpose, SecondFactor,
    SignInPolicy, SignedIn,
};
use crate::AuthError;

/// How long ago a fresh sign-in may be.
const FRESH: chrono::Duration = chrono::Duration::minutes(15);

/// What [`Accounts::open_factor_setup`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactorSetupOpened {
    /// `None` if it stayed closed.
    pub open_until: Option<DateTime<Utc>>,
    /// Why it did: these were there before. Show them to whoever is granting the role,
    /// who may not expect them.
    pub enrolled: Vec<EnrolledFactor>,
}

/// An authenticator or passkey on an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrolledFactor {
    pub method: Method,
    pub added_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

/// What the product's own code is about to store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewFactor {
    Authenticator,
    Passkey,
}

impl NewFactor {
    fn method(self) -> Method {
        match self {
            Self::Authenticator => Method::Authenticator,
            Self::Passkey => Method::Passkey,
        }
    }

    fn purpose(self) -> Purpose {
        match self {
            Self::Authenticator => Purpose::AuthenticatorAdd,
            Self::Passkey => Purpose::PasskeyAdd,
        }
    }
}

/// What [`Accounts::second_factor_added`] gave the person.
#[derive(Debug, Clone)]
pub enum FactorAdded {
    /// The session it was added in is raised, with new tokens.
    Raised(RenewedSession),
    /// It finished a sign-in.
    SignedIn(SignedIn),
    /// Their policy does not count a passkey as a second factor. Nothing else changed.
    Kept,
}

/// A second factor this transaction may store.
#[derive(Debug)]
pub(super) struct Adding {
    caller: Caller,
    account: Uuid,
    security_version: i32,
    address: String,
    factor: NewFactor,
    /// `None` at sign-in.
    session: Option<Uuid>,
}

fn check_allowed(policy: &SignInPolicy, factor: NewFactor) -> Result<(), FlowError> {
    if factor == NewFactor::Passkey && !policy.passkey {
        Err(refused("auth.forbidden", "method_not_allowed"))
    } else {
        Ok(())
    }
}

fn closed() -> FlowError {
    refused("auth.mfa_enrolment_closed", "setup_window_closed")
}

impl<P: AccountProduct> Accounts<P> {
    /// Let an account add its first second factor, for the time in
    /// [`with_factor_setup_window`](super::AccountSettings::with_factor_setup_window).
    ///
    /// Only this opens the window. Call it in the transaction that creates an account
    /// that needs a second factor, grants a role that does, or resets someone's second
    /// factor after checking who they are. Then email the person. Until they add one,
    /// their mailbox is enough to do it.
    ///
    /// It stays closed if the account has an authenticator or passkey.
    ///
    /// # Errors
    ///
    /// `auth.user_not_found`, `auth.account_deleted`, or [`FlowError::Unavailable`], also
    /// outside a transaction. Roll back on all of them.
    pub async fn open_factor_setup(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> Result<FactorSetupOpened, FlowError> {
        needs_transaction(conn).map_err(FlowError::Unavailable)?;
        let locked = LockedAccount::lock(conn, account)
            .await
            .map_err(Stop::from)?
            .ok_or_else(|| refused("auth.user_not_found", "account_missing"))?;
        if let Err((code @ "auth.account_deleted", reason)) = locked.check_status() {
            return Err(refused(code, reason));
        }
        Ok(self.open_setup(conn, account).await?)
    }

    async fn open_setup(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> Result<FactorSetupOpened, Stop> {
        let rows: Vec<(String, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT type, created_at, last_used_at FROM auth.credential \
             WHERE user_id = $1 AND verified AND type IN ('totp', 'passkey') \
             ORDER BY created_at, id",
        )
        .bind(account.into_inner())
        .fetch_all(&mut *conn)
        .await?;
        let enrolled: Vec<EnrolledFactor> = rows
            .into_iter()
            .filter_map(|(kind, added_at, last_used_at)| {
                Some(EnrolledFactor {
                    method: kind.parse().ok()?,
                    added_at,
                    last_used_at,
                })
            })
            .collect();
        let open_until = if enrolled.is_empty() {
            sqlx::query_scalar(
                "UPDATE auth.users \
                 SET factor_setup_until = clock_timestamp() + make_interval(secs => $2) \
                 WHERE id = $1 RETURNING factor_setup_until",
            )
            .bind(account.into_inner())
            .bind(self.settings.factor_setup_window().as_secs_f64())
            .fetch_one(conn)
            .await?
        } else {
            None
        };
        Ok(FactorSetupOpened {
            open_until,
            enrolled,
        })
    }

    /// Open the window for people who were there before the window was enforced: each
    /// active account whose policy needs a second factor, that has none, and whose window
    /// was never opened. It returns those it opened, for the product to email.
    ///
    /// Run it just before the release that first enforces the window, and again just
    /// after. Each account has a transaction of its own, so running it again after an
    /// error goes on from there. It never extends a window.
    ///
    /// # Errors
    ///
    /// [`FlowError::Unavailable`]. Those opened before it stay open.
    pub async fn open_factor_setup_for_existing(&self) -> Result<Vec<Uuid>, FlowError> {
        let mut opened = Vec::new();
        let mut after = None;
        loop {
            let page: Vec<RawUuid> = sqlx::query_scalar(
                "SELECT id FROM auth.users \
                 WHERE status = 'active' AND factor_setup_until IS NULL \
                   AND ($1::uuid IS NULL OR id > $1) \
                 ORDER BY id LIMIT 500",
            )
            .bind(after)
            .fetch_all(&self.pool)
            .await
            .map_err(Stop::from)?;
            let Some(last) = page.last() else {
                return Ok(opened);
            };
            after = Some(*last);
            for account in page.into_iter().map(Uuid::from) {
                if with_retry!(self.try_open_for_existing(account))? {
                    opened.push(account);
                }
            }
        }
    }

    async fn try_open_for_existing(&self, account: Uuid) -> Result<bool, Stop> {
        let mut tx = self.open().await?;
        let Some(locked) = LockedAccount::lock(&mut tx, account).await? else {
            return Ok(false);
        };
        let never_opened: bool =
            sqlx::query_scalar("SELECT factor_setup_until IS NULL FROM auth.users WHERE id = $1")
                .bind(account.into_inner())
                .fetch_one(&mut *tx)
                .await?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        if !never_opened || locked.check_status().is_err() || !policy.needs_second_factor() {
            return Ok(false);
        }
        let opened = self.open_setup(&mut tx, account).await?;
        tx.commit().await?;
        Ok(opened.open_until.is_some())
    }

    /// Lock the account, and refuse unless a second factor may be added in this session.
    ///
    /// Until Underlay adds them itself, the product's own code calls this first in a
    /// transaction from [`begin`](Self::begin), stores the authenticator or passkey in
    /// it, and finishes with [`second_factor_added`](Self::second_factor_added).
    ///
    /// The address must be verified, and the sign-in at most 15 minutes old, unless an
    /// action proof for `passkey_add` or `authenticator_add` comes with it. Once there is
    /// a second factor, only one of those counts for either. The first one needs an open
    /// set-up window where the policy says `Always` or `ForAreas`, with `WhileOpen`.
    ///
    /// # Errors
    ///
    /// `auth.email_not_verified`, `auth.recent_sign_in_required`, `auth.mfa_required`,
    /// `auth.mfa_enrolment_closed`, `auth.sensitive_action.proof_invalid`,
    /// `auth.challenge_invalid` for an authenticator when one is on, `auth.forbidden` for a
    /// passkey the policy does not allow, the session refusals and
    /// those for an account that is not active, or [`FlowError::Unavailable`]. Drop `tx`
    /// on all of them.
    pub async fn add_factor_in_session(
        &self,
        tx: &mut AccountTx,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        factor: NewFactor,
        proof: Option<Uuid>,
    ) -> Result<(), FlowError> {
        let locked = self.lock_with_session(tx, account, session).await?;
        if !locked.address_verified {
            return Err(refused("auth.email_not_verified", "add_method"));
        }
        let (_, policy) = self.policy(tx, account).await?;
        let enrolled = Enrolled::read(tx, account).await.map_err(Stop::from)?;
        check_allowed(&policy, factor)?;

        let purpose = factor.purpose();
        let has_second_factor = enrolled.has_second_factor(&policy);
        if let Some(proof) = proof {
            let action = Action {
                account,
                session,
                purpose: &purpose,
                target: None,
            };
            self.claim_proof(tx, &action, proof).await?;
        } else {
            let stored = self.live_session(tx, account, session).await?;
            let proofs = stored.proofs();
            let state = enrolled.second_factor(
                &policy,
                &proofs,
                self.settings.raise_lifetime(),
                stored.latest_end,
                stored.now,
            );
            let counted = proofs
                .iter()
                .filter(|proof| method_counts(proof.method, &purpose, &policy, &enrolled))
                .map(|proof| proof.at)
                .max();
            let basic =
                policy.second_factor == SecondFactor::ForAreas && state.raised_until.is_none();
            if has_second_factor && (counted.is_none() || basic) {
                return Err(refused("auth.mfa_required", "session_is_basic"));
            }
            let since = stored.now - FRESH;
            let fresh = stored.authenticated_at >= since
                && (!has_second_factor || counted.is_some_and(|at| at >= since));
            if !fresh {
                return Err(refused("auth.recent_sign_in_required", "add_method"));
            }
        }
        if !has_second_factor && policy.keeps_window() && !locked.setup_open {
            return Err(closed());
        }
        if factor == NewFactor::Authenticator && enrolled.authenticator {
            return Err(refused(
                "auth.challenge_invalid",
                "authenticator_already_on",
            ));
        }
        tx.adding = Some(Adding {
            caller: caller.clone(),
            account,
            security_version: locked.security_version,
            address: locked.address,
            factor,
            session: Some(session),
        });
        Ok(())
    }

    /// Whose [`SignIn::NeedsFactorSetup`](super::SignIn::NeedsFactorSetup) this is, to
    /// show them a secret or start a passkey. It proves nothing by itself.
    ///
    /// # Errors
    ///
    /// `auth.challenge_invalid` or [`FlowError::Unavailable`].
    pub async fn factor_setup_account(
        &self,
        caller: &Caller,
        setup_state_id: Uuid,
    ) -> Result<Uuid, FlowError> {
        let mut conn = self.pool.acquire().await.map_err(Stop::from)?;
        Ok(self
            .setup_challenge(&mut conn, caller, setup_state_id)
            .await?)
    }

    /// As [`add_factor_in_session`](Self::add_factor_in_session), for someone whose
    /// sign-in waits for their first second factor. It uses the challenge up, locks the
    /// account and returns it. If the transaction rolls back, the challenge still works.
    ///
    /// # Errors
    ///
    /// `auth.challenge_invalid`. `auth.mfa_required` if a second factor was added
    /// meanwhile. `auth.mfa_enrolment_closed`, `auth.forbidden` for a passkey the policy
    /// does not allow, or [`FlowError::Unavailable`]. Drop `tx` on all of them.
    pub async fn add_factor_at_sign_in(
        &self,
        tx: &mut AccountTx,
        caller: &Caller,
        setup_state_id: Uuid,
        factor: NewFactor,
    ) -> Result<Uuid, FlowError> {
        let account = self.setup_challenge(tx, caller, setup_state_id).await?;
        let (locked, _) = self
            .claim_challenge(tx, caller, setup_state_id, account, &[Waiting::FactorSetup])
            .await?;
        let (_, policy) = self.policy(tx, account).await?;
        let enrolled = Enrolled::read(tx, account).await.map_err(Stop::from)?;
        check_allowed(&policy, factor)?;
        if enrolled.has_second_factor(&policy) {
            return Err(refused("auth.mfa_required", "second_factor_enrolled"));
        }
        if !locked.setup_open {
            return Err(closed());
        }
        tx.adding = Some(Adding {
            caller: caller.clone(),
            account,
            security_version: locked.security_version,
            address: locked.address,
            factor,
            session: None,
        });
        Ok(account)
    }

    /// Finish adding a second factor. `credential` is the ID of the row the product
    /// stored in `auth.credential`, after checking the first code or the passkey.
    ///
    /// It closes the set-up window, reports the change to
    /// [`changed`](AccountProduct::changed), raises or starts the session, commits `tx`
    /// and then sends the person a message. Tell whoever granted the role as well.
    ///
    /// # Errors
    ///
    /// The refusals of [`start_session`](Self::start_session) or
    /// [`raise_session`](Self::raise_session), or [`FlowError::Unavailable`], also if the
    /// row is not there or `tx` was not told what it adds. All of them roll `tx` back.
    pub async fn second_factor_added(
        &self,
        mut tx: AccountTx,
        credential: Uuid,
    ) -> Result<FactorAdded, FlowError> {
        let internal = |message: &str| FlowError::Unavailable(AuthError::Internal(message.into()));
        let adding = tx
            .adding
            .take()
            .ok_or_else(|| internal("this transaction is not adding a second factor"))?;
        // Before anything is committed: without a mailer the person would not be told.
        self.parts()?;
        let account = adding.account;
        let method = adding.factor.method();
        let stored: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM auth.credential \
             WHERE id = $1 AND user_id = $2 AND type = $3 AND verified)",
        )
        .bind(credential.into_inner())
        .bind(account.into_inner())
        .bind(method.as_str())
        .fetch_one(&mut *tx)
        .await
        .map_err(Stop::from)?;
        if !stored {
            return Err(internal("the second factor to add is not stored"));
        }
        let (_, policy) = self.policy(&mut tx, account).await?;
        let counts = method == Method::Authenticator || passkey_is_second_factor(&policy);
        if counts {
            sqlx::query(
                "UPDATE auth.users SET factor_setup_until = clock_timestamp() \
                 WHERE id = $1 AND factor_setup_until > clock_timestamp()",
            )
            .bind(account.into_inner())
            .execute(&mut *tx)
            .await
            .map_err(Stop::from)?;
        }
        let event = AccountEvent {
            caller: adding.caller.clone(),
            account,
            change: AccountChange::MethodAdded(method),
        };
        self.product
            .changed(&mut tx, &event)
            .await
            .map_err(FlowError::Unavailable)?;

        let security_version = Some(adding.security_version);
        let caller = adding.caller;
        let code = AuthenticatorProof::Code;
        let added = match adding.session {
            Some(session) if counts => {
                let proof = match adding.factor {
                    NewFactor::Authenticator => RaiseProof::Authenticator(code),
                    NewFactor::Passkey => RaiseProof::Passkey { credential },
                };
                let raise = Raise {
                    caller,
                    account,
                    session,
                    security_version,
                    proof,
                };
                FactorAdded::Raised(self.raise(&mut tx, raise).await?)
            }
            Some(_) => FactorAdded::Kept,
            None => {
                let proofs = match adding.factor {
                    NewFactor::Authenticator => SignInProofs::Password {
                        second: Some(PasswordSecond::Authenticator(code)),
                    },
                    NewFactor::Passkey => SignInProofs::Passkey { credential },
                };
                let new = NewSession {
                    caller,
                    account,
                    security_version,
                    proofs,
                    second_factor_requested: false,
                    auth_outcome: AuthOutcome::Signin,
                };
                FactorAdded::SignedIn(self.start(&mut tx, new, false).await?)
            }
        };
        tx.commit().await?;
        self.send_behind_the_reply(AccountMessage {
            account: Some(account),
            address: adding.address,
            content: MessageContent::MethodAdded { method },
        })?;
        Ok(added)
    }
}
