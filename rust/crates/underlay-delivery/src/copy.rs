//! Copying stops between a product's old table and this one.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#moving-without-losing-or-repeating).

use std::collections::HashMap;
use std::fmt;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_email::EmailAddress;
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::delivery::{begin, once_more, Delivery};
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::{LiveKeys, Lookup};
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::stops::{
    insert, keep, move_forward, optional_purpose, NewStop, Stop, StopOwner, MERGED,
};
use crate::words::{ErasureKind, SuppressionReason, SuppressionSource};

/// The reason on a stop that was lifted in the old table.
const LIFTED_THERE: &str = "lifted_in_old_table";

/// A row of the product's old stop table.
#[derive(Clone)]
pub struct OldStop {
    key: String,
    stop: Stop,
    stopped_at: DateTime<Utc>,
    lifted_at: Option<DateTime<Utc>>,
}

impl OldStop {
    /// `key` names the old row and is the same each time. It must not hold an
    /// address. `stopped_at` is the latest time the stop was asked for.
    pub fn new(key: impl Into<String>, stop: Stop, stopped_at: DateTime<Utc>) -> Self {
        Self {
            key: key.into(),
            stop,
            stopped_at,
            lifted_at: None,
        }
    }

    /// It was lifted, and is not live now.
    pub fn lifted(mut self, at: DateTime<Utc>) -> Self {
        self.lifted_at = Some(at);
        self
    }
}

impl fmt::Debug for OldStop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OldStop")
            .field("stop", &self.stop)
            .field("stopped_at", &self.stopped_at)
            .field("lifted_at", &self.lifted_at)
            .finish_non_exhaustive()
    }
}

/// What a copy did. Once everything is copied, only `already` is not zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct CopiedStops {
    pub added: u64,
    /// The same as a live one here, so stored as covered by it.
    pub merged: u64,
    pub lifted: u64,
    pub already: u64,
}

/// What the old table lacks.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct StopsToCopy {
    /// Add each to the old table, and call [`Delivery::stop_copied`] with the new
    /// row's key in the same transaction.
    pub add: Vec<StopToCopy>,
    /// Old keys lifted here, and when. Lift one only if it was stopped earlier.
    pub lift: Vec<(String, DateTime<Utc>)>,
    /// Live stops here that cannot be written to a table of addresses, because
    /// only a hash is kept. A build that reads only the old table would mail them.
    pub only_here: u64,
}

/// A stop the old table lacks.
#[derive(Clone)]
#[non_exhaustive]
pub struct StopToCopy {
    pub id: Uuid,
    pub address: EmailAddress,
    /// As stored. Treat one the old code does not know as stopping everything.
    pub scope: String,
    pub reason: String,
    pub person_id: Option<Uuid>,
    pub stopped_at: DateTime<Utc>,
}

impl fmt::Debug for StopToCopy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StopToCopy")
            .field("id", &self.id)
            .field("scope", &self.scope)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

enum Copied {
    Added,
    Merged,
    Lifted,
    Already,
}

/// A stop known by its old key.
#[derive(sqlx::FromRow)]
struct Known {
    id: Uuid,
    address_key_id: String,
    address_hash: Vec<u8>,
    stopped_at: DateTime<Utc>,
    released_at: Option<DateTime<Utc>>,
    erased: bool,
}

impl Delivery {
    /// Copy rows of the old stop table here. Not in a transaction.
    ///
    /// Safe to repeat, and to run while both tables are in use. A stop lifted
    /// here since is not brought back, and a lift in the old table lifts only the
    /// stop with its key.
    ///
    /// # Errors
    ///
    /// Rows before the one that failed were copied. Fix it and copy again.
    pub async fn copy_stops(&self, old: &[OldStop]) -> DeliveryResult<CopiedStops> {
        let keys: Vec<_> = old.iter().map(|old| old.key.as_str()).collect();
        type Seen = (String, DateTime<Utc>, Option<DateTime<Utc>>);
        let seen: Vec<Seen> = sqlx::query_as(
            "SELECT import_key, stopped_at, released_at FROM delivery.suppression
             WHERE import_key = ANY($1)",
        )
        .bind(&keys)
        .fetch_all(&self.pool)
        .await?;
        let seen: HashMap<_, _> = seen
            .into_iter()
            .map(|(key, stopped_at, released_at)| (key, (stopped_at, released_at)))
            .collect();

        let mut copied = CopiedStops::default();
        for old in old {
            // Most rows are already here. The rest are looked at again under locks.
            let done = match (seen.get(&old.key), old.lifted_at) {
                (Some((_, released_at)), Some(_)) => released_at.is_some(),
                (Some((stopped_at, released_at)), None) => {
                    released_at.unwrap_or(*stopped_at) >= old.stopped_at
                }
                (None, lifted_at) => lifted_at.is_some(),
            };
            let result = if done {
                Copied::Already
            } else {
                once_more!(self.copy_stop(old))?
            };
            match result {
                Copied::Added => copied.added += 1,
                Copied::Merged => copied.merged += 1,
                Copied::Lifted => copied.lifted += 1,
                Copied::Already => copied.already += 1,
            }
        }
        Ok(copied)
    }

