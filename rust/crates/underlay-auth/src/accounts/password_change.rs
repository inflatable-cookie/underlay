//! Setting, changing and resetting a password.
//!
//! What allows it is checked first, in a transaction that is dropped, so nobody is told
//! about a password, or has one hashed, without that. Then the new password is checked and
//! hashed with nothing locked, and one transaction checks everything again and stores it.

use std::fmt;
#[cfg(feature = "password-hibp")]
use std::sync::Arc;

use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::action_proofs::{check_action, invalid, Action, ActionProof};
use super::address::Older;
use super::factor_setup::Grounds;
use super::live::Enrolled;
use super::mailer::{AccountMessage, MessageContent};
use super::product::AccountProduct;
use super::refusal::{refused, with_retry, Stop};
use super::removed::{move_locked, RemovedBecause};
use super::security::{change_security, SessionEffect};
use super::service::{Accounts, LockedAccount};
#[cfg(feature = "password-hibp")]
use super::settings::SettingsError;
use super::types::{AccountChange, Caller, FirstProof, FlowError, Method, Purpose, SignInPolicy};
#[cfg(feature = "password-hibp")]
use crate::password::{hibp_k_anonymity_check_with_client, HttpHibpRangeClient};
use crate::password::{PasswordStrengthAnalyzer, MAX_PASSWORD_BYTES};
use crate::AuthError;

const CHANGED: &str = "password_changed";
const RESET: &str = "password_reset";

/// What lets someone change their password.
#[derive(Clone, Copy)]
pub enum ChangeWith<'a> {
    /// The password they have, as typed.
    CurrentPassword(&'a str),
    /// An action proof for `password_change`.
    Proof(Uuid),
}

impl fmt::Debug for ChangeWith<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CurrentPassword(_) => "CurrentPassword([REDACTED])",
            Self::Proof(_) => "Proof",
        })
    }
}

/// What a reset did. It gives no session: the person signs in next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordReset {
    pub account: Uuid,
    /// Set if this was the first proof of the address. Say in the reply what it lists.
    pub first_proof: Option<FirstProof>,
}

/// An account's password as it was read, with the version it belongs to.
struct Current {
    security_version: i32,
    hash: String,
}

fn not_allowed() -> Stop {
    refused("auth.forbidden", "method_not_allowed").into()
}

impl<P: AccountProduct> Accounts<P> {
    /// Refuse new passwords that are in the Have I Been Pwned list. It is sent the first
    /// five characters of the password's SHA-1, and nothing else.
    ///
    /// If it cannot be asked, a new password is [`FlowError::Unavailable`].
    ///
    /// # Errors
    ///
    /// [`SettingsError`] if the address is not a plain `https` one, such as
    /// `https://api.pwnedpasswords.com`.
    #[cfg(feature = "password-hibp")]
    pub fn with_breached_passwords(
        mut self,
        api_base_url: &str,
        user_agent: &str,
    ) -> Result<Self, SettingsError> {
        let client = HttpHibpRangeClient::new(api_base_url, user_agent)
            .map_err(|error| SettingsError(error.to_string()))?;
        self.breached = Some(Arc::new(client));
        Ok(self)
    }

    /// Give an account its first password. The other sessions stay, and the person is sent
    /// a message.
    ///
    /// The address must be verified, and the sign-in at most 15 minutes old, unless an
    /// action proof for `password_set` comes with it.
    ///
    /// # Errors
    ///
    /// `auth.password.exists`. `auth.password_weak` or `auth.password_compromised`, which
    /// leave the proof usable. `auth.email_not_verified`, `auth.recent_sign_in_required`,
    /// `auth.mfa_required`, `auth.sensitive_action.proof_invalid`, `auth.forbidden` if the
    /// policy does not allow passwords, the session refusals and those for an account that
    /// is not active, or [`FlowError::Unavailable`].
    pub async fn set_password(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        password: &str,
        proof: Option<Uuid>,
    ) -> Result<(), FlowError> {
        self.parts()?;
        let action = Action {
            account,
            session,
            purpose: &Purpose::PasswordSet,
            target: None,
        };
        let grounds = proof.map_or(Grounds::FreshSignIn, Grounds::Proof);
        with_retry!(self.may_set_now(&action, grounds))?;
        let hash = self.hash_new(password).await?;
        let address = with_retry!(self.try_set(caller, &action, grounds, &hash))?;
        self.send_behind_the_reply(AccountMessage {
            account: Some(account),
            address,
            content: MessageContent::MethodAdded {
                method: Method::Password,
            },
        })
    }

    async fn may_set_now(&self, action: &Action<'_>, grounds: Grounds) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        self.may_set(&mut tx, action, grounds).await?;
        Ok(())
    }

