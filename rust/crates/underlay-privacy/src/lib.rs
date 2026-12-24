//! Which tables and columns hold personal data, what stops them being deleted, deleting
//! them when their time is up, and giving someone a copy of theirs.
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
//!
//! `underlay-privacy-draft`, or [`draft`], writes the first version of a
//! product's own part.
//!
//! These are steps 1 to 3 of the build. Nothing here deletes a person yet.
//! See
//! [contract 063](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md).

mod build;
mod catalog;
mod check;
mod class;
#[cfg(feature = "axum")]
mod door;
mod draft;
mod error;
mod export;
mod files;
mod holds;
mod jobs;
mod log;
pub mod parts;
mod register;
mod requests;
mod rows;
mod schema;
mod settings;
mod start;
mod timed;
mod tree;

pub use check::{Finding, Problem};
pub use class::{
    About, Also, CanHold, Class, Column, Export, Kind, LeadsTo, Limit, OnBlank, OnDelete, Period,
    Table, Tables,
};
#[cfg(feature = "axum")]
pub use door::door;
pub use draft::draft;
pub use error::{PrivacyError, PrivacyResult};
pub use export::{ExportSettings, ReadyExport, TellReady};
pub use files::{drop_file, name_file};
pub use holds::{Held, LiveHold, NewHold, PlacedHold};
pub use log::OutsideLog;
pub use parts::EXPORTS;
pub use register::Register;
pub use requests::{
    ExportLink, Identity, KnownAs, KnownAsKind, NewRequest, Proved, RequestDetails, RequestKind,
    RequestState, RequestStatus,
};
pub use rows::OldRows;
pub use schema::{check_schema, SchemaCheckError, PRIVACY_DOOR_SQL, PRIVACY_TABLES_SQL};
pub use settings::{PrivacySettings, StartError};
pub use start::{AlertSink, LogProblem, Privacy, PrivacyAlert, ShutBecause};
pub use timed::{RemoveOld, WaitingRun};
pub use underlay_db::{DeleteGuard, DeleteRefused, RestoreNumber};

#[cfg(test)]
mod tests;
