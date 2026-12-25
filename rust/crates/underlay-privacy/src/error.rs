//! Why something was refused. No error says what a row holds.

use thiserror::Error;
use underlay_auth::accounts::FlowError;
use underlay_db::audit::AuditError;
use underlay_db::DeleteRefused;
use underlay_jobs::postgres::RepoError;
use uuid::Uuid;

use crate::holds::PlacedHold;

pub type PrivacyResult<T> = Result<T, PrivacyError>;

/// Why a call was refused.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PrivacyError {
    /// The hold stands and stops deletes, but a restored backup would forget it.
    /// [`Privacy::watch`](crate::Privacy::watch) keeps trying to log it.
    #[error("privacy.hold_not_logged: the hold stands, but is not in the outside log yet")]
    HoldNotLogged(PlacedHold),
    #[error("privacy.cannot_hold: some delete of this class would not see a hold")]
    CannotHold,
    #[error(
        "privacy.covers_nothing: no row is covered, and there is nobody to hold later ones for"
    )]
    CoversNothing,
    #[error("privacy.not_found: there is nothing here with that ID")]
    NotFound,
    #[error("privacy.reason_missing: say why")]
    ReasonMissing,
    #[error("privacy.not_confirmable: this run has nothing to confirm")]
    NotConfirmable,
    #[error("privacy.file_going: this file is being deleted")]
    FileGoing,
    #[error("privacy.paused: the register does not match the database")]
    Paused,
    #[error("privacy.raise_number: raise the restore number in settings first")]
    RaiseNumber,
    #[error("privacy.log_entry_bad: an entry in the outside log cannot be opened")]
    LogEntryBad,
    #[error("privacy.holds_missing: the outside log has holds or deletions this database lacks. Run restore")]
    HoldsMissing,
    /// Its reference is here.
    #[error("privacy.already_asked: a request of this kind is open")]
    AlreadyAsked(Uuid),
    /// Why the action proof does not count. Answer with its own code and status.
    #[error("privacy.proof_refused: {}", self.code())]
    Proof(FlowError),
    #[error("privacy.person_gone: the account is closed")]
    PersonGone,
    /// Someone changed the request since. Reply with a 412.
    #[error("privacy.stale: the request has changed")]
    Stale,
    #[error("privacy.started: the deletion has started")]
    Started,
    #[error("privacy.invalid: {0}")]
    Invalid(&'static str),
    #[error("privacy.storage_failed: a file could not be read or stored")]
    StorageFailed,
    #[error("privacy.not_told: the app could not queue the message")]
    NotTold,
    /// The plan is out of date, or something new came up. Show it again.
    #[error("privacy.look_again: look at the plan again before you approve it")]
    LookAgain,
    /// The code of a part, or of the product's own code.
    #[error("privacy.part_failed: {0}")]
    Part(&'static str),
    /// Such as a hold, a shut door or a database error.
    #[error(transparent)]
    Refused(DeleteRefused),
}

impl PrivacyError {
    /// A fixed code for the reply.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::HoldNotLogged(_) => "privacy.hold_not_logged",
            Self::CannotHold => "privacy.cannot_hold",
            Self::CoversNothing => "privacy.covers_nothing",
            Self::NotFound => "privacy.not_found",
            Self::ReasonMissing => "privacy.reason_missing",
            Self::NotConfirmable => "privacy.not_confirmable",
            Self::FileGoing => "privacy.file_going",
            Self::Paused => "privacy.paused",
            Self::RaiseNumber => "privacy.raise_number",
            Self::LogEntryBad => "privacy.log_entry_bad",
            Self::HoldsMissing => "privacy.holds_missing",
            Self::AlreadyAsked(_) => "privacy.already_asked",
            Self::Proof(FlowError::Refused(refusal)) => refusal.code,
            Self::Proof(_) => "privacy.unavailable",
            Self::PersonGone => "privacy.person_gone",
            Self::Stale => "privacy.stale",
            Self::Started => "privacy.started",
            Self::Invalid(_) => "privacy.invalid",
            Self::StorageFailed => "privacy.storage_failed",
            Self::NotTold => "privacy.not_told",
            Self::LookAgain => "privacy.look_again",
            Self::Part(code) => code,
            Self::Refused(refused) => refused.code(),
        }
    }
}

impl From<DeleteRefused> for PrivacyError {
    fn from(refused: DeleteRefused) -> Self {
        Self::Refused(refused)
    }
}

impl From<sqlx::Error> for PrivacyError {
    fn from(error: sqlx::Error) -> Self {
        Self::Refused(error.into())
    }
}

impl From<RepoError> for PrivacyError {
    fn from(error: RepoError) -> Self {
        match error {
            RepoError::Database(error) => error.into(),
            other => sqlx::Error::Protocol(other.to_string()).into(),
        }
    }
}

impl From<AuditError> for PrivacyError {
    fn from(error: AuditError) -> Self {
        match error {
            AuditError::Db(error) => error.into(),
            // The name was checked when it was parsed.
            AuditError::InvalidTableName => {
                sqlx::Error::Configuration("invalid audit table".into()).into()
            }
        }
    }
}
