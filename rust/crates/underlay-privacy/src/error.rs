//! Why something was refused. No error says what a row holds.

use thiserror::Error;
use underlay_db::audit::AuditError;
use underlay_db::DeleteRefused;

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
    #[error("privacy.not_found: there is no such hold or run")]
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
    #[error("privacy.holds_missing: the outside log has holds this database lacks. Run restore")]
    HoldsMissing,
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
