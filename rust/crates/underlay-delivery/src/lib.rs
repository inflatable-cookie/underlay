//! Stops, provider events, erasure and export for messages.
//!
//! Applications copy [`DELIVERY_TABLES_SQL`] into their own migrations and call
//! [`Delivery::start`] before any worker runs. It checks the schema, the three
//! secrets behind every stored hash ([`HashKeys`]) and the product's purposes.
//!
//! Nothing here queues or sends yet: products keep their own senders, and ask
//! [`Delivery::check_stops`] before each send. The provider adapters and the mail
//! account guard are in `underlay-email`. See
//! [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md).

mod address;
mod copy;
mod delivery;
mod erasure;
mod error;
mod events;
mod export;
mod keys;
mod locks;
mod product;
mod purposes;
mod recover;
mod schema;
mod stops;
mod words;

pub use address::{AddressError, CanonicalAddress};
pub use copy::{CopiedStops, OldStop, StopToCopy, StopsToCopy};
pub use delivery::{Delivery, Recipient, StartError};
pub use erasure::{EraseKind, ErasureReceipt, Subject, SubjectAddress, TableReceipt};
pub use error::{DatabaseError, DeliveryError, DeliveryResult};
pub use events::EventResult;
pub use export::{ExportedRow, FoundBy, SubjectExport};
pub use keys::{check_keys, HashKey, HashKeys, KeyCheckError, KeyError, KeyProblem, KeyedHash};
pub use product::{DeliveryAlert, DeliveryProduct, MessageChange, StopAdded};
pub use purposes::{Purpose, PurposeList, PurposeListError, PurposeShape};
pub use recover::{RecoveredStops, UnreadStops};
pub use schema::{check_schema, SchemaCheckError, DELIVERY_TABLES_SQL};
pub use stops::{
    AddressProof, Agreeing, HeldStop, ReleaseReason, Released, Stop, StopCheck, StopOwner,
};
pub use underlay_db::RestoreNumber;
pub use underlay_email::{EventKind, MessageKind};
pub use words::{
    AttemptOutcome, Channel, Decision, ErasureKind, KeyUse, MessageStatus, PurposeRule,
    SuppressionReason, SuppressionScope, SuppressionSource, ThrottleState,
};

#[cfg(test)]
mod tests;
