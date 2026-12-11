use underlay_core::validation::{Validate, ValidationError, ValidationResult};

#[derive(Validate)]
struct Address {
    #[validate(required)]
    city: String,
}

#[derive(Validate)]
struct NestedTest {
    #[validate(email)]
    email: String,

    #[validate(nested)]
    address: Address,
}

#[test]
fn test_nested_valid() {
    let req = NestedTest {
        email: "test@example.com".to_string(),
        address: Address {
            city: "London".to_string(),
        },
    };

    assert!(req.validate().is_ok());
}

/// A nested validator whose failure is overall (message-only), with no
/// field errors: for example a cross-field rule on the nested value.
struct OverallAddress {
    city: String,
}

impl Validate for OverallAddress {
    fn validate(&self) -> ValidationResult<()> {
        if self.city.is_empty() {
            Err(ValidationError::with_message("City is required"))
        } else {
            Ok(())
        }
    }
}

#[derive(Validate)]
struct NestedOverallTest {
    #[validate(nested)]
    address: OverallAddress,
}

#[test]
fn test_nested_overall_failure_fails_derived_parent() {
    let req = NestedOverallTest {
        address: OverallAddress {
            city: String::new(),
        },
    };

    let err = req
        .validate()
        .expect_err("nested message-only failure must fail the derived parent");

    assert_eq!(err.message.as_deref(), Some("City is required"));
    assert_eq!(err.code.as_deref(), Some("validation.failed"));
}

#[test]
fn test_nested_overall_valid_passes_derived_parent() {
    let req = NestedOverallTest {
        address: OverallAddress {
            city: "London".to_string(),
        },
    };

    assert!(req.validate().is_ok());
}

/// A nested validator reporting only an overall code, with no message.
struct CodedAddress {
    city: String,
}

impl Validate for CodedAddress {
    fn validate(&self) -> ValidationResult<()> {
        if self.city.is_empty() {
            Err(ValidationError {
                message: None,
                code: Some("address.invalid".to_string()),
                field_errors: Default::default(),
            })
        } else {
            Ok(())
        }
    }
}

#[derive(Validate)]
struct NestedCodedTest {
    #[validate(nested)]
    address: CodedAddress,
}

#[test]
fn test_nested_code_only_failure_fails_parent_and_keeps_code() {
    let req = NestedCodedTest {
        address: CodedAddress {
            city: String::new(),
        },
    };

    let err = req
        .validate()
        .expect_err("nested code-only failure must fail the derived parent");

    assert_eq!(err.message.as_deref(), Some("Validation failed"));
    assert_eq!(err.code.as_deref(), Some("address.invalid"));
}

#[test]
fn test_nested_invalid() {
    let req = NestedTest {
        email: "test@example.com".to_string(),
        address: Address {
            city: "".to_string(),
        },
    };

    let err = req.validate().unwrap_err();
    assert!(err.has_field("address.city"));
}
