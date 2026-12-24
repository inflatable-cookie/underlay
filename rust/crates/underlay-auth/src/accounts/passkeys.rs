//! Asking a passkey for an answer and checking it: to sign in, confirm an action or raise
//! a session.
//!
//! A challenge belongs to the site that started it. Any answer uses it up, before anything
//! about the answer is known, and the signature is checked before a lock is taken.

use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{types::Json, PgConnection};
use underlay_core::{RawUuid, Uuid};
use url::Url;
use webauthn_rs::prelude::{
    AuthenticationResult, Passkey, PublicKeyCredential, RequestChallengeResponse,
};
use webauthn_rs_proto::{AllowCredentials, CollectedClientData, Mediation};

use super::action_proofs::{check_action, Action, ActionProof};
use super::limits::source;
use super::live::Enrolled;
use super::product::AccountProduct;
use super::proofs::{fold_address, RaiseProof, SignInProofs};
use super::raise::Raise;
use super::refresh::RenewedSession;
use super::refusal::{refused, with_retry, Stop};
use super::second_step::{invalid, Kept, NewChallenge, Owner, Waiting};
use super::service::{AccountTx, Accounts, LockedAccount};
use super::start::NewSession;
use super::types::{AuthOutcome, Caller, FlowError, Method, SignedIn};
use crate::webauthn::{StoredPasskey, WebAuthnService};
use crate::AuthError;

/// Bits of the flags byte in what an authenticator signs.
const BACKUP_ELIGIBLE: u8 = 0x08;
const BACKED_UP: u8 = 0x10;

/// What to pass to `navigator.credentials.get()`.
#[derive(Debug)]
pub struct PasskeyChallenge {
    /// Send it back with the answer.
    pub challenge_id: Uuid,
    pub options: RequestChallengeResponse,
    pub expires_at: DateTime<Utc>,
}

/// What a passkey challenge keeps in `auth.state.state`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct PasskeyAsked {
    /// The site that started it.
    pub origin: String,
    /// The `webauthn` module's own state, with the challenge in it.
    pub state: String,
    /// Whether a sign-in named an address. Without one, the passkey says whose it is.
    pub addressed: bool,
    /// The purpose and target to confirm.
    pub action: Option<(String, Option<String>)>,
    /// The sign-in a new passkey would finish.
    pub setup: Option<Uuid>,
}

/// A passkey row, read without a lock.
struct Found {
    credential: Uuid,
    account: Uuid,
    security_version: i32,
    stored: String,
}

impl Found {
    fn passkey(&self, service: &WebAuthnService) -> Result<Passkey, AuthError> {
        service.passkey_from_stored_passkey(&read_stored(&self.stored)?)
    }

    /// Whether the answer names its owner, if it names anyone.
    fn is_named_by(&self, answer: &PublicKeyCredential) -> Option<bool> {
        let named = answer.response.user_handle.as_deref()?;
        Some(named == self.account.into_inner().as_bytes())
    }
}

/// A passkey whose signature was right.
struct Answered {
    credential: Uuid,
    account: Uuid,
    /// The account's when the challenge was started, or the passkey found.
    security_version: i32,
    result: AuthenticationResult,
}

fn read_stored(stored: &str) -> Result<StoredPasskey, AuthError> {
    serde_json::from_str(stored)
        .map_err(|_| AuthError::Internal("a stored passkey cannot be read".into()))
}

fn failed(reason: &'static str) -> FlowError {
    refused("auth.passkey_authentication_failed", reason)
}

fn not_found() -> FlowError {
    refused(
        "auth.passkey_credential_not_found",
        "passkey_not_on_account",
    )
}

/// A refusal by the `webauthn` module, or a passkey it cannot read.
pub(super) fn passkey_refused(error: AuthError) -> FlowError {
    match error {
        AuthError::Internal(_) | AuthError::BadRequest(_) => FlowError::Unavailable(error),
        error => refused(error.code(), "passkey_check"),
    }
}

fn flags(answer: &PublicKeyCredential) -> u8 {
    let data = &answer.response.authenticator_data;
    data.get(32).copied().unwrap_or_default()
}

/// Whether checking gets as far as the signature. The library stops before it when the
/// passkey's backup flags do not fit, and that must not show.
fn reaches_signature(passkey: &Passkey, answer: &PublicKeyCredential) -> bool {
    let eligible = serde_json::to_value(passkey)
        .is_ok_and(|passkey| passkey["cred"]["backup_eligible"] == true);
    let flags = flags(answer);
    if eligible {
        flags & BACKUP_ELIGIBLE != 0
    } else {
        flags & BACKED_UP == 0
    }
}

