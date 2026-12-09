//! Soft-delete semantics, conventions, and traits.
//!
//! Underlay standardises soft-delete *naming*, *result semantics*, and provides
//! traits for implementing soft-delete operations.
//!
//! # Trait-based Soft Delete
//!
//! The [`SoftDeletable`] trait enables generic soft-delete and batch soft-delete
//! operations. For simple single-table entities, use the [`impl_soft_deletable!`] macro:
//!
//! ```ignore
//! use underlay_db::impl_soft_deletable;
//!
//! // Define a marker type for your entity
//! pub struct SummaryItem;
//!
//! // Generate the SoftDeletable implementation
//! impl_soft_deletable!(SummaryItem, "content.summary_item");
//!
//! // Now you can use generic functions:
//! let result = soft_delete::<SummaryItem>(&pool, id).await?;
//! let count = batch_soft_delete::<SummaryItem>(&pool, &ids).await?;
//! ```
//!
//! For complex cascading operations, implement [`SoftDeletable`] manually:
//!
//! ```ignore
//! #[async_trait]
//! impl SoftDeletable for Module {
//!     async fn soft_delete_in_tx(
//!         tx: &mut Transaction<'_, Postgres>,
//!         id: Uuid,
//!         batch_id: DeleteBatchId,
//!     ) -> Result<SoftDeleteResult, sqlx::Error> {
//!         // Custom cascade logic here. Report whether the row was missing,
//!         // already deleted, or deleted by this call.
//!     }
//! }
//! ```
//!
//! # Legacy Macros
//!
//! For restore and purge operations, macros are available:
//!
//! ```ignore
//! use underlay_db::{impl_restore_single, impl_purge_single};
//!
//! impl_restore_single!(restore_summary, "content.summary_item");
//! impl_purge_single!(purge_summary, "content.summary_item");
//! ```

pub use crate::{impl_purge_single, impl_restore_single, impl_soft_deletable};
use async_trait::async_trait;
use sqlx::{PgPool, Postgres, Transaction};
pub use underlay_core::Uuid;

/// Re-exported so the macros can name `async_trait` without the consumer
/// depending on it directly.
#[doc(hidden)]
pub use async_trait as __async_trait;

/// Re-exported so the macros can construct their transaction function names.
#[doc(hidden)]
pub use pastey::paste as __paste;

/// Re-exported so the macros can name `sqlx` without the consumer depending on
/// it directly.
#[doc(hidden)]
pub use sqlx as __sqlx;

pub const DELETED_AT_COLUMN: &str = "deleted_at";
pub const DELETE_BATCH_ID_COLUMN: &str = "delete_batch_id";

/// A stable identifier used to correlate a soft-delete operation across multiple tables.
///
/// In reference implementations this is stored in `delete_batch_id`.
pub type DeleteBatchId = Uuid;

