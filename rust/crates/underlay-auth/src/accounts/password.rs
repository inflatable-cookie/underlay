//! Password sign-in and its lockout.
//!
//! Until the password is right, every address does the same work and gets the same
//! reply. What the account is like shows only afterwards.

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::codes::CodeParts;
use super::limits::{source, Count};
use super::live::Enrolled;
use super::product::AccountProduct;
use super::proofs::{fold_address, SignInProofs};
use super::refusal::{limited_by, refused, with_retry, Stop};
use super::second_step::{email_leads_to, Kept, NewChallenge, Owner, Waiting};
use super::service::{refuse_status, Accounts, LockedAccount};
use super::start::NewSession;
use super::types::{
    AuthOutcome, Caller, FlowError, Method, PendingLogin, Purpose, SignIn, SignInPolicy, SignedIn,
};
use crate::hashing::{PasswordVerifierExt, Work};
use crate::AuthError;

/// An account's password, read in one query with the version it belongs to.
struct StoredPassword {
    account: RawUuid,
    security_version: i32,
    credential: Option<RawUuid>,
    hash: Option<String>,
}

/// What [`PASSWORD_SQL`] gives: always one row, whether or not there is an account.
#[derive(sqlx::FromRow)]
struct Read {
    account: Option<RawUuid>,
    security_version: Option<i32>,
    credential: Option<RawUuid>,
    hash: Option<String>,
    memory: Option<i64>,
    passes: Option<i64>,
}

pub(super) const PASSWORD_SQL: &str = r#"
    SELECT u.id AS account, u.security_version, c.id AS credential,
           c.secret_encrypted AS hash, strongest.memory, strongest.passes
    FROM (VALUES (1)) AS always (one)
    LEFT JOIN auth.users AS u ON lower(u.email COLLATE "C") = $1
    LEFT JOIN auth.credential AS c
        ON c.user_id = u.id AND c.type = 'password' AND c.verified
    LEFT JOIN (
        SELECT substring(secret_encrypted FROM '[$,]m=([0-9]{1,9})[$,]')::bigint AS memory,
               substring(secret_encrypted FROM '[$,]t=([0-9]{1,9})[$,]')::bigint AS passes
        FROM auth.credential
        WHERE type = 'password' AND verified
        ORDER BY substring(secret_encrypted FROM '[$,]m=([0-9]{1,9})[$,]')::bigint
            * substring(secret_encrypted FROM '[$,]t=([0-9]{1,9})[$,]')::bigint DESC NULLS LAST
        LIMIT 1
    ) AS strongest ON true
"#;

/// What a correct password leads to.
enum Accepted {
    Done(Box<SignedIn>),
    Waiting(PendingLogin),
    /// The code for this challenge still has to be sent.
    ByEmail(Uuid),
    Refused {
        refusal: FlowError,
        suspended: bool,
    },
}

/// What the policy asks for after a correct password.
enum Next {
    Nothing,
    Authenticator { or_email: bool },
    EmailCode,
}

fn wrong(reason: &'static str) -> FlowError {
    refused("auth.wrong_credentials", reason)
}

fn what_next(
    policy: &SignInPolicy,
    enrolled: &Enrolled,
    requested: bool,
    setup_open: bool,
) -> Result<Next, FlowError> {
    let alone = SignInProofs::Password { second: None };
    let missing = match alone.check_policy(policy, enrolled, requested) {
        Ok(()) => return Ok(Next::Nothing),
        Err(refusal) => refusal,
    };
    if enrolled.authenticator {
        let or_email = enrolled.accepts_email(policy);
        return Ok(Next::Authenticator { or_email });
    }
    match email_leads_to(policy, enrolled, setup_open) {
        Ok(_) => Ok(Next::EmailCode),
        Err(FlowError::Refused(refusal)) if refusal.code == "auth.forbidden" => Err(missing),
        Err(refusal) => Err(refusal),
    }
}

