//! Codes anyone can ask for without signing in.
//!
//! Each start gives an attempt ID, and a guess counts only against its own attempt.
//! So nobody can close or use up a code by asking for another, or by guessing.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::action_proofs::{ActionProof, Earned};
use super::address::can_be_an_address;
use super::codes::{claim_locked, code_refused, needs_transaction, CheckedCode, Guessed, NewCode};
use super::limits::{group, source, Count};
use super::mailer::{AccountMessage, MessageContent};
use super::product::AccountProduct;
use super::proofs::fold_address;
use super::refusal::{limited, refused, with_retry, Stop};
use super::service::{Accounts, LockedAccount};
use super::types::{Caller, FlowError, Method, PendingCode, Purpose};

/// A `contact_confirm` code someone typed correctly, for [`claim_contact`]. It is
/// its own type because it proves nothing about an account.
#[derive(Debug, Clone)]
pub struct CheckedContact(CheckedCode);

/// Someone held this address at this time. For an optional message's consent record,
/// and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedAddress {
    /// Folded.
    pub address: String,
    pub proved_at: DateTime<Utc>,
}

impl<P: AccountProduct> Accounts<P> {
    /// Ask for a password reset code.
    ///
    /// The reply is the same for every address, and nothing about the account is
    /// looked at before it is given: finding the account, storing the code and
    /// sending it all happen behind it. `resend` is the attempt being replaced.
    ///
    /// # Errors
    ///
    /// `auth.rate_limited`, which says nothing about the address, or
    /// [`FlowError::Unavailable`].
    pub async fn reset_start(
        &self,
        caller: &Caller,
        address: &str,
        resend: Option<Uuid>,
    ) -> Result<PendingCode, FlowError> {
        let purpose = Purpose::PasswordReset;
        let address = fold_address(address);
        let parts = Arc::clone(self.parts()?);
        self.take_public(caller, &self.public_send(caller, &purpose, &address)?)
            .await?;
        let (code, hash) = parts.new_code().await.map_err(FlowError::Unavailable)?;
        let attempt_id = Uuid::from(RawUuid::new_v4());

        let held = parts.in_hand.hold();
        let accounts = self.clone();
        let request_id = caller.request_id.clone();
        tokio::spawn(async move {
            let _held = held;
            let stored: Result<_, FlowError> =
                with_retry!(accounts.try_store_reset(attempt_id, &address, resend, &hash));
            match stored {
                Ok(Some((account, expires_at))) => {
                    let message = AccountMessage {
                        account: Some(account),
                        address,
                        content: MessageContent::Code {
                            purpose,
                            code,
                            expires_at,
                            attempt_id: None,
                        },
                    };
                    parts.send_and_log(message).await;
                }
                Ok(None) => tracing::info!(%request_id, "a reset request sent nothing"),
                Err(error) => {
                    tracing::error!(%request_id, %error, "a reset code could not be stored");
                }
            }
        });
        Ok(PendingCode { attempt_id })
    }

