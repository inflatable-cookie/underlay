//! The one store for emailed codes, and codes for a known account.
//!
//! A code is used in two moves. Checking counts the guess, commits that, and only
//! then compares the hash. Claiming uses the code up in the transaction of whatever
//! it allows, with the account locked, so a failure there gives the code back.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use rand::RngExt;
use sqlx::{Connection, FromRow, PgConnection};
use tokio::sync::Semaphore;
use underlay_core::secret::HmacSecret;
use underlay_core::{RawUuid, Uuid};

use super::action_proofs::email_counts;
use super::limits::Limits;
use super::live::Enrolled;
use super::mailer::{
    AccountCode, AccountMailer, AccountNotice, InHand, MailError, NoticeContent, SecretCode,
};
use super::product::AccountProduct;
use super::proofs::{fold_address, EmailedCode};
use super::refusal::{refused, with_retry, Stop};
use super::service::{refuse_status, Accounts, LockedAccount};
use super::settings::SettingsError;
use super::types::{Caller, FlowError, Purpose};
use crate::hashing::{Argon2Hasher, PasswordHasherExt, PasswordVerifierExt};
use crate::ratelimit::PostgresBackend;
use crate::AuthError;

const MIN_SECRET_BYTES: usize = 32;

/// What [`Accounts::with_mailer`] adds.
pub(super) struct CodeParts {
    pub mailer: Arc<dyn AccountMailer>,
    pub limits: Limits,
    pub in_hand: InHand,
    pub hasher: Argon2Hasher,
    /// Compared when there is no code, so that takes as long as when there is one.
    decoy: String,
    /// Each hash takes 64 MiB and a core, and anyone can ask for one.
    pub hashing: Arc<Semaphore>,
}

impl CodeParts {
    pub(super) fn new(
        mailer: Arc<dyn AccountMailer>,
        limits: Limits,
        hasher: Argon2Hasher,
    ) -> Result<Self, SettingsError> {
        let decoy = hasher
            .hash_password(RawUuid::new_v4().as_bytes())
            .map_err(|e| SettingsError(format!("could not hash: {e}")))?;
        let cores = std::thread::available_parallelism().map_or(2, usize::from);
        Ok(Self {
            mailer,
            limits,
            in_hand: InHand::new(),
            hasher,
            decoy,
            hashing: Arc::new(Semaphore::new(cores)),
        })
    }

    /// Hash or compare, off the async threads and a few at a time. The place is
    /// held until the work ends, even if the request has gone.
    pub(super) async fn hashing<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Argon2Hasher) -> Result<T, std::io::Error> + Send + 'static,
    ) -> Result<T, AuthError> {
        // No error here is shown the code: only what failed.
        let failed = |_| AuthError::Internal("could not hash a code".into());
        let place = Arc::clone(&self.hashing)
            .acquire_owned()
            .await
            .map_err(|_| AuthError::Internal("hashing has stopped".into()))?;
        let hasher = self.hasher.clone();
        tokio::task::spawn_blocking(move || {
            let _place = place;
            work(&hasher)
        })
        .await
        .map_err(|_| AuthError::Internal("hashing a code panicked".into()))?
        .map_err(failed)
    }

    pub(super) async fn hash(&self, text: String) -> Result<String, AuthError> {
        self.hashing(move |hasher| hasher.hash_password(text.as_bytes()))
            .await
    }

    /// Six digits, and what is stored of them.
    pub(super) async fn new_code(&self) -> Result<(SecretCode, String), AuthError> {
        let code = format!("{:06}", rand::rng().random_range(0..1_000_000));
        let hash = self.hash(code.clone()).await?;
        Ok((SecretCode::new(code), hash))
    }

    /// Compare a typed code. With no hash it does the same work and says no.
    pub(super) async fn matches(
        &self,
        typed: &str,
        hash: Option<String>,
    ) -> Result<bool, AuthError> {
        let typed = typed.trim().as_bytes().to_vec();
        let real = hash.is_some();
        let hash = hash.unwrap_or_else(|| self.decoy.clone());
        let same = self
            .hashing(move |hasher| hasher.verify_password(&typed, &hash))
            .await?;
        Ok(same && real)
    }
}