    async fn may_set(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        grounds: Grounds,
    ) -> Result<LockedAccount, Stop> {
        let locked = self
            .lock_with_session(conn, action.account, action.session)
            .await?;
        let (_, policy) = self.policy(conn, action.account).await?;
        let enrolled = Enrolled::read(conn, action.account).await?;
        if !policy.password {
            return Err(not_allowed());
        }
        if enrolled.password {
            return Err(refused("auth.password.exists", "password_there").into());
        }
        if !locked.address_verified {
            return Err(refused("auth.email_not_verified", "add_method").into());
        }
        self.check_grounds(conn, action, &policy, &enrolled, grounds)
            .await?;
        Ok(locked)
    }

    async fn try_set(
        &self,
        caller: &Caller,
        action: &Action<'_>,
        grounds: Grounds,
        hash: &str,
    ) -> Result<String, Stop> {
        let mut tx = self.open().await?;
        let locked = self.may_set(&mut tx, action, grounds).await?;
        store_password(&mut tx, locked.id, hash).await?;
        let change = AccountChange::MethodAdded(Method::Password);
        self.report(&mut tx, caller, locked.id, change).await?;
        tx.commit().await?;
        Ok(locked.address)
    }

    /// Change a password. Every session ends, this one too, and the person is sent a
    /// message.
    ///
    /// It takes the current password, or an action proof for `password_change`. Each call
    /// is one of the account's hourly guesses either way, because the new password is
    /// compared with the current one.
    ///
    /// # Errors
    ///
    /// `auth.wrong_password`. `auth.wrong_credentials` if the account has no password.
    /// `auth.password_weak`, `auth.password_compromised` or
    /// `auth.password_same_as_current`, which leave the proof usable. `auth.rate_limited`.
    /// `auth.mfa_required` from a session that has to be raised first.
    /// `auth.sensitive_action.proof_invalid`, `auth.forbidden` if the policy does not allow
    /// passwords, the session refusals and those for an account that is not active, or
    /// [`FlowError::Unavailable`].
    pub async fn change_password(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        with: ChangeWith<'_>,
        password: &str,
    ) -> Result<(), FlowError> {
        self.parts()?;
        let action = Action {
            account,
            session,
            purpose: &Purpose::PasswordChange,
            target: None,
        };
        with_retry!(self.may_change_now(&action, with))?;
        self.check_rules(password).await?;
        let typed = match with {
            ChangeWith::CurrentPassword(typed) => Some(typed),
            ChangeWith::Proof(_) => None,
        };
        let current = self.guess_password(caller, account, typed).await?;
        if self.is_password(password, &current.hash).await? {
            return Err(refused("auth.password_same_as_current", "same_password"));
        }
        let hash = self.hash(password).await?;
        let message =
            with_retry!(self.try_change(caller, &action, with, current.security_version, &hash))?;
        self.send_behind_the_reply(message)
    }

