use crate::query::field_mapping::{is_safe_column_identifier, FieldMapping, ResolvedField};
use crate::query::filter::FilterField;
use std::collections::HashMap;
use std::fmt;

/// Diagnostic recorded when a declared filter mapping cannot be used safely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterDiagnostic {
    /// API field name requested by the filter.
    pub field: String,
    /// Raw mapped target that failed validation (empty when masked by `filter_map`).
    pub raw_target: String,
    /// Human-readable reason explaining why the filter failed closed.
    pub reason: String,
}

impl fmt::Display for FilterDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid declared filter mapping for field '{}': {:?} ({})",
            self.field, self.raw_target, self.reason
        )
    }
}

/// Builder for constructing SQL WHERE clauses from filters
///
/// Handles parameter binding safely to prevent SQL injection.
///
/// # Example
/// ```
/// use underlay_core::query::{FilterField, FilterOperator, WhereBuilder};
/// use std::collections::HashMap;
///
/// let filters = vec![
///     FilterField::eq("pathwayId", "abc123"),
///     FilterField::new("weight", FilterOperator::Gte, "10"),
/// ];
///
/// let mut field_map = HashMap::new();
/// field_map.insert("pathwayId", "m.pathway_id");
/// field_map.insert("weight", "m.weight");
///
/// let mut builder = WhereBuilder::new(1); // Start at $1
/// for filter in &filters {
///     builder.add_filter(filter, &field_map);
/// }
///
/// let (clause, values) = builder.build();
/// assert_eq!(clause, "m.pathway_id = $1 AND m.weight >= $2");
/// assert_eq!(values, vec!["abc123", "10"]);
/// ```
#[derive(Debug, Clone)]
pub struct WhereBuilder {
    conditions: Vec<String>,
    values: Vec<String>,
    diagnostics: Vec<FilterDiagnostic>,
    param_index: u32,
}

impl WhereBuilder {
    /// Create a new WHERE builder starting at the given parameter index
    pub fn new(start_index: u32) -> Self {
        Self {
            conditions: Vec::new(),
            values: Vec::new(),
            diagnostics: Vec::new(),
            param_index: start_index,
        }
    }

    /// Add a filter condition using a plain `HashMap` of column identifiers.
    ///
    /// - Returns `true` if the filter was added.
    /// - Returns `false` without adding a condition when `filter.field` is not
    ///   declared in `field_map` (undeclared client fields are ignored).
    /// - When `filter.field` **is** declared in `field_map` but its mapped
    ///   column is not a plain SQL identifier (`name` or `alias.name`), fails
    ///   closed by appending `FALSE`, recording a [`FilterDiagnostic`], and
    ///   returning `false`. Invalid columns are never interpolated and never
    ///   widen query results.
    ///
    /// For trusted static SQL expressions (such as `COALESCE(...)` or `::text`),
    /// declare them on [`FieldMapping`] with `filter_expr` / `map_expr` and use
    /// [`Self::add_mapped_filter`].
    pub fn add_filter(&mut self, filter: &FilterField, field_map: &HashMap<&str, &str>) -> bool {
        let Some(&column) = field_map.get(filter.field.as_str()) else {
            return false;
        };

        if !is_safe_column_identifier(column) {
            let reason = if column.is_empty() {
                "declared filter target is unusable or a static SQL expression; use FieldMapping::filter_expr with WhereBuilder::add_mapped_filter"
            } else {
                "column is not a plain SQL identifier; use FieldMapping::filter_expr with WhereBuilder::add_mapped_filter for trusted static SQL expressions"
            };
            self.fail_closed_filter(&filter.field, column, reason);
            return false;
        }

        self.push_bound_condition(column, filter);
        true
    }