impl<P: AccountProduct> Accounts<P> {
    /// Sign in with a password. It needs [`with_mailer`](Self::with_mailer), and
    /// [`with_authenticator`](Self::with_authenticator) if anyone has one on.
    ///
    /// [`SignIn::NeedsSecondFactor`] gives a challenge for
    /// [`second_factor`](Self::second_factor). If an emailed code is the only choice, it
    /// has been sent. `second_factor_requested` only ever asks for more than the policy.
    ///
    /// # Errors
    ///
    /// `auth.wrong_credentials` for an unknown address, an account with no password or
    /// one that may not use it, and a wrong password, locked out or not.
    /// `auth.rate_limited` for too many tries, which says nothing about the address.
    ///
    /// Only after the right password: `auth.rate_limited` during lockout,
    /// `auth.account_suspended`, `auth.account_deleted`, `auth.mfa_enrolment_closed` if
    /// the account must have a second factor, has none and may not add one now, and
    /// `auth.2fa_required` if this way in cannot carry the one it has.
    /// [`FlowError::NotSent`] if the code could not be sent. [`FlowError::Unavailable`].
    pub async fn password_sign_in(
        &self,
        caller: &Caller,
        address: &str,
        password: &str,
        second_factor_requested: bool,
    ) -> Result<SignIn, FlowError> {
        let address = fold_address(address);
        self.take_public(caller, &self.password_tries(caller, &address)?)
            .await?;
        let (stored, all) = self.stored_password(&address).await?;
        let hash = stored.as_ref().and_then(|stored| stored.hash.clone());
        let has_password = hash.is_some();
        let matched = self.parts()?.right_password(password, hash, all).await;
        let (stored, typed) = match (stored, matched.map_err(FlowError::Unavailable)?) {
            (Some(stored), Some(typed)) => (stored, typed),
            (stored, _) => {
                let reason = match &stored {
                    None => "unknown_address",
                    Some(_) if !has_password => "no_password",
                    Some(_) => "wrong_password",
                };
                // Counted by itself, so a failure in what follows does not undo it.
                with_retry!(self.try_count_wrong(stored.as_ref()))?;
                let account = stored.as_ref().map(|stored| stored.account);
                with_retry!(self.try_record_wrong(caller, account, reason))?;
                self.watch_failures(caller)?;
                tracing::warn!(
                    request_id = %caller.request_id,
                    reason,
                    "a password sign-in was refused"
                );
                return Err(wrong(reason));
            }
        };

        let accepted: Result<Accepted, FlowError> =
            with_retry!(self.try_accept(caller, &stored, second_factor_requested));
        let signed_in = match accepted? {
            Accepted::Refused { refusal, suspended } => {
                tracing::warn!(
                    request_id = %caller.request_id,
                    refusal = %refusal,
                    "a correct password was refused"
                );
                if suspended {
                    self.password_of_suspended(caller, stored.account.into())?;
                }
                self.watch_failures(caller)?;
                return Err(refusal);
            }
            Accepted::Done(signed_in) => SignIn::Done(*signed_in),
            Accepted::Waiting(pending) => SignIn::NeedsSecondFactor(pending),
            Accepted::ByEmail(challenge) => {
                SignIn::NeedsSecondFactor(self.second_factor_by_email(caller, challenge).await?)
            }
        };
        self.strengthen(stored, typed)?;
        Ok(signed_in)
    }

    /// Tries at a password, widest first.
    fn password_tries(&self, caller: &Caller, address: &str) -> Result<[Count; 3], FlowError> {
        let limits = &self.parts()?.limits;
        let settings = self.settings.passwords();
        Ok([
            self.ip_guess(caller, &Purpose::Login)?,
            limits.count(
                "ip_address_password",
                &[&source(caller), address],
                settings.tries_per_ip_and_address,
            ),
            limits.count("address_password", &[address], settings.tries_per_address),
        ])
    }

