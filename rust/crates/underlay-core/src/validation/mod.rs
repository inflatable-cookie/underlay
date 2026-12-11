//! Declarative validation for Underlay.
//!
//! This module provides a `Validate` trait and common validators for request validation.
//! Enable `underlay-http`'s `validation` feature to validate Axum request bodies.
//!
//! # Example (Manual Implementation)
//!
//! ```rust
//! use underlay_core::validation::{Validate, ValidationError, validators};
//!
//! struct CreateUserRequest {
//!     email: String,
//!     password: String,
//!     age: i32,
//! }
//!
//! impl Validate for CreateUserRequest {
//!     fn validate(&self) -> Result<(), ValidationError> {
//!         let mut errors = ValidationError::new();
//!
//!         if let Err(e) = validators::email(&self.email) {
//!             errors.add_field("email", e);
//!         }
//!
//!         if let Err(e) = validators::length(&self.password, Some(8), Some(100)) {
//!             errors.add_field("password", e);
//!         }
//!
//!         if let Err(e) = validators::range(self.age, Some(18), Some(120)) {
//!             errors.add_field("age", e);
//!         }
//!
//!         errors.into_result()
//!     }
//! }
//! ```
//!
//! # Example (Derive Macro)
//!
//! With the `derive` feature:
//!
//! ```rust,ignore
//! use underlay_core::validation::Validate;
//!
//! #[derive(Validate)]
//! struct CreateUserRequest {
//!     #[validate(email)]
//!     email: String,
//!
//!     #[validate(length(min = 8, max = 100))]
//!     password: String,
//!
//!     #[validate(range(min = 18, max = 120))]
//!     age: i32,
//! }
//! ```
//!
//! Repeating a bound inside one validator is a compile error, because the
//! later value would silently overwrite the earlier one:
//!
//! ```compile_fail
//! use underlay_core::validation::Validate;
//!
//! #[derive(Validate)]
//! struct CreateUserRequest {
//!     #[validate(length(min = 8, min = 10))]
//!     password: String,
//! }
//! ```

mod error;
pub mod validators;

pub use error::{FieldError, ValidationError, ValidationResult};

/// Trait for types that can be validated.
///
/// Implement this trait to add validation to your request types.
/// The `validate` method should check all fields and return a
/// `ValidationError` containing all field errors.
///
/// You can implement this trait manually or use the `#[derive(Validate)]` macro.
pub trait Validate {
    /// Validate the struct and return any errors.
    ///
    /// Returns `Ok(())` if validation passes, or `Err(ValidationError)`
    /// containing all field errors if validation fails.
    fn validate(&self) -> ValidationResult<()>;

    /// Validate and return self if valid.
    ///
    /// This is a convenience method for chaining.
    fn validated(self) -> ValidationResult<Self>
    where
        Self: Sized,
    {
        self.validate()?;
        Ok(self)
    }
}

// Re-export the derive macro when the feature is enabled.
// This allows `#[derive(Validate)]` to work after importing `use underlay_core::validation::Validate;`.
#[cfg(feature = "derive")]
pub use underlay_validation_derive::Validate;

/// Extension trait for validating Options.
pub trait ValidateOption<T> {
    /// Validate the inner value if Some, skip if None.
    fn validate_if_some(&self) -> ValidationResult<()>;
}

impl<T: Validate> ValidateOption<T> for Option<T> {
    fn validate_if_some(&self) -> ValidationResult<()> {
        match self {
            Some(value) => value.validate(),
            None => Ok(()),
        }
    }
}

#[cfg(feature = "validation-validator")]
mod validator_compat;

#[cfg(feature = "validation-validator")]
pub use validator_compat::validation_to_app_error;

#[cfg(feature = "validation-nightfire")]
mod nightfire_compat;

#[cfg(feature = "validation-nightfire")]
pub use nightfire_compat::nightfire_validation_to_app_error;

#[cfg(feature = "validation-uuid")]
pub mod field_validation;

#[cfg(feature = "validation-uuid")]
pub use field_validation::{
    parse_optional_uuid_for_validation, parse_uuid_for_validation, FieldValidationResult,
};

pub mod slugify;

pub use slugify::{
    is_reserved_slug, is_valid_slug_format, validate_slug, SlugValidationError, RESERVED_SLUGS,
};

#[cfg(feature = "validation-slug")]
pub use slugify::slugify;

#[cfg(test)]
#[path = "tests/lib_tests.rs"]
mod tests;
