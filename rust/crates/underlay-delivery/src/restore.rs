//! Holding mail after the database came back from a backup.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#restoring-a-backup).

use chrono::{DateTime, Utc};
use sqlx::{Connection, PgConnection};
use underlay_db::RestoreNumber;
use underlay_email::MessageKind;
use uuid::Uuid;

use crate::delivery::{Delivery, EXCLUSIVE_PAUSE, EXCLUSIVE_TRIES};
use crate::error::{DeliveryError, DeliveryResult};
use crate::locks::{enter, lock_keys_exclusive, Isolation};
use crate::recover::RecoveredStops;
use crate::send::Stored;
use crate::words::MessageStatus;

pub(crate) const RESTORED: &str = "restored";

/// The restore number mail was last released at, and when.
async fn released(
    conn: &mut PgConnection,
    kind: MessageKind,
) -> DeliveryResult<(Option<i32>, Option<DateTime<Utc>>)> {
    let marker: Option<(String, DateTime<Utc>)> =
        sqlx::query_as("SELECT value, set_at FROM delivery.marker WHERE name = $1")
            .bind(marker(kind))
            .fetch_optional(conn)
            .await?;
    Ok(match marker {
        // A number nobody can read releases nothing.
        Some((number, at)) => (number.parse().ok(), Some(at)),
        None => (Some(0), None),
    })
}

fn marker(kind: MessageKind) -> String {
    format!("restore:{kind}")
}

pub(crate) async fn is_held(
    conn: &mut PgConnection,
    kind: MessageKind,
    restore: RestoreNumber,
) -> DeliveryResult<bool> {
    let (number, _) = released(conn, kind).await?;
    Ok(!number.is_some_and(|number| restore.is_released(number)))
}

/// Whether something from this time may have been sent before the restore and
/// forgotten by it. Needs the shared key lock, which keeps a release out.
pub(crate) async fn is_forgotten(
    conn: &mut PgConnection,
    kind: MessageKind,
    restore: RestoreNumber,
    happened_at: DateTime<Utc>,
) -> DeliveryResult<bool> {
    let (_, at) = released(conn, kind).await?;
    Ok(restore.was_raised() && at.is_some_and(|at| happened_at < at))
}

impl Delivery {
    /// Let mail of one kind go again after a restore. Returns how many messages
    /// were closed as `unknown`, because they may have been sent already.
    ///
    /// First run the erasures made since the backup, then
    /// [`recover_stops`](Self::recover_stops). For optional mail, show what that did
    /// not get back to whoever decides, and pass it here once they accept the loss.
    /// Codes and other service mail need no such answer.
    ///
    /// Releasing again changes nothing. The product's own outbox is held and closed
    /// with this one, so its sender asks [`check_old_send`](Self::check_old_send).
    pub async fn release_after_restore(
        &self,
        conn: &mut PgConnection,
        kind: MessageKind,
        accepted: Option<&RecoveredStops>,
    ) -> DeliveryResult<u64> {
        if kind == MessageKind::Optional && accepted.is_none() {
            return Err(DeliveryError::LossesNotAccepted);
        }
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.release_held(conn, kind).await;
        entered.leave(conn, result).await
    }

    async fn release_held(
        &self,
        conn: &mut PgConnection,
        kind: MessageKind,
    ) -> DeliveryResult<u64> {
        lock_all_out(conn).await?;
        if !is_held(conn, kind, self.settings.restore).await? {
            return Ok(0);
        }
        sqlx::query(
            "INSERT INTO delivery.marker (name, value, set_at) VALUES ($1, $2, clock_timestamp())
             ON CONFLICT (name) DO UPDATE SET value = excluded.value, set_at = excluded.set_at",
        )
        .bind(marker(kind))
        .bind(self.settings.restore.to_string())
        .execute(&mut *conn)
        .await?;
        let waiting: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message
             WHERE kind = $1 AND status IN ('queued', 'sending', 'takeover', 'old_sender')
             ORDER BY id FOR NO KEY UPDATE",
        )
        .bind(kind.as_str())
        .fetch_all(&mut *conn)
        .await?;
        let mut closed = 0;
        for id in waiting {
            if let Some(message) = Stored::read(conn, id).await? {
                self.end(conn, &message, MessageStatus::Unknown, Some(RESTORED))
                    .await?;
                closed += 1;
            }
        }
        Ok(closed)
    }
}

/// Take the exclusive key lock inside somebody's transaction. Each try is a
/// savepoint, so giving way keeps their work.
async fn lock_all_out(conn: &mut PgConnection) -> DeliveryResult<()> {
    for attempt in 1..=EXCLUSIVE_TRIES {
        let mut savepoint = conn.begin().await?;
        match lock_keys_exclusive(&mut savepoint).await {
            Ok(()) => return Ok(savepoint.commit().await?),
            Err(DeliveryError::Busy) => savepoint.rollback().await?,
            Err(error) => return Err(error),
        }
        if attempt < EXCLUSIVE_TRIES {
            tokio::time::sleep(EXCLUSIVE_PAUSE).await;
        }
    }
    Err(DeliveryError::Busy)
}
