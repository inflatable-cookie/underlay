//! What support staff may do to someone else's account.
//!
//! Each works in the product's own transaction, with the account locked, so the product's
//! reason and audit row commit with it. The product checks first who may do it. None of
//! them returns a code, password or token, or starts a session.
//!
//! [`open_factor_setup`](Accounts::open_factor_setup) and
//! [`send_reset_code`](Accounts::send_reset_code) are the other two.

use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::address::can_be_an_address;
use super::address_change::move_account;
use super::codes::needs_transaction;
use super::factor_setup::{enrolled_factors, EnrolledFactor};
use super::mailer::{AccountMessage, MessageContent};
use super::product::AccountProduct;
use super::proofs::fold_address;
use super::refusal::{refused, Stop};
use super::removed::{move_locked, RemovedBecause};
use super::security::{change_security, SessionEffect};
use super::service::{Accounts, LockedAccount};
use super::types::FlowError;
use crate::AuthError;

const TWO_FACTOR_RESET: &str = "two_factor_reset";
const ADDRESS_CHANGED: &str = "address_changed_by_support";
const ENDED_BY_SUPPORT: &str = "ended_by_support";

/// A message about a change that is not committed yet. Commit, then give it to
/// [`Accounts::send_notice`]. It holds no code.
#[derive(Debug)]
#[must_use = "commit, then give it to `Accounts::send_notice`"]
pub struct Notice(AccountMessage);

/// What [`Accounts::reset_two_factor`] did.
#[derive(Debug)]
pub struct TwoFactorReset {
    /// The authenticator, and the passkeys if they were to go.
    pub removed: Vec<EnrolledFactor>,
    /// Passkeys that were found and stay.
    pub left: Vec<EnrolledFactor>,
    pub sessions_ended: Vec<Uuid>,
    /// `None` if there was nothing to remove.
    pub notice: Option<Notice>,
}

/// What [`Accounts::change_email`] did.
#[derive(Debug)]
pub struct AddressMoved {
    /// Folded, as the new one is.
    pub old: String,
    pub new: String,
    pub sessions_ended: Vec<Uuid>,
    /// For the old address.
    pub notice: Notice,
}

/// Lock an account that support works on. One that is suspended can still be put right.
pub(super) async fn lock_for_support(
    conn: &mut PgConnection,
    account: Uuid,
) -> Result<LockedAccount, FlowError> {
    needs_transaction(conn).map_err(FlowError::Unavailable)?;
    let locked = LockedAccount::lock(conn, account)
        .await
        .map_err(Stop::from)?
        .ok_or_else(|| refused("auth.user_not_found", "account_missing"))?;
    match locked.check_status() {
        Err((code @ "auth.account_deleted", reason)) => Err(refused(code, reason)),
        _ => Ok(locked),
    }
}

impl<P: AccountProduct> Accounts<P> {
    /// Clear lockout, and the count of wrong passwords that leads to it. Returns whether the
    /// account was locked out. It puts nothing out of date.
    ///
    /// # Errors
    ///
    /// `auth.user_not_found`, `auth.account_deleted`, or [`FlowError::Unavailable`], also
    /// outside a transaction. Roll back on all of them.
    pub async fn unlock(&self, conn: &mut PgConnection, account: Uuid) -> Result<bool, FlowError> {
        let locked = lock_for_support(conn, account).await?;
        sqlx::query(
            "UPDATE auth.users SET failed_login_count = 0, lockout_until = NULL, \
                 updated_at = clock_timestamp() \
             WHERE id = $1",
        )
        .bind(account.into_inner())
        .execute(conn)
        .await
        .map_err(Stop::from)?;
        Ok(locked.locked_out.is_some())
    }

    /// Remove the authenticator with its recovery codes, and every passkey too if
    /// `passkeys` says so. Every session ends, whether or not there was one to remove.
    ///
    /// It closes the set-up window. If the person must add a second factor again, call
    /// [`open_factor_setup`](Self::open_factor_setup) after this in the same transaction.
    /// Passkeys that stay can still sign in, so ask the person if they have them.
    ///
    /// # Errors
    ///
    /// Those of [`unlock`](Self::unlock).
    pub async fn reset_two_factor(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        passkeys: bool,
    ) -> Result<TwoFactorReset, FlowError> {
        // Before anything is committed: without a mailer the person would not be told.
        self.parts()?;
        let locked = lock_for_support(conn, account).await?;
        Ok(self.reset_factors(conn, &locked, passkeys).await?)
    }

