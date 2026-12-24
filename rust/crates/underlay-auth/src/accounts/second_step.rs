//! What waits after a correct password: a second factor, or a first one to add.
//!
//! A challenge belongs to one account, one security version, and one browser or session.
//! Setting up an authenticator in a session keeps its challenge here too. Each try
//! is counted before the code is checked. It is deleted by the transaction that it lets
//! through, so it works once.
//!
//! Passkeys and Google keep theirs here as well, but any answer uses one up: see
//! [`use_challenge`](Accounts::use_challenge).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{types::Json, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::address::{set_verified, Older};
use super::codes::{claim_locked, close_codes, CheckedCode, NewCode};
use super::google::GoogleAccount;
use super::limits::source;
use super::live::Enrolled;
use super::mailer::{AccountMessage, MessageContent};
use super::passkeys::PasskeyAsked;
use super::product::AccountProduct;
use super::proofs::{EmailedCode, PasswordSecond, SignInProofs};
use super::refusal::{limited_by, refused, with_retry, Stop};
use super::service::{refuse_status, Accounts, LockedAccount};
use super::start::NewSession;
use super::types::{
    AuthOutcome, Caller, FlowError, Method, PendingLogin, PendingSetup, Purpose, SecondFactor,
    SignIn, SignInPolicy, SignedIn,
};

const ATTEMPTS: i32 = 5;

/// What a challenge waits for. `auth.state.state_type` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Waiting {
    Authenticator,
    EmailCode,
    /// A first second factor to be added.
    FactorSetup,
    /// The first code from an authenticator being set up in a session.
    AuthenticatorSetup,
    /// An answer from a passkey: a new one, or one that signs in, confirms an action or
    /// raises a session. Each kind is its own, so none passes for another.
    PasskeyAdd,
    PasskeySignIn,
    PasskeyProof,
    PasskeyRaise,
    /// The code sent to the address an account is moving to.
    EmailChange,
    /// Someone sent to Google, to sign in or to link it in a session, or the code sent to
    /// the address Google gave. Each is its own here too.
    GoogleSignIn,
    GoogleAdd,
    GoogleConfirm,
}

impl Waiting {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Authenticator => "accounts.second_factor",
            Self::EmailCode => "accounts.second_factor_email",
            Self::FactorSetup => "accounts.factor_setup",
            Self::AuthenticatorSetup => "accounts.authenticator_setup",
            Self::PasskeyAdd => "accounts.passkey_add",
            Self::PasskeySignIn => "accounts.passkey_sign_in",
            Self::PasskeyProof => "accounts.passkey_proof",
            Self::PasskeyRaise => "accounts.passkey_raise",
            Self::EmailChange => "accounts.email_change",
            Self::GoogleSignIn => "accounts.google_sign_in",
            Self::GoogleAdd => "accounts.google_add",
            Self::GoogleConfirm => "accounts.google_confirm",
        }
    }

    fn minutes(self) -> i32 {
        match self {
            Self::Authenticator => 5,
            Self::EmailCode | Self::EmailChange => 10,
            Self::FactorSetup
            | Self::AuthenticatorSetup
            | Self::PasskeyAdd
            | Self::PasskeySignIn
            | Self::PasskeyProof
            | Self::PasskeyRaise
            | Self::GoogleSignIn
            | Self::GoogleAdd
            | Self::GoogleConfirm => 15,
        }
    }
}

const SECOND_FACTOR: &[Waiting] = &[Waiting::Authenticator, Waiting::EmailCode];

/// Who a challenge was given to. Nobody else can use it.
#[derive(Debug, Clone, Copy)]
pub(super) enum Owner<'a> {
    /// The browser that gave the password.
    Browser(&'a Caller),
    Session(Uuid),
    /// The browser that holds this cookie, and the session if it began in one.
    Cookie {
        value: &'a str,
        session: Option<Uuid>,
    },
    /// Whoever has its ID. Only for a passkey sign-in, where the signature says who it is.
    Anyone,
}

