//! The number that says how many times this database came back from a backup.

use std::fmt;

use serde::Deserialize;

/// The restore number in settings. It starts at 0.
///
/// Whoever restores a database raises it once, before any process starts. Each
/// part that must wait after a restore stores the number it was last released
/// at, and holds while the two differ. One number covers every part, so there
/// is no separate step to forget.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "i32")]
pub struct RestoreNumber(i32);

impl RestoreNumber {
    /// # Errors
    ///
    /// Refuses a number below 0.
    pub fn new(number: i32) -> Result<Self, BadRestoreNumber> {
        if number < 0 {
            return Err(BadRestoreNumber);
        }
        Ok(Self(number))
    }

    pub const fn get(self) -> i32 {
        self.0
    }

    /// Has any restore happened?
    pub const fn was_raised(self) -> bool {
        self.0 > 0
    }

    /// Was a part that stored `released` let go after this restore? Any
    /// difference holds, including a number set back by mistake.
    pub const fn is_released(self, released: i32) -> bool {
        self.0 == released
    }
}

impl TryFrom<i32> for RestoreNumber {
    type Error = BadRestoreNumber;

    fn try_from(number: i32) -> Result<Self, Self::Error> {
        Self::new(number)
    }
}

impl fmt::Display for RestoreNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The restore number is below 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the restore number must be 0 or more")]
pub struct BadRestoreNumber;

#[cfg(test)]
#[path = "tests/restore_tests.rs"]
mod tests;
