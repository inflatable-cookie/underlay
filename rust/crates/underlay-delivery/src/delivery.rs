//! Starting up, keys and the locks for several people.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use thiserror::Error;
use underlay_db::{DeleteGuard, RestoreNumber};
use underlay_email::{EmailAddress, MailStreams};
use underlay_jobs::ShutdownReceiver;
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::{
    any_stored, check_keys, make_current, store_first_keys, HashKeys, KeyCheckError, LiveKeys,
};
use crate::links::{UnsubscribeSettings, UnsubscribeSettingsError};
use crate::locks::{enter, lock_addresses, lock_keys_exclusive, lock_people, Isolation};
use crate::moving::is_copied;
use crate::product::{DeliveryAlert, DeliveryProduct};
use crate::purposes::{self, PurposeList, PurposeListError};
use crate::schema::{check_schema, SchemaCheckError};

/// How long an attempt may stay open before it counts as unknown.
const LEASE: Duration = Duration::from_secs(60);

/// How often a key change tries for its lock, and how long it lets others go
/// first in between.
pub(crate) const EXCLUSIVE_TRIES: u32 = 20;
pub(crate) const EXCLUSIVE_PAUSE: Duration = Duration::from_millis(250);

/// The most people one transaction may lock.
const MAX_RECIPIENTS: usize = 200;

/// Run a call that has its own transaction once more if Postgres stopped it to
/// break a deadlock.
macro_rules! once_more {
    ($call:expr) => {
        match $call.await {
            Err(error) if error.is_deadlock() => $call.await,
            result => result,
        }
    };
}
pub(crate) use once_more;

/// Sending, stops, consent, unsubscribe links, provider events, erasure and export. Cheap to clone.
///
/// A call that takes `conn` works inside the product's transaction, which must
/// be read committed ([`export_subject`](Self::export_subject) needs repeatable
/// read). After any error, roll the transaction back. Take the product's own
/// account row first, and call [`lock_recipients`](Self::lock_recipients) before
/// anything else if the transaction covers several people.
#[derive(Clone)]
pub struct Delivery {
    pub(crate) pool: PgPool,
    pub(crate) keys: Arc<HashKeys>,
    pub(crate) streams: MailStreams,
    pub(crate) product: Arc<dyn DeliveryProduct>,
    pub(crate) purposes: Arc<PurposeList>,
    pub(crate) settings: SendSettings,
    /// How long an attempt may stay open. Only a test changes it.
    pub(crate) lease: Duration,
}

/// What this process may send and queue.
#[derive(Debug, Clone)]
pub struct SendSettings {
    /// Raised by whoever restores a database, before any process starts on it.
    pub restore: RestoreNumber,
    pub build: Build,
    /// Needed only for optional mail.
    pub unsubscribe: Option<UnsubscribeSettings>,
    /// Once signalled, no new attempt starts.
    pub shutdown: ShutdownReceiver,
    /// The app's `underlay_privacy::Privacy`. Clearing a person asks it first.
    /// `None` works only until `Privacy::start` has run in this database.
    pub delete_guard: Option<Arc<dyn DeleteGuard>>,
}

/// Which half of the move from the product's own outbox this process is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    /// New service mail still goes to the product's own outbox. This finishes what
    /// is queued here, and may send codes.
    Ready,
    /// New service mail is queued here. Starts only once
    /// [`finish_copy`](Delivery::finish_copy) has succeeded.
    Switch,
}

impl fmt::Debug for Delivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Delivery")
            .field("keys", &self.keys)
            .finish_non_exhaustive()
    }
}

/// Someone a transaction is about.
#[derive(Clone)]
pub struct Recipient {
    pub(crate) person: Option<Uuid>,
    pub(crate) address: Option<EmailAddress>,
}

impl Recipient {
    /// Someone with an account, and the address in use if it is known.
    pub fn person(person: Uuid, address: Option<EmailAddress>) -> Self {
        Self {
            person: Some(person),
            address,
        }
    }

    /// Someone known only by an address.
    pub fn contact(address: EmailAddress) -> Self {
        Self {
            person: None,
            address: Some(address),
        }
    }
}

impl fmt::Debug for Recipient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Recipient([REDACTED])")
    }
}

impl Delivery {
    /// Check the schema, keys and purposes, and store what is new. Call before
    /// any worker or handler starts.
    ///
    /// An empty key table takes the first key of each use from `keys`.
    ///
    /// # Errors
    ///
    /// Says what is wrong. Nothing was stored.
    pub async fn start(
        pool: PgPool,
        keys: HashKeys,
        streams: MailStreams,
        product: Arc<dyn DeliveryProduct>,
        settings: SendSettings,
    ) -> Result<Self, StartError> {
        if let Some(links) = &settings.unsubscribe {
            links.check(&keys)?;
        }
        let purposes = product.purposes();
        let mut conn = pool.acquire().await.map_err(DeliveryError::from)?;
        check_schema(&mut conn).await?;
        let empty = !any_stored(&mut conn).await?;
        drop(conn);
        if empty {
            let mut tx = exclusive(&pool).await?;
            store_first_keys(&mut tx, &keys).await?;
            tx.commit().await.map_err(DeliveryError::from)?;
        }

        let mut tx = begin(&pool).await?;
        let entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        LiveKeys::lock(&mut tx, &keys).await?;
        purposes::sync(&mut tx, &purposes).await?;
        if settings.build == Build::Switch && !is_copied(&mut tx).await? {
            return Err(StartError::NotCopied);
        }
        entered.leave(&mut tx, Ok(())).await?;
        tx.commit().await.map_err(DeliveryError::from)?;
        Ok(Self {
            pool,
            keys: Arc::new(keys),
            streams,
            product,
            purposes: Arc::new(purposes),
            settings,
            lease: LEASE,
        })
    }