    async fn copy_stop(&self, old: &OldStop) -> DeliveryResult<Copied> {
        let canonical = CanonicalAddress::new(&old.stop.address)?;
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(&mut tx).await?;
        let person = match old.stop.owner {
            StopOwner::Person(person) => Some(person),
            StopOwner::Contact | StopOwner::Erasure(_) => None,
        };
        lock_people(&mut tx, person).await?;
        lock_addresses(&mut tx, [&canonical]).await?;
        optional_purpose(&mut tx, &old.stop.scope).await?;

        let lookup = keys.address_lookup([&canonical]);
        let known: Option<Known> = sqlx::query_as(
            "SELECT id, address_key_id, address_hash, stopped_at, released_at,
                    erasure_id IS NOT NULL AS erased
             FROM delivery.suppression WHERE import_key = $1 FOR NO KEY UPDATE",
        )
        .bind(&old.key)
        .fetch_optional(&mut *tx)
        .await?;
        if known
            .as_ref()
            .is_some_and(|known| !lookup.holds(&known.address_key_id, &known.address_hash))
        {
            return Err(DeliveryError::OldStopDiffers);
        }
        let result = match (&known, old.lifted_at) {
            (None, Some(_)) => Copied::Already,
            (None, None) => copy_live(&mut tx, &keys, &canonical, person, &lookup, old).await?,
            (Some(known), Some(lifted_at)) => copy_lift(&mut tx, known, lifted_at).await?,
            (Some(known), None) => match known.released_at {
                None => {
                    sqlx::query(
                        "UPDATE delivery.suppression
                         SET stopped_at = greatest(stopped_at, least($2, clock_timestamp()))
                         WHERE id = $1",
                    )
                    .bind(known.id)
                    .bind(old.stopped_at)
                    .execute(&mut *tx)
                    .await?;
                    Copied::Already
                }
                Some(released_at) if released_at >= old.stopped_at => Copied::Already,
                // Stopped again there since. The key goes with the live stop.
                Some(_) => {
                    sqlx::query("UPDATE delivery.suppression SET import_key = NULL WHERE id = $1")
                        .bind(known.id)
                        .execute(&mut *tx)
                        .await?;
                    copy_live(&mut tx, &keys, &canonical, person, &lookup, old).await?
                }
            },
        };
        tx.commit().await?;
        Ok(result)
    }

    /// What the old table lacks. Call it in a transaction of the product's, and
    /// again until `add` and `lift` bring nothing new. `limit` is for each list.
    pub async fn stops_to_copy_back(
        &self,
        conn: &mut PgConnection,
        lifted_since: DateTime<Utc>,
        limit: u32,
    ) -> DeliveryResult<StopsToCopy> {
        type Row = (
            Uuid,
            String,
            String,
            String,
            Option<Uuid>,
            DateTime<Utc>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, address, scope, reason, person_id, stopped_at
             FROM delivery.suppression
             WHERE released_at IS NULL AND import_key IS NULL AND address IS NOT NULL
                 AND erasure_id IS NULL
             ORDER BY id LIMIT $1",
        )
        .bind(i64::from(limit))
        .fetch_all(&mut *conn)
        .await?;
        let mut add = Vec::with_capacity(rows.len());
        for (id, address, scope, reason, person_id, stopped_at) in rows {
            add.push(StopToCopy {
                id,
                address: EmailAddress::new(address).map_err(|_| crate::AddressError)?,
                scope,
                reason,
                person_id,
                stopped_at,
            });
        }
        let lift = sqlx::query_as(
            "SELECT import_key, released_at FROM delivery.suppression
             WHERE import_key IS NOT NULL AND released_at >= $1
                 AND release_reason <> ALL($2) AND erasure_id IS NULL
             ORDER BY released_at, id LIMIT $3",
        )
        .bind(lifted_since)
        .bind([MERGED, LIFTED_THERE])
        .bind(i64::from(limit))
        .fetch_all(&mut *conn)
        .await?;
        let only_here: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM delivery.suppression
             WHERE released_at IS NULL AND import_key IS NULL
                 AND (address IS NULL OR erasure_id IS NOT NULL)",
        )
        .fetch_one(conn)
        .await?;
        Ok(StopsToCopy {
            add,
            lift,
            only_here: only_here.unsigned_abs(),
        })
    }

    /// Say that a stop now has a row in the old table, with this key.
    ///
    /// # Errors
    ///
    /// `StopNotFound` if it was lifted, erased or copied since. Roll back.
    pub async fn stop_copied(
        &self,
        conn: &mut PgConnection,
        stop: Uuid,
        old_key: &str,
    ) -> DeliveryResult<()> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = async {
            sqlx::query_scalar::<_, Uuid>(
                "UPDATE delivery.suppression SET import_key = $2
                 WHERE id = $1 AND import_key IS NULL AND released_at IS NULL
                     AND erasure_id IS NULL
                 RETURNING id",
            )
            .bind(stop)
            .bind(old_key)
            .fetch_optional(&mut *conn)
            .await?
            .map(drop)
            .ok_or(DeliveryError::StopNotFound)
        }
        .await;
        entered.leave(conn, result).await
    }
}

