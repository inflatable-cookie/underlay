use crate::query::field_mapping::is_safe_column_identifier;
use crate::query::filter::FilterField;
use std::collections::HashMap;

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
    param_index: u32,
}

impl WhereBuilder {
    /// Create a new WHERE builder starting at the given parameter index
    pub fn new(start_index: u32) -> Self {
        Self {
            conditions: Vec::new(),
            values: Vec::new(),
            param_index: start_index,
        }
    }

    /// Add a filter condition
    ///
    /// Returns true if the filter was added. Returns false when the field is
    /// not in the map, or when its mapped column is not a plain SQL identifier
    /// (`name` or `alias.name`). Invalid columns are never interpolated.
    pub fn add_filter(&mut self, filter: &FilterField, field_map: &HashMap<&str, &str>) -> bool {
        if let Some(column) = field_map.get(filter.field.as_str()) {
            if !is_safe_column_identifier(column) {
                return false;
            }
            let condition = format!("{} {} ${}", column, filter.operator.sql(), self.param_index);
            self.conditions.push(condition);
            self.values.push(filter.value.clone());
            self.param_index += 1;
            true
        } else {
            false
        }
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
    fn add_filter_rejects_injected_column_without_adding_condition() {
        let mut field_map = HashMap::new();
        field_map.insert("title", "m.title");
        field_map.insert("evil", "m.title; DROP TABLE users; --");
        field_map.insert("quoted", "\"title\"");

        let mut builder = WhereBuilder::new(1);
        assert!(builder.add_filter(&FilterField::eq("title", "a"), &field_map));
        assert!(!builder.add_filter(&FilterField::eq("evil", "b"), &field_map));
        assert!(!builder.add_filter(&FilterField::eq("quoted", "c"), &field_map));

        let (clause, values) = builder.build();
        assert_eq!(clause, "m.title = $1");
        assert_eq!(values, vec!["a"]);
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
