use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use crate::{AuthError, AuthResult};

/// What a security change does to the account's sessions.
#[derive(Debug, Clone, Copy)]
pub enum SessionEffect<'a> {
    /// They stay as they are.
    Keep,
    /// They stay, but every one except `except` is basic again, and no longer a
    /// fresh sign-in. For removing a second factor.
    Lower { except: Option<Uuid> },
    /// These end. IDs from another account are ignored.
    End {
        sessions: &'a [Uuid],
        reason: &'a str,
    },
    /// All of them end.
    EndAll { reason: &'a str },
}

/// What [`security_changed`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityChange {
    /// Anything created after the change stores this version.
    pub security_version: i32,
    pub sessions_ended: Vec<Uuid>,
}

/// Put everything proved about an account so far out of date.
///
/// Call it in the transaction that changes a password, method, address, status
/// or role, after the change has claimed its own proof. It locks the account,
/// raises `security_version`, and closes the account's unfinished challenges,
/// codes and action proofs, with the unfinished `entry`, `google_confirm` and
/// `contact_confirm` codes sent to its address. Then it applies `sessions`.
///
/// After an address change, call it once the new address is on the account, so
/// codes sent there earlier are closed. A code to the old address no longer
/// leads to this account.
///
/// It closes rows only in the shared tables. A product closes its own.
///
/// # Errors
///
/// [`AuthError::UserNotFound`] if there is no such account, or
/// [`AuthError::Internal`] if storage fails. Roll the transaction back on both.
pub async fn security_changed(
    conn: &mut PgConnection,
    account: Uuid,
    sessions: SessionEffect<'_>,
) -> AuthResult<SecurityChange> {
    change_security(conn, account, sessions)
        .await
        .map_err(|error| AuthError::Internal(format!("security change failed: {error}")))?
        .ok_or(AuthError::UserNotFound)
}

/// [`security_changed`] with the storage error kept, so a flow can tell a deadlock.
/// `None` is no such account.
pub(super) async fn change_security(
    conn: &mut PgConnection,
    account: Uuid,
    sessions: SessionEffect<'_>,
) -> Result<Option<SecurityChange>, sqlx::Error> {
    let account = account.into_inner();

    // The update holds the account as FOR NO KEY UPDATE until the end. The rest
    // follows the contract's lock order: challenges, codes, proofs, sessions.
    let raised: Option<(i32, String)> = sqlx::query_as(
        r#"
        UPDATE auth.users
        SET security_version = security_version + 1, updated_at = clock_timestamp()
        WHERE id = $1
        RETURNING security_version, lower(btrim(email) COLLATE "C")
        "#,
    )
    .bind(account)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((security_version, address)) = raised else {
        return Ok(None);
    };

    sqlx::query(
        r#"
        WITH open AS (
            SELECT id FROM auth.state WHERE user_id = $1 ORDER BY id FOR UPDATE
        )
        DELETE FROM auth.state AS s USING open WHERE s.id = open.id
        "#,
    )
    .bind(account)
    .execute(&mut *conn)
    .await?;

    // Codes that may have no account are found by address. Purposes are listed
    // so the partial index on open addresses is used.
    sqlx::query(
        r#"
        WITH open AS (
            SELECT id FROM auth.email_code
            WHERE used_at IS NULL
              AND (
                  user_id = $1
                  OR (
                      user_id IS NULL
                      AND purpose IN ('entry', 'google_confirm', 'contact_confirm')
                      AND lower(email COLLATE "C") = $2
                  )
              )
            ORDER BY id FOR UPDATE
        )
        UPDATE auth.email_code AS c SET used_at = now() FROM open WHERE c.id = open.id
        "#,
    )
    .bind(account)
    .bind(&address)
    .execute(&mut *conn)
    .await?;

    sqlx::query(
        r#"
        WITH open AS (
            SELECT id FROM auth.verification_session
            WHERE user_id = $1 AND used_at IS NULL
            ORDER BY id FOR UPDATE
        )
        UPDATE auth.verification_session AS v SET used_at = now() FROM open WHERE v.id = open.id
        "#,
    )
    .bind(account)
    .execute(&mut *conn)
    .await?;

    let sessions_ended = match sessions {
        SessionEffect::Keep => Vec::new(),
        SessionEffect::Lower { except } => {
            lower_sessions(conn, account, except).await?;
            Vec::new()
        }
        SessionEffect::End { sessions, reason } => {
            end_sessions(conn, account, Some(sessions), reason).await?
        }
        SessionEffect::EndAll { reason } => end_sessions(conn, account, None, reason).await?,
    };

    Ok(Some(SecurityChange {
        security_version,
        sessions_ended,
    }))
}

/// End sessions that either column still calls live, and set both.
async fn end_sessions(
    conn: &mut PgConnection,
    account: RawUuid,
    only: Option<&[Uuid]>,
    reason: &str,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let only: Option<Vec<RawUuid>> =
        only.map(|ids| ids.iter().copied().map(Uuid::into_inner).collect());
    let ended: Vec<RawUuid> = sqlx::query_scalar(
        r#"
        WITH live AS (
            SELECT id FROM auth.session
            WHERE user_id = $1
              AND ($2::uuid[] IS NULL OR id = ANY ($2))
              AND (is_active OR status = 'active')
            ORDER BY id FOR UPDATE
        )
        UPDATE auth.session AS s
        SET is_active = FALSE,
            status = CASE WHEN s.status = 'expired' THEN 'expired' ELSE 'revoked' END,
            revoked_at = COALESCE(s.revoked_at, now()),
            revocation_reason = COALESCE(s.revocation_reason, $3),
            updated_at = now()
        FROM live WHERE s.id = live.id
        RETURNING s.id
        "#,
    )
    .bind(account)
    .bind(only)
    .bind(reason)
    .fetch_all(conn)
    .await?;
    let mut ended: Vec<Uuid> = ended.into_iter().map(Uuid::from).collect();
    ended.sort_unstable();
    Ok(ended)
}

/// Keep only the proof that a session began with. An emailed code beside a
/// password was its second factor, so it goes too.
///
/// The session is no longer a fresh sign-in either: that time may be when the
/// removed factor was proved. Null would fall back to `created_at`.
async fn lower_sessions(
    conn: &mut PgConnection,
    account: RawUuid,
    except: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        WITH live AS (
            SELECT id FROM auth.session
            WHERE user_id = $1
              AND id IS DISTINCT FROM $2
              AND is_active AND status = 'active'
            ORDER BY id FOR UPDATE
        )
        UPDATE auth.session AS s
        SET auth_methods = (
                SELECT COALESCE(jsonb_agg(proof.value ORDER BY proof.n), '[]'::jsonb)
                FROM jsonb_array_elements(s.auth_methods) WITH ORDINALITY AS proof (value, n)
                WHERE proof.value ->> 'method' IN ('password', 'oauth_google')
                   OR (proof.value ->> 'method' = 'email_totp'
                       AND NOT s.auth_methods @> '[{"method": "password"}]'::jsonb)
            ),
            authenticated_at = 'epoch',
            updated_at = now()
        FROM live WHERE s.id = live.id
        "#,
    )
    .bind(account)
    .bind(except.map(Uuid::into_inner))
    .execute(conn)
    .await?;
    Ok(())
}
