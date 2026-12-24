//! Signing in with Google.
//!
//! The browser that starts is given a cookie, and only that browser can finish. The state
//! and the PKCE verifier are not stored: the challenge is found by a keyed hash of the
//! state, and the verifier is worked out from the state and the cookie. So neither the
//! tables nor a link someone was sent is enough to finish.
//!
//! Google's account ID says whose account it is. Its address does that only for an ID that
//! is new here, and only if Google speaks for it or an emailed code proves it as well.
//! Nothing is locked while Google is asked, and its tokens are dropped after the reply.

use std::fmt;
use std::sync::Arc;

use oauth2::CsrfToken;
use serde::{Deserialize, Serialize};
use sqlx::{types::Json, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::address::{account_holding, can_be_an_address, Older};
use super::codes::{code_refused, CheckedCode};
use super::email_entry::version_now;
use super::limits::source;
use super::live::Enrolled;
use super::mailer::{NoticeContent, SecretCode};
use super::product::AccountProduct;
use super::proofs::{fold_address, SignInProofs};
use super::public_codes::claim_for_address;
use super::refusal::{refused, with_retry, Stop};
use super::second_step::{invalid, Kept, NewChallenge, Owner, Waiting};
use super::service::{refuse_status, Accounts, LockedAccount};
use super::start::NewSession;
use super::types::{
    AccountChange, AuthOutcome, Caller, FirstProof, FlowError, Method, PendingCode, ProvedIdentity,
    Purpose, SignIn, SignedIn,
};
use crate::oauth::{GoogleOAuthService, OAuthProvider, NO_GOOGLE_REFRESH_TOKEN};
use crate::{AuthError, AuthResult, CredentialMetadata, SecretCipher};

const CODE: &Purpose = &Purpose::GoogleConfirm;

/// What [`Accounts::with_google`] adds.
pub(super) struct GoogleParts {
    client: GoogleOAuthService,
    cipher: SecretCipher,
}

impl GoogleParts {
    /// Read a stored address. `None` for one an older build left in plain text: the next
    /// sign-in with Google replaces it.
    pub(super) fn open_address(&self, stored: &str) -> AuthResult<Option<String>> {
        if !SecretCipher::is_encrypted(stored) {
            return Ok(None);
        }
        let opened = self.cipher.decrypt(stored);
        opened
            .map(Some)
            .map_err(|_| AuthError::Internal("this key does not open a Google address".into()))
    }
}

/// Where to send the browser, and the cookie it has to bring back.
pub struct GoogleStart {
    /// Send the browser here. It holds the state, so do not log it.
    pub authorization_url: String,
    /// Set it as an `HttpOnly`, `Secure`, `SameSite=Lax` cookie for 30 minutes: 15 for
    /// Google and 15 for an emailed code. A client that is not a browser keeps it itself.
    pub cookie: SecretCode,
}

impl fmt::Debug for GoogleStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleStart").finish_non_exhaustive()
    }
}

/// What came back from Google with the browser.
#[derive(Clone, Copy)]
pub struct GoogleCallback<'a> {
    /// The value of the cookie from [`GoogleStart`], if the browser sent one.
    pub cookie: Option<&'a str>,
    pub state: &'a str,
    pub code: Option<&'a str>,
    /// Google's `error` parameter.
    pub error: Option<&'a str>,
}

impl fmt::Debug for GoogleCallback<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleCallback").finish_non_exhaustive()
    }
}

/// The parts of a Google account that outlast the callback.
#[derive(Serialize, Deserialize)]
pub(super) struct GoogleAccount {
    /// Google's ID for it, which never changes.
    id: String,
    /// For a new account only.
    name: Option<String>,
}

impl fmt::Debug for GoogleAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GoogleAccount([REDACTED])")
    }
}

