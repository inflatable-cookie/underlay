//! Adding, renaming and removing passkeys.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use sqlx::{types::Json, PgConnection};
use underlay_core::{RawUuid, Uuid};
use webauthn_rs::prelude::{CreationChallengeResponse, RegisterPublicKeyCredential};
use webauthn_rs_proto::ResidentKeyRequirement;

use super::action_proofs::Action;
use super::authenticator_setup::{keeps_raise, may_be_without};
use super::factor_setup::{FactorAdded, Grounds, NewFactor};
use super::live::{passkey_is_second_factor, Enrolled};
use super::passkeys::{passkey_ids, passkey_refused, to_store, PasskeyAsked};
use super::product::AccountProduct;
use super::refusal::{refused, with_retry, Stop};
use super::removed::{move_to_removed, RemovedBecause};
use super::second_step::{invalid, Kept, NewChallenge, Owner, Taken, Waiting};
use super::security::SessionEffect;
use super::service::{AccountTx, Accounts, LockedAccount};
use super::types::{Caller, FlowError, Method, Purpose};
use crate::webauthn::{StoredPasskey, WebAuthnService};

const LONGEST_NAME: usize = 100;

/// What to pass to `navigator.credentials.create()`.
#[derive(Debug)]
pub struct PasskeyCreation {
    /// Send it back with the new passkey.
    pub challenge_id: Uuid,
    pub options: CreationChallengeResponse,
    pub expires_at: DateTime<Utc>,
}

/// A passkey that is now on the account.
#[derive(Debug)]
pub struct PasskeyAdded {
    /// The ID of its row in `auth.credential`, to rename or remove it by.
    pub passkey: Uuid,
    pub added: FactorAdded,
}

/// The label to store, which is null for none.
fn label(name: Option<&str>) -> Result<Option<&str>, FlowError> {
    let name = name.map(str::trim).filter(|name| !name.is_empty());
    match name {
        Some(name) if name.chars().count() > LONGEST_NAME || name.contains(char::is_control) => {
            Err(refused("auth.bad_request", "name_does_not_fit"))
        }
        name => Ok(name),
    }
}

impl<P: AccountProduct> Accounts<P> {
    /// Start adding a passkey in a session. It replaces one that this session started and
    /// did not finish.
    ///
    /// The address must be verified, and the sign-in fresh, unless an action proof for
    /// `passkey_add` comes with it. That is used up here.
    ///
    /// # Errors
    ///
    /// `auth.forbidden` also from a site that is not on the list. Otherwise those of
    /// [`add_factor_in_session`](Self::add_factor_in_session).
    pub async fn add_passkey_start(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Option<Uuid>,
    ) -> Result<PasskeyCreation, FlowError> {
        // Now, not at the finish: without a mailer the person would not be told.
        self.parts()?;
        with_retry!(self.try_add_start(caller, account, session, proof))
    }

    async fn try_add_start(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        proof: Option<Uuid>,
    ) -> Result<PasskeyCreation, Stop> {
        let origin = self.starting_site(caller)?;
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        let grounds = proof.map_or(Grounds::FreshSignIn, Grounds::Proof);
        let factor = NewFactor::Passkey;
        let by = self
            .may_add(&mut tx, caller, account, session, factor, grounds)
            .await?;
        let asked = PasskeyAsked {
            origin,
            ..PasskeyAsked::default()
        };
        let owner = Owner::Session(session);
        let creation = self
            .ask_for_new(&mut tx, owner, &locked, by, asked, None)
            .await?;
        tx.commit().await?;
        Ok(creation)
    }

