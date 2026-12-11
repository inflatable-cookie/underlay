//! Axum integration for validation.
//!
//! Provides `ValidatedJson` extractor that automatically validates request bodies
//! and returns proper HTTP error responses.

use axum::{
    extract::{FromRequest, Request},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use underlay_core::{ErrorBody, ErrorEnvelope};

use underlay_core::validation::{Validate, ValidationError};

/// A JSON extractor that validates the request body.
///
/// This works like `axum::Json`, but additionally validates the deserialized
/// value using the `Validate` trait. If validation fails, it returns a 400
/// response with field-level errors.
///
/// # Example
///
/// ```rust,ignore
/// use axum::{routing::post, Router};
/// use underlay_core::validation::{Validate, ValidationError, validators};
/// use underlay_http::validation::ValidatedJson;
/// use serde::Deserialize;
///
/// #[derive(Deserialize)]
/// struct CreateUser {
///     email: String,
///     password: String,
/// }
///
/// impl Validate for CreateUser {
///     fn validate(&self) -> Result<(), ValidationError> {
///         let mut errors = ValidationError::new();
///         if let Err(e) = validators::email(&self.email) {
///             errors.add_field("email", e);
///         }
///         errors.into_result()
///     }
/// }
///
/// async fn create_user(ValidatedJson(payload): ValidatedJson<CreateUser>) {
///     // payload is guaranteed to be valid here
/// }
///
/// let app = Router::new().route("/users", post(create_user));
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidatedJson<T>(pub T);

/// Error type for `ValidatedJson` extraction failures.
#[derive(Debug)]
pub enum ValidatedJsonRejection {
    /// JSON deserialization failed.
    JsonRejection(axum::extract::rejection::JsonRejection),
    /// Validation failed.
    ValidationError(ValidationError),
}

#[derive(serde::Serialize)]
struct ValidationErrorEnvelope {
    error: ValidationErrorBody,
}

#[derive(serde::Serialize)]
struct ValidationErrorBody {
    code: String,
    message: String,
    #[serde(rename = "fieldErrors", skip_serializing_if = "Option::is_none")]
    field_errors: Option<HashMap<String, String>>,
    #[serde(rename = "fieldErrorCodes", skip_serializing_if = "Option::is_none")]
    field_error_codes: Option<HashMap<String, String>>,
}

impl IntoResponse for ValidatedJsonRejection {
    fn into_response(self) -> Response {
        match self {
            Self::JsonRejection(rejection) => {
                let (status, code, message) = match rejection {
                    axum::extract::rejection::JsonRejection::MissingJsonContentType(_) => (
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        "json.unsupported_media_type",
                        "Expected request with Content-Type: application/json",
                    ),
                    axum::extract::rejection::JsonRejection::JsonSyntaxError(_) => (
                        StatusCode::BAD_REQUEST,
                        "json.invalid",
                        "Malformed JSON in request body",
                    ),
                    axum::extract::rejection::JsonRejection::JsonDataError(_) => (
                        StatusCode::BAD_REQUEST,
                        "json.invalid",
                        "Invalid JSON payload",
                    ),
                    axum::extract::rejection::JsonRejection::BytesRejection(_) => (
                        StatusCode::BAD_REQUEST,
                        "json.invalid",
                        "Failed to read request body",
                    ),
                    _ => (
                        StatusCode::BAD_REQUEST,
                        "json.invalid",
                        "Invalid JSON request",
                    ),
                };
                let envelope = ErrorEnvelope {
                    error: ErrorBody {
                        code: code.to_string(),
                        message: message.to_string(),
                        field_errors: None,
                    },
                };
                (status, Json(envelope)).into_response()
            }
            Self::ValidationError(error) => {
                let mut field_errors = HashMap::new();
                let mut field_error_codes = HashMap::new();
                for (field, err) in error.field_errors {
                    if let Some(code) = err.code {
                        field_error_codes.insert(field.clone(), code);
                    }
                    field_errors.insert(field, err.message);
                }

                let envelope = ValidationErrorEnvelope {
                    error: ValidationErrorBody {
                        code: error
                            .code
                            .filter(|code| !code.is_empty())
                            .unwrap_or_else(|| "validation.failed".to_string()),
                        message: error
                            .message
                            .filter(|message| !message.is_empty())
                            .unwrap_or_else(|| "Validation failed".to_string()),
                        field_errors: (!field_errors.is_empty()).then_some(field_errors),
                        field_error_codes: (!field_error_codes.is_empty())
                            .then_some(field_error_codes),
                    },
                };
                (StatusCode::BAD_REQUEST, Json(envelope)).into_response()
            }
        }
    }
}

impl From<axum::extract::rejection::JsonRejection> for ValidatedJsonRejection {
    fn from(rejection: axum::extract::rejection::JsonRejection) -> Self {
        Self::JsonRejection(rejection)
    }
}

impl From<ValidationError> for ValidatedJsonRejection {
    fn from(error: ValidationError) -> Self {
        Self::ValidationError(error)
    }
}

impl<S, T> FromRequest<S> for ValidatedJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Validate,
{
    type Rejection = ValidatedJsonRejection;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        // First, extract and deserialize the JSON
        let Json(value) = Json::<T>::from_request(req, state).await?;

        // Then validate it
        value.validate()?;

        Ok(ValidatedJson(value))
    }
}

#[cfg(test)]
#[path = "tests/axum_integration_tests.rs"]
mod tests;
