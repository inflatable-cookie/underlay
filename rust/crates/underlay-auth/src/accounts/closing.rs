//! Closing an account and clearing what it leaves, for a deletion. See
//! [Forgetting and exporting an account](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/030-auth-and-session-systems.md#forgetting-and-exporting-an-account).

use std::collections::BTreeMap;

use sqlx::{AssertSqlSafe, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::removed::move_locked;
use super::security::change_security;
use super::service::lock_rows;
use super::{RemovedBecause, SessionEffect};
use crate::{AuthError, AuthResult};

/// One sort of record that [`forget_account`] clears. A legal hold can keep the first,
/// second or last by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountRecords {
    /// Sessions, sign-in attempts and alerts.
    Records,
    /// Passwords, authenticators, passkeys and Google, with those already removed.
    Methods,
    /// Unfinished sign-ins and codes.
    Challenges,
    /// The account itself. Its ID, status and dates stay. Clear it last, because this
    /// frees the address.
    Account,
}

/// Close an account for good. Every session ends, every open code closes, and every
/// method moves to `auth.removed_credential`. Nothing is lost yet.
///
/// Call it first in a transaction. It is safe to repeat. `false` means there is no such
/// account, as in a restored backup from before it was made.
///
/// # Errors
///
/// [`AuthError::Internal`] if storage fails. Roll the transaction back.
pub async fn close_account(conn: &mut PgConnection, account: Uuid) -> AuthResult<bool> {
    close(conn, account).await.map_err(failed)
}

async fn close(conn: &mut PgConnection, account: Uuid) -> Result<bool, sqlx::Error> {
    if lock_rows(conn, &[account]).await?.is_empty() {
        return Ok(false);
    }
    let id = account.into_inner();
    sqlx::query(
        "UPDATE auth.users SET status = 'deleted', updated_at = now()
         WHERE id = $1 AND status <> 'deleted'",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    let methods: Vec<RawUuid> = sqlx::query_scalar(
        "SELECT id FROM auth.credential WHERE user_id = $1 ORDER BY id FOR UPDATE",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    for method in methods {
        move_locked(conn, method.into(), RemovedBecause::Closed).await?;
    }
    let reason = "account_closed";
    change_security(conn, account, SessionEffect::EndAll { reason }).await?;
    Ok(true)
}

/// Clear one sort of record of a closed account, and say how many rows of each table
/// changed. Ask whether a hold keeps them first, in the same transaction.
///
/// Rows that hold only an address or an IP may be someone else's, and stay until their
/// time is up. A repeat finds nothing.
///
/// # Errors
///
/// [`AuthError::BadRequest`] if the account is still open, or [`AuthError::Internal`] if
/// storage fails. Roll the transaction back on both.
pub async fn forget_account(
    conn: &mut PgConnection,
    account: Uuid,
    what: AccountRecords,
) -> AuthResult<BTreeMap<&'static str, u64>> {
    lock_rows(conn, &[account]).await.map_err(failed)?;
    let id = account.into_inner();
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM auth.users WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(failed)?;
    if status.is_some_and(|status| status != "deleted") {
        return Err(AuthError::BadRequest("the account is still open".into()));
    }
    let statements: &[(&str, &str)] = match what {
        AccountRecords::Records => &[
            (
                "auth.session",
                "DELETE FROM auth.session WHERE user_id = $1",
            ),
            (
                "auth.login_attempt",
                "DELETE FROM auth.login_attempt WHERE user_id = $1",
            ),
            (
                "auth.security_alert_event",
                "DELETE FROM auth.security_alert_event WHERE lower(scope_key) = $1::uuid::text",
            ),
        ],
        // The authenticator's own row goes with its credential.
        AccountRecords::Methods => &[
            (
                "auth.credential",
                "DELETE FROM auth.credential WHERE user_id = $1",
            ),
            (
                "auth.removed_credential",
                "DELETE FROM auth.removed_credential WHERE user_id = $1",
            ),
        ],
        AccountRecords::Challenges => &[
            ("auth.state", "DELETE FROM auth.state WHERE user_id = $1"),
            (
                "auth.email_code",
                "DELETE FROM auth.email_code WHERE user_id = $1",
            ),
            (
                "auth.verification_session",
                "DELETE FROM auth.verification_session WHERE user_id = $1",
            ),
        ],
        AccountRecords::Account => &[(
            "auth.users",
            "UPDATE auth.users SET email = 'deleted-' || id || '@deleted.invalid',
                 suspension_reason = NULL, email_verified_at = NULL,
                 provider_verified_email = NULL, failed_login_count = 0, lockout_until = NULL,
                 factor_setup_until = NULL, last_active_at = NULL, updated_at = now()
             WHERE id = $1 AND (email <> 'deleted-' || id || '@deleted.invalid'
                 OR failed_login_count <> 0
                 OR num_nonnulls(suspension_reason, email_verified_at, provider_verified_email,
                     lockout_until, factor_setup_until, last_active_at) > 0)",
        )],
    };
    let mut changed = BTreeMap::new();
    for (table, sql) in statements {
        let done = sqlx::query(*sql).bind(id).execute(&mut *conn).await;
        changed.insert(*table, done.map_err(failed)?.rows_affected());
    }
    Ok(changed)
}

/// Delete the empty row of a forgotten account, once nothing points at it. Do nothing else
/// in the transaction.
///
/// `false` means that some row still points at it. Every table with a foreign key to
/// `auth.users` is looked at, so no cascade ever deletes anything. It is safe to repeat.
///
/// # Errors
///
/// [`AuthError::BadRequest`] if the account was not closed and forgotten, or
/// [`AuthError::Internal`] if storage fails. Roll the transaction back on both.
pub async fn remove_shell(conn: &mut PgConnection, account: Uuid) -> AuthResult<bool> {
    let id = account.into_inner();
    // No row can start to point at it while this lock is held.
    let is_shell: Option<bool> = sqlx::query_scalar(
        "SELECT status = 'deleted' AND email = 'deleted-' || id || '@deleted.invalid'
         FROM auth.users WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(failed)?;
    match is_shell {
        None => return Ok(true),
        Some(false) => {
            let why = "the account was not closed and forgotten";
            return Err(AuthError::BadRequest(why.into()));
        }
        Some(true) => {}
    }
    // Quoted by Postgres. A key of several columns is looked up by the one that holds the ID.
    let looks: Vec<String> = sqlx::query_scalar(
        "SELECT format('SELECT EXISTS (SELECT FROM %s WHERE %I = $1)', c.conrelid::regclass,
             a.attname)
         FROM pg_catalog.pg_constraint c
         CROSS JOIN LATERAL unnest(c.conkey, c.confkey) AS key (from_column, to_column)
         JOIN pg_catalog.pg_attribute a
             ON a.attrelid = c.conrelid AND a.attnum = key.from_column
         JOIN pg_catalog.pg_attribute target
             ON target.attrelid = c.confrelid AND target.attnum = key.to_column
         WHERE c.contype = 'f' AND c.confrelid = 'auth.users'::regclass AND target.attname = 'id'
         ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(failed)?;
    for look in looks {
        let points: bool = sqlx::query_scalar(AssertSqlSafe(look))
            .bind(id)
            .fetch_one(&mut *conn)
            .await
            .map_err(failed)?;
        if points {
            return Ok(false);
        }
    }
    sqlx::query("DELETE FROM auth.users WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await
        .map_err(failed)?;
    Ok(true)
}

fn failed(error: sqlx::Error) -> AuthError {
    AuthError::Internal(format!("could not close or clear an account: {error}"))
}