/// A lift counts only for the same stop, only if nobody asked for the stop
/// again since, and never for one that is part of an erasure.
async fn copy_lift(
    conn: &mut PgConnection,
    known: &Known,
    lifted_at: DateTime<Utc>,
) -> DeliveryResult<Copied> {
    if known.released_at.is_some() || known.erased || lifted_at <= known.stopped_at {
        return Ok(Copied::Already);
    }
    sqlx::query(
        "UPDATE delivery.suppression
         SET released_at = least($2, clock_timestamp()), release_reason = $3 WHERE id = $1",
    )
    .bind(known.id)
    .bind(lifted_at)
    .bind(LIFTED_THERE)
    .execute(conn)
    .await?;
    Ok(Copied::Lifted)
}

async fn copy_live(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    canonical: &CanonicalAddress,
    person: Option<Uuid>,
    lookup: &Lookup,
    old: &OldStop,
) -> DeliveryResult<Copied> {
    // A contact who came back is somebody new, so only a stop from before the
    // erasure started belongs to it.
    let named = match old.stop.owner {
        StopOwner::Erasure(erasure) => Some(erasure),
        _ => None,
    };
    let erasure: Option<Uuid> = sqlx::query_scalar(
        "SELECT e.id FROM delivery.erasure e
         WHERE CASE
             WHEN $5::uuid IS NOT NULL THEN e.id = $5
             WHEN $1::uuid IS NOT NULL THEN e.person_id = $1
             ELSE e.started_at >= $4 AND EXISTS (
                 SELECT FROM delivery.erasure_address a
                 WHERE a.erasure_id = e.id AND (a.address_key_id, a.address_hash) IN
                     (SELECT * FROM unnest($2::text[], $3::bytea[])))
             END
         ORDER BY e.started_at, e.id LIMIT 1
         FOR NO KEY UPDATE OF e",
    )
    .bind(person)
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .bind(old.stopped_at)
    .bind(named)
    .fetch_optional(&mut *conn)
    .await?;
    if named.is_some() && erasure.is_none() {
        return Err(DeliveryError::ErasureNotStarted);
    }
    // Asked once the erasure is locked, so that clearing cannot slip in between.
    let cleared: bool = named.is_some()
        || sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT FROM delivery.erasure_kind WHERE erasure_id = $1 AND kind = $2)",
        )
        .bind(erasure)
        .bind(ErasureKind::Stops.as_str())
        .fetch_one(&mut *conn)
        .await?;
    let owned = old.stop.reason == SuppressionReason::Unsubscribed;
    let mut new = NewStop {
        canonical,
        address: (!cleared).then_some(&old.stop.address),
        scope: old.stop.scope.clone(),
        reason: old.stop.reason,
        source: SuppressionSource::Import,
        person: person.filter(|_| !cleared),
        erasure: erasure.filter(|_| !cleared || owned),
        message: None,
        stopped_at: Some(old.stopped_at),
        import_key: None,
    };
    if cleared {
        // Its key was cleared too, so the stop itself says that it is here.
        let kept = keep(conn, keys, &new).await?;
        return Ok(if kept.repeated {
            Copied::Already
        } else {
            Copied::Added
        });
    }
    new.import_key = Some(&old.key);
    for _ in 0..5 {
        if move_forward(conn, keys, &new).await?.is_some() {
            insert(conn, keys, &new, Some(MERGED)).await?;
            return Ok(Copied::Merged);
        }
        if insert(conn, keys, &new, None).await?.is_some() {
            return Ok(Copied::Added);
        }
    }
    Err(DeliveryError::Busy)
}