    /// Add a filter condition using a [`FieldMapping`].
    ///
    /// Supports both validated plain columns (`map` / `filter_only`) and
    /// trusted compile-time static SQL expressions (`map_expr` / `filter_expr`).
    /// Expressions are parenthesised so operator precedence is preserved, and
    /// filter values remain bound parameters.
    ///
    /// - Undeclared client fields are ignored and return `false`.
    /// - Declared fields whose target is invalid (e.g. a non-identifier passed
    ///   to `filter_only`, or an empty static expression) fail closed by
    ///   appending `FALSE`, recording a [`FilterDiagnostic`], and returning
    ///   `false`. They never return unfiltered rows.
    pub fn add_mapped_filter(&mut self, filter: &FilterField, mapping: &FieldMapping) -> bool {
        match mapping.resolve_filter(filter.field.as_str()) {
            None => false,
            Some(ResolvedField::Identifier(column)) => {
                self.push_bound_condition(column, filter);
                true
            }
            Some(ResolvedField::Expression(expr)) => {
                let operand = format!("({})", expr.trim());
                self.push_bound_condition(&operand, filter);
                true
            }
            Some(ResolvedField::Invalid { raw, reason }) => {
                self.fail_closed_filter(&filter.field, raw, reason);
                false
            }
        }
    }

    /// Apply every filter in `filters` against `mapping` via [`Self::add_mapped_filter`].
    pub fn add_mapped_filters(&mut self, filters: &[FilterField], mapping: &FieldMapping) {
        for filter in filters {
            self.add_mapped_filter(filter, mapping);
        }
    }

    /// Diagnostics recorded for declared filters that failed closed.
    pub fn diagnostics(&self) -> &[FilterDiagnostic] {
        &self.diagnostics
    }

    /// Returns `true` if any declared filter failed closed due to an unusable mapping.
    pub fn has_invalid_filters(&self) -> bool {
        !self.diagnostics.is_empty()
    }

    fn push_bound_condition(&mut self, operand: &str, filter: &FilterField) {
        let condition = format!(
            "{} {} ${}",
            operand,
            filter.operator.sql(),
            self.param_index
        );
        self.conditions.push(condition);
        self.values.push(filter.value.clone());
        self.param_index += 1;
    }

    fn fail_closed_filter(&mut self, field: &str, raw_target: &str, reason: &str) {
        self.conditions.push("FALSE".to_string());
        let diagnostic = FilterDiagnostic {
            field: field.to_string(),
            raw_target: raw_target.to_string(),
            reason: reason.to_string(),
        };
        crate::query::emit_query_warning(&format!("{diagnostic}; failing closed with FALSE"));
        self.diagnostics.push(diagnostic);
    }

    /// Add a raw condition with a value, building the SQL from an explicit
    /// placeholder index.
    ///
    /// The callback receives the parameter index this value will bind to (the
    /// `N` in `$N`) and returns the full condition, so the placeholder is
    /// composed explicitly instead of relying on `{}` string substitution.
    ///
    /// # Example
    /// ```
    /// use underlay_core::query::WhereBuilder;
    ///
    /// let mut builder = WhereBuilder::new(1);
    /// builder.add_raw_indexed("42", |i| format!("m.weight > ${i}"));
    /// let (clause, values) = builder.build();
    /// assert_eq!(clause, "m.weight > $1");
    /// assert_eq!(values, vec!["42"]);
    /// ```
    pub fn add_raw_indexed(&mut self, value: impl Into<String>, build: impl FnOnce(u32) -> String) {
        let condition = build(self.param_index);
        self.conditions.push(condition);
        self.values.push(value.into());
        self.param_index += 1;
    }

    /// Add a raw condition with a value using `{}` as the placeholder marker.
    ///
    /// Deprecated: `{}` substitution replaces every occurrence and cannot
    /// express multiple distinct placeholders. Use
    /// [`WhereBuilder::add_raw_indexed`] with an explicit index callback.
    #[deprecated(note = "use add_raw_indexed with an explicit placeholder-index callback")]
    pub fn add_raw(&mut self, condition: &str, value: impl Into<String>) {
        let condition = condition.replace("{}", &format!("${}", self.param_index));
        self.conditions.push(condition);
        self.values.push(value.into());
        self.param_index += 1;
    }

