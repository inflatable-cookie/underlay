//! The secrets behind every stored hash.

use std::fmt;

use sqlx::PgConnection;
use thiserror::Error;
use underlay_core::secret::HmacSecret;

use crate::address::CanonicalAddress;
use crate::error::DeliveryResult;
use crate::locks::lock_keys_shared;
use crate::words::KeyUse;

const METHOD: &str = "hmac-sha-256";
const MIN_SECRET_BYTES: usize = 32;

/// One secret from settings, with the ID that names it in the database.
#[derive(Clone)]
pub struct HashKey {
    id: String,
    key_use: KeyUse,
    secret: HmacSecret,
}

impl HashKey {
    /// `secret` is at least 32 random bytes. `id` is stored and printed, so it
    /// must not be the secret or say anything about it.
    ///
    /// # Errors
    ///
    /// Names the key, never the secret.
    pub fn new(
        id: impl Into<String>,
        key_use: KeyUse,
        secret: impl Into<Vec<u8>>,
    ) -> Result<Self, KeyError> {
        let (id, secret) = (id.into(), HmacSecret::new(secret));
        if id.is_empty() || id.len() > 100 || !id.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(KeyError::BadId { key_use });
        }
        if secret.byte_len() < MIN_SECRET_BYTES {
            return Err(KeyError::TooShort { id });
        }
        Ok(Self {
            id,
            key_use,
            secret,
        })
    }

    /// Hash one kind of value. The label keeps kinds under one key apart.
    fn mac(&self, label: &str, value: &[u8]) -> [u8; 32] {
        self.secret.sign(&[label.as_bytes(), &[0], value])
    }

    fn check_value(&self) -> String {
        format!("{}\0{}", self.key_use, self.id)
    }

    /// Was this `check_value` made with this secret, for this ID and use?
    fn proves(&self, check_value: &[u8]) -> bool {
        let value = self.check_value();
        <[u8; 32]>::try_from(check_value).is_ok_and(|stored| {
            self.secret
                .verify_any(&[b"key-check", &[0], value.as_bytes()], &[stored])
        })
    }

    fn hash(&self, label: &str, value: &[u8]) -> KeyedHash {
        KeyedHash {
            key_id: self.id.clone(),
            hash: self.mac(label, value),
        }
    }
}

impl fmt::Debug for HashKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HashKey")
            .field("id", &self.id)
            .field("use", &self.key_use)
            .field("secret", &self.secret)
            .finish()
    }
}

/// A hash and the key it was made with. It is still personal data.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyedHash {
    key_id: String,
    hash: [u8; 32],
}

impl KeyedHash {
    /// The `*_key_id` column.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// The `*_hash` column.
    pub fn hash(&self) -> &[u8; 32] {
        &self.hash
    }
}

impl fmt::Debug for KeyedHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyedHash")
            .field("key_id", &self.key_id)
            .field("hash", &"[REDACTED]")
            .finish()
    }
}

/// Every secret this process holds, at least one for each use.
#[derive(Debug, Clone)]
pub struct HashKeys(Vec<HashKey>);

impl HashKeys {
    /// # Errors
    ///
    /// Refuses a repeated ID, the same secret under two IDs, and a use with no
    /// key. Names the keys, never a secret.
    pub fn new(keys: Vec<HashKey>) -> Result<Self, KeyError> {
        for (index, key) in keys.iter().enumerate() {
            for earlier in &keys[..index] {
                if earlier.id == key.id {
                    return Err(KeyError::RepeatedId { id: key.id.clone() });
                }
                if earlier.secret.is_same_key(&key.secret) {
                    return Err(KeyError::SameSecret {
                        first: earlier.id.clone(),
                        second: key.id.clone(),
                    });
                }
            }
        }
        for key_use in KeyUse::ALL {
            if !keys.iter().any(|key| key.key_use == *key_use) {
                return Err(KeyError::NoKey { key_use: *key_use });
            }
        }
        Ok(Self(keys))
    }

    /// Hash an address under every address key held, for a lookup.
    pub fn address_hashes(&self, address: &CanonicalAddress) -> Vec<KeyedHash> {
        self.0
            .iter()
            .filter(|key| key.key_use == KeyUse::Address)
            .map(|key| key.hash("address", address.as_bytes()))
            .collect()
    }

    /// Whether this secret is one of ours, so that nothing else uses it too.
    pub(crate) fn hold_secret(&self, secret: &HmacSecret) -> bool {
        self.0.iter().any(|key| key.secret.is_same_key(secret))
    }

    pub(crate) fn get(&self, id: &str) -> Option<&HashKey> {
        self.0.iter().find(|key| key.id == id)
    }
}

