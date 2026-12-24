//! A Google link on an account: adding it in a session, showing it and removing it.

use chrono::{DateTime, Utc};
use underlay_core::Uuid;

use super::action_proofs::Action;
use super::factor_setup::Grounds;
use super::google::{already_connected, insert_link, GoogleCallback, GoogleStart, Link, Shown};
use super::live::Enrolled;
use super::product::AccountProduct;
use super::refusal::{refused, with_retry, Stop};
use super::removed::{move_to_removed, RemovedBecause};
use super::second_step::{invalid, Kept, Waiting};
use super::security::SessionEffect;
use super::service::{AccountTx, Accounts, LockedAccount};
use super::types::{AccountChange, Caller, FlowError, Method, Purpose};

/// The Google account linked to an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleLink {
    /// Its address when it was last used, to show the person. `None` if Google did not mark
    /// one verified. It need not be the account's.
    pub address: Option<String>,
    pub linked_at: DateTime<Utc>,
}

/// What a link started with, for its second half.
struct Started {
    version: Option<(Uuid, i32)>,
    by: Option<Method>,
}

fn adding(account: Uuid, session: Uuid) -> Action<'static> {
    Action {
        account,
        session,
        purpose: &Purpose::GoogleAdd,
        target: None,
    }
}

impl<P: AccountProduct> Accounts<P> {
    /// Start linking a Google account to this one. `cookie` is as for
    /// [`google_start`](Self::google_start).
    ///
    /// The address must be verified, and the sign-in at most 15 minutes old, unless an
    /// action proof for `google_add` comes with it. This uses the proof up.
    ///
    /// # Errors
    ///
    /// `auth.oauth_already_connected`, `auth.email_not_verified`,
    /// `auth.recent_sign_in_required`, `auth.mfa_required`,
    /// `auth.sensitive_action.proof_invalid`, `auth.forbidden` if the policy does not allow
    /// Google, the session refusals and those for an account that is not active.
    /// `auth.bad_request` without [`with_google`](Self::with_google).
    /// [`FlowError::Unavailable`].
    pub async fn add_google_start(
        &self,
        account: Uuid,
        session: Uuid,
        proof: Option<Uuid>,
        cookie: Option<&str>,
    ) -> Result<GoogleStart, FlowError> {
        self.google()?;
        let grounds = proof.map_or(Grounds::FreshSignIn, Grounds::Proof);
        with_retry!(self.try_start_link(&adding(account, session), grounds, cookie))
    }

    async fn try_start_link(
        &self,
        action: &Action<'_>,
        grounds: Grounds,
        cookie: Option<&str>,
    ) -> Result<GoogleStart, Stop> {
        let mut tx = self.open().await?;
        let (locked, by) = self.may_link(&mut tx, action, grounds).await?;
        let of = Some((action.session, &locked));
        let kept = Kept {
            by,
            ..Kept::default()
        };
        let start = self
            .send_to_google(&mut tx, cookie, of, Waiting::GoogleAdd, kept)
            .await?;
        tx.commit().await?;
        Ok(start)
    }

    /// Lock the account, and refuse unless this session may link a Google account to it now.
    async fn may_link(
        &self,
        tx: &mut AccountTx,
        action: &Action<'_>,
        grounds: Grounds,
    ) -> Result<(LockedAccount, Option<Method>), Stop> {
        let account = action.account;
        let locked = self.lock_with_session(tx, account, action.session).await?;
        if !locked.address_verified {
            return Err(refused("auth.email_not_verified", "add_method").into());
        }
        let (_, policy) = self.policy(tx, account).await?;
        if !policy.google {
            return Err(refused("auth.forbidden", "method_not_allowed").into());
        }
        if Link::of(tx, account).await?.is_some() {
            return Err(already_connected("account_has_a_link").into());
        }
        let enrolled = Enrolled::read(tx, account).await?;
        let by = self
            .check_grounds(tx, action, &policy, &enrolled, grounds)
            .await?;
        Ok((locked, by))
    }