/// A Google account someone has just shown is theirs.
pub(super) struct Shown {
    who: GoogleAccount,
    /// Folded. `None` if there is none, or it is not one address.
    address: Option<String>,
    /// Google marks the address verified, or the code proved it.
    verified: bool,
    /// Google speaks for the address, or the code proved it.
    proves_address: bool,
    /// The code sent after Google, not claimed yet.
    code: Option<CheckedCode>,
}

impl<P: AccountProduct> Accounts<P> {
    /// Let people use Google. It also needs [`with_mailer`](Self::with_mailer). The scopes
    /// must include `openid` and `email`, as the usual ones do. `cipher` encrypts the
    /// address of a linked Google account, which is kept only to show the person.
    #[must_use]
    pub fn with_google(mut self, client: GoogleOAuthService, cipher: SecretCipher) -> Self {
        let cipher = cipher.with_plain_migration(false);
        self.google = Some(Arc::new(GoogleParts { client, cipher }));
        self
    }

    pub(super) fn google(&self) -> Result<&GoogleParts, FlowError> {
        self.parts()?;
        self.google
            .as_deref()
            .ok_or_else(|| refused("auth.bad_request", "google_not_set_up"))
    }

    /// Start signing in with Google, or creating an account. It takes 15 minutes at most.
    ///
    /// `cookie` is the value this browser has from an earlier start, if any. It is used
    /// again, so two tabs both work.
    ///
    /// # Errors
    ///
    /// `auth.rate_limited`, `auth.bad_request` without [`with_google`](Self::with_google),
    /// or [`FlowError::Unavailable`].
    pub async fn google_start(
        &self,
        caller: &Caller,
        cookie: Option<&str>,
    ) -> Result<GoogleStart, FlowError> {
        self.google()?;
        let most = self.settings.codes().guesses_per_ip;
        let limits = &self.parts()?.limits;
        let count = limits.count("ip_google", &[&source(caller)], most);
        self.take_public(caller, &[count]).await?;
        let mut conn = self.pool.acquire().await.map_err(Stop::from)?;
        let kept = Kept::default();
        Ok(self
            .send_to_google(&mut conn, cookie, None, Waiting::GoogleSignIn, kept)
            .await?)
    }

    /// Store a challenge for this browser. `of` is the session and account it is for.
    pub(super) async fn send_to_google(
        &self,
        conn: &mut PgConnection,
        cookie: Option<&str>,
        of: Option<(Uuid, &LockedAccount)>,
        waiting: Waiting,
        kept: Kept,
    ) -> Result<GoogleStart, Stop> {
        let cookie = match cookie {
            Some(cookie) if is_random_text(cookie) => cookie.to_string(),
            _ => random_text(),
        };
        let state = random_text();
        let url = self
            .google()?
            .client
            .start_login_with(&state, &self.pkce_verifier(&state, &cookie)?)?;
        let owner = Owner::Cookie {
            value: &cookie,
            session: of.map(|(session, _)| session),
        };
        let challenge = NewChallenge {
            id: self.challenge_of(&state)?,
            waiting,
            kept,
            expires_at: None,
        };
        let account = of.and_then(|(_, locked)| locked.version());
        self.insert_challenge(conn, owner, account, &challenge)
            .await?;
        Ok(GoogleStart {
            authorization_url: url,
            cookie: SecretCode::new(cookie),
        })
    }

    fn challenge_of(&self, state: &str) -> Result<Uuid, FlowError> {
        let hash = self.parts()?.limits.sign("google_state", &[state]);
        let id = u128::from_be_bytes(std::array::from_fn(|n| hash[n]));
        Ok(RawUuid::from_u128(id).into())
    }

    pub(super) fn pkce_verifier(&self, state: &str, cookie: &str) -> Result<String, FlowError> {
        Ok(self.parts()?.limits.hash("google_pkce", &[state, cookie]))
    }

