//! Secrets that sign or hash with HMAC-SHA-256, and what may be stored of them.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

/// A secret used as an HMAC-SHA-256 key. `Debug` never shows it.
#[derive(Clone)]
pub struct HmacSecret(Vec<u8>);

impl HmacSecret {
    pub fn new(secret: impl Into<Vec<u8>>) -> Self {
        Self(secret.into())
    }

    /// How many bytes it has, for a check on the shortest one allowed.
    pub fn byte_len(&self) -> usize {
        self.0.len()
    }

    fn mac(&self, parts: &[&[u8]]) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC takes a key of any length");
        for part in parts {
            mac.update(part);
        }
        mac
    }

    /// Hash the parts, joined with nothing between them.
    pub fn sign(&self, parts: &[&[u8]]) -> [u8; 32] {
        self.mac(parts).finalize().into_bytes().into()
    }

    /// Does any tag match? Hashes once, and compares each in constant time.
    pub fn verify_any(&self, parts: &[&[u8]], tags: &[[u8; 32]]) -> bool {
        let expected = self.mac(parts).finalize();
        // No early return: every tag is compared.
        tags.iter().fold(false, |found, tag| {
            found | (expected == hmac::digest::CtOutput::new((*tag).into()))
        })
    }

    /// HMAC pads a short key with zeros, so different bytes can still be the
    /// same key. This compares what they produce.
    pub fn is_same_key(&self, other: &Self) -> bool {
        self.verify_any(&[b"same-secret"], &[other.sign(&[b"same-secret"])])
    }

    /// See [`fingerprint`].
    pub fn fingerprint(&self) -> [u8; 32] {
        fingerprint(&self.0)
    }
}

impl fmt::Debug for HmacSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HmacSecret([REDACTED])")
    }
}

/// SHA-256 of a secret, to tell later whether it is still the same one. Only
/// for long random secrets: anyone can test guesses of a short one against it.
pub fn fingerprint(secret: &[u8]) -> [u8; 32] {
    Sha256::digest(secret).into()
}

#[cfg(test)]
#[path = "tests/secret_tests.rs"]
mod tests;