fn kinds(waiting: &[Waiting]) -> Vec<&'static str> {
    waiting.iter().map(|waiting| waiting.as_str()).collect()
}

pub(super) struct NewChallenge {
    pub id: Uuid,
    pub waiting: Waiting,
    pub kept: Kept,
    /// `None` is the usual time.
    pub expires_at: Option<DateTime<Utc>>,
}

/// What a challenge keeps in `auth.state.state`, beside its browser.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Kept {
    /// Tries counted so far.
    pub attempts: i32,
    /// The encrypted secret of the authenticator being set up.
    pub secret: Option<String>,
    /// What allowed the set-up to start, in a session.
    pub by: Option<Method>,
    /// What a passkey is being asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passkey: Option<PasskeyAsked>,
    /// The Google account that waits for an emailed code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google: Option<GoogleAccount>,
}

/// A challenge that has just been used up.
pub(super) struct Claimed {
    pub locked: LockedAccount,
    pub kept: Kept,
    pub expires_at: DateTime<Utc>,
}

/// Where an emailed code after a password leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EmailLeadsTo {
    Session,
    FactorSetup,
}

/// `auth.forbidden` if it leads nowhere.
pub(super) fn email_leads_to(
    policy: &SignInPolicy,
    enrolled: &Enrolled,
    setup_open: bool,
) -> Result<EmailLeadsTo, FlowError> {
    if enrolled.accepts_email(policy) {
        Ok(EmailLeadsTo::Session)
    } else if policy.second_factor != SecondFactor::Always || enrolled.has_second_factor(policy) {
        Err(refused("auth.forbidden", "email_not_a_second_factor"))
    } else if setup_open {
        Ok(EmailLeadsTo::FactorSetup)
    } else {
        Err(refused("auth.mfa_enrolment_closed", "setup_window_closed"))
    }
}

pub(super) fn invalid(reason: &'static str) -> FlowError {
    refused("auth.challenge_invalid", reason)
}

impl<P: AccountProduct> Accounts<P> {
    /// Finish a sign-in that [`password_sign_in`](Self::password_sign_in) left waiting.
    /// `typed` is a code from the authenticator, a recovery code, or the emailed code if
    /// one was sent for this challenge.
    ///
    /// It gives [`SignIn::Done`], or [`SignIn::NeedsFactorSetup`] for an account that
    /// must add its first second factor. An emailed code also verifies the address.
    ///
    /// # Errors
    ///
    /// `auth.2fa_invalid`, which leaves the challenge usable. `auth.challenge_invalid` if
    /// it is missing, old, used, replaced, from another browser, or the account changed
    /// since. `auth.rate_limited` after 5 tries, or the account's hourly authenticator
    /// guesses. [`FlowError::Unavailable`].
    pub async fn second_factor(
        &self,
        caller: &Caller,
        login_state_id: Uuid,
        typed: &str,
    ) -> Result<SignIn, FlowError> {
        let finished = self.finish_second_step(caller, login_state_id, typed).await;
        if let Err(error @ FlowError::Refused(_)) = &finished {
            tracing::warn!(
                request_id = %caller.request_id,
                refusal = %error,
                "the second step of a sign-in was refused"
            );
        }
        finished
    }

    async fn finish_second_step(
        &self,
        caller: &Caller,
        id: Uuid,
        typed: &str,
    ) -> Result<SignIn, FlowError> {
        let challenge = self
            .count_try(Owner::Browser(caller), id, SECOND_FACTOR, 1)
            .await?;
        if challenge.waiting == Waiting::Authenticator {
            self.count_authenticator_guess(challenge.account).await?;
            return with_retry!(self.try_authenticator(caller, id, challenge.account, typed))
                .map(SignIn::Done);
        }
        let checked = self
            .check_account_code(
                caller,
                challenge.account,
                &Purpose::Login,
                Some(&id.to_string()),
                typed,
            )
            .await?;
        let (sign_in, verified) =
            with_retry!(self.try_emailed(caller, id, challenge.account, &checked))?;
        if let Some(methods) = verified {
            self.send_behind_the_reply(AccountMessage {
                account: Some(challenge.account),
                address: checked.address,
                content: MessageContent::AddressVerified { methods },
            })?;
        }
        Ok(sign_in)
    }