    /// Finish with what Google sent back: sign in, join the account that has the address,
    /// or create one.
    ///
    /// If the ID is new here and Google does not speak for its address, it sends a code
    /// there and returns [`SignIn::NeedsEmailCode`]. That says nothing about whether the
    /// address has an account. Finish then with [`google_confirm`](Self::google_confirm),
    /// in the same browser.
    ///
    /// `answers` go to the product for a new account, as for
    /// [`email_entry_finish`](Self::email_entry_finish). Ask for them first: after any
    /// error the person starts with Google again.
    ///
    /// If this is the first proof of the account's address, [`SignedIn::first_proof`] says
    /// what it removed. Someone whose account is joined is sent a message.
    ///
    /// # Errors
    ///
    /// `auth.challenge_invalid` if it is missing, old, used, or from another browser.
    /// `auth.oauth_access_denied` if the person said no to Google, and `auth.oauth_error`
    /// if Google failed. `auth.2fa_required` if the account's policy needs more than Google
    /// or does not allow it, or for joining an account with a second factor.
    /// `auth.oauth_already_connected` if the account has another Google link. Those for an
    /// account that is not active. `auth.rate_limited`. [`FlowError::Product`].
    /// `auth.bad_request` without [`with_google`](Self::with_google).
    /// [`FlowError::Unavailable`].
    pub async fn google_finish(
        &self,
        caller: &Caller,
        callback: &GoogleCallback<'_>,
        answers: Option<&P::SignUp>,
    ) -> Result<SignIn, FlowError> {
        let finished = self.finish_google(caller, callback, answers).await;
        log_refused(caller, &finished);
        finished
    }

    async fn finish_google(
        &self,
        caller: &Caller,
        callback: &GoogleCallback<'_>,
        answers: Option<&P::SignUp>,
    ) -> Result<SignIn, FlowError> {
        let (shown, ..) = self
            .back_from_google(callback, None, Waiting::GoogleSignIn)
            .await?;
        if let Some(signed_in) = self.enter_by_google(caller, &shown, answers).await? {
            return Ok(SignIn::Done(signed_in));
        }
        let address = shown.address.ok_or_else(|| google_failed("no_address"))?;
        let sent = self.start_for_address(caller, CODE, &address, None).await?;
        let owner = Owner::Cookie {
            value: callback.cookie.unwrap_or_default(),
            session: None,
        };
        let challenge = NewChallenge {
            id: sent.attempt_id,
            waiting: Waiting::GoogleConfirm,
            kept: Kept {
                google: Some(shown.who),
                ..Kept::default()
            },
            expires_at: None,
        };
        let mut conn = self.pool.acquire().await.map_err(Stop::from)?;
        self.insert_challenge(&mut conn, owner, None, &challenge)
            .await?;
        Ok(SignIn::NeedsEmailCode(PendingCode {
            attempt_id: sent.attempt_id,
        }))
    }

    /// Use the challenge up, and then ask Google who this is. Also returns whose challenge
    /// it was and what that kept. `of` is the session and account it must be for.
    pub(super) async fn back_from_google(
        &self,
        callback: &GoogleCallback<'_>,
        of: Option<(Uuid, Uuid)>,
        waiting: Waiting,
    ) -> Result<(Shown, Option<(Uuid, i32)>, Kept), FlowError> {
        let google = &self.google()?.client;
        let cookie = callback.cookie.ok_or_else(|| invalid("cookie_missing"))?;
        let owner = Owner::Cookie {
            value: cookie,
            session: of.map(|(session, _)| session),
        };
        let id = self.challenge_of(callback.state)?;
        let account = of.map(|(_, account)| account);
        let (account, kept) = self.use_challenge(owner, id, account, waiting).await?;

        let code = match (callback.error, callback.code) {
            (Some("access_denied"), _) => {
                return Err(refused("auth.oauth_access_denied", "google_access_denied"));
            }
            (None, Some(code)) => code,
            _ => return Err(google_failed("google_sent_no_code")),
        };
        let verifier = self.pkce_verifier(callback.state, cookie)?;
        let tokens = google
            .exchange_code(code, &verifier)
            .await
            .map_err(|_| google_failed("google_exchange_failed"))?;
        // Straight from Google over TLS, so there is no signed ID token to check.
        let profile = google
            .fetch_userinfo(&tokens.access_token)
            .await
            .map_err(|_| google_failed("google_profile_failed"))?;
        // What Google says an ID can be.
        if profile.sub.is_empty() || profile.sub.len() > 255 || !profile.sub.is_ascii() {
            return Err(google_failed("google_id_malformed"));
        }
        let address = profile
            .email
            .map(|address| fold_address(&address))
            .filter(|address| can_be_an_address(address));
        let verified = address.is_some() && profile.email_verified == Some(true);
        let hosted = profile.hd.is_some_and(|domain| !domain.is_empty())
            || address.as_ref().is_some_and(|a| a.ends_with("@gmail.com"));
        let shown = Shown {
            who: GoogleAccount {
                id: profile.sub,
                name: profile.name.filter(|name| !name.trim().is_empty()),
            },
            address,
            verified,
            proves_address: verified && hosted,
            code: None,
        };
        Ok((shown, account, kept))
    }

