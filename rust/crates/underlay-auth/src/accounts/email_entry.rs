//! Signing in with an emailed code, with or without an account.

use sqlx::PgConnection;
use underlay_core::Uuid;

use super::address::account_holding;
use super::authenticator::Used;
use super::codes::{code_refused, CheckedCode};
use super::product::AccountProduct;
use super::proofs::{AuthenticatorProof, EmailedCode, SignInProofs};
use super::public_codes::claim_for_address;
use super::refusal::{refused, with_retry, Stop};
use super::service::{AccountTx, Accounts, LockedAccount};
use super::start::NewSession;
use super::types::{
    AuthOutcome, Caller, FlowError, Method, PendingCode, ProvedIdentity, Purpose, SignedIn,
};
use crate::AuthError;

fn refuse(reason: &'static str) -> FlowError {
    code_refused(&Purpose::Entry, reason)
}

impl<P: AccountProduct> Accounts<P> {
    /// Send a code to an address, to sign in or to create an account.
    ///
    /// It never looks for an account, so the reply is the same for every address. It
    /// does not wait for the send. `resend` is the attempt being replaced.
    ///
    /// # Errors
    ///
    /// `auth.rate_limited`, `auth.bad_request` for text that is not an address, or
    /// [`FlowError::Unavailable`].
    pub async fn email_entry_start(
        &self,
        caller: &Caller,
        address: &str,
        resend: Option<Uuid>,
    ) -> Result<PendingCode, FlowError> {
        self.start_for_address(caller, &Purpose::Entry, address, resend)
            .await
    }

    /// Sign in with the code, creating the account if the address has none.
    ///
    /// `second` is an authenticator or recovery code. Send it only after
    /// `auth.2fa_required`, together with the same emailed code. `answers` go to the
    /// product's [`may_create`](AccountProduct::may_create) and
    /// [`created`](AccountProduct::created), which run only for a new account.
    ///
    /// Everything happens in one transaction. After any error nothing is left behind,
    /// and the emailed code still works until it expires or its guesses run out.
    ///
    /// If nobody had proved the account's address, this does. Whatever was added
    /// before then is removed, and [`SignedIn::first_proof`] says what.
    ///
    /// # Errors
    ///
    /// `auth.email_entry.invalid` for a code that does not work, and for an account
    /// that may not sign in this way. After a correct code: `auth.2fa_required`,
    /// `auth.2fa_invalid`, `auth.rate_limited` for too many authenticator codes, and
    /// [`FlowError::Product`] if the product refuses a new account.
    /// `auth.rate_limited` for too many guesses from one IP.
    /// [`FlowError::Unavailable`], also if `created` or `signed_in` fails.
    pub async fn email_entry_finish(
        &self,
        caller: &Caller,
        attempt_id: Uuid,
        code: &str,
        second: Option<&str>,
        answers: Option<&P::SignUp>,
    ) -> Result<SignedIn, FlowError> {
        let checked = self
            .check_attempt(caller, attempt_id, &Purpose::Entry, code)
            .await?;
        let entered = self.enter(caller, &checked, second, answers).await;
        if let Err(FlowError::Refused(refusal)) = &entered {
            tracing::warn!(
                request_id = %caller.request_id,
                code = refusal.code,
                reason = refusal.reason,
                "email entry was refused after a correct code"
            );
        }
        entered
    }

    /// Everything after a correct code.
    async fn enter(
        &self,
        caller: &Caller,
        checked: &CheckedCode,
        second: Option<&str>,
        answers: Option<&P::SignUp>,
    ) -> Result<SignedIn, FlowError> {
        // Whose address it is can change until something is locked. Then start again,
        // once.
        for _ in 0..2 {
            let account = {
                let mut conn = self.pool.acquire().await.map_err(Stop::from)?;
                account_holding(&mut conn, &checked.address)
                    .await
                    .map_err(Stop::from)?
            };
            let entered = match (account, second) {
                (Some(account), second) => {
                    if second.is_some() {
                        // An account that has gone, or an address that has moved, is
                        // dealt with by starting again. Nothing is counted for it.
                        if !with_retry!(self.may_enter(checked, account))? {
                            continue;
                        }
                        self.count_authenticator_guess(account).await?;
                    }
                    with_retry!(self.try_enter(caller, checked, account, second))?
                }
                (None, Some(_)) => return Err(refused("auth.2fa_invalid", "no_authenticator")),
                (None, None) => with_retry!(self.try_create(caller, checked, answers))?,
            };
            if let Some(signed_in) = entered {
                return Ok(signed_in);
            }
        }
        Err(refuse("address_moved"))
    }

