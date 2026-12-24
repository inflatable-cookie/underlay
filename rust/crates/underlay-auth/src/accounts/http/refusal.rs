//! Writing a refusal, under the name the app's clients know it by.

use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use underlay_core::{ErrorBody, ErrorEnvelope};
use underlay_http::ErrorDetail;

use super::super::{FlowError, Refusal};

const ERROR_CODE: HeaderName = HeaderName::from_static("x-error-code");

/// Another code and status for one refusal, for clients that already know it by those.
#[derive(Debug, Clone, Copy)]
pub struct Rename {
    pub code: &'static str,
    /// As logged. `None` is any reason.
    pub reason: Option<&'static str>,
    pub to: &'static str,
    pub status: StatusCode,
}

/// The renames of one route. The first match counts.
///
/// ```rust,ignore
/// const OLD_CODES: Renames = Renames(&[Rename {
///     code: "auth.wrong_credentials",
///     reason: None,
///     to: "auth.login_failed",
///     status: StatusCode::UNAUTHORIZED,
/// }]);
/// post(password_sign_in::<Acme>).layer(Extension(OLD_CODES))
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Renames(pub &'static [Rename]);

impl Renames {
    fn find(self, refusal: &Refusal) -> Option<&'static Rename> {
        self.0.iter().find(|rename| {
            rename.code == refusal.code
                && rename.reason.is_none_or(|reason| reason == refusal.reason)
        })
    }
}

/// The reply to a flow that did not finish. The reason goes to the logs only.
pub(super) fn refuse(error: FlowError, renames: Option<Renames>, request_id: &str) -> Response {
    let refusal = match error {
        FlowError::Refused(refusal) => refusal,
        FlowError::NotSent => Refusal {
            code: "auth.email_send_failed",
            reason: "not_sent",
            http_status: 500,
            retry_after: None,
        },
        FlowError::Product(refusal) => {
            let status = StatusCode::from_u16(refusal.http_status)
                .ok()
                .filter(|status| status.is_client_error() || status.is_server_error())
                .unwrap_or(StatusCode::BAD_REQUEST);
            tracing::info!(request_id, code = refusal.code, "the product refused");
            return envelope(status, &refusal.code, refusal.message, "product");
        }
        FlowError::Unavailable(error) => {
            tracing::error!(request_id, %error, "an account flow failed");
            let status = StatusCode::INTERNAL_SERVER_ERROR;
            return envelope(status, INTERNAL, message(INTERNAL).into(), "unavailable");
        }
    };
    let status = StatusCode::from_u16(refusal.http_status).unwrap_or(StatusCode::BAD_REQUEST);
    let renamed = renames.and_then(|renames| renames.find(&refusal));
    let (sent, status) = renamed.map_or((refusal.code, status), |to| (to.to, to.status));
    let (code, reason) = (refusal.code, refusal.reason);
    tracing::info!(
        request_id,
        code,
        reason,
        sent,
        "an account request was refused"
    );
    let mut response = envelope(status, sent, message(code).into(), reason);
    if let Some(wait) = refusal.retry_after {
        // Rounded up, so that a client that waits is let in.
        let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
        let seconds = HeaderValue::from(seconds.max(1));
        response.headers_mut().insert(header::RETRY_AFTER, seconds);
    }
    response
}

const INTERNAL: &str = "auth.internal";

pub(super) fn envelope(status: StatusCode, code: &str, message: String, reason: &str) -> Response {
    let body = ErrorEnvelope {
        error: ErrorBody {
            code: code.to_string(),
            message: message.clone(),
            field_errors: None,
        },
    };
    let mut response = (status, Json(body)).into_response();
    let headers = response.headers_mut();
    let code = HeaderValue::from_str(code);
    headers.insert(
        ERROR_CODE,
        code.unwrap_or(HeaderValue::from_static("invalid")),
    );
    // For the error log. It is never sent.
    response.extensions_mut().insert(ErrorDetail {
        message,
        context: serde_json::json!({ "reason": reason }),
    });
    super::request::private(response)
}

/// Plain words for a client that has none of its own for this code.
fn message(code: &str) -> &'static str {
    match code {
        "auth.rate_limited" => "Too many tries. Wait a while and try again.",
        "auth.wrong_credentials" => "The email address or password is not right.",
        "auth.wrong_password" => "The password is not right.",
        "auth.password_weak" => "Choose a stronger password.",
        "auth.password_compromised" => "This password has been in a data breach. Choose another.",
        "auth.password_same_as_current" => "Choose a password you are not using now.",
        "auth.password.exists" => "The account already has a password.",
        "auth.2fa_required" => "Enter the code from your authenticator app too.",
        "auth.2fa_invalid"
        | "auth.email_entry.invalid"
        | "auth.password_reset.invalid_code"
        | "auth.email_totp.invalid_code"
        | "auth.email_totp.code_expired"
        | "auth.email_totp.no_active_code"
        | "auth.email_totp.too_many_attempts" => "The code is not right, or it is too old.",
        "auth.challenge_invalid" | "auth.sensitive_action.proof_invalid" => {
            "This took too long or was already used. Start again."
        }
        "auth.mfa_required" => "Confirm it is you with your second factor.",
        "auth.mfa_enrolment_required" => "Set up a second factor first.",
        "auth.mfa_enrolment_closed" => "Ask for help to set up a second factor.",
        "auth.recent_sign_in_required" => "Sign in again to do this.",
        "auth.email_not_verified" => "Verify your email address first.",
        "auth.sign_in_method.last_method" | "auth.last_mfa_factor" => {
            "You need this to sign in. Add another way first."
        }
        "auth.email_change.address_unavailable" => "This address cannot be used.",
        "auth.email_change.same_address" => "This is already your address.",
        "auth.account_suspended" => "This account is suspended.",
        "auth.account_deleted" => "This account has been deleted.",
        "auth.passkey_authentication_failed" => "The passkey did not work.",
        "auth.passkey_registration_failed" => "The passkey could not be added.",
        "auth.email_send_failed" => "The message could not be sent. Try again.",
        "auth.csrf.invalid" => "The page is out of date. Reload it and try again.",
        "auth.session_not_found" => "This session has already ended.",
        "resource.precondition_failed" => "This changed since you opened it. Reload and try again.",
        "resource.precondition_required" => "Send the `If-Match` header.",
        "auth.missing_refresh_token"
        | "auth.session_expired"
        | "auth.session_revoked"
        | "auth.token_invalid"
        | "auth.token_malformed"
        | "auth.token_not_yet_valid"
        | "auth.token_fingerprint_mismatch"
        | "auth.unauthorized" => "Sign in to go on.",
        "auth.forbidden" | "auth.email_change.not_allowed" => "You cannot do this.",
        "auth.internal" => "Something went wrong. Try again.",
        _ => "This could not be done.",
    }
}