/// A code that has been sent, or may have been.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeSent {
    pub expires_at: DateTime<Utc>,
    pub delivery: Delivery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The mail provider accepted it.
    Accepted,
    /// Nobody can say. The code works if it arrives, so show the usual page and let
    /// the person ask for another.
    Unknown,
}

/// A code someone typed correctly. It allows nothing until it is claimed, and by
/// then it may have been used, replaced or put out of date.
#[derive(Debug, Clone)]
pub struct CheckedCode {
    pub(super) id: Uuid,
    pub(super) account: Option<Uuid>,
    pub(super) address: String,
    pub(super) purpose: Purpose,
}

/// A row for `auth.email_code`.
pub(super) struct NewCode<'a> {
    pub id: Uuid,
    /// With its security version.
    pub account: Option<(Uuid, i32)>,
    pub address: &'a str,
    pub purpose: &'a Purpose,
    pub target: Option<&'a str>,
    pub hash: &'a str,
}

/// What a counted guess is compared with.
#[derive(FromRow)]
pub(super) struct Guessed {
    pub id: RawUuid,
    pub user_id: Option<RawUuid>,
    pub email: String,
    pub code_hash: String,
}

impl Guessed {
    pub(super) fn checked(self, purpose: &Purpose) -> CheckedCode {
        CheckedCode {
            id: self.id.into(),
            account: self.user_id.map(Uuid::from),
            address: self.email,
            purpose: purpose.clone(),
        }
    }
}

/// The refusal for a code that does not work. Only a flow inside a session says
/// which way.
pub(super) fn code_refused(purpose: &Purpose, reason: &'static str) -> FlowError {
    let code = match (purpose, reason) {
        (Purpose::Entry | Purpose::GoogleConfirm, _) => "auth.email_entry.invalid",
        (Purpose::PasswordReset, _) => "auth.password_reset.invalid_code",
        (Purpose::Login, _) => "auth.2fa_invalid",
        // A closed code would show that the address has an account.
        (Purpose::ContactConfirm, _) | (_, "code_wrong") => "auth.email_totp.invalid_code",
        (_, "code_expired") => "auth.email_totp.code_expired",
        (_, "code_used_up") => "auth.email_totp.too_many_attempts",
        _ => "auth.email_totp.no_active_code",
    };
    refused(code, reason)
}

/// Stop a claim that would commit by itself, apart from what it allows.
pub(super) fn needs_transaction(conn: &mut PgConnection) -> Result<(), AuthError> {
    if conn.is_in_transaction() {
        Ok(())
    } else {
        Err(AuthError::Internal(
            "claim a code or proof inside the transaction that uses it".into(),
        ))
    }
}

/// Whether a code can have this target. A passkey to remove has to be named.
pub(super) fn check_target(purpose: &Purpose, target: Option<&str>) -> Result<(), FlowError> {
    let fits = match purpose {
        Purpose::PasskeyRemove => target.is_some_and(|target| !target.is_empty()),
        Purpose::Product(_) => target != Some(""),
        _ => target.is_none(),
    };
    if fits {
        Ok(())
    } else {
        Err(refused("auth.bad_request", "target_does_not_fit"))
    }
}

impl<P: AccountProduct> Accounts<P> {
    /// Add what emailed codes, messages and public limits need. Without it, every method
    /// that uses one is [`FlowError::Unavailable`].
    ///
    /// `limit_secret` is at least 32 random bytes, the same in every process. It
    /// hides addresses in the hourly counts, and makes the passkeys shown for an address
    /// that has none. Changing it starts the counts again, and changes those passkeys.
    ///
    /// It hashes once, so it takes a moment. Call it at start-up.
    ///
    /// # Errors
    ///
    /// [`SettingsError`] if the secret is too short.
    pub fn with_mailer(
        mut self,
        mailer: impl AccountMailer,
        limit_secret: impl Into<Vec<u8>>,
    ) -> Result<Self, SettingsError> {
        let secret = HmacSecret::new(limit_secret);
        if secret.byte_len() < MIN_SECRET_BYTES {
            return Err(SettingsError(
                "the limit secret must have at least 32 bytes".into(),
            ));
        }
        let limits = Limits {
            secret,
            counters: PostgresBackend::new(self.pool.clone()),
        };
        let parts = CodeParts::new(Arc::new(mailer), limits, Argon2Hasher::default())?;
        self.codes = Some(Arc::new(parts));
        Ok(self)
    }

