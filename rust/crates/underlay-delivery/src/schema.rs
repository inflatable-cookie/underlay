//! The canonical migration, and the start-up check that it has run.

use sqlx::PgConnection;
use thiserror::Error;

/// Migration 0001: every table in the `delivery` schema.
///
/// Copy it into the application's migration folder. It may run twice.
pub const DELIVERY_TABLES_SQL: &str = include_str!("../migrations/0001_create_delivery_tables.sql");

/// Migration 0002: a campaign's list may count a contact with an unusable address. Copy it
/// too.
pub const DELIVERY_LIST_SQL: &str = include_str!("../migrations/0002_allow_unusable_entries.sql");

/// Migration 0003: the history may say that somebody lifted their stop on everything. Copy
/// it too.
pub const DELIVERY_LIFT_SQL: &str = include_str!("../migrations/0003_record_lifted_stops.sql");

/// Migration 0004: record signed click expiry for retention. Copy it too.
pub const DELIVERY_RETENTION_SQL: &str = include_str!("../migrations/0004_record_click_expiry.sql");

/// Migration 0005: a campaign keeps its totals when its messages are cleaned up. Copy it
/// too.
pub const DELIVERY_TOTALS_SQL: &str = include_str!("../migrations/0005_keep_group_totals.sql");

/// Migration 0006: what a message was sent for, and an index for listing provider events.
/// Copy it too.
pub const DELIVERY_SOURCE_SQL: &str = include_str!("../migrations/0006_add_message_source.sql");

/// What the migrations leave behind, as [`underlay_db::describe_schema`] prints it.
/// A database test keeps the two the same.
const EXPECTED: &str = include_str!("schema.txt");

/// Check that the migrations have run in full. Call at start-up. Reads only.
///
/// [`underlay_db::missing_from_schema`] says what is compared.
///
/// # Errors
///
/// Lists everything missing or different.
pub async fn check_schema(conn: &mut PgConnection) -> Result<(), SchemaCheckError> {
    let missing = underlay_db::missing_from_schema(conn, "delivery", EXPECTED).await?;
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
