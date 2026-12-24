//! Whose an address is, and proving it.
//!
//! An address nobody has proved gives no lasting access. The first proof of it removes
//! what was added before, because someone else may have added it.

use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::codes::{claim_locked, needs_transaction, CheckedCode, CodeSent};
use super::live::{passkey_is_second_factor, Enrolled, StoredSession};
use super::mailer::{AccountMessage, MessageContent};
use super::product::AccountProduct;
use super::proofs::fold_address;
use super::public_codes::account_at;
use super::refusal::{refused, with_retry, Stop};
use super::removed::{move_locked, RemovedBecause};
use super::security::{change_security, SecurityChange, SessionEffect};
use super::service::{refuse_status, Accounts, LockedAccount};
use super::types::{AccountChange, Caller, FirstProof, FlowError, Method, Purpose, SignInPolicy};
use crate::{AuthError, AuthResult};

const FIRST_PROOF: &str = "address_first_proved";

/// How the product's own code proved an address, for [`Accounts::address_proved`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressProof {
    /// By the reset code whose proof this transaction has claimed with
    /// [`claim_reset_proof`](Accounts::claim_reset_proof).
    Reset,
    /// By a Google account that speaks for the address and is about to be linked.
    GoogleJoin {
        /// The account's `security_version`, as read when the account was found.
        security_version: Option<i32>,
    },
    /// By a Google account that speaks for the address and is linked already.
    GoogleLinked {
        /// The link, which stays: the ID of the row in `auth.credential`.
        credential: Uuid,
        /// The account's `security_version`, as read when the link was found.
        security_version: Option<i32>,
    },
}

/// What [`Accounts::address_proved`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressProved {
    /// The account's version now. Pass it to
    /// [`start_session`](Accounts::start_session).
    pub security_version: i32,
    /// `None` if this verified nothing.
    pub first_proof: Option<FirstProof>,
    pub sessions_ended: Vec<Uuid>,
}

/// What a proof removes with it.
#[derive(Clone, Copy)]
pub(super) enum Older {
    /// Someone the account already knows proved it.
    Stays,
    /// All but second factors, and this Google link.
    Goes { except: Option<Uuid> },
}

/// Whether no account has this address, in any state. It folds the address first.
///
/// Only for staff who create accounts. It says who has one, and reads every account
/// when the answer is yes, so never call it for a public request.
///
/// Someone else can still take it before you commit. The unique index decides, so
/// handle its refusal too.
///
/// # Errors
///
/// [`AuthError::Internal`] if storage fails.
pub async fn address_is_free(conn: &mut PgConnection, address: &str) -> AuthResult<bool> {
    account_holding(conn, &fold_address(address))
        .await
        .map(|account| account.is_none())
        .map_err(|e| AuthError::Internal(format!("could not look for an address: {e}")))
}

/// As [`account_at`], and also finds an address stored with outer spaces, which its
/// index cannot. That reads every account, so use it only for a proved address.
pub(super) async fn account_holding(
    conn: &mut PgConnection,
    address: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    if let Some(account) = account_at(conn, address).await? {
        return Ok(Some(account));
    }
    let found: Option<RawUuid> = sqlx::query_scalar(
        r#"
        SELECT id FROM auth.users
        WHERE (email LIKE ' %' OR email LIKE '% ')
          AND lower(btrim(email) COLLATE "C") = $1
        ORDER BY created_at, id LIMIT 1
        "#,
    )
    .bind(address)
    .fetch_optional(conn)
    .await?;
    Ok(found.map(Uuid::from))
}

