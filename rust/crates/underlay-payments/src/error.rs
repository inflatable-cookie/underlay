//! Why something was refused. No error holds a credential, an event body or
//! anything about a customer.

use std::fmt;

use thiserror::Error;
use underlay_db::audit::AuditError;
use underlay_db::DeleteRefused;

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
    #[error("payments.wrong_isolation: call this in an open transaction that is read committed")]
    WrongIsolation,
    #[error("payments.busy: something else is using these rows. Run the whole transaction again")]
    Busy,
    #[error("payments.reason_missing: say why")]
    ReasonMissing,
    #[error("payments.account_in_use: the account has a live payment or subscription")]
    AccountInUse,
    #[error("payments.not_ready: settings leave payments with the product's own code")]
    NotReady,
    #[error("payments.hook_off: the product's own code still decides")]
    HookOff,
    #[error("payments.payment_unknown: there is no such payment")]
    PaymentUnknown,
    #[error("payments.subscription_unknown: there is no such subscription")]
    SubscriptionUnknown,
    #[error("payments.already_subscribed: this record has a subscription that is not over")]
    AlreadySubscribed,
    #[error("payments.subscription_live: this person has a subscription that can still charge")]
    SubscriptionLive,
    #[error("payments.invalid: {0}")]
    Invalid(&'static str),
    #[error("payments.held: nobody may be asked to pay while the account is held")]
    Held,
    #[error("payments.expected_differs: a different payment for this record may still be paid")]
    ExpectedDiffers,
    #[error("payments.already_paid: this record is already paid")]
    AlreadyPaid,
    #[error("payments.processing: the money is on its way")]
    Processing,
    #[error("payments.unknown: Stripe gave this payment a status we do not know")]
    Unknown,
    #[error("payments.ended: this payment is over. Call expect for a new one")]
    Ended,
    #[error("payments.person_erased: this person was deleted")]
    PersonErased,
    /// A hold keeps these rows, or nobody can say whether one does.
    #[error(transparent)]
    NotNow(DeleteRefused),
    #[error("payments.look_first: something may already exist at Stripe. Call find_asked")]
    LookFirst,
    #[error("payments.ask_expired: it is too late to use this payment's keys")]
    AskExpired,
    #[error("payments.wrong_account: the object belongs to another account")]
    ObjectWrongAccount,
    #[error("payments.object_taken: the object belongs to another payment")]
    ObjectTaken,
    #[error("payments.already_matched: the payment already has a record")]
    AlreadyMatched,
    #[error("payments.record_busy: someone could still pay another payment for this record")]
    RecordBusy,
    #[error("payments.not_ours: our key does not find an object this payment needs")]
    ObjectNotOurs,
    #[error("payments.key_refused: Stripe refused our key")]
    KeyRefused,
    #[error("payments.stripe_unclear: Stripe gave no clear answer")]
    StripeUnclear,
    #[error("payments.stripe_unreadable: Stripe rejects our request, or its reply is not in a shape we know")]
    StripeUnreadable,
    #[error("payments.account_unchecked: Stripe has not confirmed our key since start-up")]
    AccountUnchecked,
    #[error("payments.hook_failed: {0}")]
    Hook(HookError),
    #[error("payments.handler_failed: {0}")]
    Handler(HookError),
    #[error("payments.database: {0}")]
    Database(DatabaseError),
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
            Self::NotReady => "payments.not_ready",
            Self::HookOff => "payments.hook_off",
            Self::PaymentUnknown => "payments.payment_unknown",
            Self::SubscriptionUnknown => "payments.subscription_unknown",
            Self::AlreadySubscribed => "payments.already_subscribed",
            Self::SubscriptionLive => "payments.subscription_live",
            Self::Invalid(_) => "payments.invalid",
            Self::Held => "payments.held",
            Self::ExpectedDiffers => "payments.expected_differs",
            Self::AlreadyPaid => "payments.already_paid",
            Self::Processing => "payments.processing",
            Self::Unknown => "payments.unknown",
            Self::Ended => "payments.ended",
            Self::PersonErased => "payments.person_erased",
            Self::NotNow(refused) => refused.code(),
            Self::LookFirst => "payments.look_first",
            Self::AskExpired => "payments.ask_expired",
            Self::ObjectWrongAccount => "payments.wrong_account",
            Self::ObjectTaken => "payments.object_taken",
            Self::AlreadyMatched => "payments.already_matched",
            Self::RecordBusy => "payments.record_busy",
            Self::ObjectNotOurs => "payments.not_ours",
            Self::KeyRefused => "payments.key_refused",
            Self::StripeUnclear => "payments.stripe_unclear",
            Self::StripeUnreadable => "payments.stripe_unreadable",
            Self::AccountUnchecked => "payments.account_unchecked",
            Self::Hook(_) => "payments.hook_failed",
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

impl From<sqlx::Error> for PaymentError {
    fn from(error: sqlx::Error) -> Self {
        let error = DatabaseError(error);
        match error.code().as_deref() {
            // A lock we waited too long for, and a deadlock Postgres broke.
            Some("55P03" | "40P01") => Self::Busy,
            _ => Self::Database(error),
        }
    }
}

impl From<DeleteRefused> for PaymentError {
    fn from(refused: DeleteRefused) -> Self {
        match refused {
            DeleteRefused::Busy => Self::Busy,
            DeleteRefused::Database(error) => error.into(),
            refused => Self::NotNow(refused),
        }
    }
}

impl From<AuditError> for PaymentError {
    fn from(error: AuditError) -> Self {
        audit_cause(error).into()
    }
}

/// The database refused or did not answer.
///
/// Only Postgres's code is ever printed, because its message can quote a row.
/// [`into_source`](Self::into_source) gives the whole error back.
pub struct DatabaseError(sqlx::Error);

impl DatabaseError {
    /// Postgres's five-letter code, if it was Postgres that refused.
    pub fn code(&self) -> Option<String> {
        let code = self.0.as_database_error()?.code()?;
        Some(code.into_owned())
    }

    pub fn into_source(self) -> sqlx::Error {
        self.0
    }
}

impl fmt::Display for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code() {
            Some(code) => write!(f, "the database refused with {code}"),
            None => f.write_str("the database did not answer"),
        }
    }
}

impl fmt::Debug for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DatabaseError").field(&self.code()).finish()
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
    #[error("payments.take_over: could not queue the events to read: {0}")]
    TakeOver(PaymentError),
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
            Self::TakeOver(_) => "payments.take_over",
            Self::Database(_) => "payments.database",
        }
    }
}

impl From<AuditError> for PaymentSetupError {
    fn from(error: AuditError) -> Self {
        Self::Database(audit_cause(error))
    }
}
