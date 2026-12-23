//! Checking a code from an authenticator, or a recovery code in its place, and keeping
//! its secret encrypted.

use std::sync::Arc;
use std::time::SystemTime;

use sqlx::{types::Json, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::live::Enrolled;
use super::mailer::{AccountMessage, MessageContent};
use super::product::AccountProduct;
use super::proofs::AuthenticatorProof;
use super::refusal::{refused, Stop};
use super::removed::move_authenticator;
use super::service::{lock_rows, Accounts, LockedAccount};
use super::types::{Caller, FlowError};
use crate::totp::{TotpError, TotpService};
use crate::{AuthError, SecretCipher};

/// Some older code marks a secret in plain text with this.
const PLAIN: &str = "plain:";

/// What [`Accounts::with_authenticator`] adds.
pub(super) struct AuthenticatorParts {
    pub totp: TotpService,
    pub cipher: SecretCipher,
}

/// What was typed, once it is used up.
#[derive(Debug, Clone, Copy)]
pub(super) enum Used {
    Code,
    RecoveryCode { left: usize },
}

impl Used {
    pub(super) fn proof(self) -> AuthenticatorProof {
        match self {
            Self::Code => AuthenticatorProof::Code,
            Self::RecoveryCode { .. } => AuthenticatorProof::RecoveryCode,
        }
    }
}

/// An authenticator that is on. The last two are null if its replay record is gone.
#[derive(sqlx::FromRow)]
struct Stored {
    id: RawUuid,
    secret_encrypted: String,
    last_counter: Option<i64>,
    backup_code_hashes: Option<Json<Vec<String>>>,
}

impl<P: AccountProduct> Accounts<P> {
    /// Let authenticators be set up and checked. If the product has some already, pass
    /// the settings and key they were set up with.
    ///
    /// Stop start-up if the key is not set. Without this, whatever has to set one up or
    /// check one is [`FlowError::Unavailable`]. A secret stored in plain text is refused
    /// too, whatever `cipher` allows: see
    /// [`encrypt_authenticator_secrets`](Self::encrypt_authenticator_secrets).
    #[must_use]
    pub fn with_authenticator(mut self, totp: TotpService, cipher: SecretCipher) -> Self {
        let cipher = cipher.with_plain_migration(false);
        self.authenticator = Some(Arc::new(AuthenticatorParts { totp, cipher }));
        self
    }

    pub(super) fn authenticator(&self) -> Result<&AuthenticatorParts, AuthError> {
        self.authenticator.as_deref().ok_or_else(|| {
            AuthError::Internal("authenticators need `Accounts::with_authenticator`".into())
        })
    }

    /// Check that the key opens every authenticator secret stored, then encrypt those
    /// stored in plain text. Returns how many it encrypted.
    ///
    /// Call it at start-up, before anyone is served, and stop if it fails. It changes one
    /// row at a time, so after an interruption run it again. Once nothing is left it only
    /// checks the key.
    ///
    /// It takes Base32 text, with or without `plain:` before it. It also moves
    /// authenticators that were never finished to `auth.removed_credential`.
    ///
    /// # Errors
    ///
    /// [`FlowError::Unavailable`] if there is no key, the key does not open a stored
    /// secret, or something else is stored where a secret should be. Nothing is
    /// encrypted unless every row passes. Print it with `{:?}` to see why: that names the
    /// row in `auth.credential`, never what is in it.
    pub async fn encrypt_authenticator_secrets(&self) -> Result<u64, FlowError> {
        let parts = self.authenticator().map_err(FlowError::Unavailable)?;
        let unfinished: Vec<RawUuid> = sqlx::query_scalar(
            "SELECT user_id FROM auth.credential WHERE type = 'totp' AND NOT verified",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(Stop::from)?;
        for account in unfinished {
            let mut tx = self.pool.begin().await.map_err(Stop::from)?;
            lock_rows(&mut tx, &[account.into()])
                .await
                .map_err(Stop::from)?;
            // It may have been finished since.
            move_authenticator(&mut tx, account.into(), true)
                .await
                .map_err(Stop::from)?;
            tx.commit().await.map_err(Stop::from)?;
        }
        let mut plain = Vec::new();
        let mut after = None;
        loop {
            let page: Vec<(RawUuid, String)> = sqlx::query_as(
                "SELECT id, secret_encrypted FROM auth.credential \
                 WHERE type = 'totp' AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT 500",
            )
            .bind(after)
            .fetch_all(&self.pool)
            .await
            .map_err(Stop::from)?;
            let Some((last, _)) = page.last() else {
                break;
            };
            after = Some(*last);
            for (id, stored) in page {
                if parts.is_plain(id, &stored)? {
                    plain.push(id);
                }
            }
        }
        let mut encrypted = 0;
        for id in plain {
            encrypted += self.encrypt_secret(parts, id).await?;
        }
        Ok(encrypted)
    }

    /// Only if it is still what was read, because it may have been encrypted or replaced.
    async fn encrypt_secret(
        &self,
        parts: &AuthenticatorParts,
        id: RawUuid,
    ) -> Result<u64, FlowError> {
        let stored: Option<String> =
            sqlx::query_scalar("SELECT secret_encrypted FROM auth.credential WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .map_err(Stop::from)?;
        let Some(stored) = stored else {
            return Ok(0);
        };
        if !parts.is_plain(id, &stored)? {
            return Ok(0);
        }
        let secret = stored.strip_prefix(PLAIN).unwrap_or(&stored);
        let encrypted = parts
            .cipher
            .encrypt(secret)
            .map_err(FlowError::Unavailable)?;
        let changed = sqlx::query(
            "UPDATE auth.credential SET secret_encrypted = $3, updated_at = now() \
             WHERE id = $1 AND secret_encrypted = $2",
        )
        .bind(id)
        .bind(&stored)
        .bind(encrypted)
        .execute(&self.pool)
        .await
        .map_err(Stop::from)?;
        Ok(changed.rows_affected())
    }

    /// Tell the person that a recovery code was used, if that is what it was. Call it
    /// after the commit.
    pub(super) fn tell_of_recovery_code(
        &self,
        locked: &LockedAccount,
        used: Used,
    ) -> Result<(), FlowError> {
        match used {
            Used::Code => Ok(()),
            Used::RecoveryCode { left } => self.send_behind_the_reply(AccountMessage {
                account: Some(locked.id),
                address: locked.address.clone(),
                content: MessageContent::RecoveryCodeUsed { left },
            }),
        }
    }

    /// Count a guess at an account's authenticator or recovery codes, and commit it.
    /// Every flow that takes one shares this count.
    pub(super) async fn count_authenticator_guess(&self, account: Uuid) -> Result<(), FlowError> {
        let count = self.parts()?.limits.count(
            "authenticator_guess",
            &[&account.to_string()],
            self.settings.codes().authenticator_guesses_per_hour,
        );
        self.take(&[count]).await
    }

    /// Check what was typed and use it up. The caller has counted the guess, and holds
    /// the account's lock. If the transaction rolls back, it still works.
    pub(super) async fn use_authenticator(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        typed: &str,
    ) -> Result<Used, Stop> {
        let invalid = |reason| Stop::from(refused("auth.2fa_invalid", reason));
        let stored: Option<Stored> = sqlx::query_as(
            r#"
            SELECT c.id, c.secret_encrypted, t.last_counter, t.backup_code_hashes
            FROM auth.credential AS c
            LEFT JOIN auth.totp_credential AS t ON t.credential_id = c.id
            WHERE c.user_id = $1 AND c.type = 'totp' AND c.verified
            "#,
        )
        .bind(account.into_inner())
        .fetch_optional(&mut *conn)
        .await?;
        let stored = stored.ok_or_else(|| invalid("no_authenticator"))?;
        let parts = self.authenticator()?;
        let (Some(last), Some(Json(recovery))) = (stored.last_counter, stored.backup_code_hashes)
        else {
            return Err(AuthError::Internal("an authenticator has no replay record".into()).into());
        };

        let secret = parts.cipher.decrypt(&stored.secret_encrypted)?;
        let verified = parts.totp.verify_totp_with_replay_protection(
            &secret,
            typed,
            SystemTime::now(),
            u64::try_from(last).unwrap_or_default(),
        );
        // Both updates are conditional, because the product's own code may use a code up
        // without the account's lock.
        let used = match verified {
            Ok(step) => {
                let moved = sqlx::query(
                    "UPDATE auth.totp_credential SET last_counter = $2 \
                     WHERE credential_id = $1 AND last_counter < $2",
                )
                .bind(stored.id)
                .bind(i64::try_from(step.counter).unwrap_or(i64::MAX))
                .execute(&mut *conn)
                .await?;
                (moved.rows_affected() == 1).then_some(Used::Code)
            }
            Err(TotpError::InvalidSecret) => {
                let error = AuthError::Internal("an authenticator's secret is not valid".into());
                return Err(error.into());
            }
            Err(TotpError::InvalidCode | TotpError::Replay) => {
                let place = parts
                    .totp
                    .verify_backup_code(typed, &recovery)
                    .map_err(|_| invalid("authenticator_code_wrong"))?;
                let left: Option<i32> = sqlx::query_scalar(
                    "UPDATE auth.totp_credential \
                     SET backup_code_hashes = backup_code_hashes - $2 \
                     WHERE credential_id = $1 AND backup_code_hashes ? $2 \
                     RETURNING jsonb_array_length(backup_code_hashes)",
                )
                .bind(stored.id)
                .bind(&recovery[place])
                .fetch_optional(&mut *conn)
                .await?;
                left.map(|left| Used::RecoveryCode {
                    left: usize::try_from(left).unwrap_or_default(),
                })
            }
        };
        let used = used.ok_or_else(|| invalid("authenticator_code_used"))?;
        sqlx::query("UPDATE auth.credential SET last_used_at = now() WHERE id = $1")
            .bind(stored.id)
            .execute(conn)
            .await?;
        Ok(used)
    }
}

impl AuthenticatorParts {
    /// Whether a stored secret is in plain text. An error if it is neither that nor
    /// encrypted with this key.
    fn is_plain(&self, id: RawUuid, stored: &str) -> Result<bool, FlowError> {
        let failed = |what: &str| {
            let message = format!("authenticator {id}: {what}");
            FlowError::Unavailable(AuthError::Internal(message))
        };
        if SecretCipher::is_encrypted(stored) {
            return match self.cipher.decrypt(stored) {
                Ok(_) => Ok(false),
                Err(_) => Err(failed("this key does not open its secret")),
            };
        }
        let secret = stored.strip_prefix(PLAIN).unwrap_or(stored);
        match self.totp.decode_secret(secret) {
            Ok(bytes) if !bytes.is_empty() => Ok(true),
            _ => Err(failed("what is stored is not a secret")),
        }
    }
}

/// `auth.2fa_not_set_up` unless an authenticator is on.
pub(super) async fn needs_authenticator(
    conn: &mut PgConnection,
    account: Uuid,
) -> Result<(), Stop> {
    if Enrolled::read(conn, account).await?.authenticator {
        Ok(())
    } else {
        Err(refused("auth.2fa_not_set_up", "no_authenticator").into())
    }
}

/// Inside a session, a refused code is worth a line in the log.
pub(super) fn log_refused<T>(caller: &Caller, account: Uuid, result: &Result<T, FlowError>) {
    if let Err(error @ FlowError::Refused(_)) = result {
        tracing::warn!(
            request_id = %caller.request_id,
            user_id = %account,
            refusal = %error,
            "an authenticator or recovery code was refused"
        );
    }
}
