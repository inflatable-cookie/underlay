use std::collections::HashMap;

/// Whether a mapped database column is safe to interpolate into SQL.
///
/// Accepts a plain identifier (`title`) or one `alias.column` pair (`m.title`),
/// where each part matches `[a-zA-Z_][a-zA-Z0-9_]*`. Quotes, spaces, semicolons,
/// comments, and extra dots are rejected.
pub fn is_safe_column_identifier(column: &str) -> bool {
    fn is_identifier(part: &str) -> bool {
        let mut chars = part.chars();
        matches!(chars.next(), Some(c) if c == '_' || c.is_ascii_alphabetic())
            && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
    }

    match column.split_once('.') {
        None => is_identifier(column),
        Some((alias, name)) => is_identifier(alias) && is_identifier(name),
    }
}

const INVALID_IDENTIFIER_REASON: &str = "column is not a plain SQL identifier; use map_expr/filter_expr/sort_expr for trusted static SQL expressions";
const EMPTY_EXPRESSION_REASON: &str = "trusted SQL expression must not be empty";

#[derive(Debug, Clone, PartialEq, Eq)]
enum MappedColumn {
    Identifier(String),
    Expression {
        raw: &'static str,
        parenthesised: String,
    },
}

impl MappedColumn {
    fn expr(sql_expr: &'static str) -> Self {
        let trimmed = sql_expr.trim();
        let parenthesised = if trimmed.is_empty() {
            String::new()
        } else {
            format!("({trimmed})")
        };
        Self::Expression {
            raw: sql_expr,
            parenthesised,
        }
    }

    fn resolve(&self) -> ResolvedField<'_> {
        match self {
            Self::Identifier(column) if is_safe_column_identifier(column) => {
                ResolvedField::Identifier(column.as_str())
            }
            Self::Identifier(column) => ResolvedField::Invalid {
                raw: column.as_str(),
                reason: INVALID_IDENTIFIER_REASON,
            },
            Self::Expression { raw, .. } if !raw.trim().is_empty() => {
                ResolvedField::Expression(raw)
            }
            Self::Expression { raw, .. } => ResolvedField::Invalid {
                raw,
                reason: EMPTY_EXPRESSION_REASON,
            },
        }
    }
}

/// Resolved SQL target for a declared field in [`FieldMapping`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResolvedField<'a> {
    /// A validated plain or table-qualified column identifier (`title` or `m.title`).
    Identifier(&'a str),
    /// A developer-declared static SQL expression (`COALESCE(...)`, `col::text`).
    ///
    /// Always parenthesised when interpolated into SQL so operator precedence
    /// is preserved.
    Expression(&'static str),
    /// The field was declared in the mapping, but its target cannot be used safely.
    Invalid {
        /// The raw declared target that failed validation.
        raw: &'a str,
        /// Human-readable reason explaining why the target cannot be used.
        reason: &'static str,
    },
}

impl ResolvedField<'_> {
    /// Render this field as a SQL operand, parenthesising expressions so
    /// operator precedence is preserved. Returns `None` for [`ResolvedField::Invalid`].
    #[must_use]
    pub fn to_sql_operand(&self) -> Option<String> {
        match self {
            Self::Identifier(column) => Some((*column).to_string()),
            Self::Expression(expr) => Some(format!("({})", expr.trim())),
            Self::Invalid { .. } => None,
        }
    }
}

/// Builder for creating field mappings between API names and database columns
/// or trusted static SQL expressions.
///
/// Plain columns are validated with [`is_safe_column_identifier`]. For
/// expressions such as `COALESCE(...)` or `::text` casts, declare them with
/// [`Self::map_expr`], [`Self::filter_expr`], or [`Self::sort_expr`], which
/// require `&'static str` so request data cannot reach SQL text.
///
/// # Example
///
/// ```
/// use underlay_core::query::FieldMapping;
///
/// let mapping = FieldMapping::new()
///     .map("title", "m.title")
///     .map("slug", "m.slug")
///     .map("isLive", "m.is_live")
///     .sort_only("weight", "m.weight")
///     .filter_only("pathwayId", "m.pathway_id")
///     .filter_expr("search", "COALESCE(m.title, '') || ' ' || COALESCE(m.slug, '')")
///     .filter_expr("categoryId", "m.category_id::text");
/// ```
#[derive(Debug, Clone, Default)]
pub struct FieldMapping {
    sort_fields: HashMap<String, MappedColumn>,
    filter_fields: HashMap<String, MappedColumn>,
}