    pub(super) fn parts(&self) -> Result<&Arc<CodeParts>, FlowError> {
        self.codes.as_ref().ok_or_else(|| {
            FlowError::Unavailable(AuthError::Internal(
                "emailed codes, public limits and passkey decoys need `Accounts::with_mailer`"
                    .into(),
            ))
        })
    }

    /// Wait for codes that are being sent behind a reply. Call it at shutdown,
    /// once no more requests arrive, with a time limit of your own.
    pub async fn finish_sending(&self) {
        if let Some(parts) = &self.codes {
            parts.in_hand.none_left().await;
        }
    }

    /// Send a code to the account's own address, for one purpose.
    ///
    /// Use it in a session. [`password_sign_in`](Self::password_sign_in) sends its own
    /// `login` codes. It replaces the account's earlier code for that purpose. `target` names what a
    /// `passkey_remove` or `product.*` action is on.
    ///
    /// # Errors
    ///
    /// `auth.rate_limited`, which leaves the earlier code working. `auth.forbidden`
    /// if a code would not count for the action. `auth.bad_request` for a purpose
    /// that has its own method. The refusals for an account that is not active.
    /// [`FlowError::NotSent`] if it could not be sent; the code still works in case
    /// it arrives. [`FlowError::Unavailable`].
    pub async fn request_code(
        &self,
        caller: &Caller,
        account: Uuid,
        purpose: &Purpose,
        target: Option<&str>,
    ) -> Result<CodeSent, FlowError> {
        if !purpose.is_action() && !matches!(purpose, Purpose::Login | Purpose::EmailVerify) {
            return Err(refused("auth.bad_request", "purpose_has_its_own_method"));
        }
        check_target(purpose, target)?;
        let code = self
            .account_code(caller, account, purpose, target, None)
            .await?;
        self.send_now(code).await
    }

    /// Send a code to an address the account may change to. It works only for the
    /// address it was sent to, which [`claim_code`] returns.
    ///
    /// # Errors
    ///
    /// As for [`request_code`](Self::request_code).
    pub async fn request_new_address_code(
        &self,
        caller: &Caller,
        account: Uuid,
        address: &str,
    ) -> Result<CodeSent, FlowError> {
        let code = self
            .account_code(
                caller,
                account,
                &Purpose::EmailNewAddress,
                None,
                Some(address),
            )
            .await?;
        self.send_now(code).await
    }

    /// Send another `login` code to someone whose password the product's own code
    /// accepted earlier. After [`password_sign_in`](Self::password_sign_in), use
    /// [`second_factor_by_email`](Self::second_factor_by_email) instead.
    ///
    /// Anyone holding the sign-in challenge can ask, so the reply does not wait for
    /// the send, and a failed one is only logged.
    ///
    /// # Errors
    ///
    /// As for [`request_code`](Self::request_code), but never `NotSent`.
    pub async fn resend_login_code(&self, caller: &Caller, account: Uuid) -> Result<(), FlowError> {
        let code = self
            .account_code(caller, account, &Purpose::Login, None, None)
            .await?;
        self.send_behind_the_reply(code)
    }

    /// Send a reset code because support, or an invitation, asks for it.
    ///
    /// The message carries its attempt ID, for the link to the reset page. It has
    /// its own hourly count per account, so public reset requests cannot use it up.
    /// Call it after the product's own transaction has committed.
    ///
    /// # Errors
    ///
    /// `auth.user_not_found`, the refusals for an account that may not reset,
    /// `auth.rate_limited`, [`FlowError::NotSent`] or [`FlowError::Unavailable`].
    pub async fn send_reset_code(
        &self,
        caller: &Caller,
        account: Uuid,
    ) -> Result<CodeSent, FlowError> {
        let code = self
            .account_code(caller, account, &Purpose::PasswordReset, None, None)
            .await?;
        self.send_now(code).await
    }

