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
    any_cleared, attach_key, detach_key, erasure_of, insert, keep, lifted_since, lock_erasures,
    move_forward, optional_purpose, At, Erasures, LiftOf, NewStop, Stop, StopOwner, MERGED,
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

impl CopiedStops {
    /// How many were not here yet.
    pub const fn changed(&self) -> u64 {
        self.added + self.merged + self.lifted
    }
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
    scope: String,
    reason: String,
    person_id: Option<Uuid>,
    erasure_id: Option<Uuid>,
    stopped_at: DateTime<Utc>,
    released_at: Option<DateTime<Utc>>,
    merged: bool,
}

/// The same, read without a lock.
#[derive(sqlx::FromRow)]
struct Seen {
    import_key: String,
    address: Option<String>,
    person_id: Option<Uuid>,
    scope: String,
    reason: String,
    released_at: Option<DateTime<Utc>>,
    /// Nothing asked for before this is new.
    settled_at: Option<DateTime<Utc>>,
}

impl Seen {
    fn covers(&self, old: &OldStop) -> bool {
        let stop = &old.stop;
        self.address.as_ref() == Some(&stop.address.email)
            && self.person_id == person_of(stop)
            && self.scope == stop.scope.to_string()
            && self.reason == stop.reason.as_str()
            && self.settled_at.is_some_and(|at| at >= old.stopped_at)
    }
}

/// Only an unsubscribe is somebody's.
fn person_of(stop: &Stop) -> Option<Uuid> {
    match stop.owner {
        StopOwner::Person(person) => Some(person),
        StopOwner::Contact | StopOwner::Erasure(_) => None,
    }
}

