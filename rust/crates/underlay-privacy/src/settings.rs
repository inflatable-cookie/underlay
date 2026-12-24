//! What the product says, checked when the app starts.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use underlay_db::audit::AuditTable;
use underlay_db::RestoreNumber;
use underlay_storage::blob::BlobAdapter;

use crate::class::{Kind, Limit, Period};
use crate::log::{OutsideLog, EXTRA_DAYS};
use crate::parts::EXPORTS;
use crate::register::Register;
use crate::schema::SchemaCheckError;
use crate::timed::RemoveOld;

/// Everything [`Privacy::start`](crate::Privacy::start) needs besides the register.
pub struct PrivacySettings {
    /// Raised at every restore of the database. The same one messages and payments use.
    pub restore: RestoreNumber,
    /// Where holds, confirmations and restores are written down.
    pub audit: AuditTable,
    /// Each environment needs its own secret and its own storage. If staging shared
    /// production's, each would find the other's holds missing and shut its door.
    pub log: OutsideLog,
    /// The age of the oldest backup that could ever be restored.
    pub oldest_backup_days: u32,
    /// How long after its row goes a file is deleted. Longer than any upload, job
    /// or request may take. An hour is usual.
    pub settling: Duration,
    /// Each store a [`Kind::File`](crate::Kind::File) column names.
    pub stores: BTreeMap<&'static str, Arc<dyn BlobAdapter>>,
    /// Classes with a time limit that your own job still deletes. Once you take one off,
    /// its first run only counts. Turn your job off before you confirm that run.
    pub deleted_elsewhere: Vec<&'static str>,
    /// Classes whose old rows only your own code can delete.
    pub own_code: BTreeMap<&'static str, Arc<dyn RemoveOld>>,
}

impl PrivacySettings {
    pub(crate) fn check(&self, register: &Register) -> Result<(), StartError> {
        let wrong = |problem| Err(StartError::Settings(problem));
        if self.settling.is_zero() || self.oldest_backup_days == 0 {
            return wrong("the settling time and the oldest backup must be more than nothing");
        }
        let named = self.deleted_elsewhere.iter().chain(self.own_code.keys());
        let is_timed = |name| {
            { register.class(name) }.is_some_and(|class| matches!(class.limit, Limit::After(_)))
        };
        if !{ named }.all(|name| is_timed(name)) {
            return wrong("deleted_elsewhere or own_code names no class with a period");
        }
        let entries = register.entries();
        let no_store = |kind: &Kind| {
            matches!(kind, Kind::File { store }
                if *store != EXPORTS && !self.stores.contains_key(store))
        };
        if { entries.iter().flat_map(|e| &e.columns) }.any(|(_, column)| no_store(&column.kind)) {
            return wrong("the register names a file store that settings do not have");
        }
        // Or a logged hold whose row was cleaned up would look like a restore.
        let proof = register.class("privacy.holds").map(|class| class.limit);
        let proof_days = match proof {
            Some(Limit::After(Period::Days(days))) => days,
            Some(Limit::After(Period::Months(months))) => months.saturating_mul(28),
            _ => {
                return wrong("the register needs parts::privacy, with a period to keep proof for")
            }
        };
        if proof_days <= self.oldest_backup_days.saturating_add(EXTRA_DAYS) {
            return wrong("proof must be kept for longer than the outside log");
        }
        Ok(())
    }
}

/// Why the app may not start.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum StartError {
    #[error("privacy.schema: {0}")]
    Schema(#[from] SchemaCheckError),
    #[error("privacy.settings_invalid: {0}")]
    Settings(&'static str),
}

impl From<sqlx::Error> for StartError {
    fn from(error: sqlx::Error) -> Self {
        Self::Schema(error.into())
    }
}