    /// `None` if there is nobody to send to, or enough codes are live already. The
    /// person was not told, so that must not show either.
    async fn try_store_reset(
        &self,
        id: Uuid,
        address: &str,
        resend: Option<Uuid>,
        hash: &str,
    ) -> Result<Option<(Uuid, DateTime<Utc>)>, Stop> {
        let settings = self.settings.codes();
        let mut tx = self.open().await?;
        let Some(account) = account_at(&mut tx, address).await? else {
            return Ok(None);
        };
        let Some(locked) = LockedAccount::lock(&mut tx, account).await? else {
            return Ok(None);
        };
        if locked.address != address || locked.check_may_reset(settings).is_err() {
            return Ok(None);
        }
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM auth.email_code \
             WHERE user_id = $1 AND purpose = 'password_reset' AND used_at IS NULL \
               AND attempts < max_attempts AND expires_at > clock_timestamp() \
               AND id IS DISTINCT FROM $2",
        )
        .bind(account.into_inner())
        .bind(resend.map(Uuid::into_inner))
        .fetch_one(&mut *tx)
        .await?;
        if live >= i64::from(settings.sends_per_hour) {
            return Ok(None);
        }
        let purpose = Purpose::PasswordReset;
        replace(&mut tx, resend, &purpose, Some(account), address).await?;
        let expires_at = self
            .insert_code(
                &mut tx,
                &NewCode {
                    id,
                    account: Some((account, locked.security_version)),
                    address,
                    purpose: &purpose,
                    target: None,
                    hash,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(Some((account, expires_at)))
    }

    /// Exchange a reset code for the action proof that lets a new password be set.
    /// Spend it with [`claim_reset_proof`](Self::claim_reset_proof).
    ///
    /// # Errors
    ///
    /// `auth.password_reset.invalid_code` for every code that fails and for an
    /// account that may not reset, `auth.rate_limited`, or
    /// [`FlowError::Unavailable`].
    pub async fn reset_verify(
        &self,
        caller: &Caller,
        attempt_id: Uuid,
        typed: &str,
    ) -> Result<ActionProof, FlowError> {
        let purpose = Purpose::PasswordReset;
        let checked = self
            .check_attempt(caller, attempt_id, &purpose, typed)
            .await?;
        with_retry!(self.try_reset_verify(&checked))
    }

    async fn try_reset_verify(&self, checked: &CheckedCode) -> Result<ActionProof, Stop> {
        let refuse = |reason| code_refused(&checked.purpose, reason);
        let account = checked.account.ok_or_else(|| refuse("account_missing"))?;
        let mut tx = self.open().await?;
        let locked = LockedAccount::lock(&mut tx, account)
            .await?
            .ok_or_else(|| refuse("account_missing"))?;
        locked
            .check_may_reset(self.settings.codes())
            .map_err(|(_, reason)| refuse(reason))?;
        claim_locked(&mut tx, &locked, checked).await?;
        let proof = self
            .store_proof(
                &mut tx,
                &Earned {
                    account,
                    session: None,
                    purpose: &checked.purpose,
                    target: None,
                    method: Method::EmailCode,
                    address: Some(&checked.address),
                    security_version: locked.security_version,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(proof)
    }

    /// Send a code to an address someone gave for optional mail.
    ///
    /// Its counts are its own, so it can never use up a sign-in or reset code.
    /// `resend` is the attempt being replaced. The reply does not wait for the send.
    ///
    /// # Errors
    ///
    /// `auth.rate_limited`, `auth.bad_request` for text that is not an address, or
    /// [`FlowError::Unavailable`].
    pub async fn contact_confirm_start(
        &self,
        caller: &Caller,
        address: &str,
        resend: Option<Uuid>,
    ) -> Result<PendingCode, FlowError> {
        self.start_for_address(caller, &Purpose::ContactConfirm, address, resend)
            .await
    }

    /// Check a `contact_confirm` code. Then call [`claim_contact`] in the transaction
    /// that records the consent.
    ///
    /// # Errors
    ///
    /// `auth.email_totp.invalid_code` for every code that fails, `auth.rate_limited`,
    /// or [`FlowError::Unavailable`].
    pub async fn contact_confirm_check(
        &self,
        caller: &Caller,
        attempt_id: Uuid,
        typed: &str,
    ) -> Result<CheckedContact, FlowError> {
        self.check_attempt(caller, attempt_id, &Purpose::ContactConfirm, typed)
            .await
            .map(CheckedContact)
    }

    /// Start a purpose that names no account. It never looks for one.
    pub(super) async fn start_for_address(
        &self,
        caller: &Caller,
        purpose: &Purpose,
        address: &str,
        resend: Option<Uuid>,
    ) -> Result<PendingCode, FlowError> {
        let address = fold_address(address);
        if !can_be_an_address(&address) {
            return Err(refused("auth.bad_request", "not_an_address"));
        }
        self.take_public(caller, &self.public_send(caller, purpose, &address)?)
            .await?;
        let (code, hash) = self
            .parts()?
            .new_code()
            .await
            .map_err(FlowError::Unavailable)?;
        let attempt_id = Uuid::from(RawUuid::new_v4());
        let expires_at = self
            .store_for_address(attempt_id, purpose, &address, resend, &hash)
            .await?;
        self.send_behind_the_reply(AccountMessage {
            account: None,
            address,
            content: MessageContent::Code {
                purpose: purpose.clone(),
                code,
                expires_at,
                attempt_id: None,
            },
        })?;
        Ok(PendingCode { attempt_id })
    }

    async fn store_for_address(
        &self,
        id: Uuid,
        purpose: &Purpose,
        address: &str,
        resend: Option<Uuid>,
        hash: &str,
    ) -> Result<DateTime<Utc>, Stop> {
        let most = self.address_limits(purpose).0;
        let mut tx = self.open().await?;
        // One start at a time for each address, so the count below is right.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("auth.email_code {} {address}", purpose.as_str()))
            .execute(&mut *tx)
            .await?;
        // The oldest live code goes first, so the wait is until it does.
        let (live, wait): (i64, Option<f64>) = sqlx::query_as(
            r#"
            SELECT count(*),
                   EXTRACT(EPOCH FROM min(expires_at) - clock_timestamp())::float8
            FROM auth.email_code
            WHERE user_id IS NULL AND used_at IS NULL AND purpose = $1
              AND lower(email COLLATE "C") = $2
              AND attempts < max_attempts AND expires_at > clock_timestamp()
              AND id IS DISTINCT FROM $3
            "#,
        )
        .bind(purpose.as_str())
        .bind(address)
        .bind(resend.map(Uuid::into_inner))
        .fetch_one(&mut *tx)
        .await?;
        if live >= i64::from(most) {
            let wait = wait.unwrap_or_default().clamp(1.0, 900.0).ceil();
            return Err(limited(std::time::Duration::from_secs_f64(wait)).into());
        }
        replace(&mut tx, resend, purpose, None, address).await?;
        let expires_at = self
            .insert_code(
                &mut tx,
                &NewCode {
                    id,
                    account: None,
                    address,
                    purpose,
                    target: None,
                    hash,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(expires_at)
    }

    /// Count a guess for the IP, then against its attempt, then compare it. Each count
    /// commits before the next move. Whatever is wrong with the attempt, it does the
    /// same work.
    pub(super) async fn check_attempt(
        &self,
        caller: &Caller,
        attempt_id: Uuid,
        purpose: &Purpose,
        typed: &str,
    ) -> Result<CheckedCode, FlowError> {
        let parts = self.parts()?;
        let guesses = self.ip_guess(caller, purpose)?;
        self.take_public(caller, &[guesses]).await?;
        // A commit of its own. If this fails, the count above stands and the code is
        // never compared, so the caller learns nothing.
        let guessed: Option<Guessed> = sqlx::query_as(
            r#"
            UPDATE auth.email_code SET attempts = attempts + 1
            WHERE id = $1 AND purpose = $2 AND used_at IS NULL
              AND attempts < max_attempts AND expires_at > clock_timestamp()
            RETURNING id, user_id, email, code_hash
            "#,
        )
        .bind(attempt_id.into_inner())
        .bind(purpose.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;

        let hash = guessed.as_ref().map(|guessed| guessed.code_hash.clone());
        let same = parts.matches(typed, hash).await;
        match (same.map_err(FlowError::Unavailable)?, guessed) {
            (true, Some(guessed)) => Ok(guessed.checked(purpose)),
            (_, guessed) => {
                let reason = if guessed.is_some() {
                    "code_wrong"
                } else {
                    "code_missing"
                };
                tracing::warn!(
                    request_id = %caller.request_id,
                    purpose = purpose.as_str(),
                    reason,
                    "an emailed code was refused"
                );
                Err(code_refused(purpose, reason))
            }
        }
    }

    /// The count of public guesses from one source.
    pub(super) fn ip_guess(&self, caller: &Caller, purpose: &Purpose) -> Result<Count, FlowError> {
        Ok(self.parts()?.limits.count(
            "ip_guess",
            &[group(purpose), &source(caller)],
            self.settings.codes().guesses_per_ip,
        ))
    }

    /// The counts a public send takes a place in, widest first.
    fn public_send(
        &self,
        caller: &Caller,
        purpose: &Purpose,
        address: &str,
    ) -> Result<[Count; 3], FlowError> {
        let limits = &self.parts()?.limits;
        let (each, from_one_ip) = self.address_limits(purpose);
        let source = source(caller);
        let name = purpose.as_str();
        Ok([
            limits.count(
                "ip_send",
                &[group(purpose), &source],
                self.settings.codes().sends_per_ip,
            ),
            limits.count("ip_address_send", &[name, &source, address], from_one_ip),
            limits.count("address_send", &[name, address], each),
        ])
    }

    /// Sends per hour to one address, and from one IP to it.
    fn address_limits(&self, purpose: &Purpose) -> (u32, u32) {
        let codes = self.settings.codes();
        match purpose {
            Purpose::ContactConfirm => (
                codes.contact_sends_per_hour,
                codes.contact_sends_per_ip_and_address,
            ),
            _ => (codes.sends_per_hour, codes.sends_per_ip_and_address),
        }
    }
}

/// Use up a checked `contact_confirm` code, in the transaction that records what it
/// is for. If the address has an account, it locks that, so call it before the
/// transaction locks anything else of theirs.
///
/// It creates no account, starts no session and verifies nothing on an account.
///
/// # Errors
///
/// `auth.email_totp.invalid_code` if it was used, replaced or closed since it was
/// checked. [`FlowError::Unavailable`], also outside a transaction.
pub async fn claim_contact(
    conn: &mut PgConnection,
    checked: &CheckedContact,
) -> Result<ConfirmedAddress, FlowError> {
    needs_transaction(conn).map_err(FlowError::Unavailable)?;
    let code = &checked.0;
    // A change to the account closes this code, so take the account first and let
    // whichever came first win.
    if let Some(account) = account_at(conn, &code.address).await.map_err(Stop::from)? {
        LockedAccount::lock(conn, account)
            .await
            .map_err(Stop::from)?;
    }
    Ok(ConfirmedAddress {
        address: code.address.clone(),
        proved_at: claim_for_address(conn, code).await?,
    })
}

/// Use up a checked code that names no account, and say when. Call it with the
/// account that has the address locked, if there is one.
pub(super) async fn claim_for_address(
    conn: &mut PgConnection,
    code: &CheckedCode,
) -> Result<DateTime<Utc>, Stop> {
    let used_at: Option<DateTime<Utc>> = sqlx::query_scalar(
        "UPDATE auth.email_code SET used_at = clock_timestamp() \
         WHERE id = $1 AND user_id IS NULL AND purpose = $2 AND used_at IS NULL \
           AND expires_at > clock_timestamp() \
         RETURNING used_at",
    )
    .bind(code.id.into_inner())
    .bind(code.purpose.as_str())
    .fetch_optional(conn)
    .await?;
    Ok(used_at.ok_or_else(|| code_refused(&code.purpose, "code_no_longer_open"))?)
}

/// The account that has a folded address, without a lock.
pub(super) async fn account_at(
    conn: &mut PgConnection,
    address: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    let found: Option<RawUuid> =
        sqlx::query_scalar(r#"SELECT id FROM auth.users WHERE lower(email COLLATE "C") = $1"#)
            .bind(address)
            .fetch_optional(conn)
            .await?;
    Ok(found.map(Uuid::from))
}

/// Close the one attempt a resend replaces, if it was for the same thing.
async fn replace(
    conn: &mut PgConnection,
    attempt: Option<Uuid>,
    purpose: &Purpose,
    account: Option<Uuid>,
    address: &str,
) -> Result<(), sqlx::Error> {
    let Some(attempt) = attempt else {
        return Ok(());
    };
    sqlx::query(
        r#"
        UPDATE auth.email_code SET used_at = now()
        WHERE id = $1 AND purpose = $2 AND user_id IS NOT DISTINCT FROM $3
          AND lower(email COLLATE "C") = $4 AND used_at IS NULL
        "#,
    )
    .bind(attempt.into_inner())
    .bind(purpose.as_str())
    .bind(account.map(Uuid::into_inner))
    .bind(address)
    .execute(conn)
    .await?;
    Ok(())
}
