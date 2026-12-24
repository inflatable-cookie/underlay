//! The one lock order: keys, then a group's row, then people, then addresses, then
//! the list lock, then other rows.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#locks).

use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::error::{DeliveryError, DeliveryResult};

/// How long a call waits for any one lock.
const LOCK_WAIT: &str = "5s";
/// How long a key change waits before it lets everyone behind it go first. It is
/// shorter than the second after which Postgres looks for a deadlock.
const EXCLUSIVE_WAIT: &str = "500ms";

/// A call that is inside somebody's transaction and has limited its waiting.
#[must_use = "put the transaction's own limit back with `leave`"]
pub(crate) struct Entered {
    lock_timeout: String,
}

/// The isolation level a call needs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Isolation {
    /// Every statement sees what was committed before it, so a read after a lock
    /// sees what the lock waited for.
    ReadCommitted,
    /// Every statement sees one moment.
    Snapshot,
}

pub(crate) async fn enter(
    conn: &mut PgConnection,
    isolation: Isolation,
) -> DeliveryResult<Entered> {
    // Outside a transaction each lock would be let go as soon as it was taken.
    if !conn.is_in_transaction() {
        return Err(DeliveryError::NoTransaction);
    }
    let (level, lock_timeout): (String, String) = sqlx::query_as(
        "SELECT current_setting('transaction_isolation'), current_setting('lock_timeout')",
    )
    .fetch_one(&mut *conn)
    .await?;
    let right = match isolation {
        // Postgres treats the two as one.
        Isolation::ReadCommitted => matches!(level.as_str(), "read committed" | "read uncommitted"),
        Isolation::Snapshot => matches!(level.as_str(), "repeatable read" | "serializable"),
    };
    if !right {
        return Err(DeliveryError::WrongIsolation);
    }
    set_wait(conn, LOCK_WAIT).await?;
    Ok(Entered { lock_timeout })
}

impl Entered {
    /// Put the transaction's own limit back, then pass the result on.
    pub(crate) async fn leave<T>(
        self,
        conn: &mut PgConnection,
        result: DeliveryResult<T>,
    ) -> DeliveryResult<T> {
        // After a database error the transaction takes no more statements, and
        // rolling it back restores the setting.
        if !matches!(
            result,
            Err(DeliveryError::Database(_) | DeliveryError::Busy | DeliveryError::Product(_))
        ) {
            set_wait(conn, &self.lock_timeout).await?;
        }
        result
    }
}

async fn set_wait(conn: &mut PgConnection, wait: &str) -> DeliveryResult<()> {
    sqlx::query("SELECT set_config('lock_timeout', $1, TRUE)")
        .bind(wait)
        .execute(conn)
        .await?;
    Ok(())
}

/// Shared by everything that reads, writes or deletes a hash. Always the first lock.
pub async fn lock_keys_shared(conn: &mut PgConnection) -> DeliveryResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(number("keys", b""))
        .execute(conn)
        .await?;
    Ok(())
}

/// Held by a key change or a restore release. Fails with `Busy` after half a
/// second, so the caller can let go and try again.
pub(crate) async fn lock_keys_exclusive(conn: &mut PgConnection) -> DeliveryResult<()> {
    set_wait(conn, EXCLUSIVE_WAIT).await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(number("keys", b""))
        .execute(&mut *conn)
        .await?;
    set_wait(conn, LOCK_WAIT).await
}

pub(crate) async fn lock_people(
    conn: &mut PgConnection,
    people: impl IntoIterator<Item = Uuid>,
) -> DeliveryResult<()> {
    let numbers = people
        .into_iter()
        .map(|person| number("person", person.as_bytes()));
    lock_in_order(conn, numbers.collect()).await
}

/// The number comes from the address itself, not a hash that a key change alters.
pub(crate) async fn lock_addresses<'a>(
    conn: &mut PgConnection,
    addresses: impl IntoIterator<Item = &'a CanonicalAddress>,
) -> DeliveryResult<()> {
    let numbers = addresses
        .into_iter()
        .map(|address| number("address", address.as_bytes()));
    lock_in_order(conn, numbers.collect()).await
}

/// Held by a group's new list until it commits. An erasure holds it shared, so it either
/// finds the rows of a list or commits before the list looks for it.
pub(crate) async fn lock_list(conn: &mut PgConnection) -> DeliveryResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(number("list", b""))
        .execute(conn)
        .await?;
    Ok(())
}

/// See [`lock_list`].
pub(crate) async fn lock_list_shared(conn: &mut PgConnection) -> DeliveryResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(number("list", b""))
        .execute(conn)
        .await?;
    Ok(())
}

async fn lock_in_order(conn: &mut PgConnection, mut numbers: Vec<i64>) -> DeliveryResult<()> {
    numbers.sort_unstable();
    numbers.dedup();
    for number in numbers {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(number)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

fn number(sort: &str, value: &[u8]) -> i64 {
    let digest = Sha256::new()
        .chain_update("underlay.delivery.")
        .chain_update(sort)
        .chain_update([0])
        .chain_update(value)
        .finalize();
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(first)
}
