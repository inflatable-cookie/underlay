use underlay_core::query::FieldMapping;

use super::cursor::Cursor;
use super::errors::CursorError;
use super::params::{CursorPaginationParams, PaginationDirection};
use super::response::PaginatedResponse;
use super::typed_cursors::{TimestampCursor, WeightCursor};
use crate::identifiers::{IdentifierError, QualifiedTableName, SqlIdentifier};

/// Failure to resolve an API sort field to a keyset column.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeysetFieldError {
    /// The sort map has no usable column for this field.
    #[error("unmapped keyset sort field: {0}")]
    UnmappedField(String),
    /// The mapped column fails PostgreSQL identifier validation.
    #[error(transparent)]
    InvalidColumn(#[from] IdentifierError),
}

/// Helper for building paginated queries with a common pattern.
///
/// This is a convenience struct for the common case of paginating by
/// (weight, id) or (created_at, id).
#[derive(Debug, Clone)]
pub struct PaginationBuilder {
    params: CursorPaginationParams,
}

impl PaginationBuilder {
    /// Create a new pagination builder from params.
    pub fn new(params: CursorPaginationParams) -> Self {
        Self { params }
    }

    /// Get the effective LIMIT value (limit + 1 to detect has_more).
    pub fn query_limit(&self) -> i64 {
        self.page_size() + 1
    }

    /// Get the SQL OFFSET value for page-number pagination.
    pub fn query_offset(&self) -> i64 {
        self.params.offset()
    }

    /// Get the page size (without the +1).
    pub fn page_size(&self) -> i64 {
        self.params.limit()
    }

    /// Check if we should include total count.
    pub fn should_count(&self) -> bool {
        self.params.include_total
    }

    /// Get the direction.
    pub fn direction(&self) -> PaginationDirection {
        self.params.direction
    }

    /// Decode cursor for weight-based pagination.
    pub fn decode_weight_cursor(&self) -> Result<Option<WeightCursor>, CursorError> {
        self.params.decode_cursor()
    }

    /// Decode cursor for timestamp-based pagination.
    pub fn decode_timestamp_cursor(&self) -> Result<Option<TimestampCursor>, CursorError> {
        self.params.decode_cursor()
    }

    /// Check if a cursor is present.
    pub fn has_cursor(&self) -> bool {
        self.params.cursor.is_some()
    }

