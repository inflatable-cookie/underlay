//! Mail that is sent once and never after a stop: queueing, campaigns, automations,
//! in-app messages, codes, provider events, consent, unsubscribe and click links, erasure and export.
//!
//! Applications copy [`DELIVERY_TABLES_SQL`], [`DELIVERY_LIST_SQL`],
//! [`DELIVERY_LIFT_SQL`], [`DELIVERY_RETENTION_SQL`], [`DELIVERY_TOTALS_SQL`] and
//! [`DELIVERY_SOURCE_SQL`] into their own migrations and call [`Delivery::start`] before any
//! worker runs. It checks the schema, the three secrets behind every stored hash
//! ([`HashKeys`]) and the product's purposes.
//!
//! [`Delivery::queue`] adds a service email to the caller's own transaction, and
//! [`Delivery::send_code`] sends a code from memory. [`Delivery::queue_group`] takes
//! a campaign's whole audience, and [`Delivery::cancel_group`] stops it.
//! [`Delivery::queue_optional`] queues one optional email, for an automation, and
//! [`Delivery::queue_in_app`] a message to show in the app. The product's
//! [`check`](DeliveryProduct::check) can give either [`QuietHours`] and a [`Throttle`].
//! What people agree to and turn off goes through [`Delivery::record_consent`],
//! [`Delivery::unsubscribe`] and [`Delivery::lift_own_stop`].
//!
//! The provider adapters and the mail account guard are in `underlay-email`. See
//! [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md).

#[cfg(feature = "accounts")]
mod accounts;
mod address;
mod choices;
mod clicks;
mod code;
mod consent;
mod delivery;
mod erasure;
mod error;
mod events;
mod export;
mod groups;
mod in_app;
mod jobs;
mod keys;
mod lift;
mod limits;
mod links;
mod locks;
mod product;
mod purposes;
mod queue;
mod recover;
mod rehash;
mod restore;
mod schema;
mod send;
mod stops;
mod totals;
#[cfg(feature = "axum")]
mod web;
mod words;

#[cfg(feature = "accounts")]
pub use accounts::{CodeMailer, SavedNotice};
pub use address::{AddressError, CanonicalAddress};
pub use choices::OldChoice;
pub use clicks::{ClickSettings, ClickSettingsError, MessageLinks};
pub use code::{CodeMessage, CodeOutcome};
pub use consent::{AgreedBy, ConsentChange, ConsentEntry, WithdrawnBy, Wording, WordingRef};
pub use delivery::{Delivery, Recipient, SendSettings, StartError};
pub use erasure::{EraseKind, ErasureReceipt, Subject, SubjectAddress, TableReceipt};
pub use error::{DatabaseError, DeliveryError, DeliveryResult};
pub use events::EventResult;
pub use export::{ExportedRow, FoundBy, SubjectExport};
pub use groups::{GroupCounts, GroupMessage, GroupQueued, LeftOut, OptionalMessage};
pub use in_app::{InAppMessage, ShownInApp};
pub use keys::{check_keys, HashKey, HashKeys, KeyCheckError, KeyError, KeyProblem, KeyedHash};
pub use lift::{OptionalMail, StopLift};
pub use limits::{QuietHours, Throttle};
pub use links::{UnsubscribeLink, UnsubscribeSettings, UnsubscribeSettingsError, Unsubscribed};
pub use locks::lock_keys_shared;
pub use product::{Check, DeliveryAlert, DeliveryProduct, MessageChange, MessageRef, Template};
pub use purposes::{Purpose, PurposeList, PurposeListError, PurposeShape};
pub use queue::{Queued, ServiceMessage};
pub use recover::{RecoveredStops, UnreadStops};
pub use restore::RestoreRelease;
pub use schema::{
    check_schema, SchemaCheckError, DELIVERY_LIFT_SQL, DELIVERY_LIST_SQL, DELIVERY_RETENTION_SQL,
    DELIVERY_SOURCE_SQL, DELIVERY_TABLES_SQL, DELIVERY_TOTALS_SQL,
};
pub use stops::{AddressProof, HeldStop, ReleaseReason, Released, Stop, StopCheck, StopOwner};
pub use totals::{keep_totals, GoneMessage};
pub use underlay_db::RestoreNumber;
pub use underlay_email::{EventKind, MessageKind};
pub use underlay_jobs::ShutdownReceiver;
#[cfg(feature = "axum")]
pub use web::{follow_click, one_click};
pub use words::{
    AttemptOutcome, Channel, Decision, ErasureKind, KeyUse, MessageStatus, PurposeRule,
    SuppressionReason, SuppressionScope, SuppressionSource, ThrottleState,
};

#[cfg(test)]
mod tests;