/// A secret in settings is wrong.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum KeyError {
    #[error("the ID of a key for {key_use} hashes must be 1 to 100 printable ASCII characters")]
    BadId { key_use: KeyUse },
    #[error("the secret for key {id:?} is shorter than 32 bytes")]
    TooShort { id: String },
    #[error("key {id:?} is in settings twice")]
    RepeatedId { id: String },
    #[error("keys {first:?} and {second:?} have the same secret")]
    SameSecret { first: String, second: String },
    #[error("settings hold no key for {key_use} hashes")]
    NoKey { key_use: KeyUse },
}

/// Check the held secrets against the keys the database was written with.
///
/// Call at start-up. Going on with a missing or changed key would silently turn
/// off every stop stored under it. A key in settings but not yet in the table is
/// fine: that is the first half of a key change. Reads only.
///
/// # Errors
///
/// Lists every key that is wrong by ID, never a secret or a hash.
pub async fn check_keys(conn: &mut PgConnection, keys: &HashKeys) -> Result<(), KeyCheckError> {
    let stored: Vec<(String, String, String, Vec<u8>)> =
        sqlx::query_as("SELECT id, use, method, check_value FROM delivery.hash_key ORDER BY id")
            .fetch_all(conn)
            .await?;
    let problems: Vec<_> = stored
        .into_iter()
        .filter_map(|(id, key_use, method, check_value)| {
            let Some(key) = keys.get(&id) else {
                return Some(KeyProblem::NotInSettings { id, key_use });
            };
            if key.key_use.as_str() != key_use {
                return Some(KeyProblem::WrongUse {
                    id,
                    stored: key_use,
                    settings: key.key_use,
                });
            }
            if method != METHOD {
                return Some(KeyProblem::UnknownMethod { id });
            }
            (!key.proves(&check_value)).then_some(KeyProblem::WrongSecret { id })
        })
        .collect();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(KeyCheckError::Keys(problems))
    }
}

/// Why a stored key cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum KeyProblem {
    #[error("key {id:?} for {key_use} hashes is missing from settings")]
    NotInSettings { id: String, key_use: String },
    #[error("key {id:?} is stored for {stored} hashes, and settings use it for {settings} hashes")]
    WrongUse {
        id: String,
        stored: String,
        settings: KeyUse,
    },
    #[error("the secret for key {id:?} is not the one the database was written with")]
    WrongSecret { id: String },
    #[error("key {id:?} uses a method this build does not know")]
    UnknownMethod { id: String },
    #[error("no key for {key_use} hashes is current")]
    NoneCurrent { key_use: String },
}

/// Why [`check_keys`] failed.
#[derive(Debug, Error)]
pub enum KeyCheckError {
    #[error("delivery hash keys: {}", list(.0))]
    Keys(Vec<KeyProblem>),
    #[error("could not read the delivery hash keys: {0}")]
    Database(#[from] sqlx::Error),
}

fn list(problems: &[KeyProblem]) -> String {
    let problems: Vec<_> = problems.iter().map(ToString::to_string).collect();
    problems.join("; ")
}

/// The keys in use, read under the shared key lock and good for one transaction.
///
/// Every hash that is stored comes from here, through a method for its one use,
/// so a row cannot name a key made for another.
pub(crate) struct LiveKeys<'a> {
    keys: &'a HashKeys,
    /// The ID and whether it is current, for each stored key.
    stored: Vec<(String, bool)>,
}

/// A value under every key it may be stored with, as two arrays for `unnest`.
#[derive(Default)]
pub(crate) struct Lookup {
    pub(crate) keys: Vec<String>,
    pub(crate) hashes: Vec<Vec<u8>>,
}

impl Lookup {
    fn push(&mut self, hash: KeyedHash) {
        self.keys.push(hash.key_id);
        self.hashes.push(hash.hash.to_vec());
    }

    pub(crate) fn holds(&self, key: &str, hash: &[u8]) -> bool {
        self.keys
            .iter()
            .zip(&self.hashes)
            .any(|(k, h)| k == key && h == hash)
    }
}