    async fn try_authenticator(
        &self,
        caller: &Caller,
        id: Uuid,
        account: Uuid,
        typed: &str,
    ) -> Result<SignedIn, Stop> {
        let mut tx = self.open().await?;
        let owner = Owner::Browser(caller);
        let Claimed { locked, .. } = self
            .claim_challenge(&mut tx, owner, id, account, SECOND_FACTOR)
            .await?;
        let used = self.use_authenticator(&mut tx, account, typed).await?;
        let second = PasswordSecond::Authenticator(used.proof());
        let new = after_password(caller, &locked, second);
        let signed_in = self.start(&mut tx, new, false).await?;
        tx.commit().await?;
        self.tell_of_recovery_code(&locked, used)?;
        Ok(signed_in)
    }

    /// Also the methods to name in the message, if this verified the address.
    async fn try_emailed(
        &self,
        caller: &Caller,
        id: Uuid,
        account: Uuid,
        checked: &CheckedCode,
    ) -> Result<(SignIn, Option<Vec<Method>>), Stop> {
        let mut tx = self.open().await?;
        let owner = Owner::Browser(caller);
        let Claimed { locked, .. } = self
            .claim_challenge(&mut tx, owner, id, account, SECOND_FACTOR)
            .await?;
        claim_locked(&mut tx, &locked, checked).await?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        let enrolled = Enrolled::read(&mut tx, account).await?;
        let verified = (!locked.address_verified).then(|| enrolled.methods());
        let sign_in = match email_leads_to(&policy, &enrolled, locked.setup_open)? {
            EmailLeadsTo::Session => {
                let second = PasswordSecond::EmailCode(EmailedCode {
                    address: checked.address.clone(),
                    id: Some(checked.id),
                });
                let new = after_password(caller, &locked, second);
                SignIn::Done(self.start(&mut tx, new, true).await?)
            }
            EmailLeadsTo::FactorSetup => {
                locked.check_status().map_err(refuse_status)?;
                if !locked.address_verified {
                    set_verified(&mut tx, &locked, &policy, &enrolled, Older::Stays).await?;
                }
                let challenge = NewChallenge {
                    id: RawUuid::new_v4().into(),
                    waiting: Waiting::FactorSetup,
                    kept: Kept::default(),
                    expires_at: None,
                };
                self.insert_challenge(&mut tx, owner, locked.version(), &challenge)
                    .await?;
                SignIn::NeedsFactorSetup(PendingSetup {
                    setup_state_id: challenge.id,
                })
            }
        };
        tx.commit().await?;
        Ok((sign_in, verified))
    }

    /// Send a code by email for a sign-in that is waiting. Use the challenge it returns
    /// from then on: the first time, it replaces the one given.
    ///
    /// Called again with an emailed challenge, it sends another code. Then the challenge
    /// and its tries stay the same, the reply does not wait for the send, and a failed
    /// one is only logged.
    ///
    /// # Errors
    ///
    /// `auth.forbidden` if the policy does not accept email here.
    /// `auth.mfa_enrolment_closed` if the set-up window has closed since.
    /// `auth.challenge_invalid` and `auth.rate_limited` as for
    /// [`second_factor`](Self::second_factor), and for too many sends.
    /// [`FlowError::NotSent`]: the person starts again with their password.
    /// [`FlowError::Unavailable`].
    pub async fn second_factor_by_email(
        &self,
        caller: &Caller,
        login_state_id: Uuid,
    ) -> Result<PendingLogin, FlowError> {
        let challenge = self
            .count_try(Owner::Browser(caller), login_state_id, SECOND_FACTOR, 0)
            .await?;
        self.count_account_send(challenge.account, &Purpose::Login)
            .await?;
        let (code, hash) = self
            .parts()?
            .new_code()
            .await
            .map_err(FlowError::Unavailable)?;
        let again = challenge.waiting == Waiting::EmailCode;
        let next = if again {
            login_state_id
        } else {
            RawUuid::new_v4().into()
        };
        let (address, expires_at) =
            with_retry!(self.try_by_email(caller, login_state_id, challenge.account, next, &hash))?;
        let message = AccountMessage {
            account: Some(challenge.account),
            address,
            content: MessageContent::Code {
                purpose: Purpose::Login,
                code,
                expires_at,
                attempt_id: None,
            },
        };
        if again {
            self.send_behind_the_reply(message)?;
        } else {
            self.send_now(message, expires_at).await?;
        }
        Ok(PendingLogin {
            login_state_id: next,
            choices: vec![Method::EmailCode],
        })
    }

