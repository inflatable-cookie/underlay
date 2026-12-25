//! Moving an account to another address, by its owner.
//!
//! Someone who holds only a session cannot do it: it takes a fresh sign-in, a proof by a
//! method on the account, and a code sent to the new address. Whether that address is taken
//! shows only to someone who reads its mail.

use chrono::{DateTime, Utc};
use sqlx::{Connection, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::action_proofs::Action;
use super::address::{account_holding, can_be_an_address};
use super::codes::{claim_locked, close_codes, code_refused, CheckedCode, NewCode};
use super::factor_setup::Grounds;
use super::live::Enrolled;
use super::mailer::{AccountCode, NoticeContent};
use super::product::AccountProduct;
use super::proofs::fold_address;
use super::public_codes::account_at;
use super::refusal::{refused, with_retry, Stop};
use super::second_step::{Kept, NewChallenge, Owner, Waiting};
use super::security::{change_security, SessionEffect};
use super::service::{Accounts, LockedAccount};
use super::types::{AccountChange, Caller, FlowError, Method, Purpose};
use crate::AuthError;

const CODE: &Purpose = &Purpose::EmailNewAddress;

/// A code is on its way to the new address, as far as the person is told. Nothing here says
/// whether it could be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressChangeStarted {
    /// Send it back with the code.
    pub challenge_id: Uuid,
    pub expires_at: DateTime<Utc>,
}

/// What a change is asked for with.
struct Asked<'a> {
    account: Uuid,
    session: Uuid,
    proof: Uuid,
    seen: DateTime<Utc>,
    /// Folded.
    address: &'a str,
}

impl<P: AccountProduct> Accounts<P> {
    /// Start moving the account to another address, and send that a code. It replaces a
    /// change that was started and not finished.
    ///
    /// The sign-in must be at most 15 minutes old, and `proof` is an action proof for
    /// `email_change`, which this uses up. The address the account has must be verified.
    ///
    /// `seen` is the account's `updated_at` that the request's `If-Match` stands for. Refuse
    /// a request without that header, or with one that is not your `ETag` for the row you
    /// read, then pass the row's `updated_at`. It is compared with the account locked.
    ///
    /// If the address is taken, the reply is the same. Its owner is told that someone
    /// asked, and no code works. The reply does not wait for the code to be sent, and a
    /// failed one is only logged, because either would tell the two apart.
    ///
    /// # Errors
    ///
    /// `auth.email_change.not_allowed`, `auth.email_change.same_address`,
    /// `auth.email_not_verified`, `auth.recent_sign_in_required`, `auth.mfa_required`,
    /// `auth.sensitive_action.proof_invalid`, `resource.precondition_failed` if the account
    /// changed since `seen`, `auth.bad_request` for text that is not an address, the session
    /// refusals and those for an account that is not active. All of them leave the proof
    /// usable and count no send. `auth.rate_limited`, also with the proof usable.
    /// [`FlowError::Unavailable`].
    pub async fn change_email_start(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Uuid,
        seen: DateTime<Utc>,
        address: &str,
    ) -> Result<AddressChangeStarted, FlowError> {
        let parts = self.parts()?;
        let address = fold_address(address);
        if !can_be_an_address(&address) {
            return Err(refused("auth.bad_request", "not_an_address"));
        }
        let asked = Asked {
            account,
            session,
            proof,
            seen,
            address: &address,
        };
        with_retry!(self.may_start_now(&asked))?;
        self.count_account_send(account, CODE).await?;
        // Taken or free, the work and the reply are the same from here on.
        let (code, hash) = parts.new_code().await.map_err(FlowError::Unavailable)?;
        let (challenge_id, expires_at, taken) = with_retry!(self.try_start_change(&asked, &hash))?;
        tracing::info!(
            request_id = %caller.request_id,
            user_id = %account,
            "an address change was started"
        );
        if !taken {
            self.send_behind_the_reply(AccountCode {
                account: Some(account),
                address,
                purpose: CODE.clone(),
                code,
                expires_at,
                attempt_id: None,
            })?;
        }
        Ok(AddressChangeStarted {
            challenge_id,
            expires_at,
        })
    }

    async fn may_start_now(&self, asked: &Asked<'_>) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        self.may_start_change(&mut tx, asked).await?;
        Ok(())
    }