/// Whether folded text could be one address. A mail provider may read a list, or
/// ignore a stray character, where a product's own rules see something else.
pub(super) fn can_be_an_address(address: &str) -> bool {
    let odd = |c: char| c.is_whitespace() || c.is_control() || "\"(),:;<>[\\]".contains(c);
    address.len() <= 254
        && !address.contains(odd)
        && address.split_once('@').is_some_and(|(name, domain)| {
            !name.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
}

impl<P: AccountProduct> Accounts<P> {
    /// Record that an address was proved by the product's own reset or Google code,
    /// for a product that has not moved to Underlay's yet. Nothing else may set `email_verified_at` on an
    /// account that exists.
    ///
    /// Call it in the transaction of the reset or sign-in, every time. Call it before
    /// the new password or Google link is stored: if this is the first proof, it removes
    /// every password, every other Google link and every passkey that is not a second
    /// factor, and ends every session. It never removes a second factor. Say in the
    /// reply what [`FirstProof`] lists.
    ///
    /// Call it only when Google [speaks for the address], and pass that address. One
    /// that is not the account's proves nothing about it.
    ///
    /// It closes and removes only what is in the shared tables.
    ///
    /// [speaks for the address]: https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/030-auth-and-session-systems.md#flow-google
    ///
    /// # Errors
    ///
    /// `auth.2fa_required` for a [`GoogleJoin`](AddressProof::GoogleJoin) to an account
    /// with a second factor, whether or not its address is verified.
    /// `auth.challenge_invalid` if the account changed since its version was read, or a
    /// join's address is not the account's. `auth.sensitive_action.proof_invalid` for
    /// the same with a reset. `auth.user_not_found`. [`FlowError::Unavailable`], also
    /// outside a transaction. Roll back on all of them.
    pub async fn address_proved(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        address: &str,
        by: AddressProof,
    ) -> Result<AddressProved, FlowError> {
        needs_transaction(conn).map_err(FlowError::Unavailable)?;
        Ok(self.prove(conn, account, address, by).await?)
    }

    async fn prove(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        address: &str,
        by: AddressProof,
    ) -> Result<AddressProved, Stop> {
        let locked = LockedAccount::lock(conn, account)
            .await?
            .ok_or(AuthError::UserNotFound)?;
        let (_, policy) = self.policy(conn, account).await?;
        let enrolled = Enrolled::read(conn, account).await?;
        let theirs = fold_address(address) == locked.address;
        let second_factor = enrolled.has_second_factor(&policy);

        let old_version = match by {
            AddressProof::Reset => false,
            AddressProof::GoogleJoin { security_version }
            | AddressProof::GoogleLinked {
                security_version, ..
            } => security_version != Some(locked.security_version),
        };
        if old_version {
            return Err(refused("auth.challenge_invalid", "proof_out_of_date").into());
        }
        let (proves, except) = match by {
            AddressProof::Reset if !theirs => {
                let code = "auth.sensitive_action.proof_invalid";
                return Err(refused(code, "address_changed").into());
            }
            AddressProof::GoogleJoin { .. } if second_factor => {
                return Err(refused("auth.2fa_required", "join_with_second_factor").into());
            }
            AddressProof::GoogleJoin { .. } if !theirs => {
                return Err(refused("auth.challenge_invalid", "address_changed").into());
            }
            AddressProof::Reset | AddressProof::GoogleJoin { .. } => (true, None),
            AddressProof::GoogleLinked { credential, .. } => {
                (theirs && !second_factor, Some(credential))
            }
        };
        if !proves || locked.address_verified {
            return Ok(AddressProved {
                security_version: locked.security_version,
                first_proof: None,
                sessions_ended: Vec::new(),
            });
        }
        let (first_proof, change) =
            set_verified(conn, &locked, &policy, &enrolled, Older::Goes { except }).await?;
        Ok(AddressProved {
            security_version: change.security_version,
            first_proof: Some(first_proof),
            sessions_ended: change.sessions_ended,
        })
    }

    /// The first proof of an address, in a sign-in. `second` says that something else
    /// from the account came with the code.
    pub(super) async fn proved_by_entry(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        locked: &LockedAccount,
        policy: &SignInPolicy,
        enrolled: &Enrolled,
        second: bool,
    ) -> Result<FirstProof, Stop> {
        let older = if second {
            Older::Stays
        } else if enrolled.has_second_factor(policy) {
            return Err(refused("auth.2fa_required", "first_proof_with_second_factor").into());
        } else {
            Older::Goes { except: None }
        };
        self.first_proved(conn, caller, locked, policy, enrolled, older)
            .await
    }

    /// [`set_verified`], and tell the product what it did.
    pub(super) async fn first_proved(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        locked: &LockedAccount,
        policy: &SignInPolicy,
        enrolled: &Enrolled,
        older: Older,
    ) -> Result<FirstProof, Stop> {
        let (first_proof, change) = set_verified(conn, locked, policy, enrolled, older).await?;
        let mut changes: Vec<AccountChange> = first_proof
            .removed
            .iter()
            .map(|method| AccountChange::MethodRemoved(*method))
            .collect();
        if !change.sessions_ended.is_empty() {
            changes.push(AccountChange::SessionsEnded {
                sessions: change.sessions_ended,
                reason: FIRST_PROOF.to_string(),
            });
        }
        for change in changes {
            self.report(conn, caller, locked.id, change).await?;
        }
        Ok(first_proof)
    }

    /// Lock the account, and refuse to add a method unless this session is still live
    /// and the address is verified.
    ///
    /// A product that still adds methods with its own code calls it first in the
    /// transaction that stores a password or Google link. For an authenticator or passkey
    /// it calls [`add_factor_in_session`](Self::add_factor_in_session) instead. Checking
    /// the session before that is not enough: the address may be proved for the first
    /// time in between, which ends the sessions of whoever was there before. It does not
    /// check for a recent sign-in or a second factor, which can also change until the
    /// account is locked. Check those after this call, in the same transaction.
    ///
    /// # Errors
    ///
    /// `auth.email_not_verified`, the session refusals and those for an account that is
    /// not active. [`FlowError::Unavailable`], also outside a transaction. Roll back on
    /// all of them.
    pub async fn may_add_method(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        session: Uuid,
    ) -> Result<(), FlowError> {
        needs_transaction(conn).map_err(FlowError::Unavailable)?;
        let locked = self.lock_with_session(conn, account, session).await?;
        if !locked.address_verified {
            return Err(refused("auth.email_not_verified", "add_method"));
        }
        Ok(())
    }

    /// Send a code that verifies the account's address, to someone signed in.
    ///
    /// # Errors
    ///
    /// `auth.mfa_required` if the account has a second factor and this session has not
    /// proved it. The session refusals. Otherwise as for
    /// [`request_code`](Self::request_code).
    pub async fn verify_email_start(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
    ) -> Result<CodeSent, FlowError> {
        {
            let mut conn = self.pool.acquire().await.map_err(Stop::from)?;
            self.may_verify(&mut conn, account, session).await?;
        }
        self.request_code(caller, account, &Purpose::EmailVerify, None)
            .await
    }

    /// Verify the account's address with the code. It removes nothing, because the same
    /// person has shown the session and the mailbox. They are sent a message that names
    /// every method on the account.
    ///
    /// # Errors
    ///
    /// The one-time code refusals. `auth.mfa_required`, which leaves the code usable.
    /// The session refusals, those for an account that is not active, or
    /// [`FlowError::Unavailable`].
    pub async fn verify_email_finish(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        typed: &str,
    ) -> Result<(), FlowError> {
        // Before the guess is counted: a session that is gone or basic gets nothing.
        with_retry!(self.may_verify_now(account, session))?;
        let checked = self
            .check_account_code(caller, account, &Purpose::EmailVerify, None, typed)
            .await?;
        let methods = with_retry!(self.try_verify_email(&checked, account, session))?;
        if let Some(methods) = methods {
            self.send_behind_the_reply(AccountMessage {
                account: Some(account),
                address: checked.address,
                content: MessageContent::AddressVerified { methods },
            })?;
        }
        Ok(())
    }

    /// The methods to name in the message, or `None` if it was verified already.
    async fn try_verify_email(
        &self,
        checked: &CheckedCode,
        account: Uuid,
        session: Uuid,
    ) -> Result<Option<Vec<Method>>, Stop> {
        let mut tx = self.open().await?;
        let locked = LockedAccount::lock(&mut tx, account)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        locked.check_status().map_err(refuse_status)?;
        claim_locked(&mut tx, &locked, checked).await?;
        let (policy, enrolled) = self.may_verify(&mut tx, account, session).await?;
        let mut methods = None;
        if !locked.address_verified {
            set_verified(&mut tx, &locked, &policy, &enrolled, Older::Stays).await?;
            methods = Some(enrolled.methods());
        }
        tx.commit().await?;
        Ok(methods)
    }

    /// [`may_verify`](Self::may_verify), for an account that is active, before a code is
    /// checked. It holds nothing afterwards.
    async fn may_verify_now(&self, account: Uuid, session: Uuid) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        let locked = LockedAccount::lock(&mut tx, account)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        locked.check_status().map_err(refuse_status)?;
        self.may_verify(&mut tx, account, session).await?;
        Ok(())
    }

    /// Refuse a session that is not live, or has not proved the second factor the
    /// account has.
    async fn may_verify(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        session: Uuid,
    ) -> Result<(SignInPolicy, Enrolled), Stop> {
        let session = StoredSession::read(conn, session, &self.settings)
            .await?
            .ok_or(AuthError::SessionRevoked)?;
        session.check_live(account)?;
        let (_, policy) = self.policy(conn, account).await?;
        let enrolled = Enrolled::read(conn, account).await?;
        let state = enrolled.second_factor(
            &policy,
            &session.proofs(),
            self.settings.raise_lifetime(),
            session.latest_end,
            session.now,
        );
        if state.enrolled && state.raised_until.is_none() {
            return Err(refused("auth.mfa_required", "session_is_basic").into());
        }
        Ok((policy, enrolled))
    }
}

/// The one place that verifies the address of an account that exists. Its first proof
/// also removes what is `older`, puts everything proved so far out of date and ends
/// every session.
pub(super) async fn set_verified(
    conn: &mut PgConnection,
    locked: &LockedAccount,
    policy: &SignInPolicy,
    enrolled: &Enrolled,
    older: Older,
) -> Result<(FirstProof, SecurityChange), sqlx::Error> {
    let account = locked.id.into_inner();
    let mut removed = Vec::new();
    if let Older::Goes { except } = older {
        // An unfinished method goes too, and is not worth a mention.
        let rows: Vec<(RawUuid, String, bool)> = sqlx::query_as(
            r#"
            SELECT id, type, verified FROM auth.credential
            WHERE user_id = $1 AND type IN ('password', 'totp', 'passkey', 'oauth_google')
              AND NOT (verified AND (type = 'totp' OR (type = 'passkey' AND $2)))
              AND NOT (type = 'oauth_google' AND id IS NOT DISTINCT FROM $3)
            ORDER BY id FOR UPDATE
            "#,
        )
        .bind(account)
        .bind(passkey_is_second_factor(policy))
        .bind(except.map(Uuid::into_inner))
        .fetch_all(&mut *conn)
        .await?;
        for (id, ..) in &rows {
            move_locked(conn, (*id).into(), RemovedBecause::Removed).await?;
        }
        removed = rows
            .into_iter()
            .filter(|(.., verified)| *verified)
            .filter_map(|(_, kind, _)| kind.parse().ok())
            .collect();
    }
    sqlx::query(
        r#"
        UPDATE auth.users SET
            email_verified_at = clock_timestamp(),
            updated_at = now(),
            provider_verified_email = CASE WHEN EXISTS (
                SELECT 1 FROM auth.credential WHERE user_id = $1 AND type = 'oauth_google'
            ) THEN provider_verified_email END
        WHERE id = $1
        "#,
    )
    .bind(account)
    .execute(&mut *conn)
    .await?;
    let change = match older {
        Older::Stays => SecurityChange {
            security_version: locked.security_version,
            sessions_ended: Vec::new(),
        },
        Older::Goes { .. } => {
            let effect = SessionEffect::EndAll {
                reason: FIRST_PROOF,
            };
            change_security(conn, locked.id, effect)
                .await?
                .ok_or(sqlx::Error::RowNotFound)?
        }
    };
    let kept = enrolled.second_factors(policy);
    Ok((FirstProof { removed, kept }, change))
}