    async fn try_by_email(
        &self,
        caller: &Caller,
        id: Uuid,
        account: Uuid,
        next: Uuid,
        hash: &str,
    ) -> Result<(String, DateTime<Utc>), Stop> {
        let mut tx = self.open().await?;
        let owner = Owner::Browser(caller);
        let Claimed { locked, kept, .. } = self
            .claim_challenge(&mut tx, owner, id, account, SECOND_FACTOR)
            .await?;
        locked.check_status().map_err(refuse_status)?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        let enrolled = Enrolled::read(&mut tx, account).await?;
        email_leads_to(&policy, &enrolled, locked.setup_open)?;
        let challenge = NewChallenge {
            id: next,
            waiting: Waiting::EmailCode,
            kept: if next == id { kept } else { Kept::default() },
            expires_at: None,
        };
        self.insert_challenge(&mut tx, owner, locked.version(), &challenge)
            .await?;
        close_codes(&mut tx, account, &Purpose::Login).await?;
        let expires_at = self
            .insert_code(
                &mut tx,
                &NewCode {
                    id: RawUuid::new_v4().into(),
                    account: Some((account, locked.security_version)),
                    address: &locked.address,
                    purpose: &Purpose::Login,
                    // So a code sent for another sign-in does not pass for this one.
                    target: Some(&next.to_string()),
                    hash,
                },
            )
            .await?;
        tx.commit().await?;
        Ok((locked.address, expires_at))
    }

    /// The browser and the session a challenge belongs to. One that is null has to be null
    /// in its row too.
    pub(super) fn owner(
        &self,
        owner: Owner<'_>,
    ) -> Result<(Option<String>, Option<RawUuid>), FlowError> {
        match owner {
            Owner::Browser(caller) => {
                let agent = caller.user_agent.as_deref().unwrap_or_default();
                let limits = &self.parts()?.limits;
                let browser = limits.hash("sign_in_browser", &[&source(caller), agent]);
                Ok((Some(browser), None))
            }
            Owner::Session(session) => Ok((None, Some(session.into_inner()))),
            Owner::Cookie { value, session } => {
                let browser = self.parts()?.limits.hash("google_browser", &[value]);
                Ok((Some(browser), session.map(Uuid::into_inner)))
            }
            Owner::Anyone => Ok((None, None)),
        }
    }

    pub(super) async fn insert_challenge(
        &self,
        conn: &mut PgConnection,
        owner: Owner<'_>,
        account: Option<(Uuid, i32)>,
        new: &NewChallenge,
    ) -> Result<DateTime<Utc>, Stop> {
        let (browser, session) = self.owner(owner)?;
        let expires_at = sqlx::query_scalar(
            r#"
            INSERT INTO auth.state (
                id, user_id, security_version, state_type, state, session_id,
                created_at, expires_at
            )
            VALUES ($1, $2, $3, $4, $5 || jsonb_build_object('browser', $7::text), $8,
                    clock_timestamp(),
                    COALESCE($9, clock_timestamp() + make_interval(mins => $6)))
            RETURNING expires_at
            "#,
        )
        .bind(new.id.into_inner())
        .bind(account.map(|(id, _)| id.into_inner()))
        .bind(account.map(|(_, version)| version))
        .bind(new.waiting.as_str())
        .bind(Json(&new.kept))
        .bind(new.waiting.minutes())
        .bind(browser)
        .bind(session)
        .bind(new.expires_at)
        .fetch_one(conn)
        .await?;
        Ok(expires_at)
    }

