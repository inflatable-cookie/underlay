//! The one form of an address that is hashed, locked and compared.

use std::fmt;

use thiserror::Error;
use underlay_email::EmailAddress;

/// An address trimmed, with `A`–`Z` folded and its domain in ASCII form, so
/// both spellings of an international domain are equal.
///
/// Changing this form would turn off every stored stop.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CanonicalAddress(String);

impl CanonicalAddress {
    /// # Errors
    ///
    /// Refuses a malformed address, and one whose domain has no ASCII form.
    pub fn new(address: &EmailAddress) -> Result<Self, AddressError> {
        let address = address.with_ascii_domain().map_err(|_| AddressError)?;
        Ok(Self(address.email.to_ascii_lowercase()))
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl fmt::Debug for CanonicalAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CanonicalAddress([REDACTED])")
    }
}

/// The address is malformed or its domain has no ASCII form. It is not quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the email address cannot be used")]
pub struct AddressError;