/// A passkey nobody has, for an answer that cannot sign anyone in. Checking it is as much
/// work as checking a real one. Its result is never used.
fn stand_in(answer: &PublicKeyCredential) -> Result<Passkey, AuthError> {
    let flags = flags(answer);
    serde_json::from_value(json!({ "cred": {
        "cred_id": URL_SAFE_NO_PAD.encode(&answer.raw_id),
        "cred": { "type_": "ES256", "key": { "EC_EC2": {
            "curve": "SECP256R1",
            "x": "SgxUhHPgwa_iC1t_l8IxU5W2vaF7aDezGMy2omWmIYU",
            "y": "KuDJzvK8yxdkHnnT_DF4oXdHvsj9Qlf88L57mGyXPsw",
        } } },
        "counter": 0,
        "transports": null,
        "user_verified": true,
        "backup_eligible": flags & BACKUP_ELIGIBLE != 0,
        "backup_state": flags & BACKED_UP != 0,
        "registration_policy": "required",
        "extensions": {},
        "attestation": { "data": "None", "metadata": "None" },
        "attestation_format": "none",
    } }))
    .map_err(|error| AuthError::Internal(format!("no stand-in passkey: {error}")))
}

fn stored_action(action: &Action<'_>) -> (String, Option<String>) {
    let target = action.target.map(ToString::to_string);
    (action.purpose.as_str().to_string(), target)
}

impl<P: AccountProduct> Accounts<P> {
    /// Let passkeys be added and used. Give `service` every site that shares the RP ID.
    /// Changing the RP ID makes every existing passkey useless.
    ///
    /// Every request needs [`Caller::origin`]. Passkeys also need
    /// [`with_mailer`](Self::with_mailer): for its messages, and for its secret, which
    /// limits and decoys use. Without either, these flows are [`FlowError::Unavailable`].
    #[must_use]
    pub fn with_passkeys(mut self, service: WebAuthnService) -> Self {
        self.passkeys = Some(Arc::new(service));
        self
    }

    pub(super) fn passkey_service(&self) -> Result<&WebAuthnService, FlowError> {
        self.passkeys.as_deref().ok_or_else(|| {
            FlowError::Unavailable(AuthError::Internal(
                "passkeys need `Accounts::with_passkeys`".into(),
            ))
        })
    }

    /// The site a request came from, if it is on the list.
    fn site(&self, caller: &Caller) -> Result<Option<String>, FlowError> {
        let service = self.passkey_service()?;
        Ok(caller
            .origin
            .as_deref()
            .and_then(|origin| Url::parse(origin).ok())
            .map(|url| url.origin())
            .filter(|origin| {
                let listed = service.inner.get_allowed_origins();
                listed.iter().any(|url| url.origin() == *origin)
            })
            .map(|origin| origin.ascii_serialization()))
    }

    pub(super) fn starting_site(&self, caller: &Caller) -> Result<String, FlowError> {
        self.site(caller)?
            .ok_or_else(|| refused("auth.forbidden", "origin_not_allowed"))
    }

    /// Whether the request and the browser's signed data both name the site that started
    /// this. Being on the list is not enough.
    pub(super) fn same_site(
        &self,
        caller: &Caller,
        asked: &PasskeyAsked,
        client_data: &[u8],
    ) -> Result<bool, FlowError> {
        let signed = serde_json::from_slice::<CollectedClientData>(client_data).is_ok_and(|data| {
            data.origin.origin().ascii_serialization() == asked.origin
                && data.cross_origin != Some(true)
        });
        Ok(signed && self.site(caller)?.as_deref() == Some(&asked.origin))
    }

