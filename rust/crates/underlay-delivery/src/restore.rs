//! Holding mail after the database came back from a backup.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#restoring-a-backup).

use chrono::{DateTime, Utc};
use sqlx::{Connection, PgConnection};
use underlay_db::RestoreNumber;
use underlay_email::MessageKind;
use uuid::Uuid;

use crate::delivery::{canonical_all, Delivery, EXCLUSIVE_PAUSE, EXCLUSIVE_TRIES};
use crate::erasure::join_erased;
use crate::error::{DeliveryError, DeliveryResult};
use crate::limits::reserve;
use crate::locks::{enter, lock_keys_exclusive, lock_keys_shared, Isolation};
use crate::recover::RecoveredStops;
use crate::send::Stored;
use crate::words::MessageStatus;

pub(crate) const RESTORED: &str = "restored";
/// The most messages one release call ends.
const RELEASE_ROWS: i64 = 200;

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
    happened_at: DateTime<Utc>,
) -> DeliveryResult<bool> {
    let (_, at) = released(conn, kind).await?;
    Ok(at.is_some_and(|at| happened_at < at))
}

/// What one call to [`Delivery::release_after_restore`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[must_use = "mail is still held until `finished` is true"]
pub struct RestoreRelease {
    /// How many waiting messages it ended as `unknown`, because they may have been sent
    /// already.
    pub closed: u64,
    /// Whether this kind of mail goes again. If not, commit and call again.
    pub finished: bool,
}

impl Delivery {
    /// Let mail of one kind go again after a restore. Messages that are waiting end as
    /// `unknown`, at most 200 in each call, so that nobody waits long for this. Commit
    /// after each call, and repeat it until `finished`. Until then this kind stays held.
    ///
    /// First run the erasures made since the backup, then
    /// [`recover_stops`](Self::recover_stops). For optional mail, show what that did
    /// not get back to whoever decides, and pass it here once they accept the loss.
    /// Codes and other service mail need no such answer.
    ///
    /// Releasing again changes nothing.
    pub async fn release_after_restore(
        &self,
        conn: &mut PgConnection,
        kind: MessageKind,
        accepted: Option<&RecoveredStops>,
    ) -> DeliveryResult<RestoreRelease> {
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
    ) -> DeliveryResult<RestoreRelease> {
        // The exclusive lock stops every code and receipt, so only the last few
        // messages are ended under it.
        let last = !waits_beyond(conn, kind, RELEASE_ROWS).await?;
        if last {
            lock_all_out(conn).await?;
        } else {
            lock_keys_shared(conn).await?;
        }
        if !is_held(conn, kind, self.settings.restore).await? {
            return Ok(RestoreRelease {
                closed: 0,
                finished: true,
            });
        }
        let waiting: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM delivery.message
             WHERE kind = $1 AND status IN ('listed', 'queued', 'sending')
             ORDER BY id LIMIT $2 FOR NO KEY UPDATE",
        )
        .bind(kind.as_str())
        .bind(RELEASE_ROWS)
        .fetch_all(&mut *conn)
        .await?;
        let keys = self.live_keys(conn).await?;
        join_erased(conn, self.settings.delete_guard.as_deref(), &keys, &waiting).await?;
        let mut closed = 0;
        for id in waiting {
            if let Some(message) = Stored::read(conn, id).await? {
                // It may have been sent since the backup, so it takes up its throttle.
                // Nothing of this kind is sent meanwhile, and an erasure waits for this
                // message, so the person's lock is not needed.
                if kind == MessageKind::Optional && message.erasure_id.is_none() {
                    let check = self.product.check(conn, &message.message_ref()?).await?;
                    if let Some(throttle) = &check.throttle {
                        let fixed = canonical_all(&message.fixed()?)?;
                        if let Some(who) = message.claimant(&fixed) {
                            reserve(conn, &keys, who, throttle, id).await?;
                        }
                    }
                }
                self.end(conn, &message, MessageStatus::Unknown, Some(RESTORED))
                    .await?;
                closed += 1;
            }
        }
        // More may have been queued before the lock was ours.
        let finished = last && !waits_beyond(conn, kind, 0).await?;
        if finished {
            sqlx::query(
                "INSERT INTO delivery.marker (name, value, set_at)
                 VALUES ($1, $2, clock_timestamp())
                 ON CONFLICT (name) DO UPDATE
                 SET value = excluded.value, set_at = excluded.set_at",
            )
            .bind(marker(kind))
            .bind(self.settings.restore.to_string())
            .execute(&mut *conn)
            .await?;
        }
        Ok(RestoreRelease { closed, finished })
    }
}

/// Whether more than this many messages of a kind have not ended.
async fn waits_beyond(
    conn: &mut PgConnection,
    kind: MessageKind,
    count: i64,
) -> DeliveryResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM delivery.message
             WHERE kind = $1 AND status IN ('listed', 'queued', 'sending') OFFSET $2)",
    )
    .bind(kind.as_str())
    .bind(count)
    .fetch_one(conn)
    .await?)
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
