use sqlx::PgConnection;
use underlay_core::Uuid;

use crate::{AuthError, AuthResult};

/// Why a sign-in method stopped working.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovedBecause {
    Removed,
    /// It has a new secret, such as a changed password or new recovery codes. The
    /// live row stays, for you to change next in the same transaction.
    Replaced,
    /// A two-factor reset.
    Reset,
    /// The account was closed.
    Closed,
}

impl RemovedBecause {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::Replaced => "replaced",
            Self::Reset => "reset",
            Self::Closed => "closed",
        }
    }
}

/// Copy a method to `auth.removed_credential`, where nothing can sign in with it,
/// then delete the live one unless it is being replaced.
///
/// Call it in the transaction that removes a method or changes its secret, with
/// [`security_changed`](super::security_changed). It asks no hold, because the copy
/// is what a hold keeps. It locks the account, then the method. A column you added to
/// both tables is copied.
///
/// Hashing the same password more strongly is not a change.
///
/// `false` means the account has no such method, and nothing changed.
///
/// # Errors
///
/// [`AuthError::Internal`] if storage fails. Roll the transaction back.
#[must_use = "`false` means that nothing was moved"]
pub async fn move_to_removed(
    conn: &mut PgConnection,
    account: Uuid,
    credential: Uuid,
    because: RemovedBecause,
) -> AuthResult<bool> {
    let failed = |error| AuthError::Internal(format!("could not move a sign-in method: {error}"));
    super::lock_accounts(conn, &[account]).await?;
    let locked =
        sqlx::query("SELECT FROM auth.credential WHERE id = $1 AND user_id = $2 FOR UPDATE")
            .bind(credential.into_inner())
            .bind(account.into_inner())
            .execute(&mut *conn)
            .await
            .map_err(failed)?;
    if locked.rows_affected() == 0 {
        return Ok(false);
    }
    move_locked(conn, credential, because)
        .await
        .map_err(failed)?;
    Ok(true)
}

/// The same, for a method the caller has locked with its account.
pub(super) async fn move_locked(
    conn: &mut PgConnection,
    credential: Uuid,
    because: RemovedBecause,
) -> Result<(), sqlx::Error> {
    // By name, so that a product's own columns go too.
    sqlx::query(
        "INSERT INTO auth.removed_credential
         SELECT moved.* FROM auth.credential c
         LEFT JOIN auth.totp_credential t ON t.credential_id = c.id
         CROSS JOIN jsonb_populate_record(
             NULL::auth.removed_credential,
             to_jsonb(c) || jsonb_build_object(
                 'id', gen_random_uuid(), 'credential_id', c.id, 'added_at', c.created_at,
                 'last_counter', t.last_counter, 'backup_code_hashes', t.backup_code_hashes,
                 'removed_at', now(), 'reason', $2::text)
         ) AS moved
         WHERE c.id = $1",
    )
    .bind(credential.into_inner())
    .bind(because.as_str())
    .execute(&mut *conn)
    .await?;
    if because != RemovedBecause::Replaced {
        // Its `totp_credential` row goes with it.
        sqlx::query("DELETE FROM auth.credential WHERE id = $1")
            .bind(credential.into_inner())
            .execute(conn)
            .await?;
    }
    Ok(())
}

/// Move the account's authenticator, or only one whose set-up was never finished. The
/// caller has locked the account.
pub(super) async fn move_authenticator(
    conn: &mut PgConnection,
    account: Uuid,
    only_unfinished: bool,
) -> Result<(), sqlx::Error> {
    let found: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM auth.credential
         WHERE user_id = $1 AND type = 'totp' AND NOT (verified AND $2) FOR UPDATE",
    )
    .bind(account.into_inner())
    .bind(only_unfinished)
    .fetch_optional(&mut *conn)
    .await?;
    match found {
        Some(id) => move_locked(conn, id.into(), RemovedBecause::Removed).await,
        None => Ok(()),
    }
}
