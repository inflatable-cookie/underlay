//! Password hashing using Argon2id.

use argon2::{password_hash::phc::PasswordHash, Argon2, PasswordHasher, PasswordVerifier};
use std::io;

/// Trait for hashing passwords securely.
pub trait PasswordHasherExt: Send + Sync {
    /// Hash a password.
    fn hash_password(&self, password: &[u8]) -> Result<String, io::Error>;

    /// Check if a password needs rehashing (e.g., using old parameters).
    fn needs_rehash(&self, hash: &str) -> bool;
}

/// Trait for verifying passwords against hashes.
pub trait PasswordVerifierExt: Send + Sync {
    /// Verify a password against a hash.
    fn verify_password(&self, password: &[u8], hash: &str) -> Result<bool, io::Error>;
}

/// Argon2id password hasher with configurable parameters.
#[derive(Debug, Clone)]
pub struct Argon2Hasher {
    /// Memory cost in KiB (default: 64 MiB = 65536 KiB).
    memory_cost: u32,
    /// Number of iterations (default: 3).
    iterations: u32,
    /// Parallelism factor (default: 4).
    parallelism: u32,
}

impl Default for Argon2Hasher {
    fn default() -> Self {
        Self {
            memory_cost: 65536,
            iterations: 3,
            parallelism: 4,
        }
    }
}

impl Argon2Hasher {
    /// Create a new hasher with default parameters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a hasher with custom parameters.
    ///
    /// # Arguments
    /// * `memory_cost` - Memory cost in KiB (minimum 8, must be power of 2)
    /// * `iterations` - Number of iterations (minimum 1)
    /// * `parallelism` - Parallelism factor (minimum 1)
    pub fn with_params(memory_cost: u32, iterations: u32, parallelism: u32) -> Self {
        Self {
            memory_cost,
            iterations,
            parallelism,
        }
    }

    /// Whether a hash is weaker than this hasher makes. Unlike
    /// [`needs_rehash`](PasswordHasherExt::needs_rehash), it is false for a stronger one,
    /// so nothing is made weaker by rehashing.
    #[cfg(feature = "accounts")]
    pub(crate) fn is_weaker(&self, hash: &str) -> bool {
        let Ok(parsed) = PasswordHash::new(hash) else {
            return true;
        };
        if parsed.algorithm.as_str() != "argon2id" || parsed.version != Some(0x13) {
            return true;
        }
        Work::of(hash).is_none_or(|work| work.total() < self.work().total())
    }

    #[cfg(feature = "accounts")]
    pub(crate) fn work(&self) -> Work {
        Work {
            memory: self.memory_cost,
            passes: self.iterations,
        }
    }

    fn params(&self) -> Result<argon2::Params, io::Error> {
        argon2::Params::new(self.memory_cost, self.iterations, self.parallelism, None).map_err(
            |e| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Invalid Argon2 parameters: {e}"),
                )
            },
        )
    }
}

/// What a hash costs to make or compare: memory in KiB, times passes over it.
#[cfg(feature = "accounts")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Work {
    memory: u32,
    passes: u32,
}

#[cfg(feature = "accounts")]
impl Work {
    pub(crate) fn new(memory: i64, passes: i64) -> Self {
        Self {
            memory: u32::try_from(memory).unwrap_or(u32::MAX),
            passes: u32::try_from(passes).unwrap_or(u32::MAX),
        }
    }

    /// The one that takes longer.
    pub(crate) fn max(self, other: Self) -> Self {
        if self.total() < other.total() {
            other
        } else {
            self
        }
    }

    /// Read it from a hash.
    pub(crate) fn of(hash: &str) -> Option<Self> {
        let param = |name| {
            hash.split(['$', ','])
                .find_map(|part| part.strip_prefix(name)?.parse().ok())
        };
        Some(Self {
            memory: param("m=")?,
            passes: param("t=")?,
        })
    }

