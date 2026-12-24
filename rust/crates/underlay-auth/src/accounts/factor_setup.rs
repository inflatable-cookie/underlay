//! The set-up window, and adding a second factor.
//!
//! Until someone has a second factor, their mailbox is all that protects adding the
//! first. So where one is needed, that works only for a limited time.

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::action_proofs::{method_counts, Action};
use super::live::{passkey_is_second_factor, Enrolled};
use super::mailer::{AccountMessage, MessageContent};
use super::product::AccountProduct;
use super::proofs::{AuthenticatorProof, PasswordSecond, RaiseProof, SignInProofs};
use super::raise::Raise;
use super::refresh::RenewedSession;
use super::refusal::{refused, with_retry, Stop};
use super::second_step::{invalid, Claimed, Owner, Waiting};
use super::service::{AccountTx, Accounts, LockedAccount};
use super::start::NewSession;
use super::support::lock_for_support;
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

/// The finished ones, oldest first.
pub(super) async fn enrolled_factors(
    conn: &mut PgConnection,
    account: Uuid,
) -> Result<Vec<EnrolledFactor>, sqlx::Error> {
    let rows: Vec<(String, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT type, created_at, last_used_at FROM auth.credential \
         WHERE user_id = $1 AND verified AND type IN ('totp', 'passkey') \
         ORDER BY created_at, id",
    )
    .bind(account.into_inner())
    .fetch_all(conn)
    .await?;
    let factor = |(kind, added_at, last_used_at): (String, _, _)| {
        Some(EnrolledFactor {
            method: kind.parse().ok()?,
            added_at,
            last_used_at,
        })
    };
    Ok(rows.into_iter().filter_map(factor).collect())
}

/// What a transaction is about to store.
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

/// What lets a method be added, or the address changed, in a session.
#[derive(Debug, Clone, Copy)]
pub(super) enum Grounds {
    /// An action proof, which this uses up.
    Proof(Uuid),
    FreshSignIn,
    /// A change that one of those started, in this session, and what it was proved with.
    Started(Option<Method>),
}

