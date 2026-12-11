use super::*;
use axum::{body::to_bytes, extract::FromRequest};
use serde::Deserialize;
use underlay_core::validation::{FieldError, Validate, ValidationResult};

fn response_json(response: Response) -> serde_json::Value {
    let body = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async move {
            to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body")
        });

    serde_json::from_slice(&body).expect("response should be json")
}

#[test]
fn test_validation_error_response() {
    let mut error = ValidationError::with_message("Validation failed");
    error.add_field("email", "Invalid email");

    let rejection = ValidatedJsonRejection::ValidationError(error);
    let response = rejection.into_response();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let json = response_json(response);
    let error = json["error"].as_object().expect("error object");

    assert_eq!(
        error
            .get("fieldErrors")
            .and_then(|value| value["email"].as_str()),
        Some("Invalid email")
    );
    assert!(error.get("field_errors").is_none());
}

#[test]
fn json_rejection_uses_canonical_error_envelope() {
    let request = Request::builder()
        .header("content-type", "application/json")
        .body(axum::body::Body::from("{"))
        .expect("request");

    let rejection = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async move { Json::<serde_json::Value>::from_request(request, &()).await })
        .expect_err("malformed json should reject");

    let response = ValidatedJsonRejection::JsonRejection(rejection).into_response();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let json = response_json(response);
    let error = json["error"].as_object().expect("error object");

    assert_eq!(
        error.get("code").and_then(serde_json::Value::as_str),
        Some("json.invalid")
    );
    assert!(error
        .get("message")
        .and_then(serde_json::Value::as_str)
        .is_some());
    assert!(error.get("fieldErrors").is_none());
    assert!(error.get("field_errors").is_none());
}

#[test]
fn validation_error_without_fields_omits_field_errors() {
    let rejection =
        ValidatedJsonRejection::ValidationError(ValidationError::with_message("Validation failed"));
    let response = rejection.into_response();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let json = response_json(response);
    let error = json["error"].as_object().expect("error object");

    assert_eq!(
        error.get("code").and_then(serde_json::Value::as_str),
        Some("validation.failed")
    );
    assert!(error.get("fieldErrors").is_none());
    assert!(error.get("field_errors").is_none());
}

#[derive(Debug, Deserialize)]
struct SignupRequest {
    password: String,
    confirm: String,
}

impl Validate for SignupRequest {
    fn validate(&self) -> ValidationResult<()> {
        if self.password != self.confirm {
            return ValidationError::with_message("Passwords do not match").into_result();
        }
        Ok(())
    }
}

#[test]
fn validated_json_overall_only_failure_surfaces_in_envelope() {
    let request = Request::builder()
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            r#"{"password":"correct horse","confirm":"different"}"#,
        ))
        .expect("request");

    let rejection = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async move { ValidatedJson::<SignupRequest>::from_request(request, &()).await })
        .expect_err("overall-only validation failure must reject the extractor");

    let response = rejection.into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let json = response_json(response);
    let error = json["error"].as_object().expect("error object");
    assert_eq!(
        error.get("code").and_then(serde_json::Value::as_str),
        Some("validation.failed")
    );
    assert_eq!(
        error.get("message").and_then(serde_json::Value::as_str),
        Some("Passwords do not match")
    );
    assert!(error.get("fieldErrors").is_none());
    assert!(error.get("field_errors").is_none());
}

#[test]
fn code_only_overall_failure_keeps_code_in_envelope() {
    let error = ValidationError {
        message: None,
        code: Some("password.mismatch".to_string()),
        field_errors: Default::default(),
    }
    .into_result()
    .expect_err("code-only overall failure must convert to Err");

    let response = ValidatedJsonRejection::ValidationError(error).into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let json = response_json(response);
    let error = json["error"].as_object().expect("error object");
    assert_eq!(
        error.get("code").and_then(serde_json::Value::as_str),
        Some("password.mismatch")
    );
    assert_eq!(
        error.get("message").and_then(serde_json::Value::as_str),
        Some("Validation failed")
    );
    assert!(error.get("fieldErrors").is_none());
}

#[test]
fn validation_error_preserves_field_error_codes() {
    let mut error = ValidationError::with_message("Validation failed");
    error.add_field(
        "email",
        FieldError::with_code("Invalid email", "email.invalid"),
    );
    error.add_field("note", "Too short");

    let response = ValidatedJsonRejection::ValidationError(error).into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let json = response_json(response);
    let err_obj = json["error"].as_object().expect("error object");
    assert_eq!(
        err_obj.get("fieldErrors").and_then(|v| v["email"].as_str()),
        Some("Invalid email")
    );
    assert_eq!(
        err_obj
            .get("fieldErrorCodes")
            .and_then(|v| v["email"].as_str()),
        Some("email.invalid")
    );
    assert!(err_obj
        .get("fieldErrorCodes")
        .and_then(|v| v.get("note"))
        .is_none());
}

#[test]
fn missing_json_content_type_maps_to_415_unsupported_media_type() {
    let request = Request::builder()
        .body(axum::body::Body::from("{}"))
        .expect("request");

    let rejection = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async move { Json::<serde_json::Value>::from_request(request, &()).await })
        .expect_err("missing content-type should reject");

    let response = ValidatedJsonRejection::JsonRejection(rejection).into_response();
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let json = response_json(response);
    let err_obj = json["error"].as_object().expect("error object");
    assert_eq!(
        err_obj.get("code").and_then(serde_json::Value::as_str),
        Some("json.unsupported_media_type")
    );
    assert_eq!(
        err_obj.get("message").and_then(serde_json::Value::as_str),
        Some("Expected request with Content-Type: application/json")
    );
}
