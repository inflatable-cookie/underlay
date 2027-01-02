//! The canonical migration, and the start-up check that it has run.

use sqlx::PgConnection;
use thiserror::Error;

/// Migration 0001: every table in the `payment` schema but the subscription
/// ones, which come later for the products that need them.
///
/// Copy it into the application's migration folder. It may run twice.
pub const PAYMENT_TABLES_SQL: &str = include_str!("../migrations/0001_create_payment_tables.sql");

/// Migration 0002: subscriptions, for the products that have them.
///
/// Copy it into the application's migration folder, after 0001. It may run
/// twice.
#[cfg(feature = "subscriptions")]
pub const SUBSCRIPTION_TABLES_SQL: &str =
    include_str!("../migrations/0002_create_subscription_tables.sql");

/// Migration 0003: whether the invoice last read was marked uncollectible.
///
/// Copy it into the application's migration folder, after 0001 (with or without
/// 0002). It may run twice.
pub const PAYMENT_UNCOLLECTIBLE_SQL: &str =
    include_str!("../migrations/0003_add_payment_uncollectible.sql");

/// Migration 0004: indexes for the staff lists.
///
/// Copy it into the application's migration folder, after 0001. It may run
/// twice.
pub const PAYMENT_LIST_INDEXES_SQL: &str = include_str!("../migrations/0004_add_list_indexes.sql");

/// Migration 0005: finds the subscription of a payment, for the products that have
/// them.
///
/// Copy it into the application's migration folder, after 0002. It may run
/// twice.
#[cfg(feature = "subscriptions")]
pub const SUBSCRIPTION_PAYMENT_INDEX_SQL: &str =
    include_str!("../migrations/0005_add_subscription_payment_index.sql");

/// What the migrations leave behind, as [`underlay_db::describe_schema`] prints it.
/// A database test keeps the two the same.
#[cfg(not(feature = "subscriptions"))]
pub(crate) const EXPECTED: &str = include_str!("schema.txt");
#[cfg(feature = "subscriptions")]
pub(crate) const EXPECTED: &str = concat!(
    include_str!("schema.txt"),
    include_str!("schema_subscriptions.txt")
);

/// Check that the migrations have run in full. Reads only.
/// [`Payments::start`](crate::Payments::start) calls it.
///
/// [`underlay_db::missing_from_schema`] says what is compared.
///
/// # Errors
///
/// Lists everything missing or different.
pub async fn check_schema(conn: &mut PgConnection) -> Result<(), SchemaCheckError> {
    let missing = underlay_db::missing_from_schema(conn, "payment", EXPECTED).await?;
    if missing.is_empty() {
        Ok(())
    } else {
        Err(SchemaCheckError::Missing(missing))
    }
}

/// Why [`check_schema`] failed.
#[derive(Debug, Error)]
pub enum SchemaCheckError {
    #[error("the payment schema is missing or differs in: {}", .0.join("; "))]
    Missing(Vec<String>),
    #[error("could not read the payment schema: {0}")]
    Database(#[from] sqlx::Error),
}
