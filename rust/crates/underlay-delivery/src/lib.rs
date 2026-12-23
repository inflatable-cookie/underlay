//! Service mail that is sent once and never after a stop: queueing, codes,
//! provider events, erasure and export.
//!
//! Applications copy [`DELIVERY_TABLES_SQL`] into their own migrations and call
//! [`Delivery::start`] before any worker runs. It checks the schema, the three
//! secrets behind every stored hash ([`HashKeys`]) and the product's purposes.
//!
//! [`Delivery::queue`] adds a service email to the caller's own transaction, and
//! [`Delivery::send_code`] sends a code from memory. A product that has an outbox of
//! its own moves in two builds, [`Build::Ready`] and then [`Build::Switch`]. Optional
//! mail is still the product's to send, and it asks [`Delivery::check_stops`] first.
//!
//! The provider adapters and the mail account guard are in `underlay-email`. See
//! [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md).

#[cfg(feature = "accounts")]
mod accounts;
mod address;
mod code;
mod copy;
mod delivery;
mod erasure;
mod error;
mod events;
mod export;
mod jobs;
mod keys;
mod locks;
mod moving;
mod product;
mod purposes;
mod queue;
mod recover;
mod restore;
mod schema;
mod send;
mod stops;
mod words;

#[cfg(feature = "accounts")]
pub use accounts::CodeMailer;
pub use address::{AddressError, CanonicalAddress};
pub use code::{CodeMessage, CodeOutcome};
pub use copy::{CopiedStops, OldStop, StopToCopy, StopsToCopy};
pub use delivery::{Build, Delivery, Recipient, SendSettings, StartError};
pub use erasure::{EraseKind, ErasureReceipt, Subject, SubjectAddress, TableReceipt};
pub use error::{DatabaseError, DeliveryError, DeliveryResult};
pub use events::EventResult;
pub use export::{ExportedRow, FoundBy, SubjectExport};
pub use keys::{check_keys, HashKey, HashKeys, KeyCheckError, KeyError, KeyProblem, KeyedHash};
pub use moving::{OldCheck, OldSend, OldState};
pub use product::{
    Check, DeliveryAlert, DeliveryProduct, MessageChange, MessageRef, StopAdded, Template,
};
pub use purposes::{Purpose, PurposeList, PurposeListError, PurposeShape};
pub use queue::{Queued, ServiceMessage};
pub use recover::{RecoveredStops, UnreadStops};
pub use schema::{check_schema, SchemaCheckError, DELIVERY_TABLES_SQL};
pub use stops::{
    AddressProof, Agreeing, HeldStop, ReleaseReason, Released, Stop, StopCheck, StopOwner,
};
pub use underlay_db::RestoreNumber;
pub use underlay_email::{EventKind, MessageKind};
pub use underlay_jobs::ShutdownReceiver;
pub use words::{
    AttemptOutcome, Channel, Decision, ErasureKind, KeyUse, MessageStatus, PurposeRule,
    SuppressionReason, SuppressionScope, SuppressionSource, ThrottleState,
};

#[cfg(test)]
mod tests;
