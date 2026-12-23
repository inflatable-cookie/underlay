//! Clean-up for the account tables, under their names from migration `0004`.
//!
//! The older jobs beside this module read the plural names and stay for apps
//! that have not renamed yet. Change the schedules in the release that renames.
//! Every job here works in small batches and skips rows a sign-in has locked.

mod purge;
#[cfg(feature = "accounts")]
mod settle;
#[cfg(feature = "accounts")]
mod suspend;

pub use purge::{
    PurgeActionProofsJob, PurgeEmailCodesJob, PurgeLoginAttemptsJob, PurgeRateLimitCountersJob,
    PurgeSessionsJob, PurgeSignInStatesJob,
};
#[cfg(feature = "accounts")]
pub use settle::SettleSessionsJob;
#[cfg(feature = "accounts")]
pub use suspend::{InactiveAccountPolicy, SuspendInactiveAccountsJob};

#[cfg(all(test, feature = "accounts"))]
#[path = "tests.rs"]
mod tests;
