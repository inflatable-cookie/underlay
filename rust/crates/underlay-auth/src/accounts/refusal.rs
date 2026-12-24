//! Turning a failed check into a [`FlowError`].

use std::{fmt, time::Duration};

use super::types::{FlowError, Refusal};
use crate::AuthError;

/// The shared status for a code, from the contract's table.
fn http_status(code: &str) -> u16 {
    match code {
        "auth.rate_limited" => 429,
        "auth.session_expired"
        | "auth.session_revoked"
        | "auth.token_invalid"
        | "auth.token_malformed"
        | "auth.token_not_yet_valid"
        | "auth.token_fingerprint_mismatch"
        | "auth.missing_refresh_token"
        | "auth.unauthorized" => 401,
        "auth.forbidden"
        | "auth.csrf.invalid"
        | "auth.recent_sign_in_required"
        | "auth.email_not_verified"
        | "auth.email_change.not_allowed"
        | "auth.mfa_required"
        | "auth.mfa_enrolment_required"
        | "auth.mfa_enrolment_closed" => 403,
        "auth.session_not_found" => 404,
        "auth.sign_in_method.last_method"
        | "auth.last_mfa_factor"
        | "auth.password.exists"
        | "auth.email_change.address_unavailable" => 409,
        "resource.precondition_failed" => 412,
        "resource.precondition_required" => 428,
        "auth.internal" | "auth.email_send_failed" => 500,
        _ => 400,
    }
}

/// Over a limit, and how long until it lets someone in again.
pub(super) fn limited(retry_after: Duration) -> FlowError {
    limited_by("hourly_limit", retry_after)
}

/// [`limited`], by something other than an hourly count.
pub(super) fn limited_by(reason: &'static str, retry_after: Duration) -> FlowError {
    FlowError::Refused(Refusal {
        code: "auth.rate_limited",
        reason,
        http_status: http_status("auth.rate_limited"),
        retry_after: Some(retry_after),
    })
}

pub(super) fn refused(code: &'static str, reason: &'static str) -> FlowError {
    FlowError::Refused(Refusal {
        code,
        reason,
        http_status: http_status(code),
        retry_after: None,
    })
}

impl fmt::Display for FlowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => write!(f, "{} ({})", refusal.code, refusal.reason),
            Self::Product(refusal) => write!(f, "{}", refusal.code),
            Self::NotSent => write!(f, "the message could not be sent"),
            Self::Unavailable(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FlowError {}

/// Why one try of a flow stopped. Kept apart from [`FlowError`] so a deadlock can
/// be told from other storage failures and tried again.
#[derive(Debug)]
pub(super) enum Stop {
    Flow(FlowError),
    Storage(sqlx::Error),
}

impl Stop {
    pub(super) fn is_deadlock(&self) -> bool {
        matches!(self, Self::Storage(sqlx::Error::Database(e)) if e.code().as_deref() == Some("40P01"))
    }
}

impl From<sqlx::Error> for Stop {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<FlowError> for Stop {
    fn from(error: FlowError) -> Self {
        Self::Flow(error)
    }
}

/// A shared session or token error, or a failure.
impl From<AuthError> for Stop {
    fn from(error: AuthError) -> Self {
        Self::Flow(match error {
            AuthError::Internal(_) => FlowError::Unavailable(error),
            error => refused(error.code(), "session_check"),
        })
    }
}

impl From<Stop> for FlowError {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Flow(error) => error,
            Stop::Storage(error) => Self::Unavailable(AuthError::Internal(format!(
                "account storage failed: {error}"
            ))),
        }
    }
}

/// Run a flow's transaction, and once more if Postgres stopped it to break a
/// deadlock.
macro_rules! with_retry {
    ($attempt:expr) => {
        match $attempt.await {
            Err(stop) if stop.is_deadlock() => $attempt.await.map_err(FlowError::from),
            result => result.map_err(FlowError::from),
        }
    };
}
pub(super) use with_retry;