    /// Finish with the code sent to the address Google gave. `cookie` is the browser's, as
    /// for [`google_finish`](Self::google_finish).
    ///
    /// A [`FlowError::Product`] leaves the code usable, so the person can answer and try
    /// again.
    ///
    /// # Errors
    ///
    /// `auth.email_entry.invalid` for a code that does not work, another browser, and an
    /// account that may not sign in this way. After a correct code: `auth.2fa_required`,
    /// and [`FlowError::Product`]. `auth.rate_limited` for too many guesses from one IP.
    /// `auth.bad_request` without [`with_google`](Self::with_google).
    /// [`FlowError::Unavailable`].
    pub async fn google_confirm(
        &self,
        caller: &Caller,
        cookie: Option<&str>,
        attempt_id: Uuid,
        code: &str,
        answers: Option<&P::SignUp>,
    ) -> Result<SignedIn, FlowError> {
        self.google()?;
        // Before the guess is counted: another browser gets nothing to guess at.
        let who = self.waits_for_code(cookie, attempt_id).await?;
        let checked = self.check_attempt(caller, attempt_id, CODE, code).await?;
        let shown = Shown {
            who,
            address: Some(checked.address.clone()),
            verified: true,
            proves_address: true,
            code: Some(checked),
        };
        let entered = self.enter_by_google(caller, &shown, answers).await;
        log_refused(caller, &entered);
        match entered {
            Ok(Some(signed_in)) => Ok(signed_in),
            Ok(None) => Err(code_refused(CODE, "address_not_proved")),
            Err(FlowError::Refused(refusal)) if refusal.code != "auth.2fa_required" => {
                Err(code_refused(CODE, refusal.reason))
            }
            Err(error) => Err(error),
        }
    }

    async fn waits_for_code(
        &self,
        cookie: Option<&str>,
        attempt: Uuid,
    ) -> Result<GoogleAccount, FlowError> {
        let value = cookie.unwrap_or_default();
        let session = None;
        let (browser, _) = self.owner(Owner::Cookie { value, session })?;
        let kept: Option<Json<Kept>> = sqlx::query_scalar(
            "SELECT state FROM auth.state \
             WHERE id = $1 AND state_type = $2 AND state ->> 'browser' = $3 \
               AND expires_at > clock_timestamp()",
        )
        .bind(attempt.into_inner())
        .bind(Waiting::GoogleConfirm.as_str())
        .bind(browser)
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        kept.and_then(|Json(kept)| kept.google)
            .ok_or_else(|| code_refused(CODE, "challenge_missing"))
    }

