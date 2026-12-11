use super::*;
use std::collections::HashMap;

#[test]
fn test_field_error_creation() {
    let err = FieldError::new("Invalid email");
    assert_eq!(err.message, "Invalid email");
    assert!(err.code.is_none());

    let err = FieldError::with_code("Invalid email", "email.invalid");
    assert_eq!(err.message, "Invalid email");
    assert_eq!(err.code, Some("email.invalid".to_string()));
}

#[test]
fn test_validation_error_builder() {
    let mut err = ValidationError::new();
    assert!(!err.has_errors());

    err.add_field("email", "Invalid email");
    err.add_field(
        "password",
        FieldError::with_code("Too short", "password.short"),
    );

    assert!(err.has_errors());
    assert_eq!(err.field_count(), 2);
    assert!(err.has_field("email"));
    assert!(err.has_field("password"));
    assert!(!err.has_field("username"));
}

#[test]
fn test_into_result() {
    let err = ValidationError::new();
    assert!(err.into_result().is_ok());

    let mut err = ValidationError::new();
    err.add_field("email", "Invalid");
    assert!(err.into_result().is_err());
}

#[test]
fn test_nested_errors() {
    let mut err = ValidationError::new();
    err.add_nested("user", "email", "Invalid email");
    err.add_nested("user", "name", "Required");

    assert!(err.has_field("user.email"));
    assert!(err.has_field("user.name"));
}

#[test]
fn test_merge() {
    let mut err1 = ValidationError::new();
    err1.add_field("email", "Invalid");

    let mut err2 = ValidationError::new();
    err2.add_field("password", "Too short");

    err1.merge(err2);
    assert_eq!(err1.field_count(), 2);
}

#[test]
fn test_serialization() {
    let mut err = ValidationError::new();
    err.add_field(
        "email",
        FieldError::with_code("Invalid email", "email.invalid"),
    );

    let json = serde_json::to_string(&err.finalize()).unwrap();
    assert!(json.contains("field_errors"));
    assert!(json.contains("email.invalid"));
}

#[test]
fn test_validation_error_display_is_deterministic() {
    let mut err = ValidationError::new();
    err.add_field("zeta", "bad zeta");
    err.add_field("alpha", "bad alpha");
    err.add_field("mid", "bad mid");

    assert_eq!(
        err.to_string(),
        "Validation failed: alpha: bad alpha, mid: bad mid, zeta: bad zeta"
    );
}

#[test]
fn test_add_field_preserves_multiple_errors_without_overwriting() {
    let mut err = ValidationError::new();
    err.add_field(
        "email",
        FieldError::with_code("Invalid email address", "email.invalid"),
    );
    err.add_field(
        "email",
        FieldError::with_code("Must be at least 5 characters", "length.min"),
    );

    let field_err = err.get_field("email").expect("email error should exist");
    assert_eq!(
        field_err.message,
        "Invalid email address; Must be at least 5 characters"
    );
    assert_eq!(field_err.code.as_deref(), Some("email.invalid"));
}

#[test]
fn test_add_field_empty_code_does_not_block_later_code() {
    let mut err = ValidationError::new();
    err.add_field("email", FieldError::with_code("First", ""));
    err.add_field("email", FieldError::with_code("Second", "email.invalid"));

    let field_err = err.get_field("email").expect("email error should exist");
    assert_eq!(field_err.code.as_deref(), Some("email.invalid"));
}

#[test]
fn test_into_result_preserves_overall_only_failure() {
    let err = ValidationError::with_message("Passwords do not match")
        .into_result()
        .expect_err("message-only overall failure must not become Ok");

    assert_eq!(err.message.as_deref(), Some("Passwords do not match"));
    assert_eq!(err.code.as_deref(), Some("validation.failed"));
    assert_eq!(err.field_count(), 0);
}

#[test]
fn test_into_result_code_only_failure_is_not_overwritten_by_default_message() {
    let err = ValidationError {
        message: None,
        code: Some("password.mismatch".to_string()),
        field_errors: HashMap::new(),
    };

    assert!(err.has_errors());
    let err = err
        .into_result()
        .expect_err("code-only overall failure must not become Ok");

    assert_eq!(err.message.as_deref(), Some("Validation failed"));
    assert_eq!(err.code.as_deref(), Some("password.mismatch"));
}