    /// Everything a change needs. It uses the proof up, and says how that was earned.
    async fn may_start_change(
        &self,
        conn: &mut PgConnection,
        asked: &Asked<'_>,
    ) -> Result<(LockedAccount, Method), Stop> {
        let action = change_of(asked.account, asked.session);
        let locked = self
            .lock_with_session(conn, asked.account, asked.session)
            .await?;
        self.check_change(conn, &action, &locked, Grounds::FreshSignIn)
            .await?;
        let by = self.claim(conn, &action, asked.proof).await?;
        let updated_at: DateTime<Utc> =
            sqlx::query_scalar("SELECT updated_at FROM auth.users WHERE id = $1")
                .bind(asked.account.into_inner())
                .fetch_one(conn)
                .await?;
        if updated_at != asked.seen {
            return Err(refused("resource.precondition_failed", "account_changed").into());
        }
        if asked.address == locked.address {
            return Err(refused("auth.email_change.same_address", "same_address").into());
        }
        Ok((locked, by))
    }

    /// The policy, the address and the session. A second factor added since the change
    /// started may ask for more.
    async fn check_change(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        locked: &LockedAccount,
        grounds: Grounds,
    ) -> Result<(), Stop> {
        let (_, policy) = self.policy(conn, action.account).await?;
        if !policy.change_own_email {
            return Err(refused("auth.email_change.not_allowed", "policy_says_no").into());
        }
        // Otherwise an old password would be enough to take an account that support has
        // just moved, before its owner proves the new address.
        if !locked.address_verified {
            return Err(refused("auth.email_not_verified", "change_address").into());
        }
        let enrolled = Enrolled::read(conn, action.account).await?;
        self.check_grounds(conn, action, &policy, &enrolled, grounds)
            .await?;
        Ok(())
    }

