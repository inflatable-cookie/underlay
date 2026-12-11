use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Sort direction
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

impl SortDirection {
    /// Returns the SQL keyword for this direction
    pub fn sql(&self) -> &'static str {
        match self {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        }
    }
}

impl fmt::Display for SortDirection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SortDirection::Asc => write!(f, "asc"),
            SortDirection::Desc => write!(f, "desc"),
        }
    }
}

/// Error returned when parsing a [`SortDirection`] from a string fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseSortDirectionError {
    input: String,
}

impl ParseSortDirectionError {
    /// Return the unrecognized direction string.
    pub fn input(&self) -> &str {
        &self.input
    }
}

impl fmt::Display for ParseSortDirectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown sort direction: {:?}", self.input)
    }
}

impl std::error::Error for ParseSortDirectionError {}

impl FromStr for SortDirection {
    type Err = ParseSortDirectionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "asc" | "ascending" => Ok(SortDirection::Asc),
            "desc" | "descending" => Ok(SortDirection::Desc),
            _ => Err(ParseSortDirectionError {
                input: s.to_string(),
            }),
        }
    }
}

/// A single sort field with direction
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortField {
    /// The field name to sort by
    pub field: String,
    /// The sort direction
    pub direction: SortDirection,
}

impl SortField {
    /// Create a new sort field
    pub fn new(field: impl Into<String>, direction: SortDirection) -> Self {
        Self {
            field: field.into(),
            direction,
        }
    }

    /// Create an ascending sort field
    pub fn asc(field: impl Into<String>) -> Self {
        Self::new(field, SortDirection::Asc)
    }

    /// Create a descending sort field
    pub fn desc(field: impl Into<String>) -> Self {
        Self::new(field, SortDirection::Desc)
    }
}

/// Parse a sort string like `field1:asc,field2:desc`, defaulting unknown directions to ascending.
pub fn parse_sort_string(s: &str) -> Vec<SortField> {
    sort_parts(s)
        .map(|(field, direction)| SortField::new(field, direction.unwrap_or_default()))
        .collect()
}

/// Parse a sort string, rejecting an explicitly supplied unsupported direction.
/// A field without a direction still sorts ascending.
pub fn parse_sort_string_strict(s: &str) -> Result<Vec<SortField>, ParseSortDirectionError> {
    sort_parts(s)
        .map(|(field, direction)| direction.map(|direction| SortField::new(field, direction)))
        .collect()
}

fn sort_parts(
    s: &str,
) -> impl Iterator<Item = (&str, Result<SortDirection, ParseSortDirectionError>)> {
    s.split(',').filter_map(|part| {
        let (field, direction) = match part.split_once(':') {
            Some((field, direction)) => (field, Some(direction.trim())),
            None => (part, None),
        };
        let field = field.trim();
        (!field.is_empty()).then(|| (field, direction.map_or(Ok(SortDirection::Asc), str::parse)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_str_returns_typed_error_with_input() {
        let err = "sideways".parse::<SortDirection>().unwrap_err();
        assert_eq!(err.input(), "sideways");
        assert!(err.to_string().contains("sideways"));
        let _: &dyn std::error::Error = &err;
    }

    #[test]
    fn parse_sort_string_trims_direction_whitespace() {
        assert_eq!(
            parse_sort_string("created_at: desc"),
            vec![SortField::desc("created_at")]
        );
        assert_eq!(
            parse_sort_string(" created_at : DESC , name : asc "),
            vec![SortField::desc("created_at"), SortField::asc("name")]
        );
    }

    #[test]
    fn strict_sort_rejects_unknown_and_empty_directions() {
        assert_eq!(
            parse_sort_string("field:sideways"),
            vec![SortField::asc("field")]
        );
        assert_eq!(
            parse_sort_string_strict("field:sideways")
                .unwrap_err()
                .input(),
            "sideways"
        );
        assert!(parse_sort_string_strict("field:").is_err());
        assert_eq!(
            parse_sort_string_strict("name, createdAt : Descending").unwrap(),
            vec![SortField::asc("name"), SortField::desc("createdAt")]
        );
    }
}