    /// `None` if the ID is new here and nothing proves its address.
    async fn enter_by_google(
        &self,
        caller: &Caller,
        shown: &Shown,
        answers: Option<&P::SignUp>,
    ) -> Result<Option<SignedIn>, FlowError> {
        // Whose the ID and the address are can change until something is locked. Then look
        // again: once for each of an email code and another tab that got there first.
        for _ in 0..3 {
            let mut conn = self.pool.acquire().await.map_err(Stop::from)?;
            let linked = linked_to(&mut conn, &shown.who.id)
                .await
                .map_err(Stop::from)?;
            let proved = shown.address.as_deref().filter(|_| shown.proves_address);
            let holding = match (linked, proved) {
                (None, Some(address)) => account_holding(&mut conn, address)
                    .await
                    .map_err(Stop::from)?,
                _ => None,
            };
            drop(conn);
            let entered = match (linked, proved, holding) {
                (Some(account), ..) => with_retry!(self.try_linked(caller, shown, account))?,
                (None, None, _) => return Ok(None),
                (None, Some(address), Some(account)) => {
                    with_retry!(self.try_join(caller, shown, address, account))?
                }
                (None, Some(address), None) => {
                    with_retry!(self.try_create_by_google(caller, shown, address, answers))?
                }
            };
            if entered.is_some() {
                return Ok(entered);
            }
        }
        Err(invalid("google_account_moved"))
    }

    /// Sign in to the account that has this ID. `None` if it no longer has it.
    async fn try_linked(
        &self,
        caller: &Caller,
        shown: &Shown,
        account: Uuid,
    ) -> Result<Option<SignedIn>, Stop> {
        let mut tx = self.open().await?;
        let Some(locked) = LockedAccount::lock(&mut tx, account).await? else {
            return Ok(None);
        };
        let Some(link) = Link::of(&mut tx, account)
            .await?
            .filter(|link| link.google_id == shown.who.id)
        else {
            return Ok(None);
        };
        locked.check_status().map_err(refuse_status)?;
        claim_confirmed(&mut tx, shown).await?;
        let mut first_proof = None;
        let theirs = shown.address.as_ref() == Some(&locked.address);
        if shown.proves_address && theirs && !locked.address_verified {
            let (_, policy) = self.policy(&mut tx, account).await?;
            let enrolled = Enrolled::read(&mut tx, account).await?;
            if !enrolled.has_second_factor(&policy) {
                let except = Some(link.credential);
                let older = Older::Goes { except };
                let proved = self
                    .first_proved(&mut tx, caller, &locked, &policy, &enrolled, older)
                    .await?;
                first_proof = Some(proved);
            }
        }
        sqlx::query("UPDATE auth.credential SET last_used_at = clock_timestamp() WHERE id = $1")
            .bind(link.credential.into_inner())
            .execute(&mut *tx)
            .await?;
        if shown.verified {
            keep_address(self.google()?, &mut tx, account, shown).await?;
        }
        let signed_in = self
            .start_by_google(
                &mut tx,
                caller,
                account,
                link.credential,
                AuthOutcome::Signin,
                first_proof,
            )
            .await?;
        tx.commit().await?;
        Ok(Some(signed_in))
    }

    /// Link this ID to the account that has the address, and sign in. `None` if the address
    /// or the ID has moved.
    async fn try_join(
        &self,
        caller: &Caller,
        shown: &Shown,
        address: &str,
        account: Uuid,
    ) -> Result<Option<SignedIn>, Stop> {
        let mut tx = self.open().await?;
        let Some(locked) = LockedAccount::lock(&mut tx, account)
            .await?
            .filter(|locked| locked.address == address)
        else {
            return Ok(None);
        };
        let link = Link::of(&mut tx, account).await?;
        if link
            .as_ref()
            .is_some_and(|link| link.google_id == shown.who.id)
        {
            return Ok(None);
        }
        locked.check_status().map_err(refuse_status)?;
        claim_confirmed(&mut tx, shown).await?;
        let (_, policy) = self.policy(&mut tx, account).await?;
        let enrolled = Enrolled::read(&mut tx, account).await?;
        if enrolled.has_second_factor(&policy) {
            return Err(refused("auth.2fa_required", "join_with_second_factor").into());
        }
        let first_proof = if !locked.address_verified {
            let older = Older::Goes { except: None };
            let proved = self
                .first_proved(&mut tx, caller, &locked, &policy, &enrolled, older)
                .await?;
            Some(proved)
        } else if link.is_some() {
            return Err(already_connected("account_has_another_link").into());
        } else {
            None
        };
        let Some(credential) = insert_link(self.google()?, &mut tx, account, shown).await? else {
            return Ok(None);
        };
        let added = AccountChange::MethodAdded(Method::Google);
        self.report(&mut tx, caller, account, added).await?;
        let signed_in = self
            .start_by_google(
                &mut tx,
                caller,
                account,
                credential,
                AuthOutcome::Signin,
                first_proof,
            )
            .await?;
        self.tell_of_link(&mut tx, &locked).await?;
        tx.commit().await?;
        Ok(Some(signed_in))
    }