    async fn reset_factors(
        &self,
        conn: &mut PgConnection,
        locked: &LockedAccount,
        passkeys: bool,
    ) -> Result<TwoFactorReset, Stop> {
        let account = locked.id;
        let (removed, left): (Vec<_>, Vec<_>) = enrolled_factors(conn, account)
            .await?
            .into_iter()
            .partition(|factor| passkeys || factor.method == super::Method::Authenticator);
        // An unfinished one goes too, and is not worth a mention.
        let going: Vec<RawUuid> = sqlx::query_scalar(
            "SELECT id FROM auth.credential \
             WHERE user_id = $1 AND (type = 'totp' OR (type = 'passkey' AND $2)) \
             ORDER BY id FOR UPDATE",
        )
        .bind(account.into_inner())
        .bind(passkeys)
        .fetch_all(&mut *conn)
        .await?;
        for id in going {
            move_locked(conn, id.into(), RemovedBecause::Reset).await?;
        }
        sqlx::query(
            "UPDATE auth.users SET factor_setup_until = clock_timestamp() \
             WHERE id = $1 AND factor_setup_until > clock_timestamp()",
        )
        .bind(account.into_inner())
        .execute(&mut *conn)
        .await?;
        let sessions_ended = end_all(conn, account, TWO_FACTOR_RESET).await?;
        let notice = (!removed.is_empty()).then(|| {
            let removed = removed.iter().map(|factor| factor.method).collect();
            Notice(AccountMessage {
                account: Some(account),
                address: locked.address.clone(),
                content: MessageContent::SecondFactorReset { removed },
            })
        });
        Ok(TwoFactorReset {
            removed,
            left,
            sessions_ended,
            notice,
        })
    }

    /// Move an account to another address. Every session ends, and the address is not
    /// verified until the person proves it, which removes older passwords and links.
    ///
    /// It leaves the second factor on. If the person no longer has it, call
    /// [`reset_two_factor`](Self::reset_two_factor) as well.
    ///
    /// # Errors
    ///
    /// `auth.email_change.same_address`. `auth.email_change.address_unavailable` if another
    /// account has it. `auth.bad_request` for text that is not an address. Otherwise those
    /// of [`unlock`](Self::unlock).
    pub async fn change_email(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        address: &str,
    ) -> Result<AddressMoved, FlowError> {
        self.parts()?;
        let new = fold_address(address);
        if !can_be_an_address(&new) {
            return Err(refused("auth.bad_request", "not_an_address"));
        }
        let locked = lock_for_support(conn, account).await?;
        if new == locked.address {
            return Err(refused("auth.email_change.same_address", "same_address"));
        }
        move_account(conn, &locked, &new, false).await?;
        let sessions_ended = end_all(conn, account, ADDRESS_CHANGED).await?;
        Ok(AddressMoved {
            new,
            sessions_ended,
            notice: Notice(AccountMessage {
                account: Some(account),
                address: locked.address.clone(),
                content: MessageContent::AddressChanged,
            }),
            old: locked.address,
        })
    }

    /// End these sessions, or all of them for `None`, and put everything proved so far out
    /// of date. Returns those it ended. IDs from another account are ignored.
    ///
    /// # Errors
    ///
    /// Those of [`unlock`](Self::unlock).
    pub async fn end_sessions(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        only: Option<&[Uuid]>,
    ) -> Result<Vec<Uuid>, FlowError> {
        lock_for_support(conn, account).await?;
        let reason = ENDED_BY_SUPPORT;
        let effect = match only {
            Some(sessions) => SessionEffect::End { sessions, reason },
            None => SessionEffect::EndAll { reason },
        };
        Ok(apply(conn, account, effect).await?)
    }

    /// Send what a support function returned, once its transaction has committed. The reply
    /// does not wait for it, and a failed one is only logged.
    ///
    /// # Errors
    ///
    /// [`FlowError::Unavailable`] without [`with_mailer`](Self::with_mailer).
    pub fn send_notice(&self, notice: Notice) -> Result<(), FlowError> {
        self.send_behind_the_reply(notice.0)
    }
}

async fn end_all(conn: &mut PgConnection, account: Uuid, reason: &str) -> Result<Vec<Uuid>, Stop> {
    apply(conn, account, SessionEffect::EndAll { reason }).await
}

/// The sessions ended.
async fn apply(
    conn: &mut PgConnection,
    account: Uuid,
    effect: SessionEffect<'_>,
) -> Result<Vec<Uuid>, Stop> {
    let change = change_security(conn, account, effect)
        .await?
        .ok_or(AuthError::UserNotFound)?;
    Ok(change.sessions_ended)
}