/// Under `WhenEnrolled`, someone with only Google could not get in again.
fn check_way_in(
    policy: &SignInPolicy,
    mut enrolled: Enrolled,
    factor: NewFactor,
) -> Result<(), FlowError> {
    enrolled.authenticator |= factor == NewFactor::Authenticator;
    if factor == NewFactor::Passkey || enrolled.have_way_in(policy) {
        Ok(())
    } else {
        Err(refused(
            "auth.sign_in_method.last_method",
            "no_way_in_with_authenticator",
        ))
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
        lock_for_support(conn, account).await?;
        Ok(self.open_setup(conn, account).await?)
    }

    async fn open_setup(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> Result<FactorSetupOpened, Stop> {
        let enrolled = enrolled_factors(conn, account).await?;
        let open_until = if enrolled.is_empty() {
            sqlx::query_scalar(
                "UPDATE auth.users \
                 SET factor_setup_until = clock_timestamp() + make_interval(secs => $2), \
                     updated_at = clock_timestamp() \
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
    /// [`start_authenticator`](Self::start_authenticator) does all this for an
    /// authenticator, and [`add_passkey_start`](Self::add_passkey_start) for a passkey. A
    /// product that still stores one itself calls this first in a transaction from
    /// [`begin`](Self::begin), stores it in that, and finishes with
    /// [`second_factor_added`](Self::second_factor_added).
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
    /// `auth.challenge_invalid` for an authenticator when one is on,
    /// `auth.sign_in_method.last_method` for one that would leave no way in,
    /// `auth.forbidden` for a passkey the policy does not allow, the session refusals and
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
        let grounds = proof.map_or(Grounds::FreshSignIn, Grounds::Proof);
        self.may_add(tx, caller, account, session, factor, grounds)
            .await?;
        Ok(())
    }

    /// [`add_factor_in_session`](Self::add_factor_in_session), also for the second half
    /// of a set-up. Returns what it was proved with, for that half.
    pub(super) async fn may_add(
        &self,
        tx: &mut AccountTx,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        factor: NewFactor,
        grounds: Grounds,
    ) -> Result<Option<Method>, Stop> {
        let locked = self.lock_with_session(tx, account, session).await?;
        if !locked.address_verified {
            return Err(refused("auth.email_not_verified", "add_method").into());
        }
        let (_, policy) = self.policy(tx, account).await?;
        let enrolled = Enrolled::read(tx, account).await?;
        check_allowed(&policy, factor)?;

        let action = Action {
            account,
            session,
            purpose: &factor.purpose(),
            target: None,
        };
        let by = self
            .check_grounds(tx, &action, &policy, &enrolled, grounds)
            .await?;
        if !enrolled.has_second_factor(&policy) && policy.keeps_window() && !locked.setup_open {
            return Err(closed().into());
        }
        if factor == NewFactor::Authenticator && enrolled.authenticator {
            return Err(invalid("authenticator_already_on").into());
        }
        check_way_in(&policy, enrolled, factor)?;
        tx.adding = Some(Adding {
            caller: caller.clone(),
            account,
            security_version: locked.security_version,
            address: locked.address,
            factor,
            session: Some(session),
        });
        Ok(by)
    }

    /// Refuse a change to an account unless this session has shown enough for it, by the
    /// account's rules as they stand now. The caller has locked the account and checked the
    /// session. Returns what it was shown with.
    pub(super) async fn check_grounds(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        policy: &SignInPolicy,
        enrolled: &Enrolled,
        grounds: Grounds,
    ) -> Result<Option<Method>, Stop> {
        if let Grounds::Proof(proof) = grounds {
            return Ok(Some(self.claim(conn, action, proof).await?));
        }
        let has_second_factor = enrolled.has_second_factor(policy);
        let stored = self
            .live_session(conn, action.account, action.session)
            .await?;
        let proofs = stored.proofs();
        let state = enrolled.second_factor(
            policy,
            &proofs,
            self.settings.raise_lifetime(),
            stored.latest_end,
            stored.now,
        );
        let counts = |method: &Method| method_counts(*method, action.purpose, policy, enrolled);
        let last = proofs
            .iter()
            .filter(|proof| counts(&proof.method))
            .max_by_key(|proof| proof.at);
        let by = match grounds {
            // A second factor added since then may ask for more.
            Grounds::Started(by) => by.filter(counts),
            _ => last.map(|proof| proof.method),
        };
        let basic = policy.second_factor == SecondFactor::ForAreas && state.raised_until.is_none();
        if has_second_factor && (by.is_none() || basic) {
            return Err(refused("auth.mfa_required", "session_is_basic").into());
        }
        let since = stored.now - FRESH;
        let fresh = stored.authenticated_at >= since
            && (!has_second_factor || last.is_some_and(|proof| proof.at >= since));
        if !fresh && !matches!(grounds, Grounds::Started(_)) {
            return Err(refused("auth.recent_sign_in_required", "sign_in_not_fresh").into());
        }
        Ok(by)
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
    /// meanwhile. `auth.sign_in_method.last_method`, `auth.mfa_enrolment_closed`,
    /// `auth.forbidden` for a passkey the policy does not allow, or [`FlowError::Unavailable`]. Drop `tx` on all of them.
    pub async fn add_factor_at_sign_in(
        &self,
        tx: &mut AccountTx,
        caller: &Caller,
        setup_state_id: Uuid,
        factor: NewFactor,
    ) -> Result<Uuid, FlowError> {
        let claimed = self
            .may_add_first(tx, caller, setup_state_id, factor)
            .await?;
        Ok(claimed.locked.id)
    }

    /// [`add_factor_at_sign_in`](Self::add_factor_at_sign_in), with what the challenge
    /// kept.
    pub(super) async fn may_add_first(
        &self,
        tx: &mut AccountTx,
        caller: &Caller,
        setup_state_id: Uuid,
        factor: NewFactor,
    ) -> Result<Claimed, Stop> {
        let account = self.setup_challenge(tx, caller, setup_state_id).await?;
        let owner = Owner::Browser(caller);
        let claimed = self
            .claim_challenge(tx, owner, setup_state_id, account, &[Waiting::FactorSetup])
            .await?;
        let locked = &claimed.locked;
        let (_, policy) = self.policy(tx, account).await?;
        let enrolled = Enrolled::read(tx, account).await?;
        check_allowed(&policy, factor)?;
        if enrolled.has_second_factor(&policy) {
            return Err(refused("auth.mfa_required", "second_factor_enrolled").into());
        }
        if !locked.setup_open {
            return Err(closed().into());
        }
        check_way_in(&policy, enrolled, factor)?;
        tx.adding = Some(Adding {
            caller: caller.clone(),
            account,
            security_version: locked.security_version,
            address: locked.address.clone(),
            factor,
            session: None,
        });
        Ok(claimed)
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
        tx: AccountTx,
        credential: Uuid,
    ) -> Result<FactorAdded, FlowError> {
        Ok(self.added(tx, credential).await?)
    }

    pub(super) async fn added(
        &self,
        mut tx: AccountTx,
        credential: Uuid,
    ) -> Result<FactorAdded, Stop> {
        let internal = |message: &str| Stop::from(AuthError::Internal(message.into()));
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
        .await?;
        if !stored {
            return Err(internal("the second factor to add is not stored"));
        }
        let (_, policy) = self.policy(&mut tx, account).await?;
        let counts = method == Method::Authenticator || passkey_is_second_factor(&policy);
        if counts {
            sqlx::query(
                "UPDATE auth.users SET factor_setup_until = clock_timestamp(), \
                     updated_at = clock_timestamp() \
                 WHERE id = $1 AND factor_setup_until > clock_timestamp()",
            )
            .bind(account.into_inner())
            .execute(&mut *tx)
            .await?;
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