    /// `None` if the address or the ID has an account after all.
    async fn try_create_by_google(
        &self,
        caller: &Caller,
        shown: &Shown,
        address: &str,
        answers: Option<&P::SignUp>,
    ) -> Result<Option<SignedIn>, Stop> {
        let who = ProvedIdentity {
            email: address.to_string(),
            method: Method::Google,
            display_name: shown.who.name.clone(),
        };
        let Some((mut tx, account)) = self.insert_account(&who, answers).await? else {
            return Ok(None);
        };
        claim_confirmed(&mut tx, shown).await?;
        let Some(credential) = insert_link(self.google()?, &mut tx, account, shown).await? else {
            return Ok(None);
        };
        self.tell_created(&mut tx, account, &who, answers).await?;
        let signed_in = self
            .start_by_google(
                &mut tx,
                caller,
                account,
                credential,
                AuthOutcome::Signup,
                None,
            )
            .await?;
        tx.commit().await?;
        Ok(Some(signed_in))
    }

    async fn start_by_google(
        &self,
        conn: &mut PgConnection,
        caller: &Caller,
        account: Uuid,
        credential: Uuid,
        auth_outcome: AuthOutcome,
        first_proof: Option<FirstProof>,
    ) -> Result<SignedIn, Stop> {
        let new = NewSession {
            caller: caller.clone(),
            account,
            // The link was read or added with the account locked, so it is as it is now.
            security_version: Some(version_now(conn, account).await?),
            proofs: SignInProofs::Google { credential },
            second_factor_requested: false,
            auth_outcome,
        };
        let signed_in = self.start(conn, new, false).await?;
        Ok(SignedIn {
            first_proof,
            ..signed_in
        })
    }

    /// It [saves a notice](Self::save_notice), so call it last.
    pub(super) async fn tell_of_link(
        &self,
        conn: &mut PgConnection,
        locked: &LockedAccount,
    ) -> Result<(), FlowError> {
        let method = Method::Google;
        let content = NoticeContent::MethodAdded { method };
        self.save_notice(conn, locked.id, &locked.address, content)
            .await
    }
}

/// An account's Google link.
pub(super) struct Link {
    pub credential: Uuid,
    pub google_id: String,
}

impl Link {
    /// It has at most one. Call it with the account locked.
    pub(super) async fn of(
        conn: &mut PgConnection,
        account: Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        let found: Option<(RawUuid, String)> = sqlx::query_as(
            "SELECT id, metadata ->> 'google_user_id' FROM auth.credential \
             WHERE user_id = $1 AND type = 'oauth_google'",
        )
        .bind(account.into_inner())
        .fetch_optional(conn)
        .await?;
        Ok(found.map(|(credential, google_id)| Self {
            credential: credential.into(),
            google_id,
        }))
    }
}

async fn linked_to(conn: &mut PgConnection, google_id: &str) -> Result<Option<Uuid>, sqlx::Error> {
    let found: Option<RawUuid> = sqlx::query_scalar(
        "SELECT user_id FROM auth.credential \
         WHERE type = 'oauth_google' AND metadata ->> 'google_user_id' = $1",
    )
    .bind(google_id)
    .fetch_optional(conn)
    .await?;
    Ok(found.map(Uuid::from))
}

