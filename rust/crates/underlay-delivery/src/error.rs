//! Why a delivery call was refused.

use std::fmt;

use thiserror::Error;
use underlay_db::DeleteRefused;
use underlay_jobs::postgres::RepoError;
use uuid::Uuid;

use crate::address::AddressError;
use crate::keys::KeyCheckError;

/// The result of a delivery call.
pub type DeliveryResult<T> = Result<T, DeliveryError>;

/// Why a delivery call was refused. No message holds an address, a secret or
/// anything else about a person.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DeliveryError {
    #[error("the call needs an open transaction")]
    NoTransaction,
    #[error("the transaction has the wrong isolation level for this call")]
    WrongIsolation,
    /// Someone else held a lock for too long. Try the whole transaction again.
    #[error("another change to the same person or address did not finish in time")]
    Busy,
    /// This process does not hold the keys the database was written with, so it
    /// may do nothing.
    #[error(transparent)]
    Keys(KeyCheckError),
    #[error("settings hold no key {id:?}")]
    KeyUnknown { id: String },
    #[error("key {id:?} is still in use")]
    KeyInUse { id: String },
    #[error("no purpose {key:?} is registered")]
    PurposeUnknown { key: String },
    #[error("purpose {key:?} is for service mail, which nobody can turn off")]
    NotOptional { key: String },
    #[error("purpose {key:?} is not for service mail")]
    NotService { key: String },
    #[error("this build cannot render version {version:?} of template {key:?}")]
    TemplateUnknown { key: String, version: String },
    /// It happened too long ago, or is no longer worth sending.
    #[error("it is too late for this message")]
    Expired,
    /// This build still queues with the product's own code.
    #[error("only the build that has switched may queue here")]
    NotSwitched,
    #[error("releasing optional mail needs someone to accept what was lost")]
    LossesNotAccepted,
    /// Something still writes to the old tables.
    #[error("the second copy found {found} new rows: stop the previous build and copy again")]
    CopyNotFinished { found: u64 },
    #[error(
        "the previous build may not start: {unfinished} messages are not finished, \
         {stops_to_copy} stops are not copied back, and {stops_only_here} stops are kept only \
         as a hash, which that build cannot read"
    )]
    NoWayBack {
        unfinished: i64,
        stops_to_copy: i64,
        /// The previous build would mail these people. Waiting does not help.
        stops_only_here: i64,
    },
    #[error(transparent)]
    Address(#[from] AddressError),
    /// A check without the address could miss a stop.
    #[error("the address is needed to look for its stops")]
    NoAddress,
    #[error("there is no such live stop at this address")]
    StopNotFound,
    #[error("only the person who made this stop can lift it")]
    StopHasOwner,
    #[error("the address has not been proved since the stop")]
    AddressNotProved,
    /// Show the current words and ask again.
    #[error("those are not the current words for this purpose")]
    WordingOutOfDate,
    #[error("version {version} of wording {key:?} is published with other words")]
    WordingDiffers { key: String, version: i32 },
    #[error("version {version} of wording {key:?} is not published")]
    WordingUnknown { key: String, version: i32 },
    #[error("the key was used to import another choice")]
    ChoiceDiffers,
    #[error("the imported choice is dated later than now")]
    ChoiceInFuture,
    #[error("settings do not say how to make unsubscribe links")]
    NoUnsubscribeSettings,
    #[error("there is no such unsubscribe link")]
    TokenUnknown,
    #[error("the unsubscribe link is too old")]
    TokenExpired,
    #[error("the request does not ask to unsubscribe")]
    NotOneClick,
    #[error("the person's delivery records are being deleted")]
    PersonErased,
    #[error("the old row already belongs to another live stop")]
    OldStopDiffers,
    #[error("the erasure has not been started")]
    ErasureNotStarted,
    #[error("the erasure was started for a different person or addresses")]
    ErasureDiffers,
    #[error("the person already has erasure {first}")]
    ErasureExists { first: Uuid },
    /// A hold keeps these rows, or nobody can say whether one does.
    #[error(transparent)]
    NotNow(DeleteRefused),
    #[error("too many people in one transaction")]
    TooManyRecipients,
    /// The product's own code failed inside the transaction.
    #[error("the product's part of the change failed")]
    Product(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(transparent)]
    Database(DatabaseError),
}

