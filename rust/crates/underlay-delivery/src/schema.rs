//! The canonical migration, and the start-up check that it has run.

use std::collections::HashSet;

use sqlx::PgConnection;
use thiserror::Error;

/// Migration 0001: every table in the `delivery` schema.
///
/// Copy it into the application's migration folder. It may run twice.
pub const DELIVERY_TABLES_SQL: &str = include_str!("../migrations/0001_create_delivery_tables.sql");

/// What the migrations leave behind, one line each, as [`CATALOG`] prints it.
/// A database test keeps the two the same.
const EXPECTED: &str = include_str!("schema.txt");

/// Describes every table, column, constraint, index and trigger in the schema.
///
/// An unvalidated constraint, an invalid index and a disabled trigger protect
/// nothing, so they are left out and count as missing.
const CATALOG: &str = include_str!("schema.sql");

/// Check that the migrations have run in full. Call at start-up. Reads only.
///
/// Extra columns and indexes are fine, so an older build still starts after a
/// newer migration. Rules are matched by name and index conditions by presence.
/// Their text is not compared, because Postgres may print it differently after
/// an upgrade.
///
/// # Errors
///
/// Lists everything missing or different.
pub async fn check_schema(conn: &mut PgConnection) -> Result<(), SchemaCheckError> {
    let found: HashSet<String> = sqlx::query_scalar(CATALOG)
        .fetch_all(conn)
        .await?
        .into_iter()
        .collect();
    let missing: Vec<_> = EXPECTED
        .lines()
        .filter(|line| !found.contains(*line))
        .map(str::to_owned)
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(SchemaCheckError::Missing(missing))
    }
}

/// Why [`check_schema`] failed.
#[derive(Debug, Error)]
pub enum SchemaCheckError {
    #[error("the delivery schema is missing or differs in: {}", .0.join("; "))]
    Missing(Vec<String>),
    #[error("could not read the delivery schema: {0}")]
    Database(#[from] sqlx::Error),
}
