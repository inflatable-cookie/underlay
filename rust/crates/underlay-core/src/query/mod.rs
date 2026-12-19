//! Shared query model and SQL generation for Underlay.
//!
//! Holds the filter/sort vocabulary and the SQL `WHERE`/field-mapping builders
//! used by both the HTTP edge (which parses `filter[...]` / `sort=` wire
//! formats into these types) and the database layer (which turns them into
//! SQL). Splitting this out of `underlay-http` removes the inversion where
//! db-layer code depended on the HTTP crate for SQL construction.

pub mod field_mapping;
pub mod filter;
pub mod sort;
#[cfg(feature = "suggestions")]
pub mod suggestions;
pub mod where_builder;

pub use crate::field_mapping;
pub use field_mapping::{FieldMapping, ResolvedField};
pub use filter::{FilterField, FilterOperator, ParseFilterOperatorError};
pub use sort::{
    parse_sort_string, parse_sort_string_strict, ParseSortDirectionError, SortDirection, SortField,
};
pub use where_builder::{FilterDiagnostic, WhereBuilder};

#[cfg(all(test, not(feature = "client")))]
pub(crate) mod test_warnings {
    use std::cell::RefCell;

    thread_local! {
        static MESSAGES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) fn record(message: &str) {
        MESSAGES.with(|messages| messages.borrow_mut().push(message.to_string()));
    }

    pub(crate) fn take() -> Vec<String> {
        MESSAGES.with(|messages| std::mem::take(&mut *messages.borrow_mut()))
    }
}

pub(crate) fn emit_query_warning(message: &str) {
    #[cfg(feature = "client")]
    tracing::warn!("{message}");

    #[cfg(not(feature = "client"))]
    {
        eprintln!("WARN [underlay-core::query]: {message}");
        #[cfg(test)]
        test_warnings::record(message);
    }
}

/// Create a [`FieldMapping`] with a concise syntax.
///
/// All fields are mapped for both sorting and filtering by default.
///
/// # Example
///
/// ```
/// use underlay_core::field_mapping;
///
/// let mapping = field_mapping! {
///     "title" => "m.title",
///     "slug" => "m.slug",
///     "isLive" => "m.is_live",
/// };
/// ```
#[macro_export]
macro_rules! field_mapping {
    ($($api:expr => $db:expr),* $(,)?) => {{
        let mut mapping = $crate::query::FieldMapping::new();
        $(
            mapping = mapping.map($api, $db);
        )*
        mapping
    }};
}