/// An old row while it is copied, with every lock it needs.
struct Copying<'a> {
    old: &'a OldStop,
    keys: &'a LiveKeys<'a>,
    canonical: &'a CanonicalAddress,
    lookup: &'a Lookup,
    /// Every scope that means the same as the old one.
    scopes: &'a [String],
    person: Option<Uuid>,
    erasure: Option<Uuid>,
    /// Those that may have held it and cleared it since.
    erasures: Vec<Uuid>,
    /// It names nobody, and its address was given to an erasure.
    hash_only: bool,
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
        // Lifts first, so that a duplicate still live there is not judged by a stop
        // that is about to go.
        let (lifted, live): (Vec<_>, Vec<_>) = old.iter().partition(|old| old.lifted_at.is_some());
        let mut copied = CopiedStops::default();
        self.copy_all(&lifted, &mut copied).await?;
        self.copy_all(&live, &mut copied).await?;
        if copied.changed() > 0 {
            self.not_copied().await?;
        }
        Ok(copied)
    }

    async fn copy_all(&self, old: &[&OldStop], copied: &mut CopiedStops) -> DeliveryResult<()> {
        let keys: Vec<_> = old.iter().map(|old| old.key.as_str()).collect();
        // A merged row is done only while a live one covers it.
        let seen: Vec<Seen> = sqlx::query_as(
            "SELECT k.import_key, k.address, k.person_id, k.scope, k.reason, k.released_at,
                    CASE
                        WHEN k.released_at IS NULL THEN k.stopped_at
                        WHEN k.release_reason <> 'merged' THEN k.released_at
                        ELSE (
                            SELECT max(l.stopped_at) FROM delivery.suppression l
                            WHERE l.released_at IS NULL AND l.address_key_id = k.address_key_id
                                AND l.address_hash = k.address_hash AND l.scope = k.scope
                                AND l.reason = k.reason AND coalesce(l.erasure_id, l.person_id)
                                    IS NOT DISTINCT FROM coalesce(k.erasure_id, k.person_id))
                    END AS settled_at
             FROM delivery.suppression k WHERE k.import_key = ANY($1)",
        )
        .bind(&keys)
        .fetch_all(&self.pool)
        .await?;
        let seen: HashMap<_, _> = seen
            .into_iter()
            .map(|seen| (seen.import_key.clone(), seen))
            .collect();

        for old in old {
            // Most rows are already here. The rest are looked at again under locks.
            let done = match (seen.get(&old.key), old.lifted_at) {
                (Some(seen), Some(_)) => seen.released_at.is_some(),
                (Some(seen), None) => seen.covers(old),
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
        Ok(())
    }

    async fn copy_stop(&self, old: &OldStop) -> DeliveryResult<Copied> {
        let canonical = CanonicalAddress::new(&old.stop.address)?;
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(&mut tx).await?;
        let person = person_of(&old.stop);
        lock_people(&mut tx, person).await?;
        lock_addresses(&mut tx, [&canonical]).await?;
        let scopes = optional_purpose(&mut tx, &old.stop.scope).await?;
        let lookup = keys.address_lookup([&canonical]);

        // Erasures come before their rows in the lock order.
        // A contact who came back is somebody new, so only an erasure from after the
        // stop can have held it.
        let erased = if matches!(old.stop.owner, StopOwner::Contact) {
            Erasures::given(&mut tx, &lookup).await?
        } else {
            Erasures::none()
        };
        let mut erasures = erased.since(old.stopped_at);
        let erasure = erasure_for(&mut tx, old, &lookup, &scopes, &erasures).await?;
        erasures.extend(erasure);
        let known_in: Option<Uuid> =
            sqlx::query_scalar("SELECT erasure_id FROM delivery.suppression WHERE import_key = $1")
                .bind(&old.key)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
        lock_erasures(&mut tx, erasures.iter().copied().chain(known_in)).await?;
        let known: Option<Known> = sqlx::query_as(
            "SELECT id, address_key_id, address_hash, scope, reason, person_id, erasure_id,
                    stopped_at, released_at, release_reason IS NOT DISTINCT FROM 'merged' AS merged
             FROM delivery.suppression WHERE import_key = $1 FOR NO KEY UPDATE",
        )
        .bind(&old.key)
        .fetch_optional(&mut *tx)
        .await?;
        let copying = Copying {
            old,
            keys: &keys,
            canonical: &canonical,
            lookup: &lookup,
            scopes: &scopes,
            person,
            erasure,
            erasures,
            hash_only: !erased.is_empty(),
        };
        let result = match known {
            None if old.lifted_at.is_some() => Copied::Already,
            None => copying.add(&mut tx).await?,
            Some(known) => {
                if known.erasure_id != known_in {
                    // An erasure took it while we looked.
                    return Err(DeliveryError::Busy);
                }
                copying.again(&mut tx, &known).await?
            }
        };
        tx.commit().await?;
        Ok(result)
    }

    /// What the old table lacks. Call it in a transaction of the product's, and
    /// again until `add` is empty and `lift` brings nothing new. `limit` is for each
    /// list. Lifts come oldest first and stay in the list, so pass the last time you
    /// were given as the next `lifted_since`.
    pub async fn stops_to_copy_back(
        &self,
        conn: &mut PgConnection,
        lifted_since: DateTime<Utc>,
        limit: u32,
    ) -> DeliveryResult<StopsToCopy> {
        type Row = (Uuid, String, String, String, Option<Uuid>, DateTime<Utc>);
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
    /// `StopNotFound` if it was lifted, erased or copied since, and
    /// `OldStopDiffers` if the key belongs to another live stop. Roll back.
    pub async fn stop_copied(
        &self,
        conn: &mut PgConnection,
        stop: Uuid,
        old_key: &str,
    ) -> DeliveryResult<()> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = async {
            self.live_keys(conn).await?;
            let found = "SELECT address, person_id FROM delivery.suppression
                 WHERE id = $1 AND import_key IS NULL AND released_at IS NULL
                     AND erasure_id IS NULL AND address IS NOT NULL";
            type Row = (String, Option<Uuid>);
            let look = || sqlx::query_as::<_, Row>(found).bind(stop);
            let missing = DeliveryError::StopNotFound;
            let Some(seen) = look().fetch_optional(&mut *conn).await? else {
                return Err(missing);
            };
            let address = EmailAddress::new(&seen.0).map_err(|_| crate::AddressError)?;
            let canonical = CanonicalAddress::new(&address)?;
            lock_people(conn, seen.1).await?;
            lock_addresses(conn, [&canonical]).await?;
            if look().fetch_optional(&mut *conn).await? != Some(seen) {
                return Err(missing);
            }
            // An old row that was merged into this stop becomes its row.
            if attach_key(conn, stop, old_key).await? {
                Ok(())
            } else {
                Err(DeliveryError::OldStopDiffers)
            }
        }
        .await;
        entered.leave(conn, result).await
    }
}

/// The erasure an old stop belongs to: the one it names, or its person's. One that
/// names nobody never joins an erasure by its address alone. But it may be the very
/// stop that an erasure holds already.
async fn erasure_for(
    conn: &mut PgConnection,
    old: &OldStop,
    lookup: &Lookup,
    scopes: &[String],
    before: &[Uuid],
) -> DeliveryResult<Option<Uuid>> {
    match old.stop.owner {
        StopOwner::Erasure(erasure) => {
            sqlx::query_scalar("SELECT id FROM delivery.erasure WHERE id = $1")
                .bind(erasure)
                .fetch_optional(conn)
                .await?
                .map(Some)
                .ok_or(DeliveryError::ErasureNotStarted)
        }
        StopOwner::Person(person) if old.stop.reason == SuppressionReason::Unsubscribed => {
            erasure_of(conn, person).await
        }
        _ => Ok(sqlx::query_scalar(
            "SELECT erasure_id FROM delivery.suppression
             WHERE erasure_id = ANY($1) AND released_at IS NULL AND reason = 'unsubscribed'
                 AND reason = $2 AND scope = ANY($3) AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($4::text[], $5::bytea[]))
             ORDER BY id LIMIT 1",
        )
        .bind(before)
        .bind(old.stop.reason.as_str())
        .bind(scopes)
        .bind(&lookup.keys)
        .bind(&lookup.hashes)
        .fetch_optional(conn)
        .await?),
    }
}