    async fn may_change_now(&self, action: &Action<'_>, with: ChangeWith<'_>) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        self.may_change(&mut tx, action, with).await?;
        Ok(())
    }

    async fn may_change(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        with: ChangeWith<'_>,
    ) -> Result<LockedAccount, Stop> {
        let (account, session) = (action.account, action.session);
        let locked = self.lock_with_session(conn, account, session).await?;
        let (_, policy) = self.policy(conn, account).await?;
        if !policy.password {
            return Err(not_allowed());
        }
        if let ChangeWith::Proof(proof) = with {
            self.claim(conn, action, proof).await?;
        } else {
            let enrolled = Enrolled::read(conn, account).await?;
            self.check_raised(conn, account, session, &policy, &enrolled)
                .await?;
        }
        Ok(locked)
    }

    async fn try_change(
        &self,
        caller: &Caller,
        action: &Action<'_>,
        with: ChangeWith<'_>,
        security_version: i32,
        hash: &str,
    ) -> Result<AccountMessage, Stop> {
        let mut tx = self.open().await?;
        let locked = self.may_change(&mut tx, action, with).await?;
        // Only the password that was compared is changed.
        if locked.security_version != security_version {
            return Err(refused("auth.wrong_password", "proof_out_of_date").into());
        }
        let message = self
            .replace_password(&mut tx, caller, &locked, hash, CHANGED)
            .await?;
        tx.commit().await?;
        Ok(message)
    }

    /// Store the new password of someone who proved a reset code. `proof` is from
    /// [`reset_verify`](Self::reset_verify), and is used up.
    ///
    /// It clears lockout, lifts a suspension that a reset may lift, ends every session and
    /// sends the person a message that names what is still on the account. It leaves the
    /// second factor on, opens no set-up window and starts no session. If nobody had proved
    /// the address, this does, and what was added before goes, as for
    /// [`address_proved`](Self::address_proved).
    ///
    /// # Errors
    ///
    /// `auth.sensitive_action.proof_invalid` for a proof that does not work, and an account
    /// that may not reset or whose policy does not allow passwords. `auth.password_weak` or
    /// `auth.password_compromised`, which leave the proof usable, or
    /// [`FlowError::Unavailable`]. The new password may be the one they had: saying so would
    /// let someone with the mailbox guess at it.
    pub async fn reset_finish(
        &self,
        caller: &Caller,
        proof: Uuid,
        password: &str,
    ) -> Result<PasswordReset, FlowError> {
        self.parts()?;
        with_retry!(self.may_reset_now(proof))?;
        let hash = self.hash_new(password).await?;
        let (reset, message) = with_retry!(self.try_reset(caller, proof, &hash))?;
        self.send_behind_the_reply(message)?;
        Ok(reset)
    }

    async fn may_reset_now(&self, proof: Uuid) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        self.may_reset(&mut tx, proof).await?;
        Ok(())
    }

    async fn may_reset(
        &self,
        conn: &mut PgConnection,
        proof: Uuid,
    ) -> Result<(LockedAccount, SignInPolicy), Stop> {
        let locked = self.claim_reset(conn, proof).await?;
        let (_, policy) = self.policy(conn, locked.id).await?;
        if policy.password {
            Ok((locked, policy))
        } else {
            Err(invalid("method_not_allowed").into())
        }
    }

    async fn try_reset(
        &self,
        caller: &Caller,
        proof: Uuid,
        hash: &str,
    ) -> Result<(PasswordReset, AccountMessage), Stop> {
        let mut tx = self.open().await?;
        let (locked, policy) = self.may_reset(&mut tx, proof).await?;
        let first_proof = if locked.address_verified {
            None
        } else {
            let enrolled = Enrolled::read(&mut tx, locked.id).await?;
            let older = Older::Goes { except: None };
            let proved = self
                .first_proved(&mut tx, caller, &locked, &policy, &enrolled, older)
                .await?;
            Some(proved)
        };
        // One that is suspended got here only because a reset may lift that.
        sqlx::query(
            r#"
            UPDATE auth.users SET
                failed_login_count = 0, lockout_until = NULL, updated_at = clock_timestamp(),
                suspension_reason = CASE WHEN status <> 'suspended' THEN suspension_reason END,
                status = 'active'
            WHERE id = $1
            "#,
        )
        .bind(locked.id.into_inner())
        .execute(&mut *tx)
        .await?;
        let message = self
            .replace_password(&mut tx, caller, &locked, hash, RESET)
            .await?;
        tx.commit().await?;
        let reset = PasswordReset {
            account: locked.id,
            first_proof,
        };
        Ok((reset, message))
    }

    /// Store a new password in place of the one there, if any, put everything proved so far
    /// out of date and end every session. Returns the message to send after the commit.
    async fn replace_password(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        locked: &LockedAccount,
        hash: &str,
        reason: &str,
    ) -> Result<AccountMessage, Stop> {
        let account = locked.id;
        store_password(conn, account, hash).await?;
        let ended = change_security(conn, account, SessionEffect::EndAll { reason })
            .await?
            .ok_or(AuthError::UserNotFound)?
            .sessions_ended;
        self.report(conn, caller, account, AccountChange::PasswordChanged)
            .await?;
        if !ended.is_empty() {
            self.sessions_ended(conn, caller, account, ended, reason)
                .await?;
        }
        let mut methods = Enrolled::read(conn, account).await?.methods();
        methods.retain(|method| *method != Method::Password);
        Ok(AccountMessage {
            account: Some(account),
            address: locked.address.clone(),
            content: MessageContent::PasswordChanged { methods },
        })
    }

    /// Exchange the account's password for an action proof.
    ///
    /// # Errors
    ///
    /// `auth.wrong_password`. `auth.wrong_credentials` if the account has no password.
    /// `auth.rate_limited` after the account's hourly password guesses. Otherwise as
    /// [`prove_by_code`](Self::prove_by_code).
    pub async fn prove_by_password(
        &self,
        caller: &Caller,
        action: &Action<'_>,
        password: &str,
    ) -> Result<ActionProof, FlowError> {
        self.parts()?;
        check_action(action)?;
        with_retry!(self.may_prove(action, Method::Password))?;
        let current = self
            .guess_password(caller, action.account, Some(password))
            .await?;
        with_retry!(self.try_prove_by_password(action, current.security_version))
    }

    async fn try_prove_by_password(
        &self,
        action: &Action<'_>,
        security_version: i32,
    ) -> Result<ActionProof, Stop> {
        let mut tx = self.open().await?;
        let locked = self
            .lock_with_session(&mut tx, action.account, action.session)
            .await?;
        if locked.security_version != security_version {
            return Err(refused("auth.wrong_password", "proof_out_of_date").into());
        }
        let proof = self
            .earn(&mut tx, action, &locked, Method::Password, None)
            .await?;
        tx.commit().await?;
        Ok(proof)
    }

    /// Count a guess at the account's password, commit that, and only then compare what was
    /// typed. With nothing typed, the caller compares something else with what it returns.
    async fn guess_password(
        &self,
        caller: &Caller,
        account: Uuid,
        typed: Option<&str>,
    ) -> Result<Current, FlowError> {
        let guess = self.parts()?.limits.count(
            "password_guess",
            &[&account.to_string()],
            self.settings.passwords().guesses_in_session,
        );
        self.take(&[guess]).await?;
        // One query, so the hash is the one this version had.
        let read: Option<(i32, String)> = sqlx::query_as(
            "SELECT u.security_version, c.secret_encrypted \
             FROM auth.users AS u JOIN auth.credential AS c ON c.user_id = u.id \
             WHERE u.id = $1 AND c.type = 'password' AND c.verified",
        )
        .bind(account.into_inner())
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        let refusal = match (read, typed) {
            (None, _) => refused("auth.wrong_credentials", "no_password"),
            (Some((security_version, hash)), typed) => {
                let right = match typed {
                    Some(typed) => self.is_password(typed, &hash).await?,
                    None => true,
                };
                if right {
                    return Ok(Current {
                        security_version,
                        hash,
                    });
                }
                refused("auth.wrong_password", "wrong_password")
            }
        };
        tracing::warn!(
            request_id = %caller.request_id,
            user_id = %account,
            %refusal,
            "a password was refused inside a session"
        );
        Err(refusal)
    }

    async fn is_password(&self, typed: &str, hash: &str) -> Result<bool, FlowError> {
        let parts = self.parts()?;
        let matched = parts
            .right_password(typed, Some(hash.to_string()), parts.hasher.work())
            .await;
        Ok(matched.map_err(FlowError::Unavailable)?.is_some())
    }

    async fn hash_new(&self, password: &str) -> Result<String, FlowError> {
        self.check_rules(password).await?;
        self.hash(password).await
    }

    async fn hash(&self, password: &str) -> Result<String, FlowError> {
        let password = password.trim().to_string();
        let hash = self.parts()?.hash(password).await;
        hash.map_err(FlowError::Unavailable)
    }

    async fn check_rules(&self, password: &str) -> Result<(), FlowError> {
        let password = password.trim();
        let settings = self.settings.passwords();
        let strong = password.len() <= MAX_PASSWORD_BYTES && {
            let analyzer = PasswordStrengthAnalyzer::new().with_min_length(settings.min_length);
            analyzer.analyze(password).strength >= settings.min_strength
        };
        if !strong {
            return Err(refused("auth.password_weak", "breaks_the_rules"));
        }
        #[cfg(feature = "password-hibp")]
        if let Some(client) = &self.breached {
            let breached = hibp_k_anonymity_check_with_client(password, &**client).await;
            if breached.map_err(|error| FlowError::Unavailable(error.into()))? {
                return Err(refused("auth.password_compromised", "breached"));
            }
        }
        Ok(())
    }
}

/// Store the account's password, which the caller has locked, and keep the old one as
/// evidence. One that was never finished is replaced too, because it holds the only place.
async fn store_password(
    conn: &mut PgConnection,
    account: Uuid,
    hash: &str,
) -> Result<(), sqlx::Error> {
    let old: Option<RawUuid> = sqlx::query_scalar(
        "SELECT id FROM auth.credential WHERE user_id = $1 AND type = 'password' FOR UPDATE",
    )
    .bind(account.into_inner())
    .fetch_optional(&mut *conn)
    .await?;
    let query = if let Some(old) = old {
        move_locked(conn, old.into(), RemovedBecause::Replaced).await?;
        sqlx::query(
            "UPDATE auth.credential SET secret_encrypted = $3, verified = TRUE, \
                 last_used_at = NULL, updated_at = clock_timestamp() \
             WHERE id = $1 AND user_id = $2",
        )
        .bind(old)
    } else {
        sqlx::query(
            "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata) \
             VALUES ($1, $2, 'password', $3, '{}')",
        )
        .bind(Uuid::new_v7().into_inner())
    };
    query
        .bind(account.into_inner())
        .bind(hash)
        .execute(conn)
        .await?;
    Ok(())
}
