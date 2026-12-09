//! Shared login security alerting helpers for Underlay consumers.
//!
//! This crate provides:
//! - alert thresholds/config (`SecurityAlertConfig`)
//! - signal evaluation from login-attempt counts (`evaluate_alerts`)
//! - SQL helpers for loading counts and persisting deduped alert events
//!
//! Consuming applications own:
//! - where login attempts are written
//! - notification transport (email/webhook/pager)
//! - audit/event emission policy
//!
//! ## Example migration
//!
//! See `migrations/0001__security_alert_events.sql` in this crate for a
//! copy-paste-ready baseline table definition.

mod detector;
mod error;
mod store;
mod tables;
mod types;

#[cfg(test)]
#[path = "tests/detector_tests.rs"]
mod detector_tests;

#[cfg(test)]
#[path = "tests/integration.rs"]
mod integration;

pub use crate::detector::{evaluate_account_alerts, evaluate_alerts, evaluate_global_alerts};
pub use crate::error::{SecurityAlertError, SecurityAlertResult};
pub use crate::store::{
    has_recent_alert_in_table, has_recent_scoped_alert_in_table,
    insert_alert_event_if_not_in_cooldown, insert_alert_event_if_not_in_cooldown_in_tx,
    insert_alert_event_into_table, insert_alert_event_into_table_in_tx,
    insert_scoped_alert_event_if_not_in_cooldown,
    insert_scoped_alert_event_if_not_in_cooldown_in_tx, insert_scoped_alert_event_into_table,
    insert_scoped_alert_event_into_table_in_tx, load_account_signal_counts_from_table,
    load_global_signal_counts_from_table, load_ip_signal_counts_from_table,
};
pub use crate::tables::{LoginAttemptsTable, SecurityAlertEventsTable, SecurityAlertTables};
pub use crate::types::{
    AccountSignalCounts, GlobalSignalCounts, LoginAttemptSignalCounts,
    ScopedSecurityAlertEventInput, SecurityAlertConfig, SecurityAlertEventInput, SecurityAlertType,
};