    /// Link the Google account, with what Google sent back. It takes the browser and the
    /// session that started. The sessions stay, and the person is sent a message.
    ///
    /// The Google address need not be the account's, and verifies nothing.
    ///
    /// # Errors
    ///
    /// `auth.challenge_invalid`, also from another browser or session, or if the account
    /// changed since. `auth.oauth_access_denied`, `auth.oauth_error`.
    /// `auth.oauth_already_connected` if this account has a link, or another account has
    /// this Google account. Otherwise as [`add_google_start`](Self::add_google_start).
    /// After any of them the person starts again.
    pub async fn add_google_finish(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        callback: &GoogleCallback<'_>,
    ) -> Result<(), FlowError> {
        let of = Some((session, account));
        let (shown, version, kept) = self
            .back_from_google(callback, of, Waiting::GoogleAdd)
            .await?;
        let started = Started {
            version,
            by: kept.by,
        };
        let action = adding(account, session);
        let address = with_retry!(self.try_link(caller, &action, &started, &shown))?;
        self.tell_of_link(account, address)
    }

    /// Where to send the message.
    async fn try_link(
        &self,
        caller: &Caller,
        action: &Action<'_>,
        started: &Started,
        shown: &Shown,
    ) -> Result<String, Stop> {
        let mut tx = self.open().await?;
        let grounds = Grounds::Started(started.by);
        let (locked, _) = self.may_link(&mut tx, action, grounds).await?;
        if started.version != locked.version() {
            return Err(invalid("proof_out_of_date").into());
        }
        if insert_link(self.google()?, &mut tx, locked.id, shown)
            .await?
            .is_none()
        {
            return Err(already_connected("linked_to_another_account").into());
        }
        let added = AccountChange::MethodAdded(Method::Google);
        self.report(&mut tx, caller, locked.id, added).await?;
        tx.commit().await?;
        Ok(locked.address)
    }

    /// The Google account linked to an account, if there is one.
    ///
    /// # Errors
    ///
    /// `auth.bad_request` without [`with_google`](Self::with_google).
    /// [`FlowError::Unavailable`], also if the key does not open the stored address.
    pub async fn google_status(&self, account: Uuid) -> Result<Option<GoogleLink>, FlowError> {
        let google = self.google()?;
        let found: Option<(Option<String>, DateTime<Utc>)> = sqlx::query_as(
            "SELECT u.provider_verified_email, c.created_at \
             FROM auth.credential AS c JOIN auth.users AS u ON u.id = c.user_id \
             WHERE c.user_id = $1 AND c.type = 'oauth_google'",
        )
        .bind(account.into_inner())
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        let Some((stored, linked_at)) = found else {
            return Ok(None);
        };
        let address = match stored {
            Some(stored) => google.open_address(&stored).map_err(Stop::from)?,
            None => None,
        };
        Ok(Some(GoogleLink { address, linked_at }))
    }

    /// Remove the Google link. `proof` is an action proof for `google_remove`, which this
    /// uses up.
    ///
    /// The sessions stay, everything proved so far is out of date, and the person is sent a
    /// message. It works without [`with_google`](Self::with_google).
    ///
    /// # Errors
    ///
    /// `auth.oauth_not_connected`. `auth.sign_in_method.last_method` if nothing else on the
    /// account signs the person in. Both leave the proof usable. Those of
    /// [`claim_proof`](Self::claim_proof), the session refusals, or
    /// [`FlowError::Unavailable`].
    pub async fn remove_google(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Uuid,
    ) -> Result<(), FlowError> {
        // Before anything is committed: without a mailer the person would not be told.
        self.parts()?;
        let address = with_retry!(self.try_remove_google(caller, account, session, proof))?;
        self.tell_of_removal(account, Some(address), Method::Google)
    }

    /// Where to send the message.
    async fn try_remove_google(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Uuid,
    ) -> Result<String, Stop> {
        let not_connected = || refused("auth.oauth_not_connected", "no_link");
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        let link = Link::of(&mut tx, account)
            .await?
            .ok_or_else(not_connected)?;
        let action = Action {
            account,
            session,
            purpose: &Purpose::GoogleRemove,
            target: None,
        };
        self.claim(&mut tx, &action, proof).await?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        let mut enrolled = Enrolled::read(&mut tx, account).await?;
        enrolled.google.clear();
        if !enrolled.have_way_in(&policy) {
            return Err(refused("auth.sign_in_method.last_method", "no_way_in_left").into());
        }
        let because = RemovedBecause::Removed;
        if !move_to_removed(&mut tx, account, link.credential, because).await? {
            return Err(not_connected().into());
        }
        sqlx::query("UPDATE auth.users SET provider_verified_email = NULL WHERE id = $1")
            .bind(account.into_inner())
            .execute(&mut *tx)
            .await?;
        self.removed(tx, caller, account, SessionEffect::Keep, Method::Google)
            .await?;
        Ok(locked.address)
    }
}