    /// Start a sign-in with a passkey. Without an address, the browser's own picker shows
    /// what it has.
    ///
    /// An address with no passkey gets a made-up one, the same every time. It is made with
    /// the secret from [`with_mailer`](Self::with_mailer), so keep that the same.
    ///
    /// # Errors
    ///
    /// `auth.forbidden` from a site that is not on the list. `auth.rate_limited`, which
    /// says nothing about the address. [`FlowError::Unavailable`].
    pub async fn passkey_start(
        &self,
        caller: &Caller,
        address: Option<&str>,
    ) -> Result<PasskeyChallenge, FlowError> {
        let origin = self.starting_site(caller)?;
        let limits = &self.parts()?.limits;
        let most = self.settings.codes().guesses_per_ip;
        let count = limits.count("ip_passkey", &[&source(caller)], most);
        self.take_public(caller, &[count]).await?;

        let mut conn = self.pool.acquire().await.map_err(Stop::from)?;
        let mut account = None;
        let mut ids = Vec::new();
        if let Some(address) = address {
            let address = fold_address(address);
            let decoy = self.decoy(&address)?;
            // Postgres cannot take a zero byte, and no address has one.
            let looked_up = if address.contains('\0') { "" } else { &address };
            let rows: Vec<(RawUuid, i32, String)> = sqlx::query_as(
                r#"
                SELECT u.id, u.security_version, c.metadata ->> 'credential_id'
                FROM auth.users AS u JOIN auth.credential AS c ON c.user_id = u.id
                WHERE lower(u.email COLLATE "C") = $1 AND c.type = 'passkey' AND c.verified
                ORDER BY c.created_at, c.id
                "#,
            )
            .bind(looked_up)
            .fetch_all(&mut *conn)
            .await
            .map_err(Stop::from)?;
            account = rows
                .first()
                .map(|(id, version, _)| ((*id).into(), *version));
            ids = rows.into_iter().map(|(_, _, id)| id).collect();
            if ids.is_empty() {
                ids.push(decoy);
            }
        }
        let asked = PasskeyAsked {
            origin,
            addressed: address.is_some(),
            ..PasskeyAsked::default()
        };
        let mut challenge = self
            .ask(
                &mut conn,
                Owner::Anyone,
                account,
                Waiting::PasskeySignIn,
                asked,
                &ids,
            )
            .await?;
        if address.is_none() {
            challenge.options.mediation = Some(Mediation::Conditional);
        }
        Ok(challenge)
    }

    /// The made-up credential ID for an address. Its length is one real authenticators
    /// use, and comes from a second hash: worked out from the ID itself, it would show
    /// which IDs are made up.
    fn decoy(&self, address: &str) -> Result<String, FlowError> {
        let limits = &self.parts()?.limits;
        let [first, ..] = limits.sign("passkey_decoy_length", &[address]);
        let length = [16, 20, 32][usize::from(first % 3)];
        let id = limits.sign("passkey_decoy", &[address]);
        Ok(URL_SAFE_NO_PAD.encode(&id[..length]))
    }

    /// Store a challenge and say what to ask the browser for. The IDs come without their
    /// transports, which a made-up one has not got.
    async fn ask(
        &self,
        conn: &mut PgConnection,
        owner: Owner<'_>,
        account: Option<(Uuid, i32)>,
        waiting: Waiting,
        mut asked: PasskeyAsked,
        ids: &[String],
    ) -> Result<PasskeyChallenge, Stop> {
        let service = self.passkey_service()?;
        // Which passkey answers is looked up at the finish, so none is stored here.
        let (mut options, state) = service.start_passkey_authentication(Vec::new())?;
        asked.state = WebAuthnService::encode_authentication_state(&state)?;
        options.public_key.allow_credentials = ids
            .iter()
            .filter_map(|id| URL_SAFE_NO_PAD.decode(id).ok())
            .map(|id| AllowCredentials {
                type_: "public-key".to_string(),
                id,
                transports: None,
            })
            .collect();
        let challenge = NewChallenge {
            id: RawUuid::new_v4().into(),
            waiting,
            kept: Kept {
                passkey: Some(asked),
                ..Kept::default()
            },
            expires_at: None,
        };
        let expires_at = self
            .insert_challenge(conn, owner, account, &challenge)
            .await?;
        Ok(PasskeyChallenge {
            challenge_id: challenge.id,
            options,
            expires_at,
        })
    }

    /// Finish a sign-in with a passkey. It needs no other step, whatever the policy.
    ///
    /// # Errors
    ///
    /// `auth.challenge_invalid` if the challenge is missing, old or used.
    /// `auth.passkey_authentication_failed` for everything else that is wrong before a
    /// valid signature, and for a policy that does not allow passkeys.
    ///
    /// Only after a valid signature: `auth.passkey_counter_regression`,
    /// `auth.account_suspended` and `auth.account_deleted`. [`FlowError::Unavailable`].
    ///
    /// Any answer uses the challenge up, so the person starts again after each of these.
    pub async fn passkey_finish(
        &self,
        caller: &Caller,
        challenge_id: Uuid,
        answer: &PublicKeyCredential,
    ) -> Result<SignedIn, FlowError> {
        let finished = match self.answered(caller, challenge_id, answer).await {
            Ok(answered) => with_retry!(self.try_passkey_sign_in(caller, &answered)),
            Err(error) => Err(error),
        };
        if let Err(error @ FlowError::Refused(_)) = &finished {
            tracing::warn!(
                request_id = %caller.request_id,
                refusal = %error,
                "a passkey sign-in was refused"
            );
        }
        finished
    }

