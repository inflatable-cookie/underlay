//! Stored shapes for messages, consent, suppression and erasure.
//!
//! Applications copy [`DELIVERY_TABLES_SQL`] into their own migrations and call
//! [`check_schema`] at start-up. [`HashKeys`] holds the three secrets behind
//! every stored hash, and [`check_keys`] proves they are the ones the database
//! was written with.
//!
//! Nothing here queues or sends yet. The provider adapters and the mail account
//! guard are in `underlay-email`. See
//! [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md).

mod address;
mod keys;
mod schema;
mod words;

pub use address::{AddressError, CanonicalAddress};
pub use keys::{check_keys, HashKey, HashKeys, KeyCheckError, KeyError, KeyProblem, KeyedHash};
pub use schema::{check_schema, SchemaCheckError, DELIVERY_TABLES_SQL};
pub use underlay_db::RestoreNumber;
pub use underlay_email::MessageKind;
pub use words::{
    AttemptOutcome, Channel, Decision, ErasureKind, EventKind, KeyUse, MessageStatus, PurposeRule,
    SuppressionReason, SuppressionScope, SuppressionSource, ThrottleState,
};

#[cfg(test)]
mod tests;