    /// Count the send, make the code and store it. What is left is to send it.
    pub(super) async fn account_code(
        &self,
        caller: &Caller,
        account: Uuid,
        purpose: &Purpose,
        target: Option<&str>,
        new_address: Option<&str>,
    ) -> Result<AccountCode, FlowError> {
        let parts = self.parts()?;
        self.count_account_send(account, purpose).await?;
        let (code, hash) = parts.new_code().await.map_err(FlowError::Unavailable)?;
        let new_address = new_address.map(fold_address);
        let id = Uuid::from(RawUuid::new_v4());
        let (address, expires_at) = with_retry!(self.try_store(
            id,
            account,
            purpose,
            target,
            new_address.as_deref(),
            &hash
        ))?;
        tracing::info!(
            request_id = %caller.request_id,
            user_id = %account,
            purpose = purpose.as_str(),
            "made an emailed code"
        );
        Ok(AccountCode {
            account: Some(account),
            address,
            purpose: purpose.clone(),
            code,
            expires_at,
            attempt_id: (*purpose == Purpose::PasswordReset).then_some(id),
        })
    }

    /// Count a code for a known account, and commit it.
    pub(super) async fn count_account_send(
        &self,
        account: Uuid,
        purpose: &Purpose,
    ) -> Result<(), FlowError> {
        let count = self.parts()?.limits.count(
            "account_send",
            &[purpose.as_str(), &account.to_string()],
            self.settings.codes().sends_per_hour,
        );
        self.take(&[count]).await
    }

    async fn try_store(
        &self,
        id: Uuid,
        account: Uuid,
        purpose: &Purpose,
        target: Option<&str>,
        new_address: Option<&str>,
        hash: &str,
    ) -> Result<(String, DateTime<Utc>), Stop> {
        let mut tx = self.open().await?;
        let locked = LockedAccount::lock(&mut tx, account)
            .await?
            .ok_or_else(|| refused("auth.user_not_found", "account_missing"))?;
        if *purpose == Purpose::PasswordReset {
            // Several may be live, so nobody can close one by asking for another.
            locked
                .check_may_reset(self.settings.codes())
                .map_err(refuse_status)?;
        } else {
            locked.check_status().map_err(refuse_status)?;
            if purpose.is_action() {
                let (_, policy) = self.policy(&mut tx, account).await?;
                let enrolled = Enrolled::read(&mut tx, account).await?;
                email_counts(purpose, &policy, &enrolled)?;
            }
            close_codes(&mut tx, account, purpose).await?;
        }
        let address = new_address.unwrap_or(&locked.address);
        let expires_at = self
            .insert_code(
                &mut tx,
                &NewCode {
                    id,
                    account: Some((account, locked.security_version)),
                    address,
                    purpose,
                    target,
                    hash,
                },
            )
            .await?;
        tx.commit().await?;
        Ok((address.to_string(), expires_at))
    }

    pub(super) async fn insert_code(
        &self,
        conn: &mut PgConnection,
        new: &NewCode<'_>,
    ) -> Result<DateTime<Utc>, sqlx::Error> {
        let settings = self.settings.codes();
        sqlx::query_scalar(
            r#"
            INSERT INTO auth.email_code (
                id, user_id, security_version, email, purpose, target_id, code_hash,
                max_attempts, created_at, expires_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, clock_timestamp(),
                    clock_timestamp() + make_interval(secs => $9))
            RETURNING expires_at
            "#,
        )
        .bind(new.id.into_inner())
        .bind(new.account.map(|(account, _)| account.into_inner()))
        .bind(new.account.map(|(_, version)| version))
        .bind(new.address)
        .bind(new.purpose.as_str())
        .bind(new.target)
        .bind(new.hash)
        .bind(i32::try_from(settings.guesses).unwrap_or(1))
        .bind(settings.code_life.as_secs_f64())
        .fetch_one(conn)
        .await
    }