    /// Get the comparison operator for keyset pagination.
    ///
    /// For descending order (most common), returns `<` for forward pagination.
    /// For ascending order, returns `>` for forward pagination.
    ///
    /// # Arguments
    /// * `descending` - Whether the primary sort is descending (true for most recent first)
    ///
    /// # Example
    /// ```text
    /// let op = builder.keyset_operator(true); // "<" for forward, ">" for backward
    /// let sql = format!("WHERE (updated_at, id) {} ($1, $2)", op);
    /// ```
    pub fn keyset_operator(&self, descending: bool) -> &'static str {
        match (self.params.direction, descending) {
            (PaginationDirection::Forward, true) => "<",
            (PaginationDirection::Forward, false) => ">",
            (PaginationDirection::Backward, true) => ">",
            (PaginationDirection::Backward, false) => "<",
        }
    }

    /// Generate the keyset WHERE clause fragment for a two-column cursor.
    ///
    /// Returns a SQL fragment like `("col", id) < ($1, $2)` suitable for keyset
    /// pagination. The sort column is validated and quoted as a
    /// [`SqlIdentifier`], so an invalid column name is an error rather than a
    /// panic or an injection path.
    /// For a request-controlled sort field, use [`Self::mapped_keyset_condition`].
    ///
    /// # Arguments
    /// * `column` - The primary sort column name (e.g., "updated_at", "weight").
    ///   Must be a valid [`SqlIdentifier`](crate::identifiers::SqlIdentifier).
    /// * `param_offset` - Starting parameter number (1-indexed for PostgreSQL)
    /// * `descending` - Whether the primary sort is descending
    ///
    /// # Errors
    /// Returns [`IdentifierError`] when `column` is not a valid SQL identifier.
    ///
    /// # Example
    /// ```text
    /// // For a query with existing WHERE clause
    /// let keyset = builder.keyset_condition("updated_at", 1, true)?;
    /// // Returns: `("updated_at", id) < ($1, $2)`
    ///
    /// let sql = format!(
    ///     "SELECT * FROM items WHERE deleted_at IS NULL AND {} LIMIT $3",
    ///     keyset
    /// );
    /// ```
    pub fn keyset_condition(
        &self,
        column: &str,
        param_offset: usize,
        descending: bool,
    ) -> Result<String, IdentifierError> {
        let column = SqlIdentifier::parse(column)?;
        Ok(self.format_keyset_condition(&column.quoted(), "id", param_offset, descending))
    }

    /// Generate the keyset condition for an API field in the consumer's sort map.
    ///
    /// Use the same field, map and sort direction for [`Self::mapped_keyset_order_by`].
    pub fn mapped_keyset_condition(
        &self,
        field: &str,
        mapping: &FieldMapping,
        param_offset: usize,
        descending: bool,
    ) -> Result<String, KeysetFieldError> {
        let (column, id) = mapped_keyset_columns(field, mapping)?;
        Ok(self.format_keyset_condition(&column, &id, param_offset, descending))
    }

    fn format_keyset_condition(
        &self,
        column: &str,
        id: &str,
        param_offset: usize,
        descending: bool,
    ) -> String {
        let op = self.keyset_operator(descending);
        format!(
            "({column}, {id}) {op} (${param_offset}, ${})",
            param_offset + 1
        )
    }

    /// Get the ORDER BY direction string.
    ///
    /// # Arguments
    /// * `descending` - Whether the base sort order is descending
    ///
    /// Returns "DESC" or "ASC" adjusted for pagination direction.
    pub fn order_direction(&self, descending: bool) -> &'static str {
        match (self.params.direction, descending) {
            (PaginationDirection::Forward, true) => "DESC",
            (PaginationDirection::Forward, false) => "ASC",
            (PaginationDirection::Backward, true) => "ASC",
            (PaginationDirection::Backward, false) => "DESC",
        }
    }

    /// Generate the ORDER BY clause for a two-column keyset.
    ///
    /// The sort column is validated and quoted as a [`SqlIdentifier`], so an
    /// invalid column name is an error rather than a panic or an injection
    /// path.
    /// For a request-controlled sort field, use [`Self::mapped_keyset_order_by`].
    ///
    /// # Arguments
    /// * `column` - The primary sort column name. Must be a valid
    ///   [`SqlIdentifier`](crate::identifiers::SqlIdentifier).
    /// * `descending` - Whether the primary sort is descending
    ///
    /// # Errors
    /// Returns [`IdentifierError`] when `column` is not a valid SQL identifier.
    ///
    /// # Example
    /// ```text
    /// let order = builder.keyset_order_by("updated_at", true)?;
    /// // Returns: `"updated_at" DESC, id DESC`
    /// ```
    pub fn keyset_order_by(
        &self,
        column: &str,
        descending: bool,
    ) -> Result<String, IdentifierError> {
        let column = SqlIdentifier::parse(column)?;
        Ok(self.format_keyset_order_by(&column.quoted(), "id", descending))
    }

    /// Generate the keyset order for an API field in the consumer's sort map.
    ///
    /// Unmapped and filter-only fields return an error. Mapped columns may be
    /// plain identifiers or `alias.column`. An alias also qualifies the `id`
    /// tie-breaker. Identifiers must satisfy PostgreSQL validation.
    pub fn mapped_keyset_order_by(
        &self,
        field: &str,
        mapping: &FieldMapping,
        descending: bool,
    ) -> Result<String, KeysetFieldError> {
        let (column, id) = mapped_keyset_columns(field, mapping)?;
        Ok(self.format_keyset_order_by(&column, &id, descending))
    }

    fn format_keyset_order_by(&self, column: &str, id: &str, descending: bool) -> String {
        let dir = self.order_direction(descending);
        format!("{column} {dir}, {id} {dir}")
    }

    /// Build response from fetched items.
    ///
    /// Items should be fetched with `query_limit()` (`limit + 1`).
    /// This method trims to the actual page size and sets `has_more` to
    /// indicate whether more items exist in the requested traversal direction
    /// (`next_cursor` for `Forward`, `prev_cursor` for `Backward`).
    pub fn build_response<T, F>(
        &self,
        mut items: Vec<T>,
        total: Option<i64>,
        cursor_fn: F,
    ) -> PaginatedResponse<T>
    where
        F: Fn(&T) -> Cursor,
    {
        let page_size = self.page_size() as usize;
        let has_more = items.len() > page_size;

        // Trim to actual page size
        if has_more {
            items.truncate(page_size);
        }

        // Backward queries flip ORDER BY in SQL, so restore forward display order.
        let is_backward = self.params.direction == PaginationDirection::Backward;
        if is_backward {
            items.reverse();
        }

        // Build cursors
        let (next_cursor, prev_cursor) = if is_backward {
            let next = if self.params.cursor.is_some() {
                items.last().map(|item| cursor_fn(item).encode())
            } else {
                None
            };
            let prev = if has_more {
                items.first().map(|item| cursor_fn(item).encode())
            } else {
                None
            };
            (next, prev)
        } else {
            let next = if has_more {
                items.last().map(|item| cursor_fn(item).encode())
            } else {
                None
            };
            let prev = if self.params.cursor.is_some() {
                items.first().map(|item| cursor_fn(item).encode())
            } else {
                None
            };
            (next, prev)
        };

        PaginatedResponse {
            data: items,
            next_cursor,
            prev_cursor,
            has_more,
            total,
        }
    }
}

fn mapped_keyset_columns(
    field: &str,
    mapping: &FieldMapping,
) -> Result<(String, String), KeysetFieldError> {
    let column = mapping
        .get_sort(field)
        .ok_or_else(|| KeysetFieldError::UnmappedField(field.to_owned()))?;
    let column = QualifiedTableName::parse(column)?;
    let id = match column.schema() {
        Some(alias) => format!("{}.id", alias.quoted()),
        None => "id".to_owned(),
    };
    Ok((column.quoted(), id))
}