    /// Hash with this key from now on. It must be in settings already, and no
    /// process may still be running without it.
    ///
    /// # Errors
    ///
    /// `Busy` if the lock stayed taken for several seconds. Try again later.
    pub async fn promote_key(&self, id: &str) -> DeliveryResult<()> {
        let unknown = || DeliveryError::KeyUnknown { id: id.into() };
        let key = self.keys.get(id).ok_or_else(unknown)?;
        let mut tx = exclusive(&self.pool).await?;
        check_keys(&mut tx, &self.keys).await?;
        make_current(&mut tx, key).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Delete a key's row, once nothing was hashed with it. Keep its secret for as
    /// long as a backup could name it. A key that is already gone is fine.
    ///
    /// # Errors
    ///
    /// `KeyInUse` if it is current or any row still names it.
    pub async fn remove_key(&self, id: &str) -> DeliveryResult<()> {
        let mut tx = exclusive(&self.pool).await?;
        let in_use = || DeliveryError::KeyInUse { id: id.into() };
        let current: Option<bool> =
            sqlx::query_scalar("SELECT is_current FROM delivery.hash_key WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        if current == Some(true) {
            return Err(in_use());
        }
        sqlx::query("DELETE FROM delivery.hash_key WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|error| match error.as_database_error() {
                Some(found) if found.is_foreign_key_violation() => in_use(),
                _ => error.into(),
            })?;
        tx.commit().await?;
        Ok(())
    }

    /// Take every lock for these people, before the first other call. At most 200
    /// in one transaction.
    pub async fn lock_recipients(
        &self,
        conn: &mut PgConnection,
        who: &[Recipient],
    ) -> DeliveryResult<()> {
        if who.len() > MAX_RECIPIENTS {
            return Err(DeliveryError::TooManyRecipients);
        }
        let addresses = canonical_all(who.iter().filter_map(|who| who.address.as_ref()))?;
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = async {
            self.live_keys(conn).await?;
            lock_people(conn, who.iter().filter_map(|who| who.person)).await?;
            lock_addresses(conn, &addresses).await
        }
        .await;
        entered.leave(conn, result).await
    }

    /// Take the shared key lock and read the keys. Always the first lock.
    pub(crate) async fn live_keys(&self, conn: &mut PgConnection) -> DeliveryResult<LiveKeys<'_>> {
        let result = LiveKeys::lock(conn, &self.keys).await;
        if let Err(DeliveryError::Keys(error)) = &result {
            self.product.alert(&DeliveryAlert::KeysWrong {
                problems: error.to_string(),
            });
        }
        result
    }
}

pub(crate) fn canonical_all<'a>(
    addresses: impl IntoIterator<Item = &'a EmailAddress>,
) -> DeliveryResult<Vec<CanonicalAddress>> {
    let mut all = addresses
        .into_iter()
        .map(CanonicalAddress::new)
        .collect::<Result<Vec<_>, _>>()?;
    all.sort_unstable();
    all.dedup();
    Ok(all)
}

/// A transaction of our own. The database's default isolation may be another.
pub(crate) async fn begin(pool: &PgPool) -> DeliveryResult<Transaction<'static, Postgres>> {
    Ok(pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await?)
}

/// A transaction that holds the exclusive key lock.
pub(crate) async fn exclusive(pool: &PgPool) -> DeliveryResult<Transaction<'static, Postgres>> {
    for _ in 1..EXCLUSIVE_TRIES {
        match try_exclusive(pool).await {
            Err(DeliveryError::Busy) => tokio::time::sleep(EXCLUSIVE_PAUSE).await,
            result => return result,
        }
    }
    try_exclusive(pool).await
}

async fn try_exclusive(pool: &PgPool) -> DeliveryResult<Transaction<'static, Postgres>> {
    let mut tx = begin(pool).await?;
    match lock_keys_exclusive(&mut tx).await {
        Ok(()) => Ok(tx),
        Err(error) => {
            // Let go now, not when the connection is next used.
            tx.rollback().await?;
            Err(error)
        }
    }
}

/// Why [`Delivery::start`] failed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum StartError {
    #[error(transparent)]
    Schema(#[from] SchemaCheckError),
    #[error(transparent)]
    Keys(KeyCheckError),
    #[error(transparent)]
    Purposes(#[from] PurposeListError),
    #[error(transparent)]
    Unsubscribe(#[from] UnsubscribeSettingsError),
    #[error(
        "the old tables are not copied: run `finish_copy` once the previous build has stopped"
    )]
    NotCopied,
    #[error(transparent)]
    Delivery(DeliveryError),
}

impl From<DeliveryError> for StartError {
    fn from(error: DeliveryError) -> Self {
        match error {
            DeliveryError::Keys(error) => Self::Keys(error),
            error => Self::Delivery(error),
        }
    }
}
