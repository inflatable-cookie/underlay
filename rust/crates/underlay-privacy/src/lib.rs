//! Which tables and columns hold personal data, what stops them being deleted, deleting
//! them when their time is up, giving someone a copy of theirs, and deleting a person.
//!
//! Applications copy [`PRIVACY_TABLES_SQL`] and [`PRIVACY_DOOR_SQL`] into their own
//! migrations, add up a [`Register`] from the parts in [`parts`] and their own
//! [`Tables`], and:
//!
//! - fail their own database tests unless [`Register::check`] finds nothing
//! - call [`Privacy::start`] when the app starts, and give the [`Privacy`] to every part
//!   that deletes, as its [`DeleteGuard`]
//! - ask [`may_delete`](DeleteGuard::may_delete) before each delete of their own
//! - call [`name_file`] and [`drop_file`] wherever a row names a stored file
//! - register the jobs, schedule both tasks, and put `door` in front of their routes
//! - let people [`ask`](Privacy::ask) for their data and [fetch](Privacy::open_export) it
//! - [`allow_deletions`](Privacy::allow_deletions), with a [`Part`] for whatever the register
//!   cannot clear, and call [`still_here`] before a late write about anyone
//!
//! `underlay-privacy-draft`, or [`draft`], writes the first version of a
//! product's own part.
//!
//! See [contract 063](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md).

mod approve;
mod begin;
mod build;
mod carry;
mod catalog;
mod check;
mod class;
mod clear;
mod deletion;
#[cfg(feature = "axum")]
mod door;
mod draft;
mod error;
mod export;
mod files;
mod holds;
mod jobs;
mod log;
#[cfg(feature = "messages")]
mod message_rules;
#[cfg(feature = "messages")]
mod messages;
pub mod parts;
#[cfg(feature = "payments")]
mod payments;
mod people;
mod register;
mod requests;
mod restore;
mod rows;
mod schema;
mod settings;
mod start;
mod timed;
mod tree;
mod whose;

pub use approve::{DeletionPlan, PlannedClass};
pub use check::{Finding, Problem};
pub use class::{
    About, Also, CanHold, Class, Column, Export, Kind, LeadsTo, Limit, OnBlank, OnDelete, Period,
    Table, Tables,
};
pub use deletion::{
    Approval, Concern, DeletionProduct, DeletionSettings, Leaving, OutsideId, Part, PartError,
    PeopleRule, Warning,
};
#[cfg(feature = "axum")]
pub use door::door;
pub use draft::draft;
pub use error::{PrivacyError, PrivacyResult};
pub use export::{ExportSettings, ReadyExport, TellReady};
pub use files::{drop_file, name_file};
pub use holds::{still_here, Held, Hold, HoldPage, LiveHold, NewHold, PlacedHold};
pub use log::OutsideLog;
#[cfg(feature = "messages")]
pub use message_rules::messages_by_time;
#[cfg(feature = "messages")]
pub use messages::Messages;
pub use parts::EXPORTS;
#[cfg(feature = "payments")]
pub use payments::PaymentLinks;
pub use register::Register;
pub use requests::{
    ExportAccess, ExportLink, Identity, KnownAs, KnownAsKind, NewRequest, Proved, RequestDetails,
    RequestFilter, RequestGroup, RequestKind, RequestPage, RequestState, RequestStatus,
    StaffRequest,
};
pub use restore::Restored;
pub use rows::OldRows;
pub use schema::{check_schema, SchemaCheckError, PRIVACY_DOOR_SQL, PRIVACY_TABLES_SQL};
pub use settings::{PrivacySettings, StartError};
pub use start::{AlertSink, LogProblem, Privacy, PrivacyAlert, ShutBecause};
pub use timed::{RemoveOld, WaitingRun};
pub use underlay_db::{DeleteGuard, DeleteRefused, RestoreNumber};

#[cfg(test)]
mod tests;