impl DeliveryError {
    /// A fixed code for the reply.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NoTransaction => "delivery.no_transaction",
            Self::WrongIsolation => "delivery.wrong_isolation",
            Self::Busy => "delivery.busy",
            Self::Keys(_) => "delivery.keys_wrong",
            Self::KeyUnknown { .. } => "delivery.key_unknown",
            Self::KeyInUse { .. } => "delivery.key_in_use",
            Self::PurposeUnknown { .. } => "delivery.purpose_unknown",
            Self::NotOptional { .. } => "delivery.not_optional",
            Self::NotService { .. } => "delivery.not_service",
            Self::TemplateUnknown { .. } => "delivery.template_unknown",
            Self::Expired => "delivery.expired",
            Self::NotSwitched => "delivery.not_switched",
            Self::LossesNotAccepted => "delivery.losses_not_accepted",
            Self::CopyNotFinished { .. } => "delivery.copy_not_finished",
            Self::NoWayBack { .. } => "delivery.no_way_back",
            Self::Address(_) => "delivery.address_unusable",
            Self::NoAddress => "delivery.no_address",
            Self::StopNotFound => "delivery.stop_not_found",
            Self::StopHasOwner => "delivery.stop_has_owner",
            Self::AddressNotProved => "delivery.address_not_proved",
            Self::WordingOutOfDate => "delivery.wording_out_of_date",
            Self::WordingDiffers { .. } => "delivery.wording_differs",
            Self::WordingUnknown { .. } => "delivery.wording_unknown",
            Self::ChoiceDiffers => "delivery.choice_differs",
            Self::ChoiceInFuture => "delivery.choice_in_future",
            Self::NoUnsubscribeSettings => "delivery.no_unsubscribe_settings",
            Self::TokenUnknown => "delivery.token_unknown",
            Self::TokenExpired => "delivery.token_expired",
            Self::NotOneClick => "delivery.not_one_click",
            Self::PersonErased => "delivery.person_erased",
            Self::OldStopDiffers => "delivery.old_stop_differs",
            Self::ErasureNotStarted => "delivery.erasure_not_started",
            Self::ErasureDiffers => "delivery.erasure_differs",
            Self::ErasureExists { .. } => "delivery.erasure_exists",
            Self::NotNow(refused) => refused.code(),
            Self::TooManyRecipients => "delivery.too_many_recipients",
            Self::Product(_) => "delivery.product_failed",
            Self::Database(_) => "delivery.database_failed",
        }
    }

    /// Wrap an error from the product's own code.
    pub fn product(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::Product(error.into())
    }

    /// Postgres stopped the transaction so that another could go on.
    pub(crate) fn is_deadlock(&self) -> bool {
        matches!(self, Self::Database(error) if error.code().as_deref() == Some("40P01"))
    }
}

impl From<KeyCheckError> for DeliveryError {
    fn from(error: KeyCheckError) -> Self {
        match error {
            KeyCheckError::Database(error) => error.into(),
            KeyCheckError::Keys(_) => Self::Keys(error),
        }
    }
}

impl From<DeleteRefused> for DeliveryError {
    fn from(refused: DeleteRefused) -> Self {
        match refused {
            DeleteRefused::Busy => Self::Busy,
            DeleteRefused::Database(error) => error.into(),
            refused => Self::NotNow(refused),
        }
    }
}

impl From<RepoError> for DeliveryError {
    fn from(error: RepoError) -> Self {
        match error {
            RepoError::Database(error) => error.into(),
            error => Self::product(error),
        }
    }
}

impl From<sqlx::Error> for DeliveryError {
    fn from(error: sqlx::Error) -> Self {
        let error = DatabaseError(error);
        if error.code().as_deref() == Some("55P03") {
            Self::Busy
        } else {
            Self::Database(error)
        }
    }
}

/// A database error. Postgres quotes whole rows in some of them, so this prints
/// only its code and the rule it broke.
pub struct DatabaseError(sqlx::Error);

impl DatabaseError {
    pub(crate) fn new(error: sqlx::Error) -> Self {
        Self(error)
    }

    /// The error as it came. It can quote an address, so do not log it.
    pub fn get_ref(&self) -> &sqlx::Error {
        &self.0
    }

    pub(crate) fn code(&self) -> Option<String> {
        self.0
            .as_database_error()
            .and_then(|error| error.code())
            .map(|code| code.into_owned())
    }
}

impl fmt::Display for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.as_database_error() {
            Some(error) => write!(
                f,
                "the database refused the change ({}{}{})",
                error.code().unwrap_or("no code".into()),
                if error.constraint().is_some() {
                    ", "
                } else {
                    ""
                },
                error.constraint().unwrap_or_default(),
            ),
            None => f.write_str(match self.0 {
                sqlx::Error::PoolTimedOut => "no database connection was free in time",
                sqlx::Error::Io(_) => "the database connection failed",
                _ => "the database call failed",
            }),
        }
    }
}

impl fmt::Debug for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DatabaseError({self})")
    }
}

impl std::error::Error for DatabaseError {}