#[test]
fn test_into_result_message_only_failure_gets_default_code() {
    let err = ValidationError {
        message: Some("Passwords do not match".to_string()),
        code: None,
        field_errors: HashMap::new(),
    };

    let err = err
        .into_result()
        .expect_err("message-only overall failure must default its code");

    assert_eq!(err.message.as_deref(), Some("Passwords do not match"));
    assert_eq!(err.code.as_deref(), Some("validation.failed"));
}

#[test]
fn test_finalize_preserves_supplied_code_when_filling_missing_message() {
    let mut err = ValidationError {
        message: None,
        code: Some("email.invalid".to_string()),
        field_errors: HashMap::new(),
    };
    err.add_field("email", "Invalid email");

    let err = err.finalize();

    assert_eq!(err.message.as_deref(), Some("Validation failed"));
    assert_eq!(err.code.as_deref(), Some("email.invalid"));
}

#[test]
fn test_finalize_preserves_supplied_message_when_filling_missing_code() {
    let mut err = ValidationError {
        message: Some("Passwords do not match".to_string()),
        code: None,
        field_errors: HashMap::new(),
    };
    err.add_field("password", "Too short");

    let err = err.finalize();

    assert_eq!(err.message.as_deref(), Some("Passwords do not match"));
    assert_eq!(err.code.as_deref(), Some("validation.failed"));
}

#[test]
fn test_merge_preserves_overall_failure_from_other() {
    let mut err = ValidationError::new();
    err.merge(ValidationError::with_message("Passwords do not match"));

    assert!(err.has_errors());
    let err = err
        .into_result()
        .expect_err("merged overall failure must fail conversion");

    assert_eq!(err.message.as_deref(), Some("Passwords do not match"));
    assert_eq!(err.code.as_deref(), Some("validation.failed"));
}

#[test]
fn test_merge_adopts_message_and_code_independently() {
    let mut err = ValidationError {
        message: None,
        code: Some("password.mismatch".to_string()),
        field_errors: HashMap::new(),
    };
    err.merge(ValidationError::with_message("Passwords do not match"));

    assert_eq!(err.message.as_deref(), Some("Passwords do not match"));
    assert_eq!(err.code.as_deref(), Some("password.mismatch"));
}

#[test]
fn test_merge_nested_preserves_overall_failure_from_other() {
    let mut err = ValidationError::new();
    err.merge_nested("address", ValidationError::with_message("City is required"));

    assert!(err.has_errors());
    let err = err
        .into_result()
        .expect_err("nested overall failure must fail the parent");

    assert_eq!(err.message.as_deref(), Some("City is required"));
    assert_eq!(err.code.as_deref(), Some("validation.failed"));
}

#[test]
fn test_merge_nested_keeps_existing_overall_code() {
    let mut err = ValidationError {
        message: None,
        code: Some("order.invalid".to_string()),
        field_errors: HashMap::new(),
    };
    err.merge_nested(
        "address",
        ValidationError {
            message: Some("City is required".to_string()),
            code: Some("address.invalid".to_string()),
            field_errors: HashMap::new(),
        },
    );

    assert_eq!(err.message.as_deref(), Some("City is required"));
    assert_eq!(err.code.as_deref(), Some("order.invalid"));
}

#[test]
fn test_blank_overall_components_are_not_failures() {
    let err = ValidationError {
        message: Some(String::new()),
        code: Some(String::new()),
        field_errors: HashMap::new(),
    };

    assert!(!err.has_errors());
    assert!(err.into_result().is_ok());
}

#[test]
fn test_add_field_keeps_first_non_empty_code() {
    let mut err = ValidationError::new();
    err.add_field("email", FieldError::with_code("First", "email.invalid"));
    err.add_field("email", FieldError::with_code("Second", "length.min"));

    let field_err = err.get_field("email").expect("email error should exist");
    assert_eq!(field_err.code.as_deref(), Some("email.invalid"));
}
