//! Slug utilities for generating and validating URL-friendly identifiers.

use regex::Regex;
use std::sync::LazyLock;

/// List of reserved slugs that could conflict with routes.
pub const RESERVED_SLUGS: &[&str] = &[
    "new",
    "edit",
    "delete",
    "create",
    "update",
    "list",
    "admin",
    "api",
    "auth",
    "login",
    "logout",
    "register",
    "settings",
    "profile",
    "dashboard",
    "search",
];

/// Regex pattern for valid slugs.
static SLUG_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]+(?:-[a-z0-9]+)*$").expect("slug regex should compile"));

/// Convert a string to a URL-friendly slug.
///
/// # Examples
/// ```
/// use underlay_core::validation::slugify::slugify;
/// assert_eq!(slugify("Hello World!"), "hello-world");
/// assert_eq!(slugify("FA1 2024"), "fa1-2024");
/// assert_eq!(slugify("  Spaces  "), "spaces");
/// assert_eq!(slugify("Über Café"), "uber-cafe");
/// ```
#[cfg(feature = "validation-slug")]
pub fn slugify(input: &str) -> String {
    use deunicode::deunicode;

    let normalized = deunicode(input);

    let chars: String = normalized
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();

    chars
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Validate slug format without checking availability.
///
/// A valid slug:
/// - Contains only lowercase letters, numbers, and hyphens
/// - Starts and ends with a letter or number
/// - Is between 2 and 100 characters
/// - Has no consecutive hyphens
pub fn is_valid_slug_format(slug: &str) -> bool {
    SLUG_REGEX.is_match(slug) && slug.len() >= 2 && slug.len() <= 100
}

/// Check if a slug is reserved (would conflict with routes).
pub fn is_reserved_slug(slug: &str) -> bool {
    RESERVED_SLUGS.contains(&slug)
}

/// Validation error types for slugs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlugValidationError {
    TooShort,
    TooLong,
    InvalidFormat,
    Reserved,
}

impl std::fmt::Display for SlugValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SlugValidationError::TooShort => write!(f, "too_short"),
            SlugValidationError::TooLong => write!(f, "too_long"),
            SlugValidationError::InvalidFormat => write!(f, "invalid_format"),
            SlugValidationError::Reserved => write!(f, "reserved"),
        }
    }
}

impl std::error::Error for SlugValidationError {}

/// Validate a slug and return detailed error information.
pub fn validate_slug(slug: &str) -> Result<(), SlugValidationError> {
    if slug.len() < 2 {
        return Err(SlugValidationError::TooShort);
    }
    if slug.len() > 100 {
        return Err(SlugValidationError::TooLong);
    }
    if !is_valid_slug_format(slug) {
        return Err(SlugValidationError::InvalidFormat);
    }
    if is_reserved_slug(slug) {
        return Err(SlugValidationError::Reserved);
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/slugify_tests.rs"]
mod tests;