    async fn answered(
        &self,
        caller: &Caller,
        id: Uuid,
        answer: &PublicKeyCredential,
    ) -> Result<Answered, FlowError> {
        let service = self.passkey_service()?;
        let taken = self
            .take_challenge(Owner::Anyone, id, None, Waiting::PasskeySignIn)
            .await?;
        let found = self.passkey_with_id(&answer.raw_id).await?;
        // Nothing leaves early from here to the signature: whatever is wrong with the
        // passkey, one is checked.
        let real = found
            .filter(|found| {
                let named = found.is_named_by(answer);
                if taken.asked.addressed {
                    taken.account.is_some_and(|(id, _)| id == found.account) && named != Some(false)
                } else {
                    named == Some(true)
                }
            })
            .and_then(|found| match found.passkey(service) {
                Ok(passkey) => Some((found, passkey)),
                Err(error) => {
                    tracing::error!(credential = %found.credential, %error, "a passkey is unusable");
                    None
                }
            })
            .filter(|(_, passkey)| reaches_signature(passkey, answer));
        let same_site = self.same_site(caller, &taken.asked, &answer.response.client_data_json)?;
        let passkey = match &real {
            Some((_, passkey)) => passkey.clone(),
            None => stand_in(answer).map_err(FlowError::Unavailable)?,
        };
        let result = check(service, &taken.asked, answer, passkey);
        let (found, _) = real.ok_or_else(|| failed("no_such_passkey"))?;
        if !same_site {
            return Err(failed("another_site"));
        }
        Ok(Answered {
            credential: found.credential,
            account: found.account,
            security_version: taken
                .account
                .map_or(found.security_version, |(_, version)| version),
            result: result?,
        })
    }

    async fn try_passkey_sign_in(
        &self,
        caller: &Caller,
        answered: &Answered,
    ) -> Result<SignedIn, Stop> {
        let mut tx = self.open().await?;
        let locked = LockedAccount::lock(&mut tx, answered.account).await?;
        if locked.is_none() || !self.record_use(&mut tx, answered).await? {
            return Err(failed("passkey_removed").into());
        }
        let new = NewSession {
            caller: caller.clone(),
            account: answered.account,
            security_version: Some(answered.security_version),
            proofs: SignInProofs::Passkey {
                credential: answered.credential,
            },
            second_factor_requested: false,
            auth_outcome: AuthOutcome::Signin,
        };
        let signed_in = self.start(&mut tx, new, false).await?;
        tx.commit().await?;
        Ok(signed_in)
    }

    async fn passkey_with_id(&self, id: &[u8]) -> Result<Option<Found>, FlowError> {
        let row: Option<(RawUuid, RawUuid, i32, String)> = sqlx::query_as(
            "SELECT c.id, u.id, u.security_version, c.secret_encrypted \
             FROM auth.credential AS c JOIN auth.users AS u ON u.id = c.user_id \
             WHERE c.type = 'passkey' AND c.verified AND c.metadata ->> 'credential_id' = $1",
        )
        .bind(URL_SAFE_NO_PAD.encode(id))
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        Ok(
            row.map(|(credential, account, security_version, stored)| Found {
                credential: credential.into(),
                account: account.into(),
                security_version,
                stored,
            }),
        )
    }

