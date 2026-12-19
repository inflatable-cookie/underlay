use axum::response::{IntoResponse, Response};
use serde::{de::DeserializeOwned, Deserialize, Deserializer};
use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use underlay_core::query::field_mapping::is_safe_column_identifier;
use underlay_core::query::{
    parse_sort_string, parse_sort_string_strict, FieldMapping, FilterField, FilterOperator,
    ResolvedField, SortField,
};

use crate::errors::ApiError;
use crate::pagination::PagePaginationParams;

/// Validation errors from strict query parsing. Converts to the standard HTTP
/// 400 error envelope or to [`ApiError`] for handlers using `ApiResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum QueryValidationError {
    #[error("Invalid query parameters")]
    InvalidQuery,
    #[error("Unsupported sort direction")]
    UnsupportedSortDirection,
    #[error("Unsupported filter operator")]
    UnsupportedFilterOperator,
}

impl From<QueryValidationError> for ApiError {
    fn from(error: QueryValidationError) -> Self {
        let code = match error {
            QueryValidationError::InvalidQuery => "validation.invalid_query",
            QueryValidationError::UnsupportedSortDirection => "validation.invalid_sort_direction",
            QueryValidationError::UnsupportedFilterOperator => "validation.invalid_filter_operator",
        };
        Self::bad_request(code, error.to_string())
    }
}

impl IntoResponse for QueryValidationError {
    fn into_response(self) -> Response {
        ApiError::from(self).into_response()
    }
}

/// Unified query parameters for admin list endpoints: page/limit
/// pagination, sort, filters, named variant, and free-text search.
///
/// One extractor instead of merging `Query<QueryParams>` +
/// `Query<PagePaginationParams>` per handler:
///
/// ```ignore
/// async fn list_modules(Query(q): Query<ListQueryParams>) -> impl IntoResponse {
///     let filters = q.filter_fields();
///     let order = q.sql_order_by_or(&field_map, "m.weight ASC, m.id ASC");
///     let (limit, offset) = (q.limit_i64(), q.offset_i64());
///     // ...
///     Ok(Json(q.params().wrap_page_list(items, total)))
/// }
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListQueryParams {
    /// Sort/filter parameters (`sort=f:asc`, `filter[field]=v`).
    #[serde(flatten)]
    pub query: QueryParams,

    /// Page/limit pagination.
    #[serde(flatten)]
    pub pagination: PagePaginationParams,

    /// Named baseline query variant (contract 116 `variant=`).
    #[serde(default)]
    pub variant: Option<String>,

    /// Free-text search term.
    #[serde(default)]
    pub search: Option<String>,
}

impl ListQueryParams {
    /// Parse the raw query string, rejecting unsupported operators and directions.
    /// See [`QueryParams::from_query_string_strict`].
    pub fn from_query_string_strict(query: &str) -> Result<Self, QueryValidationError> {
        parse_strict_query(query)
    }

    /// Access the pagination params.
    pub fn params(&self) -> PagePaginationParams {
        self.pagination.clone()
    }

    /// Clamp limit to the default maximum (100).
    pub fn clamped(mut self) -> Self {
        self.pagination = self.pagination.clamped();
        self
    }

    /// Clamp limit to a custom maximum.
    pub fn with_max_limit(mut self, max: u32) -> Self {
        self.pagination = self.pagination.with_max_limit(max);
        self
    }

    pub fn limit_i64(&self) -> i64 {
        self.pagination.limit_i64()
    }

    pub fn offset_i64(&self) -> i64 {
        self.pagination.offset_i64()
    }

    /// Sort fields from the embedded query params.
    pub fn sort_fields(&self) -> &[SortField] {
        self.query.sort_fields()
    }

    /// Filter fields from the embedded query params.
    pub fn filter_fields(&self) -> Vec<FilterField> {
        self.query.filter_fields()
    }

    /// SQL ORDER BY clause (no keyword) via a trusted SQL expression allowlist.
    pub fn sql_order_by(&self, field_map: &HashMap<&str, &str>) -> String {
        self.query.sql_order_by(field_map)
    }

    /// SQL ORDER BY clause limited to plain or qualified column identifiers.
    pub fn sql_order_by_checked(&self, field_map: &HashMap<&str, &str>) -> String {
        self.query.sql_order_by_checked(field_map)
    }

    /// SQL ORDER BY clause limited to plain or qualified column identifiers,
    /// falling back to `default` when no valid sort field was applied.
    pub fn sql_order_by_checked_or(
        &self,
        field_map: &HashMap<&str, &str>,
        default: &str,
    ) -> String {
        self.query.sql_order_by_checked_or(field_map, default)
    }

    /// SQL ORDER BY clause resolved through a [`FieldMapping`].
    ///
    /// Supports plain column identifiers and parenthesised trusted static SQL
    /// expressions. Invalid declared sort columns are skipped with a warning
    /// diagnostic.
    pub fn sql_order_by_mapped(&self, mapping: &FieldMapping) -> String {
        self.query.sql_order_by_mapped(mapping)
    }

