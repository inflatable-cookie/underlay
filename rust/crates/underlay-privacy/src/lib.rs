//! Which tables and columns hold personal data, and what a deletion must clear.
//!
//! Applications copy [`PRIVACY_TABLES_SQL`] into their own migrations, add up a
//! [`Register`] from the parts in [`parts`] and their own [`Tables`], and:
//!
//! - fail their own database tests unless [`Register::check`] finds nothing
//! - call [`Privacy::start`] when the app starts
//!
//! `underlay-privacy-draft`, or [`draft`], writes the first version of a
//! product's own part.
//!
//! This is step 1 of the build. Nothing here deletes, holds or exports yet. See
//! [contract 063](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md).

mod catalog;
mod check;
mod class;
mod draft;
pub mod parts;
mod register;
mod schema;
mod start;

pub use check::{Finding, Problem};
pub use class::{
    CanHold, Class, Column, Export, Kind, LeadsTo, Limit, OnBlank, OnDelete, Period, Table, Tables,
};
pub use draft::draft;
pub use register::Register;
pub use schema::{check_schema, SchemaCheckError, PRIVACY_TABLES_SQL};
pub use start::{AlertSink, Privacy, PrivacyAlert};

#[cfg(test)]
mod tests;
