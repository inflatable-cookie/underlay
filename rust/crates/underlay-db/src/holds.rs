//! Asking before a delete. `underlay-privacy` keeps the holds; the parts that
//! delete what one can cover only need this. See
//! [contract 063](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md#asking-before-a-delete).

use async_trait::async_trait;
use sqlx::{Connection, PgConnection};
use thiserror::Error;
use uuid::Uuid;

/// Says whether a hold stops a delete. `underlay_privacy::Privacy` is the one to use.
#[async_trait]
pub trait DeleteGuard: std::fmt::Debug + Send + Sync {
    /// Ask in the transaction that deletes, before it locks its own rows. No
    /// `person` means rows that name nobody, or rows of everyone at once.
    async fn may_delete(
        &self,
        conn: &mut PgConnection,
        class: &str,
        person: Option<Uuid>,
    ) -> Result<(), DeleteRefused>;
}

/// Why nothing may be deleted now. Printing one never shows what a row holds.
#[derive(Error)]
#[non_exhaustive]
pub enum DeleteRefused {
    #[error("privacy.held: a hold keeps these rows")]
    Held,
    #[error("privacy.restoring: the database may have been restored, and has forgotten holds")]
    Restoring,
    #[error("privacy.log_unread: the outside log of holds has not been read")]
    LogUnread,
    #[error("privacy.unknown_class: no part has this class")]
    UnknownClass,
    #[error("privacy.not_asked: holds are in use, and this process was given no DeleteGuard")]
    NoGuard,
    #[error("privacy.busy: someone else kept a lock. Run the whole transaction again")]
    Busy,
    #[error("privacy.wrong_isolation: ask in an open transaction that is read committed")]
    WrongIsolation,
    /// The whole error may quote a row, so only Postgres's code is printed.
    #[error("privacy.database: the database refused or did not answer ({})", sqlstate(.0))]
    Database(sqlx::Error),
}

impl DeleteRefused {
    /// A fixed code for the reply.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Held => "privacy.held",
            Self::Restoring => "privacy.restoring",
            Self::LogUnread => "privacy.log_unread",
            Self::UnknownClass => "privacy.unknown_class",
            Self::NoGuard => "privacy.not_asked",
            Self::Busy => "privacy.busy",
            Self::WrongIsolation => "privacy.wrong_isolation",
            Self::Database(_) => "privacy.database",
        }
    }
}

impl std::fmt::Debug for DeleteRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeleteRefused({self})")
    }
}

fn sqlstate(error: &sqlx::Error) -> String {
    let code = error.as_database_error().and_then(|error| error.code());
    code.map_or_else(|| "no code".to_owned(), |code| code.into_owned())
}

impl From<sqlx::Error> for DeleteRefused {
    fn from(error: sqlx::Error) -> Self {
        match sqlstate(&error).as_str() {
            // A lock we waited too long for, and a deadlock Postgres broke.
            "55P03" | "40P01" => Self::Busy,
            _ => Self::Database(error),
        }
    }
}

/// Ask `guard`. Without one, a delete is allowed only while the database has never
/// been used with holds, so a guard somebody forgot to pass is refused.
///
/// # Errors
///
/// Nothing may be deleted.
pub async fn ask_before_delete(
    guard: Option<&dyn DeleteGuard>,
    conn: &mut PgConnection,
    class: &str,
    person: Option<Uuid>,
) -> Result<(), DeleteRefused> {
    if let Some(guard) = guard {
        return guard.may_delete(conn, class, person).await;
    }
    lock_named(conn, &[HOLD_LOCK], LockSide::Shared).await?;
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('privacy.restore_mark') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await?;
    // `Privacy::start` sets it, and nobody can place a hold before that.
    let used = exists
        && sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM privacy.restore_mark WHERE seen_at IS NOT NULL)",
        )
        .fetch_one(conn)
        .await?;
    if used {
        Err(DeleteRefused::NoGuard)
    } else {
        Ok(())
    }
}

/// The one lock between holds and deletes. Only a [`DeleteGuard`] takes it itself.
pub const HOLD_LOCK: &str = "privacy.hold";

/// How a named lock is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockSide {
    Shared,
    Alone,
}

/// Take named locks to the end of the transaction, always in the same order. Waits at
/// most 5 seconds for each.
///
/// # Errors
///
/// It is not in a read committed transaction, or someone else kept the lock.
pub async fn lock_named(
    conn: &mut PgConnection,
    names: &[&str],
    side: LockSide,
) -> Result<(), DeleteRefused> {
    let (isolation, before): (String, String) = sqlx::query_as(
        "SELECT current_setting('transaction_isolation'), current_setting('lock_timeout')",
    )
    .fetch_one(&mut *conn)
    .await?;
    // Outside a transaction the lock would go as soon as it was taken. At another
    // level what is read next could be older than the lock. Postgres treats these
    // two as one.
    let committed = matches!(isolation.as_str(), "read committed" | "read uncommitted");
    if !conn.is_in_transaction() || !committed {
        return Err(DeleteRefused::WrongIsolation);
    }
    set_wait(conn, "5s").await?;
    // Sorted by lock number, so two calls never take the same pair in turn.
    let lock = match side {
        LockSide::Shared => {
            "SELECT pg_advisory_xact_lock_shared(number) FROM (
                 SELECT DISTINCT hashtextextended(name, 0) AS number
                 FROM unnest($1::text[]) AS name ORDER BY number OFFSET 0) AS sorted"
        }
        LockSide::Alone => {
            "SELECT pg_advisory_xact_lock(number) FROM (
                 SELECT DISTINCT hashtextextended(name, 0) AS number
                 FROM unnest($1::text[]) AS name ORDER BY number OFFSET 0) AS sorted"
        }
    };
    sqlx::query(lock).bind(names).execute(&mut *conn).await?;
    set_wait(conn, &before).await?;
    Ok(())
}

async fn set_wait(conn: &mut PgConnection, wait: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config('lock_timeout', $1, TRUE)")
        .bind(wait)
        .execute(conn)
        .await?;
    Ok(())
}