    /// SQL ORDER BY clause resolved through a [`FieldMapping`], falling back to
    /// `default` when no valid sort field was applied.
    pub fn sql_order_by_mapped_or(&self, mapping: &FieldMapping, default: &str) -> String {
        self.query.sql_order_by_mapped_or(mapping, default)
    }

    /// SQL ORDER BY clause with a default fallback.
    pub fn sql_order_by_or(&self, field_map: &HashMap<&str, &str>, default: &str) -> String {
        self.query.sql_order_by_or(field_map, default)
    }

    /// Trimmed search term, if any non-empty value was supplied.
    pub fn search_term(&self) -> Option<&str> {
        self.search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

/// Query parameters for sorting and filtering
///
/// Use with Axum's `Query` extractor:
///
/// ```ignore
/// use axum::extract::Query;
/// use underlay_http::query::QueryParams;
///
/// async fn list_items(Query(query): Query<QueryParams>) -> impl IntoResponse {
///     let sorts = query.sort_fields();
///     let filters = query.filter_fields();
///     // Apply to database query...
/// }
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct QueryParams {
    /// Sort parameter: `sort=field1:asc,field2:desc`
    #[serde(default, deserialize_with = "deserialize_sort")]
    pub sort: Vec<SortField>,

    /// Filter parameters: collected from `filter[field]=value` or `filter[field][op]=value`
    #[serde(default, flatten)]
    pub(crate) filter_raw: BTreeMap<String, String>,
}

fn deserialize_sort<'de, D>(deserializer: D) -> Result<Vec<SortField>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt: Option<String> = Option::deserialize(deserializer)?;
    match opt {
        None => Ok(Vec::new()),
        Some(s) if s.is_empty() => Ok(Vec::new()),
        Some(s) => Ok(parse_sort_string(&s)),
    }
}

impl QueryParams {
    /// Parse a raw URL query string without the leading `?`.
    ///
    /// Unsupported filter operators or sort directions return an HTTP 400
    /// validation error. Omitted operators and directions still default to
    /// equality and ascending. Ordinary deserialization remains lenient.
    pub fn from_query_string_strict(query: &str) -> Result<Self, QueryValidationError> {
        parse_strict_query(query)
    }

    /// Get the sort fields
    pub fn sort_fields(&self) -> &[SortField] {
        &self.sort
    }

    /// Check if any sort fields are specified
    pub fn has_sort(&self) -> bool {
        !self.sort.is_empty()
    }

    /// Parse filter fields from the raw filter parameters
    ///
    /// Handles both formats:
    /// - `filter[field]=value` -> equality filter
    /// - `filter[field][op]=value` -> filter with operator
    pub fn filter_fields(&self) -> Vec<FilterField> {
        self.filter_raw
            .iter()
            .filter_map(|(key, value)| {
                let (field, operator) = filter_parts(key)?;
                let operator = operator.and_then(|op| op.parse().ok()).unwrap_or_default();
                Some(FilterField::new(field, operator, value.clone()))
            })
            .collect()
    }

    /// Check if any filters are specified
    pub fn has_filters(&self) -> bool {
        self.filter_raw.keys().any(|k| k.starts_with("filter["))
    }

    /// Get a specific filter value by field name (equality filter only)
    pub fn get_filter(&self, field: &str) -> Option<&str> {
        let key = format!("filter[{}]", field);
        self.filter_raw.get(&key).map(|s| s.as_str())
    }

    /// Get a specific filter value as a parsed type
    pub fn get_filter_as<T: FromStr>(&self, field: &str) -> Option<T> {
        self.get_filter(field).and_then(|s| s.parse().ok())
    }

    /// Build a SQL ORDER BY clause from an application-owned expression allowlist.
    ///
    /// Mapping values are interpolated as SQL. Supply only trusted expressions,
    /// or use [`Self::sql_order_by_checked`] to allow only column identifiers.
    ///
    /// # Arguments
    /// * `field_map` - Maps API field names to database column names
    ///
    /// # Returns
    /// SQL ORDER BY clause (without the "ORDER BY" keyword), or empty string if no sorts
    ///
    /// # Example
    /// ```
    /// use underlay_http::query::{QueryParams, parse_sort_string};
    /// use std::collections::HashMap;
    ///
    /// let mut params = QueryParams::default();
    /// params.sort = parse_sort_string("title:asc,createdAt:desc");
    ///
    /// let mut field_map = HashMap::new();
    /// field_map.insert("title", "m.title");
    /// field_map.insert("createdAt", "m.created_at");
    ///
    /// let clause = params.sql_order_by(&field_map);
    /// assert_eq!(clause, "m.title ASC, m.created_at DESC");
    /// ```
    pub fn sql_order_by(&self, field_map: &HashMap<&str, &str>) -> String {
        self.build_order_by(field_map, |_| true)
    }

