//! Whole sign-in and account flows, built in steps.
//!
//! These are steps 1 to 4 of the build steps in
//! `docs/knowledge/contracts/030-auth-and-session-systems.md`: the stored
//! shapes (migration `0004`), [`check_schema`] for start-up, [`security_changed`],
//! sessions, emailed codes with the action proofs they earn, and email entry.
//! [`Accounts`] starts, refreshes, raises, checks, lists and ends sessions. With a
//! mailer it also sends and checks codes, and signs people in with them, creating
//! accounts for new addresses. The flows that check the other proofs follow. Until they do, the
//! product checks them and states each as [`SignInProofs`], [`RaiseProof`] or
//! [`StatedProof`].

mod action_proofs;
mod address;
mod authenticator;
mod codes;
mod email_entry;
mod ending;
mod limits;
mod live;
mod mailer;
mod policy;
mod product;
mod proofs;
mod public_codes;
mod raise;
mod refresh;
mod refusal;
mod schema;
mod security;
mod service;
mod settings;
mod start;
mod types;

pub use action_proofs::{Action, ActionProof, ProvedReset, StatedProof};
pub use address::{address_is_free, AddressProof, AddressProved};
pub use codes::{claim_code, CheckedCode, CodeSent, Delivery};
pub use ending::{settle_ended_sessions, EndedSession, SessionSummary};
pub use mailer::{AccountMailer, AccountMessage, MailError, MessageContent, SecretCode};
pub use policy::{check_policies, PolicyCheckError, PolicyProblem};
pub use product::AccountProduct;
pub use proofs::{
    fold_address, AuthenticatorProof, EmailedCode, PasswordSecond, RaiseProof, SignInProofs,
};
pub use public_codes::{claim_contact, CheckedContact, ConfirmedAddress};
pub use raise::Raise;
pub use refresh::RenewedSession;
pub use schema::{check_schema, SchemaCheckError, SchemaProblem};
pub use security::{security_changed, SecurityChange, SessionEffect};
pub use service::{lock_accounts, AccountSession, AccountTx, Accounts};
pub use settings::{AccountSettings, CodeSettings, SettingsError};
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

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/code_tests.rs"]
mod code_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/action_proof_tests.rs"]
mod action_proof_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/email_entry_tests.rs"]
mod email_entry_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/address_tests.rs"]
mod address_tests;