    /// Store the new passkey under this name, if it has one. It raises the session and
    /// closes the set-up window where the policy counts a passkey as a second factor, and
    /// sends the person a message.
    ///
    /// # Errors
    ///
    /// `auth.passkey_registration_failed` if it does not check out, or is on any account
    /// already. `auth.challenge_invalid` if the challenge is missing, old, used, replaced,
    /// or from another account, session or site, or the account changed since.
    /// `auth.mfa_required` if a second factor was added since that asks for more.
    /// `auth.bad_request` for a name over 100 characters, which leaves the challenge
    /// usable. Otherwise as [`add_passkey_start`](Self::add_passkey_start).
    pub async fn add_passkey_finish(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        challenge_id: Uuid,
        created: &RegisterPublicKeyCredential,
        name: Option<&str>,
    ) -> Result<PasskeyAdded, FlowError> {
        let name = label(name)?;
        let owner = Owner::Session(session);
        let (taken, passkey) = self
            .new_passkey(caller, owner, challenge_id, Some(account), created)
            .await?;
        with_retry!(self.try_add(caller, account, session, &taken, &passkey, name))
    }

    async fn try_add(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        taken: &Taken,
        passkey: &StoredPasskey,
        name: Option<&str>,
    ) -> Result<PasskeyAdded, Stop> {
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        if taken.account != locked.version() {
            return Err(invalid("account_changed").into());
        }
        let grounds = Grounds::Started(taken.by);
        let factor = NewFactor::Passkey;
        self.may_add(&mut tx, caller, account, session, factor, grounds)
            .await?;
        self.keep(tx, account, passkey, name).await
    }

    /// Start adding a passkey for a sign-in that waits for a first second factor. The time
    /// that sign-in has does not start again.
    ///
    /// # Errors
    ///
    /// `auth.forbidden` also from a site that is not on the list. Otherwise those of
    /// [`add_factor_at_sign_in`](Self::add_factor_at_sign_in).
    pub async fn add_passkey_at_sign_in_start(
        &self,
        caller: &Caller,
        setup_state_id: Uuid,
    ) -> Result<PasskeyCreation, FlowError> {
        with_retry!(self.try_add_at_sign_in_start(caller, setup_state_id))
    }

    async fn try_add_at_sign_in_start(
        &self,
        caller: &Caller,
        setup: Uuid,
    ) -> Result<PasskeyCreation, Stop> {
        let origin = self.starting_site(caller)?;
        let mut tx = self.open().await?;
        let claimed = self
            .may_add_first(&mut tx, caller, setup, NewFactor::Passkey)
            .await?;
        let (locked, expires_at) = (claimed.locked, Some(claimed.expires_at));
        // It goes back as it was, for the finish or for an authenticator instead.
        let same = NewChallenge {
            id: setup,
            waiting: Waiting::FactorSetup,
            kept: claimed.kept,
            expires_at,
        };
        let owner = Owner::Browser(caller);
        self.insert_challenge(&mut tx, owner, locked.version(), &same)
            .await?;
        let asked = PasskeyAsked {
            origin,
            setup: Some(setup),
            ..PasskeyAsked::default()
        };
        let creation = self
            .ask_for_new(&mut tx, owner, &locked, None, asked, expires_at)
            .await?;
        tx.commit().await?;
        Ok(creation)
    }

    /// Store the new passkey, and finish the sign-in. `challenge_id` is the one from
    /// [`add_passkey_at_sign_in_start`](Self::add_passkey_at_sign_in_start).
    ///
    /// # Errors
    ///
    /// As [`add_passkey_finish`](Self::add_passkey_finish) and
    /// [`add_passkey_at_sign_in_start`](Self::add_passkey_at_sign_in_start). After a
    /// refusal the sign-in still waits, so start the passkey again.
    pub async fn add_passkey_at_sign_in_finish(
        &self,
        caller: &Caller,
        challenge_id: Uuid,
        created: &RegisterPublicKeyCredential,
        name: Option<&str>,
    ) -> Result<PasskeyAdded, FlowError> {
        let name = label(name)?;
        let owner = Owner::Browser(caller);
        let (taken, passkey) = self
            .new_passkey(caller, owner, challenge_id, None, created)
            .await?;
        let setup = taken
            .asked
            .setup
            .ok_or_else(|| invalid("not_for_a_sign_in"))?;
        with_retry!(self.try_add_at_sign_in(caller, setup, &passkey, name))
    }