impl<'a> LiveKeys<'a> {
    /// Take the shared key lock, then read which keys are in use.
    pub(crate) async fn lock(
        conn: &mut PgConnection,
        keys: &'a HashKeys,
    ) -> DeliveryResult<LiveKeys<'a>> {
        lock_keys_shared(conn).await?;
        check_keys(conn, keys).await?;
        let stored = sqlx::query_as("SELECT id, is_current FROM delivery.hash_key ORDER BY id")
            .fetch_all(conn)
            .await?;
        Ok(Self { keys, stored })
    }

    fn of_use(&self, key_use: KeyUse) -> impl Iterator<Item = (&HashKey, bool)> {
        self.stored
            .iter()
            .filter_map(|(id, current)| self.keys.get(id).map(|key| (key, *current)))
            .filter(move |(key, _)| key.key_use == key_use)
    }

    fn current(&self, key_use: KeyUse) -> DeliveryResult<&HashKey> {
        self.of_use(key_use)
            .find_map(|(key, current)| current.then_some(key))
            .ok_or_else(|| {
                KeyCheckError::Keys(vec![KeyProblem::NoneCurrent {
                    key_use: key_use.as_str().into(),
                }])
                .into()
            })
    }

    fn lookup<'v>(
        &self,
        key_use: KeyUse,
        label: &str,
        values: impl IntoIterator<Item = &'v [u8]>,
    ) -> Lookup {
        let mut lookup = Lookup::default();
        for value in values {
            for (key, _) in self.of_use(key_use) {
                lookup.push(key.hash(label, value));
            }
        }
        lookup
    }

    /// The hash to store for an address.
    pub(crate) fn address(&self, address: &CanonicalAddress) -> DeliveryResult<KeyedHash> {
        Ok(self
            .current(KeyUse::Address)?
            .hash("address", address.as_bytes()))
    }

    /// The hashes any of these addresses may be stored under.
    pub(crate) fn address_lookup<'v>(
        &self,
        addresses: impl IntoIterator<Item = &'v CanonicalAddress>,
    ) -> Lookup {
        self.lookup(
            KeyUse::Address,
            "address",
            addresses.into_iter().map(CanonicalAddress::as_bytes),
        )
    }

    /// The hash to store for the product's name for a message.
    /// The ID of the key that new hashes use.
    pub(crate) fn current_id(&self, key_use: KeyUse) -> DeliveryResult<&str> {
        Ok(&self.current(key_use)?.id)
    }

    pub(crate) fn dedupe(&self, name: &str) -> DeliveryResult<KeyedHash> {
        let current = self.current(KeyUse::Dedupe)?;
        Ok(current.hash("dedupe", name.as_bytes()))
    }

    pub(crate) fn dedupe_lookup(&self, name: &str) -> Lookup {
        self.lookup(KeyUse::Dedupe, "dedupe", [name.as_bytes()])
    }

    /// The hash to store for what an attempt sends.
    pub(crate) fn content(&self, content: &[u8]) -> DeliveryResult<KeyedHash> {
        Ok(self.current(KeyUse::Event)?.hash("content", content))
    }

    pub(crate) fn content_lookup(&self, content: &[u8]) -> Lookup {
        self.lookup(KeyUse::Event, "content", [content])
    }

    /// The hashes to store for an event: its key and its content, under one key.
    pub(crate) fn event(
        &self,
        key: &[u8],
        content: &[u8],
    ) -> DeliveryResult<(KeyedHash, KeyedHash)> {
        let current = self.current(KeyUse::Event)?;
        Ok((
            current.hash("event-key", key),
            current.hash("event-content", content),
        ))
    }

    /// Every key an event may be stored under, each with both hashes.
    pub(crate) fn event_lookup(&self, key: &[u8], content: &[u8]) -> (Lookup, Lookup) {
        (
            self.lookup(KeyUse::Event, "event-key", [key]),
            self.lookup(KeyUse::Event, "event-content", [content]),
        )
    }
}

/// Store the first key of each use, if the table is empty. Needs the exclusive
/// key lock.
pub(crate) async fn store_first_keys(
    conn: &mut PgConnection,
    keys: &HashKeys,
) -> DeliveryResult<()> {
    if any_stored(conn).await? {
        return Ok(());
    }
    for key_use in KeyUse::ALL {
        if let Some(first) = keys.0.iter().find(|key| key.key_use == *key_use) {
            make_current(conn, first).await?;
        }
    }
    Ok(())
}

pub(crate) async fn any_stored(conn: &mut PgConnection) -> DeliveryResult<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM delivery.hash_key)")
            .fetch_one(conn)
            .await?,
    )
}

/// Add the key if it is new, and hash with it from now on. Needs the exclusive
/// key lock.
pub(crate) async fn make_current(conn: &mut PgConnection, key: &HashKey) -> DeliveryResult<()> {
    let (id, key_use, method, check) = stored_row(key);
    sqlx::query("UPDATE delivery.hash_key SET is_current = FALSE WHERE use = $1 AND id <> $2")
        .bind(key_use)
        .bind(&id)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO delivery.hash_key (id, use, method, check_value, is_current)
         VALUES ($1, $2, $3, $4, TRUE)
         ON CONFLICT (id) DO UPDATE SET is_current = TRUE",
    )
    .bind(id)
    .bind(key_use)
    .bind(method)
    .bind(check)
    .execute(conn)
    .await?;
    Ok(())
}

/// The row that stores a key.
pub(crate) fn stored_row(key: &HashKey) -> (String, &'static str, &'static str, Vec<u8>) {
    let check = key.mac("key-check", key.check_value().as_bytes()).to_vec();
    (key.id.clone(), key.key_use.as_str(), METHOD, check)
}