    pub(crate) fn total(self) -> u64 {
        u64::from(self.memory) * u64::from(self.passes)
    }

    /// What is left of it once `done` has been done: whole passes, then part of one.
    fn after(self, done: u64) -> Vec<Self> {
        let left = self.total().saturating_sub(done);
        let memory = u64::from(self.memory.max(1));
        let part = |memory: u64, passes: u64| Self {
            memory: u32::try_from(memory).unwrap_or(u32::MAX),
            passes: u32::try_from(passes).unwrap_or(u32::MAX),
        };
        [part(memory, left / memory), part(left % memory, 1)]
            .into_iter()
            // Argon2 takes no less memory than this.
            .filter(|work| work.passes > 0 && work.memory >= argon2::Params::MIN_M_COST)
            .collect()
    }

    /// Do what is left of it after `done`, for nothing but the time it takes.
    pub(crate) fn finish(self, typed: &[u8], done: u64) -> Result<(), io::Error> {
        for work in self.after(done) {
            Argon2Hasher::with_params(work.memory, work.passes, 1).hash_password(typed)?;
        }
        Ok(())
    }
}

impl PasswordHasherExt for Argon2Hasher {
    fn hash_password(&self, password: &[u8]) -> Result<String, io::Error> {
        let argon2 = Argon2::new(
            argon2::Algorithm::Argon2id,
            argon2::Version::V0x13,
            self.params()?,
        );
        let mut salt_bytes = [0_u8; 16];
        getrandom::fill(&mut salt_bytes)
            .map_err(|e| io::Error::other(format!("Failed to generate password salt: {e}")))?;
        let password_hash = argon2
            .hash_password_with_salt(password, &salt_bytes)
            .map_err(|e| io::Error::other(format!("Failed to hash password: {}", e)))?;

        Ok(password_hash.to_string())
    }

    fn needs_rehash(&self, hash: &str) -> bool {
        match PasswordHash::new(hash) {
            Ok(parsed) => {
                if parsed.algorithm.as_str() != "argon2id" {
                    return true;
                }

                // Argon2 v0x13 == decimal 19.
                if parsed.version != Some(0x13) {
                    return true;
                }

                if parsed.salt.is_none() || parsed.hash.is_none() {
                    return true;
                }

                let memory_cost_str = parsed.params.get("m").map(|v| v.as_str());
                let iterations_str = parsed.params.get("t").map(|v| v.as_str());
                let parallelism_str = parsed.params.get("p").map(|v| v.as_str());

                let memory_cost = memory_cost_str.and_then(|v| v.parse().ok()).unwrap_or(0);
                let iterations = iterations_str.and_then(|v| v.parse().ok()).unwrap_or(0);
                let parallelism = parallelism_str.and_then(|v| v.parse().ok()).unwrap_or(0);

                memory_cost != self.memory_cost
                    || iterations != self.iterations
                    || parallelism != self.parallelism
            }
            Err(_) => true,
        }
    }
}

impl PasswordVerifierExt for Argon2Hasher {
    fn verify_password(&self, password: &[u8], hash: &str) -> Result<bool, io::Error> {
        match PasswordHash::new(hash) {
            Ok(parsed_hash) => {
                let argon2 = Argon2::new(
                    argon2::Algorithm::Argon2id,
                    argon2::Version::V0x13,
                    self.params()?,
                );

                let result = argon2.verify_password(password, &parsed_hash);

                match result {
                    Ok(()) => Ok(true),
                    Err(argon2::password_hash::Error::PasswordInvalid) => Ok(false),
                    Err(e) => Err(io::Error::other(format!(
                        "Failed to verify password: {}",
                        e
                    ))),
                }
            }
            Err(e) => Err(io::Error::other(format!(
                "Failed to parse password hash: {}",
                e
            ))),
        }
    }
}

#[cfg(test)]
#[path = "tests/hashing_tests.rs"]
mod tests;