impl FieldMapping {
    /// Create a new empty field mapping.
    pub fn new() -> Self {
        Self::default()
    }

    /// Map an API field name to a database column for both sorting and filtering.
    ///
    /// This is the most common case where a field can be used for both operations.
    pub fn map(mut self, api_name: &str, db_column: &str) -> Self {
        self.sort_fields.insert(
            api_name.to_string(),
            MappedColumn::Identifier(db_column.to_string()),
        );
        self.filter_fields.insert(
            api_name.to_string(),
            MappedColumn::Identifier(db_column.to_string()),
        );
        self
    }

    /// Map a field only for sorting (not filtering).
    ///
    /// Use this for plain columns that should be sortable but not filterable.
    /// For computed expressions, use [`Self::sort_expr`].
    pub fn sort_only(mut self, api_name: &str, db_column: &str) -> Self {
        self.sort_fields.insert(
            api_name.to_string(),
            MappedColumn::Identifier(db_column.to_string()),
        );
        self
    }

    /// Map a field only for filtering (not sorting).
    ///
    /// Use this for plain columns that should be filterable but not sortable.
    /// For computed expressions or casts, use [`Self::filter_expr`].
    pub fn filter_only(mut self, api_name: &str, db_column: &str) -> Self {
        self.filter_fields.insert(
            api_name.to_string(),
            MappedColumn::Identifier(db_column.to_string()),
        );
        self
    }

    /// Map an API field name to a trusted compile-time static SQL expression
    /// for both sorting and filtering.
    ///
    /// The expression is parenthesised when interpolated into SQL so operator
    /// precedence is preserved. Filter values remain bound parameters.
    pub fn map_expr(mut self, api_name: &str, sql_expr: &'static str) -> Self {
        let expr = MappedColumn::expr(sql_expr);
        self.sort_fields.insert(api_name.to_string(), expr.clone());
        self.filter_fields.insert(api_name.to_string(), expr);
        self
    }

    /// Map a field only for sorting using a trusted compile-time static SQL expression.
    ///
    /// The expression is parenthesised when interpolated into `ORDER BY`.
    pub fn sort_expr(mut self, api_name: &str, sql_expr: &'static str) -> Self {
        self.sort_fields
            .insert(api_name.to_string(), MappedColumn::expr(sql_expr));
        self
    }

    /// Map a field only for filtering using a trusted compile-time static SQL expression.
    ///
    /// The expression is parenthesised when interpolated into `WHERE`, and
    /// filter values remain bound parameters.
    pub fn filter_expr(mut self, api_name: &str, sql_expr: &'static str) -> Self {
        self.filter_fields
            .insert(api_name.to_string(), MappedColumn::expr(sql_expr));
        self
    }

