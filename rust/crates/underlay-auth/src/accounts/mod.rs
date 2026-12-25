//! Whole sign-in and account flows, built in steps.
//!
//! These are steps 1 to 9 of the build steps in
//! `docs/knowledge/contracts/030-auth-and-session-systems.md`: the stored
//! shapes (migrations `0004` to `0006`), [`check_schema`] for start-up, [`security_changed`],
//! sessions, emailed codes with the action proofs they earn, email entry, password
//! sign-in with its second step, authenticators, and passkeys. [`Accounts`] starts, refreshes,
//! raises, checks, lists and ends sessions. With a mailer it also sends and checks codes,
//! signs people in with them or with a password, and creates accounts for new addresses.
//! With a key it sets up, checks and turns off authenticators, and with a
//! [`WebAuthnService`](crate::webauthn::WebAuthnService) it adds, checks and removes
//! passkeys. It sets, changes and resets passwords, moves an account to another address,
//! and has the functions for support staff. With a
//! [`GoogleOAuthService`](crate::oauth::GoogleOAuthService) it signs people in with Google,
//! and adds, shows and removes the link. With the `accounts-http` feature, `http` has the
//! Axum handlers, which are the server half of step 10.

mod action_proofs;
mod address;
mod address_change;
mod alerts;
mod authenticator;
mod authenticator_setup;
mod closing;
mod codes;
mod email_entry;
mod ending;
mod factor_setup;
mod google;
mod google_link;
#[cfg(feature = "accounts-http")]
pub mod http;
mod limits;
mod live;
mod mailer;
mod methods;
mod passkey_setup;
mod passkeys;
mod password;
mod password_change;
mod policy;
mod product;
mod proofs;
mod public_codes;
mod raise;
mod refresh;
mod refusal;
mod removed;
mod schema;
mod second_step;
mod security;
mod service;
mod settings;
mod start;
mod support;
mod types;

pub use action_proofs::{Action, ActionProof, ProvedReset, StatedProof};
pub use address::{address_is_free, AddressProof, AddressProved};
pub use address_change::AddressChangeStarted;
pub use authenticator_setup::{AuthenticatorOn, AuthenticatorSetup};
pub use closing::{close_account, forget_account, remove_shell, AccountRecords};
pub use codes::{claim_code, CheckedCode, CodeSent, Delivery};
pub use ending::{settle_ended_sessions, EndedSession, SessionSummary};
pub use factor_setup::{EnrolledFactor, FactorAdded, FactorSetupOpened, NewFactor};
pub use google::{GoogleCallback, GoogleStart};
pub use google_link::GoogleLink;
pub use mailer::{AccountCode, AccountMailer, AccountNotice, MailError, NoticeContent, SecretCode};
pub use methods::{SignInMethod, SignInMethods};
pub use passkey_setup::{PasskeyAdded, PasskeyCreation};
pub use passkeys::PasskeyChallenge;
pub use password_change::{ChangeWith, PasswordReset};
pub use policy::{check_policies, PolicyCheckError, PolicyProblem};
pub use product::AccountProduct;
pub use proofs::{
    fold_address, AuthenticatorProof, EmailedCode, PasswordSecond, RaiseProof, SignInProofs,
};
pub use public_codes::{claim_contact, CheckedContact, ConfirmedAddress};
pub use raise::Raise;
pub use refresh::RenewedSession;
pub use removed::{move_to_removed, RemovedBecause};
pub use schema::{check_schema, SchemaCheckError, SchemaProblem};
pub use security::{security_changed, SecurityChange, SessionEffect};
pub use service::{lock_accounts, AccountSession, AccountTx, Accounts};
pub use settings::{AccountSettings, CodeSettings, PasswordSettings, SettingsError};
pub use start::NewSession;
pub use support::{AddressMoved, TwoFactorReset};
pub use types::{
    AccountChange, AccountEmail, AccountEvent, AuthOutcome, Caller, DeviceKind, EmailFactor,
    FactorSetup, FirstProof, FlowError, Method, PendingCode, PendingLogin, PendingSetup,
    ProductPurpose, ProductRefusal, ProvedIdentity, Purpose, Refusal, SecondFactor,
    SecondFactorState, SecurityAlert, SecurityAlertKind, SessionProof, SignIn, SignInPolicy,
    SignedIn, SignedInEvent, UnknownStoredValue,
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

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/password_tests.rs"]
mod password_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/password_change_tests.rs"]
mod password_change_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/address_change_tests.rs"]
mod address_change_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/support_tests.rs"]
mod support_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/notice_tests.rs"]
mod notice_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/security_race_tests.rs"]
mod security_race_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/factor_setup_tests.rs"]
mod factor_setup_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/google_support.rs"]
mod google_support;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/google_tests.rs"]
mod google_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/google_link_tests.rs"]
mod google_link_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/removed_tests.rs"]
mod removed_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/closing_tests.rs"]
mod closing_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/authenticator_tests.rs"]
mod authenticator_tests;

#[cfg(all(test, feature = "state-postgres"))]
#[path = "tests/passkey_tests.rs"]
mod passkey_tests;

#[cfg(all(test, feature = "state-postgres", feature = "accounts-http"))]
#[path = "tests/http_client.rs"]
mod http_client;

#[cfg(all(test, feature = "state-postgres", feature = "accounts-http"))]
#[path = "tests/http_tests.rs"]
mod http_tests;

#[cfg(all(test, feature = "state-postgres", feature = "accounts-http"))]
#[path = "tests/http_app_tests.rs"]
mod http_app_tests;

#[cfg(all(test, feature = "state-postgres", feature = "accounts-http"))]
#[path = "tests/browser_server.rs"]
mod browser_server;

#[cfg(all(test, feature = "accounts-http", feature = "openapi"))]
#[path = "tests/http_openapi_tests.rs"]
mod http_openapi_tests;