    /// Add a condition without a parameter (e.g., for boolean checks)
    pub fn add_condition(&mut self, condition: impl Into<String>) {
        self.conditions.push(condition.into());
    }

    /// Get the current parameter index (for adding more parameters after build)
    pub fn next_param_index(&self) -> u32 {
        self.param_index
    }

    /// Check if any conditions have been added
    pub fn is_empty(&self) -> bool {
        self.conditions.is_empty()
    }

    /// Build the WHERE clause and values
    ///
    /// Returns (clause, values) where clause is conditions joined by AND
    pub fn build(self) -> (String, Vec<String>) {
        (self.conditions.join(" AND "), self.values)
    }

    /// Build the WHERE clause with prefix
    ///
    /// Returns "WHERE ..." if there are conditions, empty string otherwise
    pub fn build_with_where(self) -> (String, Vec<String>) {
        if self.conditions.is_empty() {
            (String::new(), Vec::new())
        } else {
            let (clause, values) = self.build();
            (format!("WHERE {}", clause), values)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::FilterOperator;

    #[test]
    fn add_filter_fails_closed_on_invalid_declared_column() {
        let mut field_map = HashMap::new();
        field_map.insert("title", "m.title");
        field_map.insert("evil", "m.title; DROP TABLE users; --");
        field_map.insert("quoted", "\"title\"");

        let mut builder = WhereBuilder::new(1);
        assert!(builder.add_filter(&FilterField::eq("title", "a"), &field_map));
        assert!(!builder.add_filter(&FilterField::eq("evil", "b"), &field_map));
        assert!(!builder.add_filter(&FilterField::eq("quoted", "c"), &field_map));
        assert!(builder.has_invalid_filters());
        assert_eq!(builder.diagnostics().len(), 2);
        assert_eq!(builder.diagnostics()[0].field, "evil");
        assert_eq!(builder.diagnostics()[1].field, "quoted");

        let (clause, values) = builder.build();
        assert_eq!(clause, "m.title = $1 AND FALSE AND FALSE");
        assert!(!clause.contains("DROP TABLE"));
        assert!(!clause.contains("\"title\""));
        assert_eq!(values, vec!["a"]);
    }

    #[test]
    fn add_mapped_filter_supports_expression_search_cast_and_combined_filters() {
        let mapping = FieldMapping::new()
            .map("status", "p.status")
            .filter_expr(
                "search",
                "COALESCE(p.name, '') || ' ' || COALESCE(p.email, '')",
            )
            .filter_expr("categoryId", "p.category_id::text");

        let mut builder = WhereBuilder::new(1);
        assert!(builder.add_mapped_filter(&FilterField::eq("status", "active"), &mapping));
        assert!(builder.add_mapped_filter(
            &FilterField::new("search", FilterOperator::Like, "%alice%"),
            &mapping,
        ));
        assert!(builder.add_mapped_filter(&FilterField::eq("categoryId", "cat-123"), &mapping));
        assert!(!builder.has_invalid_filters());

        let (clause, values) = builder.build();
        assert_eq!(
            clause,
            "p.status = $1 AND (COALESCE(p.name, '') || ' ' || COALESCE(p.email, '')) ILIKE $2 AND (p.category_id::text) = $3"
        );
        assert_eq!(values, vec!["active", "%alice%", "cat-123"]);
    }

    #[test]
    fn invalid_declared_filter_fails_closed_even_when_caller_ignores_return() {
        let mapping = FieldMapping::new()
            .filter_only(
                "search",
                "COALESCE(u.name, '') || ' ' || COALESCE(u.email, '')",
            )
            .filter_expr("empty", "   ");

        // Direct FieldMapping path
        let mut builder = WhereBuilder::new(1);
        let _ = builder.add_mapped_filter(
            &FilterField::new("search", FilterOperator::Like, "%nobody%"),
            &mapping,
        );
        assert!(builder.has_invalid_filters());
        assert_eq!(builder.diagnostics()[0].field, "search");
        let (clause, values) = builder.build_with_where();
        assert_eq!(clause, "WHERE FALSE");
        assert!(values.is_empty());

        // Legacy filter_map() path also fails closed
        let mut legacy = WhereBuilder::new(1);
        let _ = legacy.add_filter(
            &FilterField::new("search", FilterOperator::Like, "%nobody%"),
            &mapping.filter_map(),
        );
        assert!(legacy.has_invalid_filters());
        let (clause, values) = legacy.build_with_where();
        assert_eq!(clause, "WHERE FALSE");
        assert!(values.is_empty());

        // Empty static expression also fails closed
        let mut empty_expr = WhereBuilder::new(1);
        let _ = empty_expr.add_mapped_filter(&FilterField::eq("empty", "x"), &mapping);
        assert!(empty_expr.has_invalid_filters());
        let (clause, values) = empty_expr.build_with_where();
        assert_eq!(clause, "WHERE FALSE");
        assert!(values.is_empty());
    }

    #[test]
    fn undeclared_client_fields_are_ignored_without_diagnostics() {
        let mapping = FieldMapping::new().map("status", "p.status");
        let mut builder = WhereBuilder::new(1);

        assert!(!builder.add_mapped_filter(&FilterField::eq("unknown", "val"), &mapping));
        assert!(!builder.add_filter(&FilterField::eq("unknown2", "val"), &mapping.filter_map()));
        assert!(!builder.has_invalid_filters());
        assert!(builder.diagnostics().is_empty());

        let (clause, values) = builder.build_with_where();
        assert_eq!(clause, "");
        assert!(values.is_empty());
    }

    #[test]
    fn injection_attempts_stay_bound_or_fail_closed() {
        let mapping = FieldMapping::new()
            .filter_expr(
                "search",
                "COALESCE(u.name, '') || ' ' || COALESCE(u.email, '')",
            )
            .filter_only("evil", "u.name; DROP TABLE users; --");

        let mut builder = WhereBuilder::new(1);
        assert!(builder.add_mapped_filter(
            &FilterField::new(
                "search",
                FilterOperator::Like,
                "%' OR 1=1; DROP TABLE users; --%"
            ),
            &mapping,
        ));
        assert!(!builder.add_mapped_filter(&FilterField::eq("evil", "x"), &mapping));

        let (clause, values) = builder.build();
        assert_eq!(
            clause,
            "(COALESCE(u.name, '') || ' ' || COALESCE(u.email, '')) ILIKE $1 AND FALSE"
        );
        assert!(!clause.contains("DROP TABLE"));
        assert_eq!(values, vec!["%' OR 1=1; DROP TABLE users; --%"]);
    }

    #[cfg(not(feature = "client"))]
    #[test]
    fn default_build_emits_diagnostic_when_declared_filter_fails_closed() {
        let _ = crate::query::test_warnings::take();
        let mapping = FieldMapping::new().filter_only("search", "COALESCE(u.name, '')");

        let mut builder = WhereBuilder::new(1);
        let _ = builder.add_filter(&FilterField::eq("search", "alice"), &mapping.filter_map());
        let (clause, _) = builder.build_with_where();
        assert_eq!(clause, "WHERE FALSE");

        let warnings = crate::query::test_warnings::take();
        assert!(
            warnings
                .iter()
                .any(|msg| msg.contains("search") && msg.contains("failing closed with FALSE")),
            "expected default-build diagnostic for fail-closed filter, got: {warnings:?}"
        );
    }

    #[test]
    fn add_filter_accepts_plain_and_qualified_columns() {
        let mut field_map = HashMap::new();
        field_map.insert("weight", "weight");
        field_map.insert("live", "m.is_live");

        let mut builder = WhereBuilder::new(1);
        assert!(builder.add_filter(
            &FilterField::new("weight", FilterOperator::Gte, "10"),
            &field_map
        ));
        assert!(builder.add_filter(&FilterField::eq("live", "true"), &field_map));

        let (clause, _) = builder.build();
        assert_eq!(clause, "weight >= $1 AND m.is_live = $2");
    }
}
