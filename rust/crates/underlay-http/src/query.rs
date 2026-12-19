//! Query parameters for API sorting and filtering.
//!
//! Sorting uses `sort=field:direction` pairs. Filtering uses bracket notation
//! such as `filter[field]=value` or `filter[weight][gte]=10`.
//!
//! The shared query model and SQL builders (`FilterField`, `FilterOperator`,
//! `SortField`, `SortDirection`, `WhereBuilder`, `FieldMapping`) live in the
//! `underlay_core::query` module; this module owns the HTTP-side wire parsing
//! (`QueryParams`) and re-exports the model so existing
//! `underlay_http::query::*` paths keep working.

mod params;

pub use params::{ListQueryParams, QueryParams, QueryValidationError};

pub use underlay_core::query::{
    field_mapping, parse_sort_string, parse_sort_string_strict, FieldMapping, FilterDiagnostic,
    FilterField, FilterOperator, ResolvedField, SortDirection, SortField, WhereBuilder,
};

#[cfg(test)]
#[path = "tests/query_tests.rs"]
mod tests;
