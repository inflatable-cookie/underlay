//! The secrets behind every stored hash.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use sqlx::PgConnection;
use thiserror::Error;

use crate::address::CanonicalAddress;
use crate::words::KeyUse;

const METHOD: &str = "hmac-sha-256";
const MIN_SECRET_BYTES: usize = 32;

/// One secret from settings, with the ID that names it in the database.
#[derive(Clone)]
pub struct HashKey {
    id: String,
    key_use: KeyUse,
    secret: Vec<u8>,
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
        let (id, secret) = (id.into(), secret.into());
        if id.is_empty() || id.len() > 100 || !id.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(KeyError::BadId { key_use });
        }
        if secret.len() < MIN_SECRET_BYTES {
            return Err(KeyError::TooShort { id });
        }
        Ok(Self {
            id,
            key_use,
            secret,
        })
    }

    /// Hash one kind of value. The label keeps kinds under one key apart.
    fn mac(&self, label: &str, value: &[u8]) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC takes a key of any length");
        mac.update(label.as_bytes());
        mac.update(&[0]);
        mac.update(value);
        mac
    }

    fn check(&self) -> Hmac<Sha256> {
        self.mac(
            "key-check",
            format!("{}\0{}", self.key_use, self.id).as_bytes(),
        )
    }

    fn hash(&self, label: &str, value: &[u8]) -> KeyedHash {
        KeyedHash {
            key_id: self.id.clone(),
            hash: self.mac(label, value).finalize().into_bytes().into(),
        }
    }
}

impl fmt::Debug for HashKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HashKey")
            .field("id", &self.id)
            .field("use", &self.key_use)
            .field("secret", &"[REDACTED]")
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
                // HMAC pads a short key with zeros, so different bytes can still
                // be the same key. Compare what they produce.
                if earlier.mac("same-secret", &[]).finalize()
                    == key.mac("same-secret", &[]).finalize()
                {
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

    /// Hash an address under every address key, for a lookup.
    pub fn address_hashes(&self, address: &CanonicalAddress) -> Vec<KeyedHash> {
        self.0
            .iter()
            .filter(|key| key.key_use == KeyUse::Address)
            .map(|key| key.hash("address", address.as_bytes()))
            .collect()
    }

    fn get(&self, id: &str) -> Option<&HashKey> {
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
            key.check()
                .verify_slice(&check_value)
                .is_err()
                .then_some(KeyProblem::WrongSecret { id })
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

/// The row step 2 will write when it first stores a key.
#[cfg(test)]
pub(crate) fn stored_row(key: &HashKey) -> (String, &'static str, &'static str, Vec<u8>) {
    let check = key.check().finalize().into_bytes().to_vec();
    (key.id.clone(), key.key_use.as_str(), METHOD, check)
}