/// Outcome of a soft-delete operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoftDeleteResult {
    /// The target row does not exist.
    NotFound,
    /// The row exists but is already marked as deleted.
    AlreadyDeleted,
    /// The row was successfully soft-deleted.
    Deleted { batch_id: DeleteBatchId },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreBlockerKind {
    Conflict,
    ParentState,
    InvalidState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReference {
    pub entity_type: String,
    pub entity_id: Uuid,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreFieldConflict {
    pub field_name: String,
    pub candidate_value: Option<String>,
    pub active_occupant: Option<RestoreReference>,
    pub resolution_hints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreBlocker {
    pub kind: RestoreBlockerKind,
    pub entity: RestoreReference,
    pub parent: Option<RestoreReference>,
    pub parent_state: Option<String>,
    pub message: Option<String>,
    pub field_conflicts: Vec<RestoreFieldConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreBatchResult {
    /// No rows were restored for this batch id.
    NotFound,
    /// One or more rows were restored.
    Restored,
    /// Restore is blocked and should not mutate any rows.
    Blocked { blockers: Vec<RestoreBlocker> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeBatchResult {
    /// No rows were found to purge for this batch id.
    NotFound,
    /// One or more rows were permanently deleted.
    Purged,
}

pub fn new_delete_batch_id() -> DeleteBatchId {
    Uuid::new_v7()
}

// ============================================================================
// SoftDeletable Trait
// ============================================================================

/// Trait for entities that support soft-delete operations.
///
/// Implement this trait to enable generic [`soft_delete`] and [`batch_soft_delete`]
/// functions for your entity type.
///
/// For simple single-table entities, use [`impl_soft_deletable!`] to generate
/// the implementation. For complex cascading deletes, implement manually.
#[async_trait]
pub trait SoftDeletable: Send + Sync {
    /// Soft delete an entity within an existing transaction.
    ///
    /// Returns [`SoftDeleteResult::Deleted`] when this call marked the row,
    /// [`SoftDeleteResult::AlreadyDeleted`] when the row exists but was already
    /// soft-deleted, and [`SoftDeleteResult::NotFound`] when no row exists.
    ///
    /// For cascade deletes, this method should delete the entity and all its
    /// dependent entities within the same transaction.
    async fn soft_delete_in_tx(
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        batch_id: DeleteBatchId,
    ) -> Result<SoftDeleteResult, sqlx::Error>;
}

/// Soft delete a single entity.
///
/// Creates a new delete batch ID and transaction, delegates to the entity's
/// [`SoftDeletable::soft_delete_in_tx`] implementation.
pub async fn soft_delete<T: SoftDeletable>(
    pool: &PgPool,
    id: Uuid,
) -> Result<SoftDeleteResult, sqlx::Error> {
    soft_delete_with_batch_id::<T>(pool, id, new_delete_batch_id()).await
}

/// Soft delete a single entity with a provided batch ID.
///
/// Use this when you want to control the batch ID (e.g., for grouping related deletes).
pub async fn soft_delete_with_batch_id<T: SoftDeletable>(
    pool: &PgPool,
    id: Uuid,
    batch_id: DeleteBatchId,
) -> Result<SoftDeleteResult, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let result = T::soft_delete_in_tx(&mut tx, id, batch_id).await?;

    tx.commit().await?;
    Ok(result)
}

/// Batch soft delete multiple entities.
///
/// All entities share the same delete batch ID, enabling bulk restore.
/// Returns the count of entities that were successfully deleted and the batch
/// ID. Rows that were missing or already deleted are not counted.
pub async fn batch_soft_delete<T: SoftDeletable>(
    pool: &PgPool,
    ids: &[Uuid],
) -> Result<(i64, DeleteBatchId), sqlx::Error> {
    let batch_id = new_delete_batch_id();
    if ids.is_empty() {
        return Ok((0, batch_id));
    }

    let count = batch_soft_delete_with_batch_id::<T>(pool, ids, batch_id).await?;
    Ok((count, batch_id))
}

/// Batch soft delete multiple entities with a provided batch ID.
///
/// Use this when you want to control the batch ID. Rows that were missing or
/// already deleted are not counted.
pub async fn batch_soft_delete_with_batch_id<T: SoftDeletable>(
    pool: &PgPool,
    ids: &[Uuid],
    batch_id: DeleteBatchId,
) -> Result<i64, sqlx::Error> {
    if ids.is_empty() {
        return Ok(0);
    }

    let mut tx = pool.begin().await?;
    let mut count: i64 = 0;

    for &id in ids {
        if matches!(
            T::soft_delete_in_tx(&mut tx, id, batch_id).await?,
            SoftDeleteResult::Deleted { .. }
        ) {
            count += 1;
        }
    }

    tx.commit().await?;
    Ok(count)
}

// ============================================================================
// Implementation details for generated macros
// ============================================================================

/// Implementation details used by the generated macro implementations.
///
/// This module is not part of the public contract; `#[macro_export]` macros
/// need a `$crate::`-reachable path for their shared logic.
#[doc(hidden)]
pub mod __private {
    use sqlx::{PgConnection, PgPool};

    use super::{SoftDeleteResult, Uuid};

    /// Classify the outcome of a soft-delete `UPDATE`.
    ///
    /// `rows_affected` is the update's affected row count and `row_exists` is
    /// whether the target row still exists, which is what distinguishes
    /// [`SoftDeleteResult::AlreadyDeleted`] from
    /// [`SoftDeleteResult::NotFound`].
    pub fn classify_update(
        rows_affected: u64,
        row_exists: bool,
        batch_id: Uuid,
    ) -> SoftDeleteResult {
        if rows_affected > 0 {
            SoftDeleteResult::Deleted { batch_id }
        } else if row_exists {
            SoftDeleteResult::AlreadyDeleted
        } else {
            SoftDeleteResult::NotFound
        }
    }

    pub async fn change_single(
        pool: &PgPool,
        id: Uuid,
        query: &'static str,
    ) -> Result<u64, sqlx::Error> {
        let mut tx = pool.begin().await?;
        let rows = change_single_in_tx(&mut tx, id, query).await?;
        tx.commit().await?;
        Ok(rows)
    }

    pub async fn change_single_in_tx(
        conn: &mut PgConnection,
        id: Uuid,
        query: &'static str,
    ) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(query)
            .bind(id.into_inner())
            .execute(conn)
            .await?;
        Ok(result.rows_affected())
    }
}

// ============================================================================
// Macros
// ============================================================================

/// Generates a [`SoftDeletable`] implementation for a simple single-table entity.
///
/// This macro creates an implementation that updates a single row in the specified
/// table, setting `deleted_at` and `delete_batch_id`. When the update matches no
/// row, the generated implementation checks whether the row still exists so
/// callers can tell an already-deleted row from a missing one.
///
/// All crate paths are hygienic (`$crate::`), so the consuming crate does not
/// need to depend on `sqlx`, `async-trait`, or `uuid` directly.
///
/// # Example
///
/// ```ignore
/// pub struct SummaryItem;
/// impl_soft_deletable!(SummaryItem, "content.summary_item");
///
/// // Now you can use:
/// let result = soft_delete::<SummaryItem>(&pool, id).await?;
/// let (count, batch_id) = batch_soft_delete::<SummaryItem>(&pool, &ids).await?;
/// ```
#[macro_export]
macro_rules! impl_soft_deletable {
    ($type:ty, $table:literal) => {
        #[$crate::soft_delete::__async_trait::async_trait]
        impl $crate::soft_delete::SoftDeletable for $type {
            async fn soft_delete_in_tx(
                tx: &mut $crate::soft_delete::__sqlx::Transaction<
                    '_,
                    $crate::soft_delete::__sqlx::Postgres,
                >,
                id: $crate::soft_delete::Uuid,
                batch_id: $crate::soft_delete::Uuid,
            ) -> ::core::result::Result<
                $crate::soft_delete::SoftDeleteResult,
                $crate::soft_delete::__sqlx::Error,
            > {
                let result = $crate::soft_delete::__sqlx::query(::core::concat!(
                    "UPDATE ",
                    $table,
                    " SET deleted_at = NOW(), delete_batch_id = $2 WHERE id = $1 AND deleted_at IS NULL"
                ))
                .bind(id.into_inner())
                .bind(batch_id.into_inner())
                .execute(&mut **tx)
                .await?;

                let rows_affected = result.rows_affected();
                if rows_affected > 0 {
                    return ::core::result::Result::Ok(
                        $crate::soft_delete::SoftDeleteResult::Deleted { batch_id },
                    );
                }

                let row_exists: bool = $crate::soft_delete::__sqlx::query_scalar(::core::concat!(
                    "SELECT EXISTS(SELECT 1 FROM ",
                    $table,
                    " WHERE id = $1)"
                ))
                .bind(id.into_inner())
                .fetch_one(&mut **tx)
                .await?;

                ::core::result::Result::Ok($crate::soft_delete::__private::classify_update(
                    rows_affected,
                    row_exists,
                    batch_id,
                ))
            }
        }
    };
}

// ============================================================================
// Legacy Macros for single-table operations
// ============================================================================

#[doc(hidden)]
#[macro_export]
macro_rules! __impl_single_transition {
    ($fn_name:ident, $query:expr, $summary:literal) => {
        $crate::soft_delete::__paste! {
            pub async fn $fn_name(
                pool: &$crate::soft_delete::__sqlx::PgPool,
                id: $crate::soft_delete::Uuid,
            ) -> ::core::result::Result<u64, $crate::soft_delete::__sqlx::Error> {
                $crate::soft_delete::__private::change_single(pool, id, $query).await
            }

            #[doc = $summary]
            ///
            /// Row locks last until the caller's transaction ends.
            ///
            /// # Errors
            ///
            /// Returns a database error if the statement fails.
            pub async fn [<$fn_name _in_tx>](
                conn: &mut $crate::soft_delete::__sqlx::PgConnection,
                id: $crate::soft_delete::Uuid,
            ) -> ::core::result::Result<u64, $crate::soft_delete::__sqlx::Error> {
                $crate::soft_delete::__private::change_single_in_tx(conn, id, $query).await
            }
        }
    };
}

/// Generates pool and transaction functions to restore a single soft-deleted row by ID.
///
/// The generated function clears `deleted_at` and `delete_batch_id` for the row
/// where `id` matches and `deleted_at IS NOT NULL`. Crate paths are hygienic.
///
/// # Example
///
/// ```ignore
/// impl_restore_single!(restore_summary, "content.summary_item");
///
/// // Generates:
/// // pub async fn restore_summary(pool: &sqlx::PgPool, id: Uuid) -> Result<u64, sqlx::Error>
/// // pub async fn restore_summary_in_tx(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<u64, sqlx::Error>
/// ```
#[macro_export]
macro_rules! impl_restore_single {
    ($fn_name:ident, $table:literal) => {
        $crate::__impl_single_transition!(
            $fn_name,
            ::core::concat!(
                "UPDATE ",
                $table,
                " SET deleted_at = NULL, delete_batch_id = NULL WHERE id = $1 AND deleted_at IS NOT NULL"
            ),
            "Restore a soft-deleted row within an existing transaction."
        );
    };
}

/// Generates pool and transaction functions to permanently delete a soft-deleted row by ID.
///
/// The generated function deletes the row where `id` matches and `deleted_at IS NOT NULL`.
/// This ensures only already-soft-deleted rows can be purged. Crate paths are hygienic.
///
/// # Example
///
/// ```ignore
/// impl_purge_single!(purge_summary, "content.summary_item");
///
/// // Generates:
/// // pub async fn purge_summary(pool: &sqlx::PgPool, id: Uuid) -> Result<u64, sqlx::Error>
/// // pub async fn purge_summary_in_tx(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<u64, sqlx::Error>
/// ```
#[macro_export]
macro_rules! impl_purge_single {
    ($fn_name:ident, $table:literal) => {
        $crate::__impl_single_transition!(
            $fn_name,
            ::core::concat!(
                "DELETE FROM ",
                $table,
                " WHERE id = $1 AND deleted_at IS NOT NULL"
            ),
            "Purge a soft-deleted row within an existing transaction."
        );
    };
}

#[cfg(test)]
#[path = "tests/lib_tests.rs"]
mod tests;
