//! Whole sign-in and account flows, built in steps.
//!
//! These are steps 1 and 2 of the build steps in
//! `docs/knowledge/contracts/030-auth-and-session-systems.md`: the stored
//! shapes (migration `0004`), [`check_schema`] for start-up, [`security_changed`],
//! and sessions. [`Accounts`] starts, refreshes, raises, checks, lists and ends
//! them. The flows that check a proof follow. Until they do, the product checks it
//! and states it as [`SignInProofs`] or [`RaiseProof`].

mod ending;
mod live;
mod policy;
mod product;
mod proofs;
mod raise;
mod refresh;
mod refusal;
mod schema;
mod security;
mod service;
mod settings;
mod start;
mod types;

pub use ending::{settle_ended_sessions, EndedSession, SessionSummary};
pub use policy::{check_policies, PolicyCheckError, PolicyProblem};
pub use product::AccountProduct;
pub use proofs::{AuthenticatorProof, EmailedCode, PasswordSecond, RaiseProof, SignInProofs};
pub use raise::Raise;
pub use refresh::RenewedSession;
pub use schema::{check_schema, SchemaCheckError, SchemaProblem};
pub use security::{security_changed, SecurityChange, SessionEffect};
pub use service::{lock_accounts, AccountSession, AccountTx, Accounts};
pub use settings::{AccountSettings, SettingsError};
pub use start::NewSession;
pub use types::{
    AccountChange, AccountEvent, AuthOutcome, Caller, DeviceKind, EmailFactor, FactorSetup,
    FirstProof, FlowError, Method, PendingCode, PendingLogin, ProductPurpose, ProductRefusal,
    ProvedIdentity, Purpose, Refusal, SecondFactor, SecondFactorState, SessionProof, SignIn,
    SignInPolicy, SignedIn, SignedInEvent, UnknownStoredValue,
};

#[cfg(test)]
#[path = "tests/types_tests.rs"]
mod types_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/postgres_tests.rs"]
mod postgres_tests;

#[cfg(test)]
#[path = "tests/policy_tests.rs"]
mod policy_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/session_tests.rs"]
mod session_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/session_race_tests.rs"]
mod session_race_tests;
