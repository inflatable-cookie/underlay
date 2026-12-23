//! Checking a code from an authenticator, or a recovery code in its place.

use std::sync::Arc;
use std::time::SystemTime;

use sqlx::{types::Json, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::product::AccountProduct;
use super::proofs::AuthenticatorProof;
use super::refusal::{refused, Stop};
use super::service::Accounts;
use super::types::FlowError;
use crate::totp::{TotpError, TotpService};
use crate::{AuthError, SecretCipher};

/// What [`Accounts::with_authenticator`] adds.
pub(super) struct AuthenticatorParts {
    totp: TotpService,
    cipher: SecretCipher,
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
    /// Let sign-in check authenticator codes. Pass the service and key the product
    /// already sets authenticators up with.
    ///
    /// Without it, a sign-in that has to check one is [`FlowError::Unavailable`].
    #[must_use]
    pub fn with_authenticator(mut self, totp: TotpService, cipher: SecretCipher) -> Self {
        self.authenticator = Some(Arc::new(AuthenticatorParts { totp, cipher }));
        self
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
    ) -> Result<AuthenticatorProof, Stop> {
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
        let parts = self.authenticator.as_ref().ok_or_else(|| {
            AuthError::Internal("authenticator codes need `Accounts::with_authenticator`".into())
        })?;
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
        let (proof, used) = match verified {
            Ok(step) => {
                let used = sqlx::query(
                    "UPDATE auth.totp_credential SET last_counter = $2 \
                     WHERE credential_id = $1 AND last_counter < $2",
                )
                .bind(stored.id)
                .bind(i64::try_from(step.counter).unwrap_or(i64::MAX))
                .execute(&mut *conn)
                .await?;
                (AuthenticatorProof::Code, used)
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
                let used = sqlx::query(
                    "UPDATE auth.totp_credential \
                     SET backup_code_hashes = backup_code_hashes - $2 \
                     WHERE credential_id = $1 AND backup_code_hashes ? $2",
                )
                .bind(stored.id)
                .bind(&recovery[place])
                .execute(&mut *conn)
                .await?;
                (AuthenticatorProof::RecoveryCode, used)
            }
        };
        if used.rows_affected() == 0 {
            return Err(invalid("authenticator_code_used"));
        }
        sqlx::query("UPDATE auth.credential SET last_used_at = now() WHERE id = $1")
            .bind(stored.id)
            .execute(conn)
            .await?;
        Ok(proof)
    }
}