impl Copying<'_> {
    /// The key is here already. Is there anything new?
    async fn again(&self, conn: &mut PgConnection, known: &Known) -> DeliveryResult<Copied> {
        let same = self.is_same(known);
        if let Some(lifted_at) = self.old.lifted_at {
            return if same {
                copy_lift(conn, known, lifted_at).await
            } else {
                Ok(Copied::Already)
            };
        }
        let here = same
            && match known.released_at {
                None => {
                    sqlx::query(
                        "UPDATE delivery.suppression
                         SET stopped_at = greatest(stopped_at, least($2, clock_timestamp()))
                         WHERE id = $1",
                    )
                    .bind(known.id)
                    .bind(self.old.stopped_at)
                    .execute(&mut *conn)
                    .await?;
                    true
                }
                // The one that covered it may have been lifted since, in the old
                // table. This one was not.
                Some(_) if known.merged => {
                    let covering = NewStop {
                        address: None,
                        person: known.person_id,
                        erasure: known.erasure_id,
                        ..self.new_stop()
                    };
                    move_forward(conn, self.keys, &covering).await?.is_some()
                }
                Some(released_at) => released_at >= self.old.stopped_at,
            };
        if here {
            return Ok(Copied::Already);
        }
        // The old row is a different stop now, or was stopped again. The key goes
        // with the live stop, and the one here stays as it is.
        detach_key(conn, known.id).await?;
        self.add(conn).await
    }

    fn is_same(&self, known: &Known) -> bool {
        let stop = &self.old.stop;
        self.lookup
            .holds(&known.address_key_id, &known.address_hash)
            && self.scopes.contains(&known.scope)
            && known.reason == stop.reason.as_str()
            && (stop.reason != SuppressionReason::Unsubscribed || known.person_id == self.person)
    }

    fn new_stop(&self) -> NewStop<'_> {
        let stop = &self.old.stop;
        NewStop {
            at: At::Address(self.canonical),
            address: (!self.hash_only).then_some(&stop.address),
            scope: stop.scope.clone(),
            reason: stop.reason,
            source: SuppressionSource::Import,
            person: self.person,
            erasure: self.erasure,
            message: None,
            stopped_at: Some(self.old.stopped_at),
            import_key: Some(&self.old.key),
        }
    }

    /// Add a stop that is live in the old table.
    async fn add(&self, conn: &mut PgConnection) -> DeliveryResult<Copied> {
        let old = self.old;
        let cleared = matches!(old.stop.owner, StopOwner::Erasure(_))
            || any_cleared(conn, &self.erasures, ErasureKind::Stops).await?;
        let owned = old.stop.reason == SuppressionReason::Unsubscribed;
        if cleared {
            let new = NewStop {
                address: None,
                person: None,
                erasure: self.erasure.filter(|_| owned),
                import_key: None,
                ..self.new_stop()
            };
            // Its key was cleared too, so the stop itself says that it is here, or
            // that support lifted it.
            let whose = match new.erasure {
                Some(erasure) => LiftOf::Owner(erasure),
                None if owned => LiftOf::Nobody(&self.erasures),
                None => LiftOf::Anyone,
            };
            let (reason, at) = (new.reason, old.stopped_at);
            // A lift in the old table was for its own row only.
            let not_for = [MERGED, LIFTED_THERE];
            if lifted_since(conn, self.lookup, self.scopes, reason, whose, at, &not_for).await? {
                return Ok(Copied::Already);
            }
            if self.erasure.is_some() {
                let kept = keep(conn, self.keys, &new).await?;
                return Ok(if kept.repeated {
                    Copied::Already
                } else {
                    Copied::Added
                });
            }
            if move_forward(conn, self.keys, &new)
                .await?
                .is_some_and(|kept| kept.erased)
            {
                return Ok(Copied::Already);
            }
            // No erasure has it, so it is an ordinary stop kept as a hash. Its key
            // lets a lift reach both places.
        }
        let new = self.new_stop();
        for _ in 0..5 {
            if move_forward(conn, self.keys, &new).await?.is_some() {
                insert(conn, self.keys, &new, Some(MERGED)).await?;
                return Ok(Copied::Merged);
            }
            if insert(conn, self.keys, &new, None).await?.is_some() {
                return Ok(Copied::Added);
            }
        }
        Err(DeliveryError::Busy)
    }
}

/// A lift counts only for the same stop, only if nobody asked for the stop
/// again since, and never for one that is part of an erasure.
async fn copy_lift(
    conn: &mut PgConnection,
    known: &Known,
    lifted_at: DateTime<Utc>,
) -> DeliveryResult<Copied> {
    if known.released_at.is_some() || known.erasure_id.is_some() || lifted_at <= known.stopped_at {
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