/// Link the ID to an account that has no link, and keep its address to show. `None` if
/// another account has the ID: the unique index decides, also between two requests at once.
pub(super) async fn insert_link(
    google: &GoogleParts,
    conn: &mut PgConnection,
    account: Uuid,
    shown: &Shown,
) -> Result<Option<Uuid>, Stop> {
    let id = Uuid::new_v7();
    let stored = sqlx::query(
        "INSERT INTO auth.credential \
             (id, user_id, type, secret_encrypted, metadata, verified, last_used_at) \
         VALUES ($1, $2, 'oauth_google', $3, $4, TRUE, clock_timestamp()) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id.into_inner())
    .bind(account.into_inner())
    .bind(NO_GOOGLE_REFRESH_TOKEN)
    .bind(Json(CredentialMetadata::OAuthGoogle {
        google_user_id: shown.who.id.clone(),
        scopes: Vec::new(),
    }))
    .execute(&mut *conn)
    .await?;
    if stored.rows_affected() == 0 {
        return Ok(None);
    }
    keep_address(google, conn, account, shown).await?;
    Ok(Some(id))
}

/// Keep the Google account's address, encrypted, to show the person. It finds nobody. Call
/// it with the account locked.
async fn keep_address(
    google: &GoogleParts,
    conn: &mut PgConnection,
    account: Uuid,
    shown: &Shown,
) -> Result<(), Stop> {
    let address = shown.address.as_deref().filter(|_| shown.verified);
    let stored: Option<String> =
        sqlx::query_scalar("SELECT provider_verified_email FROM auth.users WHERE id = $1")
            .bind(account.into_inner())
            .fetch_one(&mut *conn)
            .await?;
    // It encrypts differently each time, so compare what is inside. What this key does not
    // open is replaced.
    let same = match &stored {
        Some(stored) => google
            .open_address(stored)
            .is_ok_and(|opened| opened.is_some() && opened.as_deref() == address),
        None => address.is_none(),
    };
    if same {
        return Ok(());
    }
    let encrypted = address
        .map(|address| google.cipher.encrypt(address))
        .transpose()?;
    sqlx::query(
        "UPDATE auth.users SET provider_verified_email = $2, updated_at = clock_timestamp() \
         WHERE id = $1",
    )
    .bind(account.into_inner())
    .bind(encrypted)
    .execute(conn)
    .await?;
    Ok(())
}

/// Use up the code sent after Google, if there was one, with what waited for it.
async fn claim_confirmed(conn: &mut PgConnection, shown: &Shown) -> Result<(), Stop> {
    let Some(checked) = &shown.code else {
        return Ok(());
    };
    sqlx::query("DELETE FROM auth.state WHERE id = $1 AND state_type = $2")
        .bind(checked.id.into_inner())
        .bind(Waiting::GoogleConfirm.as_str())
        .execute(&mut *conn)
        .await?;
    claim_for_address(conn, checked).await?;
    Ok(())
}

pub(super) fn already_connected(reason: &'static str) -> FlowError {
    refused("auth.oauth_already_connected", reason)
}

fn google_failed(reason: &'static str) -> FlowError {
    refused("auth.oauth_error", reason)
}

fn log_refused<T>(caller: &Caller, result: &Result<T, FlowError>) {
    if let Err(FlowError::Refused(refusal)) = result {
        tracing::warn!(
            request_id = %caller.request_id,
            code = refusal.code,
            reason = refusal.reason,
            "signing in with Google was refused"
        );
    }
}

/// 32 random bytes, as text that is safe in a URL and a cookie.
fn random_text() -> String {
    CsrfToken::new_random_len(32).into_secret()
}

/// Whether text could have come from [`random_text`].
fn is_random_text(text: &str) -> bool {
    text.len() == 43
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}