    /// Store the new counter, checked against the one stored now. `false` if the passkey
    /// is no longer on the account, which the caller has locked.
    async fn record_use(&self, conn: &mut PgConnection, answered: &Answered) -> Result<bool, Stop> {
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT secret_encrypted FROM auth.credential \
             WHERE id = $1 AND user_id = $2 AND type = 'passkey' AND verified FOR UPDATE",
        )
        .bind(answered.credential.into_inner())
        .bind(answered.account.into_inner())
        .fetch_optional(&mut *conn)
        .await?;
        let Some(stored) = stored else {
            return Ok(false);
        };
        let updated = self
            .passkey_service()?
            .update_stored_passkey_after_authentication(&read_stored(&stored)?, &answered.result)
            .map_err(passkey_refused)?
            .stored_passkey;
        sqlx::query(
            "UPDATE auth.credential SET secret_encrypted = $2, metadata = metadata || $3, \
                 last_used_at = clock_timestamp(), updated_at = clock_timestamp() \
             WHERE id = $1",
        )
        .bind(answered.credential.into_inner())
        .bind(to_store(&updated)?)
        .bind(Json(
            WebAuthnService::credential_metadata_from_stored_passkey(&updated),
        ))
        .execute(conn)
        .await?;
        Ok(true)
    }

    /// Ask for a passkey that confirms an action. Give the answer and the same `action` to
    /// [`prove_by_passkey_finish`](Self::prove_by_passkey_finish).
    ///
    /// # Errors
    ///
    /// `auth.forbidden` from a site that is not on the list, or if a passkey does not
    /// count here. `auth.2fa_not_set_up` if the account has none. `auth.mfa_required` from
    /// a session that has to be raised first. The session refusals, those for an account
    /// that is not active, or [`FlowError::Unavailable`].
    pub async fn prove_by_passkey_start(
        &self,
        caller: &Caller,
        action: &Action<'_>,
    ) -> Result<PasskeyChallenge, FlowError> {
        self.parts()?;
        check_action(action)?;
        with_retry!(self.try_ask(caller, action.account, action.session, Some(action)))
    }

    /// Exchange the answer for an action proof.
    ///
    /// # Errors
    ///
    /// `auth.challenge_invalid` if the challenge is missing, old, used, or for another
    /// account, session, site or action, or the account changed since.
    /// `auth.passkey_credential_not_found` if the passkey is not on the account.
    /// `auth.passkey_authentication_failed`. `auth.passkey_counter_regression`. Otherwise as
    /// [`prove_by_passkey_start`](Self::prove_by_passkey_start). Any answer uses the
    /// challenge up.
    pub async fn prove_by_passkey_finish(
        &self,
        caller: &Caller,
        action: &Action<'_>,
        challenge_id: Uuid,
        answer: &PublicKeyCredential,
    ) -> Result<ActionProof, FlowError> {
        check_action(action)?;
        let (account, session) = (action.account, action.session);
        let answered = self
            .answered_in_session(caller, account, session, Some(action), challenge_id, answer)
            .await?;
        with_retry!(self.try_prove_by_passkey(action, &answered))
    }

    async fn try_prove_by_passkey(
        &self,
        action: &Action<'_>,
        answered: &Answered,
    ) -> Result<ActionProof, Stop> {
        let (mut tx, locked) = self.open_with_answer(action.session, answered).await?;
        let proof = self
            .earn(&mut tx, action, &locked, Method::Passkey, None)
            .await?;
        tx.commit().await?;
        Ok(proof)
    }

    /// Ask for a passkey that raises this session.
    ///
    /// # Errors
    ///
    /// `auth.forbidden` from a site that is not on the list. `auth.2fa_not_set_up` if the
    /// account has no passkey, or the policy does not count one as a second factor.
    /// `auth.passkey_authentication_failed` if it no longer allows them. The session refusals, those for an account that is not active, or
    /// [`FlowError::Unavailable`].
    pub async fn raise_by_passkey_start(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
    ) -> Result<PasskeyChallenge, FlowError> {
        self.parts()?;
        with_retry!(self.try_ask(caller, account, session, None))
    }

    /// Raise the session with the answer.
    ///
    /// # Errors
    ///
    /// As [`prove_by_passkey_finish`](Self::prove_by_passkey_finish) and
    /// [`raise_by_passkey_start`](Self::raise_by_passkey_start).
    pub async fn raise_by_passkey_finish(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        challenge_id: Uuid,
        answer: &PublicKeyCredential,
    ) -> Result<RenewedSession, FlowError> {
        let answered = self
            .answered_in_session(caller, account, session, None, challenge_id, answer)
            .await?;
        with_retry!(self.try_raise_by_passkey(caller, session, &answered))
    }

    async fn try_raise_by_passkey(
        &self,
        caller: &Caller,
        session: Uuid,
        answered: &Answered,
    ) -> Result<RenewedSession, Stop> {
        let (mut tx, locked) = self.open_with_answer(session, answered).await?;
        let raise = Raise {
            caller: caller.clone(),
            account: answered.account,
            session,
            security_version: Some(locked.security_version),
            proof: RaiseProof::Passkey {
                credential: answered.credential,
            },
        };
        let renewed = self.raise(&mut tx, raise).await?;
        tx.commit().await?;
        Ok(renewed)
    }

    /// Ask in a session: to confirm `action`, or to raise the session if there is none.
    async fn try_ask(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        action: Option<&Action<'_>>,
    ) -> Result<PasskeyChallenge, Stop> {
        let origin = self.starting_site(caller)?;
        let mut tx = self.open().await?;
        let locked = self.lock_with_session(&mut tx, account, session).await?;
        let enrolled = Enrolled::read(&mut tx, account).await?;
        let Some(credential) = enrolled.passkeys.first().copied() else {
            return Err(refused("auth.2fa_not_set_up", "no_passkey").into());
        };
        if let Some(action) = action {
            self.check_counts(&mut tx, action, Method::Passkey).await?;
        } else {
            let (_, policy) = self.policy(&mut tx, account).await?;
            RaiseProof::Passkey { credential }.check(&policy, &enrolled, &locked.address, false)?;
        }
        let owner = Owner::Session(session);
        let waiting = waiting_for(action);
        self.forget_challenges(&mut tx, owner, account, waiting)
            .await?;
        let ids = passkey_ids(&mut tx, account).await?;
        let asked = PasskeyAsked {
            origin,
            action: action.map(stored_action),
            ..PasskeyAsked::default()
        };
        let challenge = self
            .ask(&mut tx, owner, locked.version(), waiting, asked, &ids)
            .await?;
        tx.commit().await?;
        Ok(challenge)
    }

    /// Use the challenge up and check the answer to it, for the action it was asked for.
    async fn answered_in_session(
        &self,
        caller: &Caller,
        account: Uuid,
        session: Uuid,
        action: Option<&Action<'_>>,
        id: Uuid,
        answer: &PublicKeyCredential,
    ) -> Result<Answered, FlowError> {
        let service = self.passkey_service()?;
        let owner = Owner::Session(session);
        let taken = self
            .take_challenge(owner, id, Some(account), waiting_for(action))
            .await?;
        if !self.same_site(caller, &taken.asked, &answer.response.client_data_json)? {
            return Err(invalid("another_site"));
        }
        if taken.asked.action != action.map(stored_action) {
            return Err(invalid("another_action"));
        }
        let found = self
            .passkey_with_id(&answer.raw_id)
            .await?
            .filter(|found| found.account == account && found.is_named_by(answer) != Some(false))
            .ok_or_else(not_found)?;
        let passkey = found.passkey(service).map_err(passkey_refused)?;
        let (_, security_version) = taken
            .account
            .ok_or_else(|| invalid("challenge_names_no_account"))?;
        Ok(Answered {
            credential: found.credential,
            account,
            security_version,
            result: check(service, &taken.asked, answer, passkey)?,
        })
    }

    /// A transaction in which the account, the session and the passkey that answered are
    /// all still good, and its use is recorded.
    async fn open_with_answer(
        &self,
        session: Uuid,
        answered: &Answered,
    ) -> Result<(AccountTx, LockedAccount), Stop> {
        let mut tx = self.open().await?;
        let locked = self
            .lock_with_session(&mut tx, answered.account, session)
            .await?;
        if locked.security_version != answered.security_version {
            return Err(invalid("account_changed").into());
        }
        if !self.record_use(&mut tx, answered).await? {
            return Err(not_found().into());
        }
        Ok((tx, locked))
    }
}