    /// Resolve a declared sort field.
    ///
    /// Returns `None` when `api_name` was never declared in this mapping.
    /// Returns `Some(ResolvedField::Invalid { .. })` when the field was
    /// declared with an unusable column or empty expression.
    pub fn resolve_sort(&self, api_name: &str) -> Option<ResolvedField<'_>> {
        self.sort_fields.get(api_name).map(MappedColumn::resolve)
    }

    /// Resolve a declared filter field.
    ///
    /// Returns `None` when `api_name` was never declared in this mapping.
    /// Returns `Some(ResolvedField::Invalid { .. })` when the field was
    /// declared with an unusable column or empty expression.
    pub fn resolve_filter(&self, api_name: &str) -> Option<ResolvedField<'_>> {
        self.filter_fields.get(api_name).map(MappedColumn::resolve)
    }

    /// Get the sort field mapping as a HashMap with `&str` references.
    ///
    /// Valid plain identifiers and parenthesised static expressions are
    /// included. Entries whose column is not a plain SQL identifier (or whose
    /// expression is empty) are omitted so `QueryParams::sql_order_by()` never
    /// interpolates unsafe SQL. Prefer `QueryParams::sql_order_by_mapped_or()`
    /// so invalid declared sorts also emit a diagnostic when requested.
    pub fn sort_map(&self) -> HashMap<&str, &str> {
        self.sort_fields
            .iter()
            .filter_map(|(api, target)| match target {
                MappedColumn::Identifier(column) if is_safe_column_identifier(column) => {
                    Some((api.as_str(), column.as_str()))
                }
                MappedColumn::Expression { parenthesised, .. } if !parenthesised.is_empty() => {
                    Some((api.as_str(), parenthesised.as_str()))
                }
                MappedColumn::Identifier(raw) => {
                    crate::query::emit_query_warning(&format!(
                        "omitting invalid declared sort mapping for field '{api}': {raw:?} ({INVALID_IDENTIFIER_REASON})"
                    ));
                    None
                }
                MappedColumn::Expression { raw, .. } => {
                    crate::query::emit_query_warning(&format!(
                        "omitting empty declared sort expression for field '{api}': {raw:?} ({EMPTY_EXPRESSION_REASON})"
                    ));
                    None
                }
            })
            .collect()
    }

    /// Get the filter field mapping as a HashMap with `&str` references.
    ///
    /// Valid plain identifiers map to their column name. Declared fields with
    /// invalid columns or static expressions map to an empty sentinel (`""`) so
    /// [`crate::query::WhereBuilder::add_filter`] still recognises the field as
    /// declared and fails closed (`FALSE`) rather than silently dropping the
    /// filter. Prefer [`crate::query::WhereBuilder::add_mapped_filter`] when
    /// using [`FieldMapping`] directly (required for static SQL expressions).
    pub fn filter_map(&self) -> HashMap<&str, &str> {
        self.filter_fields
            .iter()
            .map(|(api, target)| match target {
                MappedColumn::Identifier(column) if is_safe_column_identifier(column) => {
                    (api.as_str(), column.as_str())
                }
                MappedColumn::Identifier(_) | MappedColumn::Expression { .. } => (api.as_str(), ""),
            })
            .collect()
    }

    /// Look up a plain sort column identifier by API field name.
    ///
    /// Returns `None` when the field is unmapped, is a SQL expression rather
    /// than a plain identifier, or its column is not a plain SQL identifier.
    pub fn get_sort(&self, api_name: &str) -> Option<&str> {
        match self.resolve_sort(api_name) {
            Some(ResolvedField::Identifier(column)) => Some(column),
            _ => None,
        }
    }

    /// Look up a plain filter column identifier by API field name.
    ///
    /// Returns `None` when the field is unmapped, is a SQL expression rather
    /// than a plain identifier, or its column is not a plain SQL identifier.
    pub fn get_filter(&self, api_name: &str) -> Option<&str> {
        match self.resolve_filter(api_name) {
            Some(ResolvedField::Identifier(column)) => Some(column),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_column_identifier_accepts_plain_and_qualified_names() {
        assert!(is_safe_column_identifier("title"));
        assert!(is_safe_column_identifier("_private1"));
        assert!(is_safe_column_identifier("m.title"));
        assert!(is_safe_column_identifier("m.is_live"));
    }

    #[test]
    fn safe_column_identifier_rejects_injection_shapes() {
        for column in [
            "",
            "m.",
            ".title",
            "1title",
            "m.1title",
            "m title",
            "title;",
            "title; DROP TABLE users",
            "title--",
            "title/*x*/",
            "\"title\"",
            "'title'",
            "title)",
            "m.title.extra",
            "a-b",
            "m.title OR 1=1",
        ] {
            assert!(!is_safe_column_identifier(column), "accepted {column:?}");
        }
    }

    #[test]
    fn unsafe_mapped_columns_are_never_returned_as_usable_sql() {
        let mapping = FieldMapping::new()
            .map("title", "m.title")
            .map("evil", "m.title; DROP TABLE users")
            .sort_only("sortEvil", "m.x --")
            .filter_only("filterEvil", "\"quoted\"");

        assert_eq!(mapping.get_filter("title"), Some("m.title"));
        assert_eq!(mapping.get_filter("evil"), None);
        assert_eq!(mapping.get_sort("sortEvil"), None);
        assert_eq!(mapping.get_filter("filterEvil"), None);

        assert!(matches!(
            mapping.resolve_filter("evil"),
            Some(ResolvedField::Invalid {
                raw: "m.title; DROP TABLE users",
                ..
            })
        ));
        assert!(matches!(
            mapping.resolve_sort("sortEvil"),
            Some(ResolvedField::Invalid { raw: "m.x --", .. })
        ));
        assert_eq!(mapping.resolve_filter("undeclared"), None);
        assert_eq!(mapping.resolve_sort("undeclared"), None);

        let sort = mapping.sort_map();
        assert_eq!(sort.get("title"), Some(&"m.title"));
        assert!(!sort.contains_key("evil"));
        assert!(!sort.contains_key("sortEvil"));

        // filter_map preserves declared keys with an empty sentinel so
        // WhereBuilder::add_filter fails closed instead of silently widening.
        let filter = mapping.filter_map();
        assert_eq!(filter.get("title"), Some(&"m.title"));
        assert_eq!(filter.get("evil"), Some(&""));
        assert_eq!(filter.get("filterEvil"), Some(&""));
        assert!(!filter.contains_key("undeclared"));
    }

    #[test]
    fn static_expressions_resolve_and_parenthesise() {
        let mapping = FieldMapping::new()
            .map("name", "u.name")
            .filter_expr(
                "search",
                "COALESCE(u.name, '') || ' ' || COALESCE(u.email, '')",
            )
            .filter_expr("categoryId", "p.category_id::text")
            .sort_expr("displayName", "COALESCE(u.display_name, u.email)")
            .map_expr("score", "m.base_score + m.bonus")
            .filter_expr("emptyExpr", "   ");

        assert_eq!(mapping.get_filter("search"), None);
        assert_eq!(mapping.get_sort("displayName"), None);

        let search = mapping.resolve_filter("search").expect("search declared");
        assert_eq!(
            search,
            ResolvedField::Expression("COALESCE(u.name, '') || ' ' || COALESCE(u.email, '')")
        );
        assert_eq!(
            search.to_sql_operand().as_deref(),
            Some("(COALESCE(u.name, '') || ' ' || COALESCE(u.email, ''))")
        );

        let score = mapping.resolve_sort("score").expect("score declared");
        assert_eq!(
            score.to_sql_operand().as_deref(),
            Some("(m.base_score + m.bonus)")
        );

        let sort = mapping.sort_map();
        assert_eq!(sort.get("name"), Some(&"u.name"));
        assert_eq!(
            sort.get("displayName"),
            Some(&"(COALESCE(u.display_name, u.email))")
        );
        assert_eq!(sort.get("score"), Some(&"(m.base_score + m.bonus)"));

        assert!(matches!(
            mapping.resolve_filter("emptyExpr"),
            Some(ResolvedField::Invalid { raw: "   ", .. })
        ));
    }

    #[cfg(not(feature = "client"))]
    #[test]
    fn default_build_emits_diagnostic_when_sort_map_omits_invalid_column() {
        let _ = crate::query::test_warnings::take();
        let mapping = FieldMapping::new()
            .map("title", "m.title")
            .sort_only("broken", "m.x; DROP TABLE users");

        let sort = mapping.sort_map();
        assert_eq!(sort.get("title"), Some(&"m.title"));
        assert!(!sort.contains_key("broken"));

        let warnings = crate::query::test_warnings::take();
        assert!(
            warnings
                .iter()
                .any(|msg| msg.contains("broken") && msg.contains("invalid declared sort mapping")),
            "expected default-build diagnostic for invalid sort_map entry, got: {warnings:?}"
        );
    }
}