    pub(super) async fn send_now(&self, code: AccountCode) -> Result<CodeSent, FlowError> {
        let expires_at = code.expires_at;
        let delivery = match self.parts()?.mailer.send_code(code).await {
            Ok(()) => Delivery::Accepted,
            Err(MailError::Unknown) => Delivery::Unknown,
            Err(MailError::NotSent) => return Err(FlowError::NotSent),
        };
        Ok(CodeSent {
            expires_at,
            delivery,
        })
    }

    pub(super) fn send_behind_the_reply(&self, code: AccountCode) -> Result<(), FlowError> {
        let parts = Arc::clone(self.parts()?);
        let held = parts.in_hand.hold();
        tokio::spawn(async move {
            let _held = held;
            parts.send_and_log(code).await;
        });
        Ok(())
    }

    /// Save a notice with the change it reports. Do it last, just before the commit: the
    /// mailer's locks come after every row that a flow locks, and hold up the person's mail.
    pub(super) async fn save_notice(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        address: &str,
        content: NoticeContent,
    ) -> Result<(), FlowError> {
        let notice = AccountNotice {
            account,
            address: address.to_string(),
            content,
        };
        let saved = self.parts()?.mailer.save_notice(conn, &notice).await;
        saved.map_err(FlowError::Unavailable)
    }

    /// Check a code for `login`, `email_verify` or `email_new_address`.
    ///
    /// A code for a sensitive action has one way through,
    /// [`prove_by_code`](Self::prove_by_code), which also checks the session and what
    /// the account's rules accept. It is refused here.
    ///
    /// The guess is counted and committed before the code is compared, so it counts
    /// whatever happens next. A correct code allows nothing until [`claim_code`].
    ///
    /// # Errors
    ///
    /// The one-time code refusals: `auth.email_totp.*`, or `auth.2fa_invalid` for
    /// `login`. `auth.bad_request` for any other purpose. [`FlowError::Unavailable`].
    pub async fn check_code(
        &self,
        caller: &Caller,
        account: Uuid,
        purpose: &Purpose,
        typed: &str,
    ) -> Result<CheckedCode, FlowError> {
        if !matches!(
            purpose,
            Purpose::Login | Purpose::EmailVerify | Purpose::EmailNewAddress
        ) {
            return Err(refused("auth.bad_request", "purpose_has_its_own_method"));
        }
        self.check_account_code(caller, account, purpose, None, typed)
            .await
    }

    /// `purpose` and `target` must be those the code was asked for with.
    pub(super) async fn check_account_code(
        &self,
        caller: &Caller,
        account: Uuid,
        purpose: &Purpose,
        target: Option<&str>,
        typed: &str,
    ) -> Result<CheckedCode, FlowError> {
        let parts = self.parts()?;
        let guessed: Option<Guessed> = sqlx::query_as(
            r#"
            UPDATE auth.email_code SET attempts = attempts + 1
            WHERE user_id = $1 AND purpose = $2 AND target_id IS NOT DISTINCT FROM $3
              AND used_at IS NULL AND attempts < max_attempts
              AND expires_at > clock_timestamp()
            RETURNING id, user_id, email, code_hash
            "#,
        )
        .bind(account.into_inner())
        .bind(purpose.as_str())
        .bind(target)
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;

        let reason = match guessed {
            None => self.why_no_code(account, purpose, target).await?,
            Some(guessed) => {
                let hash = Some(guessed.code_hash.clone());
                let same = parts.matches(typed, hash).await;
                if same.map_err(FlowError::Unavailable)? {
                    return Ok(guessed.checked(purpose));
                }
                "code_wrong"
            }
        };
        tracing::warn!(
            request_id = %caller.request_id,
            user_id = %account,
            purpose = purpose.as_str(),
            reason,
            "an emailed code was refused"
        );
        Err(code_refused(purpose, reason))
    }