    /// The challenge, when it ends, and whether the address is taken.
    async fn try_start_change(
        &self,
        asked: &Asked<'_>,
        hash: &str,
    ) -> Result<(Uuid, DateTime<Utc>, bool), Stop> {
        let account = asked.account;
        let owner = Owner::Session(asked.session);
        let mut tx = self.open().await?;
        let (locked, by) = self.may_start_change(&mut tx, asked).await?;
        let holder = account_at(&mut tx, asked.address).await?;
        self.forget_challenges(&mut tx, owner, account, Waiting::EmailChange)
            .await?;
        close_codes(&mut tx, account, CODE).await?;
        // The code names the challenge, so it works for this change and no other.
        let id = Uuid::from(RawUuid::new_v4());
        let expires_at = self
            .insert_code(
                &mut tx,
                &NewCode {
                    id: RawUuid::new_v4().into(),
                    account: locked.version(),
                    address: asked.address,
                    purpose: CODE,
                    target: Some(&id.to_string()),
                    hash,
                },
            )
            .await?;
        let challenge = NewChallenge {
            id,
            waiting: Waiting::EmailChange,
            kept: Kept {
                by: Some(by),
                ..Kept::default()
            },
            expires_at: Some(expires_at),
        };
        self.insert_challenge(&mut tx, owner, locked.version(), &challenge)
            .await?;
        // Saved for a free address too, and then undone. Otherwise the time it takes, or
        // its failure, would tell the two apart. The mailer waits for no lock of the owner's.
        let mut trial = (*tx).begin().await?;
        let owner = holder.unwrap_or(account);
        let content = NoticeContent::AddressTaken;
        self.save_notice(&mut trial, owner, asked.address, content)
            .await?;
        // A closed account can keep its address for a while. Its owner is told nothing.
        let is_open: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM auth.users WHERE id = $1 AND status <> 'deleted')",
        )
        .bind(holder.map(Uuid::into_inner))
        .fetch_one(&mut *trial)
        .await?;
        if is_open {
            trial.commit().await?;
        } else {
            trial.rollback().await?;
        }
        tx.commit().await?;
        Ok((id, expires_at, holder.is_some()))
    }

    /// Move the account with the code sent to its new address, which is verified by that.
    /// The sessions stay, everything proved so far is out of date, and the old address is
    /// sent a message.
    ///
    /// # Errors
    ///
    /// The one-time code refusals, also from another session.
    /// `auth.email_change.address_unavailable`, only after a correct code, if the address
    /// was taken meanwhile. `auth.email_change.not_allowed` and `auth.mfa_required` if the
    /// account's rules changed since. The session refusals and those for an account that is
    /// not active, or [`FlowError::Unavailable`].
    pub async fn change_email_finish(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        challenge_id: Uuid,
        typed: &str,
    ) -> Result<(), FlowError> {
        let action = change_of(account, session);
        // Before the guess is counted: another session gets nothing to guess at.
        if !with_retry!(self.may_finish_now(&action, challenge_id))? {
            let target = challenge_id.to_string();
            let reason = match self.why_no_code(account, CODE, Some(&target)).await? {
                "code_expired" => "code_expired",
                _ => "code_missing",
            };
            return Err(code_refused(CODE, reason));
        }
        let target = challenge_id.to_string();
        let checked = self
            .check_account_code(caller, account, CODE, Some(&target), typed)
            .await?;
        with_retry!(self.try_finish_change(caller, &action, challenge_id, &checked))
    }

    async fn may_finish_now(&self, action: &Action<'_>, id: Uuid) -> Result<bool, Stop> {
        let mut tx = self.open().await?;
        Ok(self.may_finish_change(&mut tx, action, id).await?.is_some())
    }

    /// Use the challenge up and check the account's rules again. `None` if it is not open
    /// for this session.
    async fn may_finish_change(
        &self,
        conn: &mut PgConnection,
        action: &Action<'_>,
        id: Uuid,
    ) -> Result<Option<LockedAccount>, Stop> {
        self.lock_with_session(conn, action.account, action.session)
            .await?;
        let owner = Owner::Session(action.session);
        let claimed = self
            .claim_challenge(conn, owner, id, action.account, &[Waiting::EmailChange])
            .await;
        let claimed = match claimed {
            Err(Stop::Flow(FlowError::Refused(_))) => return Ok(None),
            claimed => claimed?,
        };
        let grounds = Grounds::Started(claimed.kept.by);
        self.check_change(conn, action, &claimed.locked, grounds)
            .await?;
        Ok(Some(claimed.locked))
    }

    async fn try_finish_change(
        &self,
        caller: &Caller,
        action: &Action<'_>,
        id: Uuid,
        checked: &CheckedCode,
    ) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        let locked = self
            .may_finish_change(&mut tx, action, id)
            .await?
            .ok_or_else(|| code_refused(CODE, "code_no_longer_open"))?;
        claim_locked(&mut tx, &locked, checked).await?;
        move_account(&mut tx, &locked, &checked.address, true).await?;
        change_security(&mut tx, locked.id, SessionEffect::Keep)
            .await?
            .ok_or(AuthError::UserNotFound)?;
        let change = AccountChange::EmailChanged {
            old: locked.address.clone(),
            new: checked.address.clone(),
        };
        self.report(&mut tx, caller, locked.id, change).await?;
        let content = NoticeContent::AddressChanged;
        self.save_notice(&mut tx, locked.id, &locked.address, content)
            .await?;
        tx.commit().await
    }
}

fn change_of<'a>(account: Uuid, session: Uuid) -> Action<'a> {
    Action {
        account,
        session,
        purpose: &Purpose::EmailChange,
        target: None,
    }
}

/// Put a folded address on a locked account. `proved` says that this transaction proved it.
/// Call `change_security` next, which closes the codes sent there.
///
/// It says whether the address has an account, so call it only for someone who has proved
/// it, or for staff.
pub(super) async fn move_account(
    conn: &mut PgConnection,
    locked: &LockedAccount,
    address: &str,
    proved: bool,
) -> Result<(), Stop> {
    let unavailable = || refused("auth.email_change.address_unavailable", "address_taken");
    if account_holding(conn, address).await?.is_some() {
        return Err(unavailable().into());
    }
    // The unique index has the last word.
    let moved = sqlx::query(
        "UPDATE auth.users SET email = $2, updated_at = clock_timestamp(), \
             email_verified_at = CASE WHEN $3 THEN clock_timestamp() END \
         WHERE id = $1",
    )
    .bind(locked.id.into_inner())
    .bind(address)
    .bind(proved)
    .execute(conn)
    .await;
    match moved {
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            Err(unavailable().into())
        }
        moved => {
            moved?;
            Ok(())
        }
    }
}