    /// Forget what this browser or session started before and did not finish.
    pub(super) async fn forget_challenges(
        &self,
        conn: &mut PgConnection,
        owner: Owner<'_>,
        account: Uuid,
        waiting: Waiting,
    ) -> Result<(), Stop> {
        let (browser, session) = self.owner(owner)?;
        sqlx::query(
            "DELETE FROM auth.state WHERE user_id = $1 AND state_type = $2 \
               AND state ->> 'browser' IS NOT DISTINCT FROM $3 \
               AND session_id IS NOT DISTINCT FROM $4",
        )
        .bind(account.into_inner())
        .bind(waiting.as_str())
        .bind(browser)
        .bind(session)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// [`use_challenge`](Self::use_challenge), for one that asks a passkey.
    pub(super) async fn take_challenge(
        &self,
        owner: Owner<'_>,
        id: Uuid,
        account: Option<Uuid>,
        waiting: Waiting,
    ) -> Result<Taken, FlowError> {
        let (account, kept) = self.use_challenge(owner, id, account, waiting).await?;
        Ok(Taken {
            account,
            by: kept.by,
            asked: kept
                .passkey
                .ok_or_else(|| invalid("challenge_asks_no_passkey"))?,
        })
    }

    /// Use a challenge up before its answer is looked at. This commits by itself, so an
    /// answer that fails cannot be tried again, and nothing is locked while a signature is
    /// checked or Google is asked. Returns whose it was, with their version then, and what
    /// it kept.
    pub(super) async fn use_challenge(
        &self,
        owner: Owner<'_>,
        id: Uuid,
        account: Option<Uuid>,
        waiting: Waiting,
    ) -> Result<(Option<(Uuid, i32)>, Kept), FlowError> {
        let (browser, session) = self.owner(owner)?;
        let taken: Option<(Option<RawUuid>, Option<i32>, Json<Kept>)> = sqlx::query_as(
            "DELETE FROM auth.state \
             WHERE id = $1 AND state_type = $2 \
               AND state ->> 'browser' IS NOT DISTINCT FROM $3 \
               AND session_id IS NOT DISTINCT FROM $4 \
               AND ($5::uuid IS NULL OR user_id = $5) AND expires_at > clock_timestamp() \
             RETURNING user_id, security_version, state",
        )
        .bind(id.into_inner())
        .bind(waiting.as_str())
        .bind(browser)
        .bind(session)
        .bind(account.map(Uuid::into_inner))
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        let (account, version, Json(kept)) = taken.ok_or_else(|| invalid("challenge_missing"))?;
        Ok((account.map(Uuid::from).zip(version), kept))
    }

    /// Read a challenge, and count `tries` at it in the same statement, which commits by
    /// itself.
    pub(super) async fn count_try(
        &self,
        owner: Owner<'_>,
        id: Uuid,
        waiting: &[Waiting],
        tries: i32,
    ) -> Result<Challenge, FlowError> {
        let (browser, session) = self.owner(owner)?;
        let open: Option<(RawUuid, String)> = sqlx::query_as(
            r#"
            UPDATE auth.state SET state = jsonb_set(
                state, '{attempts}', to_jsonb((state ->> 'attempts')::int + $4)
            )
            WHERE id = $1 AND state_type = ANY ($2)
              AND state ->> 'browser' IS NOT DISTINCT FROM $3
              AND session_id IS NOT DISTINCT FROM $6
              AND expires_at > clock_timestamp() AND (state ->> 'attempts')::int < $5
            RETURNING user_id, state_type
            "#,
        )
        .bind(id.into_inner())
        .bind(kinds(waiting))
        .bind(&browser)
        .bind(tries)
        .bind(ATTEMPTS)
        .bind(session)
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        if let Some((account, kind)) = open {
            return Ok(Challenge {
                account: account.into(),
                waiting: *waiting
                    .iter()
                    .find(|waiting| waiting.as_str() == kind)
                    .ok_or_else(|| invalid("challenge_missing"))?,
            });
        }
        let used_up: Option<f64> = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM expires_at - clock_timestamp())::float8 FROM auth.state \
             WHERE id = $1 AND state_type = ANY ($2) \
               AND state ->> 'browser' IS NOT DISTINCT FROM $3 \
               AND session_id IS NOT DISTINCT FROM $4 AND expires_at > clock_timestamp()",
        )
        .bind(id.into_inner())
        .bind(kinds(waiting))
        .bind(&browser)
        .bind(session)
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        Err(match used_up {
            Some(left) => limited_by(
                "challenge_used_up",
                std::time::Duration::from_secs_f64(left.max(1.0).ceil()),
            ),
            None => invalid("challenge_missing"),
        })
    }

    /// Whose set-up challenge this is.
    pub(super) async fn setup_challenge(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        id: Uuid,
    ) -> Result<Uuid, Stop> {
        let account: Option<RawUuid> = sqlx::query_scalar(
            "SELECT user_id FROM auth.state \
             WHERE id = $1 AND state_type = $2 AND state ->> 'browser' = $3 \
               AND expires_at > clock_timestamp()",
        )
        .bind(id.into_inner())
        .bind(Waiting::FactorSetup.as_str())
        .bind(self.owner(Owner::Browser(caller))?.0)
        .fetch_optional(conn)
        .await?;
        Ok(account.ok_or_else(|| invalid("challenge_missing"))?.into())
    }

    /// Lock the account and use the challenge up, if it is still good for both.
    pub(super) async fn claim_challenge(
        &self,
        conn: &mut PgConnection,
        owner: Owner<'_>,
        id: Uuid,
        account: Uuid,
        waiting: &[Waiting],
    ) -> Result<Claimed, Stop> {
        let locked = LockedAccount::lock(conn, account)
            .await?
            .ok_or_else(|| invalid("account_missing"))?;
        let (browser, session) = self.owner(owner)?;
        let used: Option<(Json<Kept>, DateTime<Utc>)> = sqlx::query_as(
            "DELETE FROM auth.state \
             WHERE id = $1 AND state_type = ANY ($2) \
               AND state ->> 'browser' IS NOT DISTINCT FROM $3 \
               AND session_id IS NOT DISTINCT FROM $6 \
               AND user_id = $4 AND security_version = $5 AND expires_at > clock_timestamp() \
             RETURNING state, expires_at",
        )
        .bind(id.into_inner())
        .bind(kinds(waiting))
        .bind(browser)
        .bind(account.into_inner())
        .bind(locked.security_version)
        .bind(session)
        .fetch_optional(conn)
        .await?;
        let (Json(kept), expires_at) = used.ok_or_else(|| invalid("challenge_no_longer_open"))?;
        Ok(Claimed {
            locked,
            kept,
            expires_at,
        })
    }
}

/// A passkey challenge that has just been used up.
pub(super) struct Taken {
    /// Whose it was, and their security version then.
    pub account: Option<(Uuid, i32)>,
    pub by: Option<Method>,
    pub asked: PasskeyAsked,
}

pub(super) struct Challenge {
    account: Uuid,
    waiting: Waiting,
}

fn after_password(caller: &Caller, locked: &LockedAccount, second: PasswordSecond) -> NewSession {
    NewSession {
        caller: caller.clone(),
        account: locked.id,
        // The claim checked that the challenge has this version.
        security_version: Some(locked.security_version),
        proofs: SignInProofs::Password {
            second: Some(second),
        },
        second_factor_requested: true,
        auth_outcome: AuthOutcome::Signin,
    }
}
