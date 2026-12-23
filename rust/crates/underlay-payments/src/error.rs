//! Why something was refused. No error holds a credential, an event body or
//! anything about a customer.

use std::fmt;

use thiserror::Error;
use underlay_db::audit::AuditError;

use crate::settings::AccountName;

pub type PaymentResult<T> = Result<T, PaymentError>;

/// Why a call was refused.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PaymentError {
    #[error("payments.signature_refused: the signature is missing, wrong or too old")]
    SignatureRefused,
    #[error("payments.event_too_large: the event is over the size limit")]
    TooLarge,
    #[error("payments.event_unreadable: the event is signed but cannot be read")]
    Unreadable,
    #[error("payments.event_wrong_mode: the event is for the other mode of this account")]
    WrongMode,
    #[error("payments.event_wrong_account: the event is for another account")]
    WrongAccount,
    #[error("payments.event_not_ours: our key does not find this event")]
    NotOurs,
    #[error("payments.secret_unchecked: Stripe did not say whose signing secret this is")]
    SecretUnchecked,
    #[error("payments.account_unknown: settings do not name this account")]
    AccountUnknown,
    #[error("payments.event_unknown: there is no such event")]
    EventUnknown,
    #[error("payments.event_not_claimed: call claim_event first, in the same transaction")]
    NotClaimed,
    #[error("payments.status_unknown: a newer build stored a status this one does not know")]
    StatusUnknown,
    #[error("payments.wrong_isolation: the transaction must be read committed")]
    WrongIsolation,
    #[error("payments.busy: another delivery is still being handled")]
    Busy,
    #[error("payments.reason_missing: say why")]
    ReasonMissing,
    #[error("payments.account_in_use: the account has a live payment")]
    AccountInUse,
    #[error("payments.handler_failed: {0}")]
    Handler(HookError),
    #[error("payments.database: the database refused or did not answer")]
    Database(#[from] sqlx::Error),
}

impl PaymentError {
    /// A fixed code for the problem.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::SignatureRefused => "payments.signature_refused",
            Self::TooLarge => "payments.event_too_large",
            Self::Unreadable => "payments.event_unreadable",
            Self::WrongMode => "payments.event_wrong_mode",
            Self::WrongAccount => "payments.event_wrong_account",
            Self::NotOurs => "payments.event_not_ours",
            Self::SecretUnchecked => "payments.secret_unchecked",
            Self::AccountUnknown => "payments.account_unknown",
            Self::EventUnknown => "payments.event_unknown",
            Self::NotClaimed => "payments.event_not_claimed",
            Self::StatusUnknown => "payments.status_unknown",
            Self::WrongIsolation => "payments.wrong_isolation",
            Self::Busy => "payments.busy",
            Self::ReasonMissing => "payments.reason_missing",
            Self::AccountInUse => "payments.account_in_use",
            Self::Handler(_) => "payments.handler_failed",
            Self::Database(_) => "payments.database",
        }
    }

    /// What to answer Stripe. Anything but 200 makes it send the event again.
    pub const fn http_status(&self) -> u16 {
        match self {
            Self::SignatureRefused => 401,
            Self::TooLarge => 413,
            Self::Unreadable | Self::WrongMode | Self::WrongAccount | Self::NotOurs => 400,
            _ => 503,
        }
    }
}

impl From<AuditError> for PaymentError {
    fn from(error: AuditError) -> Self {
        Self::Database(audit_cause(error))
    }
}

/// The table name was checked when it was parsed, so only the database is left.
fn audit_cause(error: AuditError) -> sqlx::Error {
    match error {
        AuditError::Db(error) => error,
        AuditError::InvalidTableName => sqlx::Error::Configuration("invalid audit table".into()),
    }
}

/// The product's handler could not do its work.
///
/// Only the code is ever printed, because the cause may quote the product's
/// own data. [`into_source`](Self::into_source) gives it back.
pub struct HookError {
    code: &'static str,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl HookError {
    pub const fn new(code: &'static str) -> Self {
        Self { code, source: None }
    }

    /// Keep the cause, for the product to log as it sees fit.
    pub fn with_source(
        mut self,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        self.source = Some(source.into());
        self
    }

    pub const fn code(&self) -> &'static str {
        self.code
    }

    pub fn into_source(self) -> Option<Box<dyn std::error::Error + Send + Sync>> {
        self.source
    }
}

impl From<sqlx::Error> for HookError {
    fn from(error: sqlx::Error) -> Self {
        Self::new("database").with_source(error)
    }
}

impl fmt::Display for HookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code)
    }
}

impl fmt::Debug for HookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookError")
            .field("code", &self.code)
            .field("source", &self.source.as_ref().map(|_| "[HIDDEN]"))
            .finish()
    }
}

/// Why payments may not start.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PaymentSetupError {
    #[error("payments.secret_missing: account {account} has no API key or no signing secret")]
    SecretMissing { account: AccountName },
    #[error("payments.secret_shared: account {account} uses a signing secret twice, or another account's")]
    SecretShared { account: AccountName },
    #[error("payments.settings_invalid: {problem}")]
    Settings { problem: &'static str },
    #[error("payments.wrong_account: the key for {account} belongs to another account or mode than the stored one")]
    WrongAccount { account: AccountName },
    #[error(
        "payments.account_shared: {account} is a Stripe account that is stored under another name"
    )]
    AccountShared { account: AccountName },
    #[error("payments.account_missing: settings no longer mention the stored account {account:?}")]
    AccountMissing { account: String },
    #[error("payments.account_test: {account} is a test account, and the setting is must_be_live")]
    AccountTest { account: AccountName },
    #[error("payments.account_live: {account} is a live account, and the setting is must_be_test")]
    AccountLive { account: AccountName },
    #[error(
        "payments.account_unchecked: Stripe did not confirm the account and mode for {account}"
    )]
    AccountUnchecked { account: AccountName },
    #[error("payments.schema: {0}")]
    Schema(#[from] crate::schema::SchemaCheckError),
    #[error("payments.database: could not read or store the accounts")]
    Database(#[from] sqlx::Error),
}

impl PaymentSetupError {
    /// A fixed code for the problem.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::SecretMissing { .. } => "payments.secret_missing",
            Self::SecretShared { .. } => "payments.secret_shared",
            Self::Settings { .. } => "payments.settings_invalid",
            Self::WrongAccount { .. } => "payments.wrong_account",
            Self::AccountShared { .. } => "payments.account_shared",
            Self::AccountMissing { .. } => "payments.account_missing",
            Self::AccountTest { .. } => "payments.account_test",
            Self::AccountLive { .. } => "payments.account_live",
            Self::AccountUnchecked { .. } => "payments.account_unchecked",
            Self::Schema(_) => "payments.schema",
            Self::Database(_) => "payments.database",
        }
    }
}

impl From<AuditError> for PaymentSetupError {
    fn from(error: AuditError) -> Self {
        Self::Database(audit_cause(error))
    }
}