    /// Build a SQL ORDER BY clause using only plain `column` or `alias.column` identifiers.
    ///
    /// Unmapped fields are ignored. Declared mappings that fail the WHERE
    /// builder's identifier check are skipped and emit a warning diagnostic
    /// (via `tracing::warn!` when the `tracing` feature is enabled, or `stderr`
    /// in default builds). The result omits the `ORDER BY` keyword.
    pub fn sql_order_by_checked(&self, field_map: &HashMap<&str, &str>) -> String {
        self.sort
            .iter()
            .filter_map(|sf| {
                let &col = field_map.get(sf.field.as_str())?;
                if is_safe_column_identifier(col) {
                    Some(format!("{} {}", col, sf.direction.sql()))
                } else {
                    emit_invalid_sort_warning(
                        &sf.field,
                        col,
                        "column is not a plain SQL identifier",
                    );
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Build a SQL ORDER BY clause using only plain `column` or `alias.column`
    /// identifiers, falling back to `default` when no valid sort was applied.
    pub fn sql_order_by_checked_or(
        &self,
        field_map: &HashMap<&str, &str>,
        default: &str,
    ) -> String {
        let clause = self.sql_order_by_checked(field_map);
        if clause.is_empty() {
            default.to_string()
        } else {
            clause
        }
    }

    /// Build a SQL ORDER BY clause from a [`FieldMapping`].
    ///
    /// Supports plain column identifiers and parenthesised trusted static SQL
    /// expressions declared via `map_expr` / `sort_expr`. Undeclared client
    /// fields are ignored. Declared fields whose target is invalid are skipped
    /// and emit a warning diagnostic (via `tracing::warn!` when the `tracing`
    /// feature is enabled, or `stderr` in default builds).
    pub fn sql_order_by_mapped(&self, mapping: &FieldMapping) -> String {
        self.sort
            .iter()
            .filter_map(|sf| match mapping.resolve_sort(sf.field.as_str()) {
                None => None,
                Some(ResolvedField::Identifier(col)) => {
                    Some(format!("{} {}", col, sf.direction.sql()))
                }
                Some(ResolvedField::Expression(expr)) => {
                    Some(format!("({}) {}", expr.trim(), sf.direction.sql()))
                }
                Some(ResolvedField::Invalid { raw, reason }) => {
                    emit_invalid_sort_warning(&sf.field, raw, reason);
                    None
                }
                Some(_) => None,
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Build a SQL ORDER BY clause from a [`FieldMapping`], falling back to
    /// `default` when no valid sort was applied.
    pub fn sql_order_by_mapped_or(&self, mapping: &FieldMapping, default: &str) -> String {
        let clause = self.sql_order_by_mapped(mapping);
        if clause.is_empty() {
            default.to_string()
        } else {
            clause
        }
    }

    fn build_order_by(
        &self,
        field_map: &HashMap<&str, &str>,
        allow: impl Fn(&str) -> bool,
    ) -> String {
        self.sort
            .iter()
            .filter_map(|sf| {
                field_map
                    .get(sf.field.as_str())
                    .filter(|col| allow(col))
                    .map(|col| format!("{} {}", col, sf.direction.sql()))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Build a SQL ORDER BY clause with a default if no mapped sorts were specified.
    /// Mapping values and the default must be trusted SQL expressions.
    pub fn sql_order_by_or(&self, field_map: &HashMap<&str, &str>, default: &str) -> String {
        let clause = self.sql_order_by(field_map);
        if clause.is_empty() {
            default.to_string()
        } else {
            clause
        }
    }
}

#[cfg(all(test, not(feature = "tracing")))]
pub(crate) mod test_sort_warnings {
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

fn emit_invalid_sort_warning(field: &str, target: &str, reason: &str) {
    let message = format!(
        "invalid declared sort mapping for field '{field}': {target:?} ({reason}); ignoring sort field"
    );
    #[cfg(feature = "tracing")]
    tracing::warn!(field = %field, target = %target, reason = %reason, "{message}");

    #[cfg(not(feature = "tracing"))]
    {
        eprintln!("WARN [underlay-http::query]: {message}");
        #[cfg(test)]
        test_sort_warnings::record(&message);
    }
}

fn filter_parts(key: &str) -> Option<(&str, Option<&str>)> {
    let (field, remainder) = key.strip_prefix("filter[")?.split_once(']')?;
    if remainder.is_empty() {
        Some((field, None))
    } else {
        let operator = remainder.strip_prefix('[')?.strip_suffix(']')?;
        Some((field, Some(operator)))
    }
}

fn parse_strict_query<T: DeserializeOwned>(query: &str) -> Result<T, QueryValidationError> {
    let invalid_query = |_| QueryValidationError::InvalidQuery;
    let pairs: Vec<(String, String)> = serde_urlencoded::from_str(query).map_err(invalid_query)?;
    for (key, value) in pairs {
        if key == "sort" && parse_sort_string_strict(&value).is_err() {
            return Err(QueryValidationError::UnsupportedSortDirection);
        }
        if let Some((_, Some(operator))) = filter_parts(&key) {
            operator
                .parse::<FilterOperator>()
                .map_err(|_| QueryValidationError::UnsupportedFilterOperator)?;
        }
    }
    serde_urlencoded::from_str(query).map_err(invalid_query)
}
