//! The canonical migration, and the check that it has run.

use sqlx::PgConnection;
use thiserror::Error;

/// Migration 0001: every table in the `privacy` schema.
///
/// Copy it into the application's migration folder. It may run twice.
pub const PRIVACY_TABLES_SQL: &str = include_str!("../migrations/0001_create_privacy_tables.sql");

/// Migration 0002: when the door was shut and the outside log read. Copy it too.
pub const PRIVACY_DOOR_SQL: &str = include_str!("../migrations/0002_add_door_times.sql");

/// What the migrations leave behind, as [`underlay_db::describe_schema`] prints it.
/// A database test keeps the two the same.
const EXPECTED: &str = include_str!("schema.txt");

/// Check that the migrations have run in full. Reads only.
/// [`Privacy::start`](crate::Privacy::start) calls it.
///
/// [`underlay_db::missing_from_schema`] says what is compared.
///
/// # Errors
///
/// Lists everything missing or different.
pub async fn check_schema(conn: &mut PgConnection) -> Result<(), SchemaCheckError> {
    let missing = underlay_db::missing_from_schema(conn, "privacy", EXPECTED).await?;
    if missing.is_empty() {
        Ok(())
    } else {
        Err(SchemaCheckError::Missing(missing))
    }
}

/// Why [`check_schema`] failed.
#[derive(Debug, Error)]
pub enum SchemaCheckError {
    #[error("the privacy schema is missing or differs in: {}", .0.join("; "))]
    Missing(Vec<String>),
    #[error("could not read the privacy schema: {0}")]
    Database(#[from] sqlx::Error),
}