    async fn try_add_at_sign_in(
        &self,
        caller: &Caller,
        setup: Uuid,
        passkey: &StoredPasskey,
        name: Option<&str>,
    ) -> Result<PasskeyAdded, Stop> {
        let mut tx = self.open().await?;
        let claimed = self
            .may_add_first(&mut tx, caller, setup, NewFactor::Passkey)
            .await?;
        self.keep(tx, claimed.locked.id, passkey, name).await
    }

    async fn ask_for_new(
        &self,
        conn: &mut PgConnection,
        owner: Owner<'_>,
        locked: &LockedAccount,
        by: Option<Method>,
        mut asked: PasskeyAsked,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<PasskeyCreation, Stop> {
        self.forget_challenges(conn, owner, locked.id, Waiting::PasskeyAdd)
            .await?;
        // So the browser does not offer an authenticator that is on the account already.
        let there = passkey_ids(conn, locked.id).await?;
        let there = there
            .iter()
            .filter_map(|id| URL_SAFE_NO_PAD.decode(id).ok())
            .map(Into::into)
            .collect();
        let (mut options, state) = self
            .passkey_service()?
            .start_passkey_registration(locked.id, &locked.address, &locked.address, Some(there))
            .map_err(passkey_refused)?;
        if self.settings.require_discoverable_passkeys() {
            if let Some(selection) = &mut options.public_key.authenticator_selection {
                selection.resident_key = Some(ResidentKeyRequirement::Required);
                selection.require_resident_key = true;
            }
        }
        asked.state = WebAuthnService::encode_registration_state(&state)?;
        let challenge = NewChallenge {
            id: RawUuid::new_v4().into(),
            waiting: Waiting::PasskeyAdd,
            kept: Kept {
                by,
                passkey: Some(asked),
                ..Kept::default()
            },
            expires_at,
        };
        let expires_at = self
            .insert_challenge(conn, owner, locked.version(), &challenge)
            .await?;
        Ok(PasskeyCreation {
            challenge_id: challenge.id,
            options,
            expires_at,
        })
    }

    /// Use the challenge up and check what the browser made for it.
    async fn new_passkey(
        &self,
        caller: &Caller,
        owner: Owner<'_>,
        id: Uuid,
        account: Option<Uuid>,
        created: &RegisterPublicKeyCredential,
    ) -> Result<(Taken, StoredPasskey), FlowError> {
        let service = self.passkey_service()?;
        let taken = self
            .take_challenge(owner, id, account, Waiting::PasskeyAdd)
            .await?;
        if !self.same_site(caller, &taken.asked, &created.response.client_data_json)? {
            return Err(invalid("another_site"));
        }
        let passkey = WebAuthnService::decode_registration_state(&taken.asked.state)
            .and_then(|state| service.finish_passkey_registration(&state, created))
            .and_then(|passkey| service.stored_passkey_from_passkey(&passkey))
            .map_err(passkey_refused)?;
        Ok((taken, passkey))
    }

    /// Store the passkey and finish. `tx` knows that it is adding one.
    async fn keep(
        &self,
        mut tx: AccountTx,
        account: Uuid,
        passkey: &StoredPasskey,
        name: Option<&str>,
    ) -> Result<PasskeyAdded, Stop> {
        let id = Uuid::new_v7();
        // The unique index decides, also between two requests at once.
        let stored = sqlx::query(
            "INSERT INTO auth.credential \
                 (id, user_id, type, secret_encrypted, metadata, verified, display_name) \
             VALUES ($1, $2, 'passkey', $3, $4, TRUE, $5) ON CONFLICT DO NOTHING",
        )
        .bind(id.into_inner())
        .bind(account.into_inner())
        .bind(to_store(passkey)?)
        .bind(Json(
            WebAuthnService::credential_metadata_from_stored_passkey(passkey),
        ))
        .bind(name)
        .execute(&mut *tx)
        .await?;
        if stored.rows_affected() == 0 {
            return Err(refused("auth.passkey_registration_failed", "already_registered").into());
        }
        let added = self.added(tx, id).await?;
        Ok(PasskeyAdded { passkey: id, added })
    }

    /// Change the person's label for a passkey. `None` or empty text takes it away.
    ///
    /// # Errors
    ///
    /// `auth.passkey_credential_not_found` if it is not on the account.
    /// `auth.bad_request` for a name over 100 characters. The session refusals, those for
    /// an account that is not active, or [`FlowError::Unavailable`].
    pub async fn rename_passkey(
        &self,
        account: Uuid,
        session: Uuid,
        passkey: Uuid,
        name: Option<&str>,
    ) -> Result<(), FlowError> {
        let name = label(name)?;
        with_retry!(self.try_rename(account, session, passkey, name))
    }

    async fn try_rename(
        &self,
        account: Uuid,
        session: Uuid,
        passkey: Uuid,
        name: Option<&str>,
    ) -> Result<(), Stop> {
        let mut tx = self.open().await?;
        self.lock_with_session(&mut tx, account, session).await?;
        let renamed = sqlx::query(
            "UPDATE auth.credential SET display_name = $3, updated_at = clock_timestamp() \
             WHERE id = $1 AND user_id = $2 AND type = 'passkey' AND verified",
        )
        .bind(passkey.into_inner())
        .bind(account.into_inner())
        .bind(name)
        .execute(&mut *tx)
        .await?;
        if renamed.rows_affected() == 0 {
            return Err(refused(
                "auth.passkey_credential_not_found",
                "passkey_not_on_account",
            )
            .into());
        }
        tx.commit().await
    }

    /// Remove a passkey. `proof` is an action proof for `passkey_remove`, with the
    /// passkey's ID as its target. This uses it up.
    ///
    /// It puts everything proved so far out of date and sends the person a message. Where
    /// the policy counts a passkey as a second factor, it also makes the other sessions
    /// basic, and this one if no second factor is left.
    ///
    /// If the passkey is not on this account, it succeeds, changes nothing and leaves the
    /// proof usable.
    ///
    /// # Errors
    ///
    /// `auth.last_mfa_factor` if the policy needs a second factor and nothing else on the
    /// account can be it. `auth.sign_in_method.last_method` if nothing else on it signs the
    /// person in. Both leave the proof usable. Those of
    /// [`claim_proof`](Self::claim_proof), the session refusals, or
    /// [`FlowError::Unavailable`].
    pub async fn remove_passkey(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        passkey: Uuid,
        proof: Uuid,
    ) -> Result<(), FlowError> {
        // Before anything is committed: without a mailer the person would not be told.
        self.parts()?;
        let address =
            with_retry!(self.try_remove_passkey(caller, account, session, passkey, proof))?;
        self.tell_of_removal(account, address, Method::Passkey)
    }

    /// Where to send the message, or `None` if there was nothing to remove.
    async fn try_remove_passkey(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        passkey: Uuid,
        proof: Uuid,
    ) -> Result<Option<String>, Stop> {
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        let mut enrolled = Enrolled::read(&mut tx, account).await?;
        if !enrolled.passkeys.contains(&passkey) {
            return Ok(None);
        }
        let action = Action {
            account,
            session,
            purpose: &Purpose::PasskeyRemove,
            target: Some(&passkey.to_string()),
        };
        self.claim(&mut tx, &action, proof).await?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        enrolled.passkeys.retain(|other| *other != passkey);
        if !may_be_without(&policy, &enrolled) {
            return Err(refused("auth.last_mfa_factor", "policy_needs_second_factor").into());
        }
        if !enrolled.have_way_in(&policy) {
            return Err(refused("auth.sign_in_method.last_method", "no_way_in_left").into());
        }
        if !move_to_removed(&mut tx, account, passkey, RemovedBecause::Removed).await? {
            return Ok(None);
        }
        let effect = if passkey_is_second_factor(&policy) {
            SessionEffect::Lower {
                except: keeps_raise(&policy, &enrolled).then_some(session),
            }
        } else {
            SessionEffect::Keep
        };
        self.removed(tx, caller, account, effect, Method::Passkey)
            .await?;
        Ok(Some(locked.address))
    }
}
