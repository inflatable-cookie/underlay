//! Whole sign-in and account flows, built in steps.
//!
//! This is step 1 of the build steps in
//! `docs/knowledge/contracts/030-auth-and-session-systems.md`: the stored
//! shapes (migration `0004`), the types the flows speak in,
//! [`check_schema`] for start-up, and [`security_changed`]. The flows follow.

mod schema;
mod security;
mod types;

pub use schema::{check_schema, SchemaCheckError, SchemaProblem};
pub use security::{security_changed, SecurityChange, SessionEffect};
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