    /// Someone who may not sign in this way hears the usual refusal, whatever their
    /// second code is and however many were tried. It comes before the guess is counted,
    /// so a mailbox that does not open the account cannot use its guesses up.
    ///
    /// `false` if the account has gone or the address has moved. Then nothing is counted:
    /// the caller starts again with whoever has the address now.
    async fn may_enter(&self, checked: &CheckedCode, account: Uuid) -> Result<bool, Stop> {
        let mut tx = self.open().await?;
        let locked = LockedAccount::lock(&mut tx, account).await?;
        let Some(locked) = locked.filter(|locked| locked.address == checked.address) else {
            return Ok(false);
        };
        locked
            .check_status()
            .map_err(|(_, reason)| refuse(reason))?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        if !policy.email_entry {
            return Err(refuse("method_not_allowed").into());
        }
        Ok(true)
    }

    /// `None` if the address is no longer this account's.
    async fn try_enter(
        &self,
        caller: &Caller,
        checked: &CheckedCode,
        account: Uuid,
        second: Option<&str>,
    ) -> Result<Option<SignedIn>, Stop> {
        let mut tx = self.open().await?;
        let Some(locked) = LockedAccount::lock(&mut tx, account)
            .await?
            .filter(|locked| locked.address == checked.address)
        else {
            return Ok(None);
        };
        claim_for_address(&mut tx, checked).await?;
        let used = match second {
            None => None,
            Some(typed) => Some(self.use_authenticator(&mut tx, account, typed).await?),
        };
        let signed_in = self
            .start(
                &mut tx,
                NewSession {
                    caller: caller.clone(),
                    account,
                    // The claim above is what a change to the account would have closed.
                    security_version: Some(locked.security_version),
                    proofs: entry_proofs(checked, used.map(Used::proof)),
                    second_factor_requested: false,
                    auth_outcome: AuthOutcome::Signin,
                },
                true,
            )
            .await?;
        if let Some(used) = used {
            self.tell_of_recovery_code(&mut tx, &locked, used).await?;
        }
        tx.commit().await?;
        Ok(Some(signed_in))
    }

    /// `None` if the address has an account after all.
    async fn try_create(
        &self,
        caller: &Caller,
        checked: &CheckedCode,
        answers: Option<&P::SignUp>,
    ) -> Result<Option<SignedIn>, Stop> {
        let who = ProvedIdentity {
            email: checked.address.clone(),
            method: Method::EmailCode,
            display_name: None,
        };
        let Some((mut tx, account)) = self.insert_account(&who, answers).await? else {
            return Ok(None);
        };
        claim_for_address(&mut tx, checked).await?;
        let security_version = self.tell_created(&mut tx, account, &who, answers).await?;
        let signed_in = self
            .start(
                &mut tx,
                NewSession {
                    caller: caller.clone(),
                    account,
                    security_version: Some(security_version),
                    proofs: entry_proofs(checked, None),
                    second_factor_requested: false,
                    auth_outcome: AuthOutcome::Signup,
                },
                true,
            )
            .await?;
        tx.commit().await?;
        Ok(Some(signed_in))
    }

    /// Ask the product, and add an account with this address, verified. `None` if the
    /// address has one after all. The rest of the transaction claims the proof and calls
    /// [`tell_created`](Self::tell_created).
    pub(super) async fn insert_account(
        &self,
        who: &ProvedIdentity,
        answers: Option<&P::SignUp>,
    ) -> Result<Option<(AccountTx, Uuid)>, Stop> {
        let mut tx = self.open().await?;
        if let Err(refusal) = self.product.may_create(&mut tx, who, answers).await {
            drop(tx);
            // The product may have refused because another request has just used up an
            // invitation to create this account.
            let mut conn = self.pool.acquire().await?;
            return match account_holding(&mut conn, &who.email).await? {
                Some(_) => Ok(None),
                None => Err(FlowError::Product(refusal).into()),
            };
        }
        let account = Uuid::new_v7();
        // It waits for another request that is creating the same account, and then does
        // nothing.
        let made = sqlx::query(
            r#"
            INSERT INTO auth.users (id, email, email_verified_at)
            VALUES ($1, $2, clock_timestamp())
            ON CONFLICT (lower(email COLLATE "C")) DO NOTHING
            "#,
        )
        .bind(account.into_inner())
        .bind(&who.email)
        .execute(&mut *tx)
        .await?;
        Ok((made.rows_affected() == 1).then_some((tx, account)))
    }

    /// Let the product fill the account in. Returns its version, which giving it roles may
    /// have raised.
    pub(super) async fn tell_created(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        who: &ProvedIdentity,
        answers: Option<&P::SignUp>,
    ) -> Result<i32, Stop> {
        self.product
            .created(conn, account, who, answers)
            .await
            .map_err(FlowError::Unavailable)?;
        version_now(conn, account).await
    }
}

/// The version of an account this transaction has locked or added.
pub(super) async fn version_now(conn: &mut PgConnection, account: Uuid) -> Result<i32, Stop> {
    let locked = LockedAccount::lock(conn, account).await?;
    Ok(locked.ok_or(AuthError::UserNotFound)?.security_version)
}

fn entry_proofs(checked: &CheckedCode, second: Option<AuthenticatorProof>) -> SignInProofs {
    SignInProofs::EmailCode {
        code: EmailedCode {
            address: checked.address.clone(),
            id: Some(checked.id),
        },
        second,
    }
}