    /// The address's password, if it has one, and the most work that any stored password
    /// needs, or a new one. Every wrong password takes that much, so the time says nothing
    /// about whose hash it was, or if there was one.
    ///
    /// One statement reads both, so the hash is never stronger than what was read with it,
    /// whoever stores one meanwhile. Migration `0005` has an index on this expression.
    async fn stored_password(
        &self,
        address: &str,
    ) -> Result<(Option<StoredPassword>, Work), FlowError> {
        let read: Read = sqlx::query_as(PASSWORD_SQL)
            // Postgres cannot take this character, so no account has it.
            .bind((!address.contains('\0')).then_some(address))
            .fetch_one(&self.pool)
            .await
            .map_err(Stop::from)?;
        let new = self.parts()?.hasher.work();
        let all = match (read.memory, read.passes) {
            (Some(memory), Some(passes)) => Work::new(memory, passes).max(new),
            _ => new,
        };
        let stored = match (read.account, read.security_version) {
            (Some(account), Some(security_version)) => Some(StoredPassword {
                account,
                security_version,
                credential: read.credential,
                hash: read.hash,
            }),
            _ => None,
        };
        Ok((stored, all))
    }

    /// Count a wrong password towards lockout. An address with no account runs the same
    /// statement.
    async fn try_count_wrong(&self, stored: Option<&StoredPassword>) -> Result<(), Stop> {
        let settings = self.settings.passwords();
        // The count stays when the wait ends, so the next wrong one locks again. An old
        // version means the password checked is no longer theirs.
        sqlx::query(
            r#"
            UPDATE auth.users SET
                failed_login_count = failed_login_count + 1,
                lockout_until = CASE WHEN failed_login_count + 1 >= $3
                    THEN clock_timestamp() + make_interval(secs => $4) END
            WHERE id = $1 AND security_version = $2
              AND (lockout_until IS NULL OR lockout_until <= clock_timestamp())
            "#,
        )
        .bind(stored.map(|stored| stored.account))
        .bind(stored.map(|stored| stored.security_version))
        .bind(i32::try_from(settings.wrong_before_lockout).unwrap_or(i32::MAX))
        .bind(settings.lockout.as_secs_f64())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn try_record_wrong(
        &self,
        caller: &Caller,
        account: Option<RawUuid>,
        reason: &'static str,
    ) -> Result<(), Stop> {
        let mut conn = self.pool.acquire().await?;
        record(&mut conn, caller, account, Some(reason)).await?;
        Ok(())
    }

    /// Everything after a correct password, with the account locked.
    async fn try_accept(
        &self,
        caller: &Caller,
        stored: &StoredPassword,
        requested: bool,
    ) -> Result<Accepted, Stop> {
        let account = Uuid::from(stored.account);
        let mut tx = self.open().await?;
        let locked = LockedAccount::lock(&mut tx, account)
            .await?
            .filter(|locked| locked.security_version == stored.security_version)
            .ok_or_else(|| wrong("proof_out_of_date"))?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        let enrolled = Enrolled::read(&mut tx, account).await?;

        let status = locked.check_status();
        let may_go_on = if !policy.password {
            Err(wrong("method_not_allowed"))
        } else if let Err(status) = status {
            Err(refuse_status(status))
        } else if let Some(left) = locked.locked_out {
            let left = Duration::from_secs_f64(left.max(1.0).ceil());
            Err(limited_by("locked_out", left))
        } else {
            sqlx::query(
                "UPDATE auth.users SET failed_login_count = 0, lockout_until = NULL \
                 WHERE id = $1 AND (failed_login_count <> 0 OR lockout_until IS NOT NULL)",
            )
            .bind(stored.account)
            .execute(&mut *tx)
            .await?;
            what_next(&policy, &enrolled, requested, locked.setup_open)
        };
        let next = match may_go_on {
            Ok(next) => next,
            Err(refusal) => {
                let reason = match &refusal {
                    FlowError::Refused(refusal) => refusal.reason,
                    _ => "refused",
                };
                record(&mut tx, caller, Some(stored.account), Some(reason)).await?;
                tx.commit().await?;
                return Ok(Accepted::Refused {
                    refusal,
                    suspended: reason == "account_suspended",
                });
            }
        };
        record(&mut tx, caller, Some(stored.account), None).await?;
        sqlx::query("UPDATE auth.credential SET last_used_at = now() WHERE id = $1")
            .bind(stored.credential)
            .execute(&mut *tx)
            .await?;

        let accepted = match next {
            Next::Nothing => {
                let new = NewSession {
                    caller: caller.clone(),
                    account,
                    security_version: Some(stored.security_version),
                    proofs: SignInProofs::Password { second: None },
                    second_factor_requested: requested,
                    auth_outcome: AuthOutcome::Signin,
                };
                Accepted::Done(Box::new(self.start(&mut tx, new, false).await?))
            }
            Next::Authenticator { .. } | Next::EmailCode => {
                let id = Uuid::from(RawUuid::new_v4());
                let challenge = NewChallenge {
                    id,
                    waiting: Waiting::Authenticator,
                    kept: Kept::default(),
                    expires_at: None,
                };
                self.insert_challenge(
                    &mut tx,
                    Owner::Browser(caller),
                    locked.version(),
                    &challenge,
                )
                .await?;
                match next {
                    Next::Authenticator { or_email } => Accepted::Waiting(PendingLogin {
                        login_state_id: id,
                        choices: std::iter::once(Method::Authenticator)
                            .chain(or_email.then_some(Method::EmailCode))
                            .collect(),
                    }),
                    _ => Accepted::ByEmail(id),
                }
            }
        };
        tx.commit().await?;
        Ok(accepted)
    }

    /// Hash a password again if its hash is weaker than new ones are. It happens behind
    /// the reply, and only if the hash is still the one that was checked.
    fn strengthen(&self, stored: StoredPassword, typed: String) -> Result<(), FlowError> {
        let parts = Arc::clone(self.parts()?);
        let (Some(credential), Some(old)) = (stored.credential, stored.hash) else {
            return Ok(());
        };
        if !parts.hasher.is_weaker(&old) {
            return Ok(());
        }
        let held = parts.in_hand.hold();
        let pool = self.pool.clone();
        tokio::spawn(async move {
            let _held = held;
            let stronger = match parts.hash(typed).await {
                Ok(stronger) => stronger,
                Err(error) => return tracing::error!(%error, "a password was not hashed again"),
            };
            let updated = sqlx::query(
                "UPDATE auth.credential SET secret_encrypted = $3 \
                 WHERE id = $1 AND secret_encrypted = $2",
            )
            .bind(credential)
            .bind(old)
            .bind(stronger)
            .execute(&pool)
            .await;
            if let Err(error) = updated {
                tracing::error!(%error, "a stronger password hash was not stored");
            }
        });
        Ok(())
    }
}

impl CodeParts {
    /// The text that matched, or `None`. Spaces around a password are ignored, but one
    /// stored with them still works.
    ///
    /// Unless it matches, it does `all` the work, whatever the hash and with none.
    pub(super) async fn right_password(
        &self,
        typed: &str,
        hash: Option<String>,
        all: Work,
    ) -> Result<Option<String>, AuthError> {
        let trimmed = typed.trim();
        for text in [Some(typed), (trimmed != typed).then_some(trimmed)]
            .into_iter()
            .flatten()
        {
            let bytes = text.as_bytes().to_vec();
            let hash = hash.clone();
            let same = self
                .hashing(move |hasher| {
                    let compared = hash.map(|hash| {
                        let done = Work::of(&hash).map_or(0, Work::total);
                        (hasher.verify_password(&bytes, &hash), done)
                    });
                    let done = match compared {
                        Some((Ok(true), _)) => return Ok(true),
                        Some((Ok(false), done)) => done,
                        Some((Err(_), _)) => {
                            tracing::error!("a stored password hash could not be read");
                            0
                        }
                        None => 0,
                    };
                    all.finish(&bytes, done)?;
                    Ok(false)
                })
                .await?;
            if same {
                return Ok(Some(text.to_string()));
            }
        }
        Ok(None)
    }
}

/// Every try is recorded. `failure` is `None` for a password that was accepted.
async fn record(
    conn: &mut PgConnection,
    caller: &Caller,
    account: Option<RawUuid>,
    failure: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO auth.login_attempt \
             (user_id, ip_address, attempted_at, success, failure_reason) \
         VALUES ($1, $2::inet, clock_timestamp(), $3, $4)",
    )
    .bind(account)
    .bind(caller.ip.map(|ip| ip.to_canonical().to_string()))
    .bind(failure.is_none())
    .bind(failure)
    .execute(conn)
    .await?;
    Ok(())
}