fn waiting_for(action: Option<&Action<'_>>) -> Waiting {
    if action.is_some() {
        Waiting::PasskeyProof
    } else {
        Waiting::PasskeyRaise
    }
}

fn check(
    service: &WebAuthnService,
    asked: &PasskeyAsked,
    answer: &PublicKeyCredential,
    passkey: Passkey,
) -> Result<AuthenticationResult, FlowError> {
    // Both kinds of state are stored alike. This one takes the passkey now.
    WebAuthnService::decode_discoverable_authentication_state(&asked.state)
        .and_then(|state| service.finish_discoverable_authentication(answer, &state, vec![passkey]))
        .map_err(passkey_refused)
}

/// What `auth.credential.secret_encrypted` holds for a passkey.
pub(super) fn to_store(passkey: &StoredPasskey) -> Result<String, AuthError> {
    serde_json::to_string(passkey)
        .map_err(|_| AuthError::Internal("a passkey cannot be stored".into()))
}

/// The account's credential IDs, as `metadata` has them.
pub(super) async fn passkey_ids(
    conn: &mut PgConnection,
    account: Uuid,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT metadata ->> 'credential_id' FROM auth.credential \
         WHERE user_id = $1 AND type = 'passkey' AND verified ORDER BY created_at, id",
    )
    .bind(account.into_inner())
    .fetch_all(conn)
    .await
}
