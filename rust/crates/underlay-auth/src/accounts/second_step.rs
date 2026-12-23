//! What waits after a correct password: a second factor, or a first one to add.
//!
//! A challenge belongs to one account, one browser and one security version. Each try
//! is counted before the code is checked. It is deleted by the transaction that it lets
//! through, so it works once.

use sqlx::{types::Json, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::address::{set_verified, Older};
use super::codes::{claim_locked, close_codes, CheckedCode, NewCode};
use super::limits::source;
use super::live::Enrolled;
use super::mailer::{AccountMessage, MessageContent};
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
}

impl Waiting {
    fn as_str(self) -> &'static str {
        match self {
            Self::Authenticator => "accounts.second_factor",
            Self::EmailCode => "accounts.second_factor_email",
            Self::FactorSetup => "accounts.factor_setup",
        }
    }

    fn minutes(self) -> i32 {
        match self {
            Self::Authenticator => 5,
            Self::EmailCode => 10,
            Self::FactorSetup => 15,
        }
    }
}

const SECOND_FACTOR: &[Waiting] = &[Waiting::Authenticator, Waiting::EmailCode];

fn kinds(waiting: &[Waiting]) -> Vec<&'static str> {
    waiting.iter().map(|waiting| waiting.as_str()).collect()
}

pub(super) struct NewChallenge {
    pub id: Uuid,
    pub waiting: Waiting,
    pub attempts: i32,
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

fn invalid(reason: &'static str) -> FlowError {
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
        let challenge = self.count_try(caller, id, 1).await?;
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
        let (locked, _) = self
            .claim_challenge(&mut tx, caller, id, account, SECOND_FACTOR)
            .await?;
        let proof = self.use_authenticator(&mut tx, account, typed).await?;
        let second = PasswordSecond::Authenticator(proof);
        let new = after_password(caller, &locked, second);
        let signed_in = self.start(&mut tx, new, false).await?;
        tx.commit().await?;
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
        let (locked, _) = self
            .claim_challenge(&mut tx, caller, id, account, SECOND_FACTOR)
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
                    attempts: 0,
                };
                self.insert_challenge(&mut tx, caller, &locked, &challenge)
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
        let challenge = self.count_try(caller, login_state_id, 0).await?;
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
    ) -> Result<(String, chrono::DateTime<chrono::Utc>), Stop> {
        let mut tx = self.open().await?;
        let (locked, attempts) = self
            .claim_challenge(&mut tx, caller, id, account, SECOND_FACTOR)
            .await?;
        locked.check_status().map_err(refuse_status)?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        let enrolled = Enrolled::read(&mut tx, account).await?;
        email_leads_to(&policy, &enrolled, locked.setup_open)?;
        let challenge = NewChallenge {
            id: next,
            waiting: Waiting::EmailCode,
            attempts: if next == id { attempts } else { 0 },
        };
        self.insert_challenge(&mut tx, caller, &locked, &challenge)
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

    /// Whose challenge it is, from the browser it was given to.
    fn browser(&self, caller: &Caller) -> Result<String, FlowError> {
        let agent = caller.user_agent.as_deref().unwrap_or_default();
        let limits = &self.parts()?.limits;
        Ok(limits.hash("sign_in_browser", &[&source(caller), agent]))
    }

    pub(super) async fn insert_challenge(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        locked: &LockedAccount,
        new: &NewChallenge,
    ) -> Result<(), Stop> {
        let state = serde_json::json!({
            "browser": self.browser(caller)?,
            "attempts": new.attempts,
        });
        sqlx::query(
            r#"
            INSERT INTO auth.state (
                id, user_id, security_version, state_type, state, created_at, expires_at
            )
            VALUES ($1, $2, $3, $4, $5, clock_timestamp(),
                    clock_timestamp() + make_interval(mins => $6))
            "#,
        )
        .bind(new.id.into_inner())
        .bind(locked.id.into_inner())
        .bind(locked.security_version)
        .bind(new.waiting.as_str())
        .bind(Json(state))
        .bind(new.waiting.minutes())
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Read a second-factor challenge, and count `tries` at it in the same statement.
    async fn count_try(
        &self,
        caller: &Caller,
        id: Uuid,
        tries: i32,
    ) -> Result<Challenge, FlowError> {
        let browser = self.browser(caller)?;
        let open: Option<(RawUuid, String)> = sqlx::query_as(
            r#"
            UPDATE auth.state SET state = jsonb_set(
                state, '{attempts}', to_jsonb((state ->> 'attempts')::int + $4)
            )
            WHERE id = $1 AND state_type = ANY ($2) AND state ->> 'browser' = $3
              AND expires_at > clock_timestamp() AND (state ->> 'attempts')::int < $5
            RETURNING user_id, state_type
            "#,
        )
        .bind(id.into_inner())
        .bind(kinds(SECOND_FACTOR))
        .bind(&browser)
        .bind(tries)
        .bind(ATTEMPTS)
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        if let Some((account, kind)) = open {
            return Ok(Challenge {
                account: account.into(),
                waiting: if kind == Waiting::EmailCode.as_str() {
                    Waiting::EmailCode
                } else {
                    Waiting::Authenticator
                },
            });
        }
        let used_up: Option<f64> = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM expires_at - clock_timestamp())::float8 FROM auth.state \
             WHERE id = $1 AND state_type = ANY ($2) AND state ->> 'browser' = $3 \
               AND expires_at > clock_timestamp()",
        )
        .bind(id.into_inner())
        .bind(kinds(SECOND_FACTOR))
        .bind(&browser)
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
        .bind(self.browser(caller)?)
        .fetch_optional(conn)
        .await?;
        Ok(account.ok_or_else(|| invalid("challenge_missing"))?.into())
    }

    /// Lock the account and use the challenge up, if it is still good for both. Also
    /// returns the tries counted at it.
    pub(super) async fn claim_challenge(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        id: Uuid,
        account: Uuid,
        waiting: &[Waiting],
    ) -> Result<(LockedAccount, i32), Stop> {
        let locked = LockedAccount::lock(conn, account)
            .await?
            .ok_or_else(|| invalid("account_missing"))?;
        let attempts: Option<i32> = sqlx::query_scalar(
            "DELETE FROM auth.state \
             WHERE id = $1 AND state_type = ANY ($2) AND state ->> 'browser' = $3 \
               AND user_id = $4 AND security_version = $5 AND expires_at > clock_timestamp() \
             RETURNING (state ->> 'attempts')::int",
        )
        .bind(id.into_inner())
        .bind(kinds(waiting))
        .bind(self.browser(caller)?)
        .bind(account.into_inner())
        .bind(locked.security_version)
        .fetch_optional(conn)
        .await?;
        let attempts = attempts.ok_or_else(|| invalid("challenge_no_longer_open"))?;
        Ok((locked, attempts))
    }
}

struct Challenge {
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