    /// Why there was no code to guess at.
    pub(super) async fn why_no_code(
        &self,
        account: Uuid,
        purpose: &Purpose,
        target: Option<&str>,
    ) -> Result<&'static str, FlowError> {
        let last: Option<(bool, bool)> = sqlx::query_as(
            r#"
            SELECT used_at IS NOT NULL, expires_at <= clock_timestamp()
            FROM auth.email_code
            WHERE user_id = $1 AND purpose = $2 AND target_id IS NOT DISTINCT FROM $3
            ORDER BY created_at DESC LIMIT 1
            "#,
        )
        .bind(account.into_inner())
        .bind(purpose.as_str())
        .bind(target)
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        Ok(match last {
            None | Some((true, _)) => "code_missing",
            Some((false, true)) => "code_expired",
            Some((false, false)) => "code_used_up",
        })
    }

    /// Count a request, and commit that before anything else is done.
    pub(super) async fn take(&self, counts: &[super::limits::Count]) -> Result<(), FlowError> {
        let limits = &self.parts()?.limits;
        let mut tx = self.open().await?;
        let taken = limits.take(&mut tx, counts).await?;
        tx.commit().await?;
        Ok(taken?)
    }
}

/// Close the code an account has for a purpose, before another is stored.
pub(super) async fn close_codes(
    conn: &mut PgConnection,
    account: Uuid,
    purpose: &Purpose,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE auth.email_code SET used_at = now() \
         WHERE user_id = $1 AND purpose = $2 AND used_at IS NULL",
    )
    .bind(account.into_inner())
    .bind(purpose.as_str())
    .execute(conn)
    .await?;
    Ok(())
}

impl CodeParts {
    /// Where a failed send is nobody's to know but ours.
    pub(super) async fn send_and_log(&self, code: AccountCode) {
        let purpose = code.purpose.clone();
        if let Err(error) = self.mailer.send_code(code).await {
            tracing::warn!(purpose = purpose.as_str(), %error, "a code was not known to be sent");
        }
    }
}

/// Use up a checked code for a known account.
///
/// Call it in the transaction that does what the code allows: for `login`, the one
/// from [`Accounts::begin`] that goes on to `start_session`. It locks the account, so
/// call it before the transaction locks anything else of theirs. If the transaction
/// rolls back, the code still works.
///
/// `purpose` is what this transaction is about to do. A code checked for something
/// else is refused.
///
/// The address returned is where the code was sent. For `email_new_address` that is
/// the only address it may be used for.
///
/// # Errors
///
/// The refusal of a used code, if it was used, replaced, expired or put out of date
/// since it was checked. The refusals for an account that is not active.
/// [`FlowError::Unavailable`], also outside a transaction. Roll back on all of them.
pub async fn claim_code(
    conn: &mut PgConnection,
    purpose: &Purpose,
    checked: &CheckedCode,
) -> Result<EmailedCode, FlowError> {
    needs_transaction(conn).map_err(FlowError::Unavailable)?;
    if checked.purpose != *purpose {
        return Err(code_refused(purpose, "code_for_another_purpose"));
    }
    let locked = match checked.account {
        Some(account) => LockedAccount::lock(conn, account)
            .await
            .map_err(Stop::from)?,
        None => None,
    };
    let locked = locked.ok_or_else(|| code_refused(&checked.purpose, "account_missing"))?;
    claim_locked(conn, &locked, checked).await?;
    locked.check_status().map_err(refuse_status)?;
    Ok(EmailedCode {
        address: checked.address.clone(),
        id: Some(checked.id),
    })
}

/// [`claim_code`] once the account is locked.
pub(super) async fn claim_locked(
    conn: &mut PgConnection,
    locked: &LockedAccount,
    checked: &CheckedCode,
) -> Result<(), Stop> {
    if checked.purpose != Purpose::EmailNewAddress && checked.address != locked.address {
        return Err(code_refused(&checked.purpose, "address_changed").into());
    }
    let claimed = sqlx::query(
        "UPDATE auth.email_code SET used_at = clock_timestamp() \
         WHERE id = $1 AND user_id = $2 AND purpose = $3 AND security_version = $4 \
           AND used_at IS NULL AND expires_at > clock_timestamp()",
    )
    .bind(checked.id.into_inner())
    .bind(checked.account.map(Uuid::into_inner))
    .bind(checked.purpose.as_str())
    .bind(locked.security_version)
    .execute(conn)
    .await?;
    if claimed.rows_affected() == 1 {
        Ok(())
    } else {
        Err(code_refused(&checked.purpose, "code_no_longer_open").into())
    }
}
