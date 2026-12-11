//! Validation error types.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// Result type alias for validation operations.
pub type ValidationResult<T> = Result<T, ValidationError>;

/// A field-level validation error.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldError {
    /// The error message.
    pub message: String,
    /// Optional error code for i18n.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl FieldError {
    /// Create a new field error with just a message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }

    /// Create a new field error with a message and code.
    pub fn with_code(message: impl Into<String>, code: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: Some(code.into()),
        }
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl From<String> for FieldError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for FieldError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

/// A validation error containing field-level errors.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ValidationError {
    /// Overall error message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Error code for the overall error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Field-level errors.
    pub field_errors: HashMap<String, FieldError>,
}

impl ValidationError {
    /// Create a new empty validation error.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a validation error with a message.
    pub fn with_message(message: impl Into<String>) -> Self {
        Self {
            message: Some(message.into()),
            code: Some("validation.failed".to_string()),
            field_errors: HashMap::new(),
        }
    }

    /// Add a field error.
    ///
    /// When multiple validators fail on the same field, messages are appended
    /// cleanly (`"; "`-delimited) instead of overwriting earlier failures, and
    /// the first non-empty error code is preserved.
    pub fn add_field(&mut self, field: impl Into<String>, error: impl Into<FieldError>) {
        let field = field.into();
        let incoming = error.into();
        match self.field_errors.entry(field) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(incoming);
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                if !incoming.message.is_empty()
                    && !existing
                        .message
                        .split("; ")
                        .any(|part| part == incoming.message)
                {
                    if existing.message.is_empty() {
                        existing.message = incoming.message;
                    } else {
                        existing.message.push_str("; ");
                        existing.message.push_str(&incoming.message);
                    }
                }
                // Keep the first non-empty code. `Some("")` counts as no code.
                let existing_code_is_blank = existing.code.as_deref().is_none_or(str::is_empty);
                let incoming_code_is_set = incoming.code.as_deref().is_some_and(|c| !c.is_empty());
                if existing_code_is_blank && incoming_code_is_set {
                    existing.code = incoming.code;
                }
            }
        }
    }

    /// Check if there are any errors, field-level or overall.
    ///
    /// An overall failure is a non-empty `message` or `code` with no field
    /// errors, as produced by [`ValidationError::with_message`] or a manual
    /// `Validate` implementation reporting a cross-field failure.
    pub fn has_errors(&self) -> bool {
        !self.field_errors.is_empty()
            || self.message.as_deref().is_some_and(Self::is_set)
            || self.code.as_deref().is_some_and(Self::is_set)
    }

    fn is_set(value: &str) -> bool {
        !value.is_empty()
    }

    /// Adopt overall `message`/`code` components this error does not have.
    ///
    /// Each component is adopted independently: a supplied message never
    /// discards a supplied code and vice versa, and an existing non-empty
    /// component always wins over the incoming one.
    fn merge_overall(&mut self, other: &ValidationError) {
        if !self.message.as_deref().is_some_and(Self::is_set)
            && other.message.as_deref().is_some_and(Self::is_set)
        {
            self.message = other.message.clone();
        }
        if !self.code.as_deref().is_some_and(Self::is_set)
            && other.code.as_deref().is_some_and(Self::is_set)
        {
            self.code = other.code.clone();
        }
    }

    /// Check if a specific field has an error.
    pub fn has_field(&self, field: &str) -> bool {
        self.field_errors.contains_key(field)
    }

    /// Get the number of field errors.
    pub fn field_count(&self) -> usize {
        self.field_errors.len()
    }

    /// Get a specific field error.
    pub fn get_field(&self, field: &str) -> Option<&FieldError> {
        self.field_errors.get(field)
    }

    /// Convert to a Result, returning Ok only when there are no errors.
    ///
    /// Overall failures (a `message` and/or `code` with no field errors)
    /// are failures too: they convert to `Err` with the supplied message
    /// and code preserved.
    pub fn into_result(self) -> ValidationResult<()> {
        if self.has_errors() {
            Err(self.finalize())
        } else {
            Ok(())
        }
    }

    /// Finalize the error, defaulting a missing message and code independently.
    ///
    /// A supplied message or code is never replaced: only a missing or
    /// empty component receives the default (`"Validation failed"` /
    /// `"validation.failed"`). An error with no failures is left unchanged.
    pub fn finalize(mut self) -> Self {
        if self.has_errors() {
            if !self.message.as_deref().is_some_and(Self::is_set) {
                self.message = Some("Validation failed".to_string());
            }
            if !self.code.as_deref().is_some_and(Self::is_set) {
                self.code = Some("validation.failed".to_string());
            }
        }
        self
    }

    /// Merge another validation error into this one.
    ///
    /// Field errors accumulate as in [`ValidationError::add_field`]. An
    /// overall failure in `other` is preserved: its message and code are
    /// adopted independently for any component this error does not already
    /// have, so merging a message-only error never yields `Ok` downstream.
    pub fn merge(&mut self, other: ValidationError) {
        self.merge_overall(&other);
        for (field, error) in other.field_errors {
            self.add_field(field, error);
        }
    }

    /// Add a field error with a prefix (for nested validation).
    pub fn add_nested(&mut self, prefix: &str, field: &str, error: impl Into<FieldError>) {
        let key = if prefix.is_empty() {
            field.to_string()
        } else {
            format!("{}.{}", prefix, field)
        };
        self.add_field(key, error);
    }

    /// Merge another validation error with a prefix.
    ///
    /// Field errors are namespaced under `prefix`. An overall failure in
    /// `other` (no field errors of its own) is promoted to this error's
    /// overall message/code, adopted independently as in
    /// [`ValidationError::merge`], so a nested message-only failure still
    /// fails the parent instead of being discarded.
    pub fn merge_nested(&mut self, prefix: &str, other: ValidationError) {
        self.merge_overall(&other);
        for (field, error) in other.field_errors {
            self.add_nested(prefix, &field, error);
        }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(ref msg) = self.message {
            write!(f, "{}", msg)?;
        } else {
            write!(f, "Validation failed")?;
        }

        if !self.field_errors.is_empty() {
            write!(f, ": ")?;
            let mut entries: Vec<_> = self.field_errors.iter().collect();
            entries.sort_by_key(|(lhs, _)| *lhs);
            for (idx, (field, err)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{}: {}", field, err.message)?;
            }
        }

        Ok(())
    }
}

impl std::error::Error for ValidationError {}

#[cfg(test)]
#[path = "tests/error_tests.rs"]
mod tests;
