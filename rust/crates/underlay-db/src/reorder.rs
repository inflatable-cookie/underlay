//! Transactional weight-based reordering for admin list endpoints.
//!
//! Canonical contract: clients submit the complete ordered id list for a
//! scope; the server diffs against the current set inside one transaction
//! and either rewrites weights in a single statement or returns a
//! [`ReorderConflict`] describing the set difference. Membership writers
//! take the same transaction lock with [`lock_reorder_scope_in_tx`], or
//! [`lock_reorder_scopes_in_tx`] when one write touches several parents. HTTP
//! handlers can use [`ReorderConflict::into_recovery_context`] for the 409
//! response consumed by the TypeScript recovery helper.
//!
//! Replaces per-row UPDATE loops, which are non-transactional and corrupt
//! weights on partial failure.

use std::collections::HashSet;

use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

use crate::identifiers::{QualifiedTableName, SqlIdentifier};

/// The submitted id set does not match the persisted set in the target scope.
///
/// Field names reflect the **submitted list relative to the persisted set**
/// (`submitted - persisted` and `persisted - submitted`), not concurrent server
/// mutations:
/// - `added_ids`: ids present in the client's submission that are not in the
///   persisted set (for example, items deleted on the server concurrently).
/// - `removed_ids`: ids present in the persisted set that are missing from the
///   client's submission (for example, items created on the server concurrently).
///
/// Use [`Self::into_recovery_context`] for the HTTP response payload.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReorderConflict {
    /// Ids present in the submission but not in the persisted set (`submitted - persisted`).
    pub added_ids: Vec<Uuid>,
    /// Ids present in the persisted set but missing from the submission (`persisted - submitted`).
    pub removed_ids: Vec<Uuid>,
}

impl ReorderConflict {
    /// Convert to the context payload for an HTTP 409 reorder conflict.
    pub fn into_recovery_context(self) -> ReorderConflictContext {
        ReorderConflictContext {
            added_ids: self.removed_ids,
            removed_ids: self.added_ids,
        }
    }
}

/// Server-side membership changes for the TypeScript reorder recovery helper.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReorderConflictContext {
    /// Persisted ids missing from the submission.
    pub added_ids: Vec<Uuid>,
    /// Submitted ids missing from the persisted set.
    pub removed_ids: Vec<Uuid>,
}

impl std::fmt::Display for ReorderConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "reorder set changed: {} added, {} removed",
            self.added_ids.len(),
            self.removed_ids.len()
        )
    }
}

impl std::error::Error for ReorderConflict {}

/// Errors from [`reorder_scoped`].
#[derive(Debug, thiserror::Error)]
pub enum ReorderError {
    #[error(transparent)]
    Conflict(#[from] ReorderConflict),
    #[error("reorder submission contains duplicate ids")]
    DuplicateIds,
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Optional scoping for a reorder: a parent column and value (e.g.
/// `pathway_id = $x`) plus an optional soft-delete column to exclude
/// (`deleted_at IS NULL`).
#[derive(Debug, Clone, Copy)]
pub struct ReorderScope<'a> {
    pub parent_column: Option<(&'a SqlIdentifier, Uuid)>,
    pub not_deleted_column: Option<&'a SqlIdentifier>,
}

impl<'a> ReorderScope<'a> {
    pub fn none() -> Self {
        Self {
            parent_column: None,
            not_deleted_column: None,
        }
    }

    pub fn parent(column: &'a SqlIdentifier, value: Uuid) -> Self {
        Self {
            parent_column: Some((column, value)),
            not_deleted_column: None,
        }
    }

    pub fn exclude_deleted(mut self, column: &'a SqlIdentifier) -> Self {
        self.not_deleted_column = Some(column);
        self
    }
}

/// Coordinate a collection membership change with [`reorder_scoped_in_tx`].
///
/// Call inside a SQLx transaction before reading or changing membership, and
/// use the same transaction for the write. The lock lasts until commit or
/// rollback. Use `READ COMMITTED` so the membership query sees changes committed
/// by the previous lock holder.
///
/// A scope with a parent locks that parent column and value. A scope without a
/// parent locks the whole table, including all parent scopes. The soft-delete
/// filter shares the same lock with its unfiltered scope. For a move between
/// parents, lock both scopes in a consistent order before changing either; a
/// write that touches several parents at once should use
/// [`lock_reorder_scopes_in_tx`] instead of locking scopes one by one.
///
/// # Errors
///
/// Returns an error if the connection is outside a SQLx transaction, the table
/// cannot be resolved, or PostgreSQL cannot acquire the lock.
pub async fn lock_reorder_scope_in_tx(
    conn: &mut PgConnection,
    table: &QualifiedTableName,
    scope: ReorderScope<'_>,
) -> Result<(), sqlx::Error> {
    ensure_in_transaction(conn)?;

    // Resolve the relation on this connection so equivalent qualified and
    // unqualified names lock the same table. The two-integer advisory lock
    // namespace is independent of the bigint namespace used for parent locks.
    let table = table.quoted();
    if let Some((parent_column, parent_id)) = scope.parent_column {
        lock_table_shared(conn, &table).await?;
        lock_parent_scope(conn, &table, parent_column.as_str(), parent_id).await?;
    } else {
        lock_table_exclusive(conn, &table).await?;
    }
    Ok(())
}

/// Coordinate a membership change that touches several parent scopes at once,
/// such as a batch or cascade writer, with [`reorder_scoped_in_tx`].
///
/// Takes the shared table lock once, then locks each distinct parent under
/// `parent_column` in sorted UUID order. Sorting makes overlapping batches
/// acquire their parents in the same order whatever order the caller lists
/// them in, so two batches cannot deadlock against each other, and it avoids
/// falling back to the whole-table lock for writes that know their parents.
/// Duplicate parents are locked once. An empty `parents` list takes only the
/// shared table lock and locks no parent scope.
///
/// Call inside a SQLx transaction before reading or changing membership, and
/// use the same transaction for the write. The locks last until commit or
/// rollback. Use `READ COMMITTED` so the membership query sees changes
/// committed by the previous lock holder.
///
/// # Errors
///
/// Returns an error if the connection is outside a SQLx transaction, the table
/// cannot be resolved, or PostgreSQL cannot acquire the lock.
pub async fn lock_reorder_scopes_in_tx(
    conn: &mut PgConnection,
    table: &QualifiedTableName,
    parent_column: &SqlIdentifier,
    parents: &[Uuid],
) -> Result<(), sqlx::Error> {
    ensure_in_transaction(conn)?;

    let table = table.quoted();
    lock_table_shared(conn, &table).await?;
    for parent_id in sorted_distinct_parents(parents) {
        lock_parent_scope(conn, &table, parent_column.as_str(), parent_id).await?;
    }
    Ok(())
}

/// The two-integer advisory lock namespace for the table lock, independent of
/// the bigint namespace used for parent locks.
const TABLE_LOCK_NAMESPACE: i32 = i32::from_be_bytes(*b"ULRO");

/// The membership read must see rows committed by the previous lock holder, so
/// the pool path does not inherit the database's default isolation level.
const READ_COMMITTED_BEGIN: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

fn ensure_in_transaction(conn: &PgConnection) -> Result<(), sqlx::Error> {
    if conn.is_in_transaction() {
        Ok(())
    } else {
        Err(sqlx::Error::InvalidArgument(
            "reorder scope lock requires an open SQLx transaction".into(),
        ))
    }
}

async fn lock_table_shared(conn: &mut PgConnection, table: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1, $2::regclass::oid::integer)")
        .bind(TABLE_LOCK_NAMESPACE)
        .bind(table)
        .execute(conn)
        .await?;
    Ok(())
}

async fn lock_table_exclusive(conn: &mut PgConnection, table: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1, $2::regclass::oid::integer)")
        .bind(TABLE_LOCK_NAMESPACE)
        .bind(table)
        .execute(conn)
        .await?;
    Ok(())
}

async fn lock_parent_scope(
    conn: &mut PgConnection,
    table: &str,
    parent_column: &str,
    parent_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(
            jsonb_build_array('underlay.reorder'::text, $1::regclass::oid, $2::text, $3::uuid)::text, 0
        ))",
    )
    .bind(table)
    .bind(parent_column)
    .bind(parent_id)
    .execute(conn)
    .await?;
    Ok(())
}

fn sorted_distinct_parents(parents: &[Uuid]) -> Vec<Uuid> {
    let mut sorted = parents.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    sorted
}

/// Reorder the weight column of a table within a scope, transactionally.
///
/// - Locks the scope and current set, then diffs it against `ordered_ids`.
/// - On set mismatch returns [`ReorderError::Conflict`] (no writes).
/// - On match rewrites weights to 1..=N in a single `UPDATE ... FROM
///   unnest ... WITH ORDINALITY` statement.
///
/// Identifiers must come through [`QualifiedTableName`]/[`SqlIdentifier`],
/// so table and column names are validated, never interpolated raw.
///
/// The transaction runs at Read Committed whatever the database default is,
/// so the membership read sees changes committed by the previous lock holder
/// instead of a stale snapshot under a stricter default.
///
/// Returns the number of rows updated.
pub async fn reorder_scoped(
    pool: &PgPool,
    table: &QualifiedTableName,
    id_column: &SqlIdentifier,
    weight_column: &SqlIdentifier,
    scope: ReorderScope<'_>,
    ordered_ids: &[Uuid],
) -> Result<u64, ReorderError> {
    let submitted = unique_ids(ordered_ids)?;
    let mut tx = pool.begin_with(READ_COMMITTED_BEGIN).await?;
    let rows = reorder_validated_in_tx(
        &mut tx,
        table,
        id_column,
        weight_column,
        scope,
        ordered_ids,
        submitted,
    )
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// Reorder the weight column of a table within the caller's transaction.
///
/// The scope and current set are locked even when the submission conflicts.
/// Locks last until the caller's transaction ends. Use `READ COMMITTED` and
/// coordinate membership writers with [`lock_reorder_scope_in_tx`].
///
/// # Errors
///
/// Returns the same errors as [`reorder_scoped`].
pub async fn reorder_scoped_in_tx(
    conn: &mut PgConnection,
    table: &QualifiedTableName,
    id_column: &SqlIdentifier,
    weight_column: &SqlIdentifier,
    scope: ReorderScope<'_>,
    ordered_ids: &[Uuid],
) -> Result<u64, ReorderError> {
    let submitted = unique_ids(ordered_ids)?;
    reorder_validated_in_tx(
        conn,
        table,
        id_column,
        weight_column,
        scope,
        ordered_ids,
        submitted,
    )
    .await
}

fn unique_ids(ordered_ids: &[Uuid]) -> Result<HashSet<Uuid>, ReorderError> {
    let mut submitted = HashSet::with_capacity(ordered_ids.len());
    if ordered_ids.iter().any(|id| !submitted.insert(*id)) {
        return Err(ReorderError::DuplicateIds);
    }
    Ok(submitted)
}

async fn reorder_validated_in_tx(
    conn: &mut PgConnection,
    table: &QualifiedTableName,
    id_column: &SqlIdentifier,
    weight_column: &SqlIdentifier,
    scope: ReorderScope<'_>,
    ordered_ids: &[Uuid],
    submitted: HashSet<Uuid>,
) -> Result<u64, ReorderError> {
    lock_reorder_scope_in_tx(conn, table, scope).await?;

    let table_q = table.quoted();
    let id_q = id_column.quoted();
    let weight_q = weight_column.quoted();

    let scope_sql = build_scope_sql(&table_q, scope);
    let where_sql = if scope_sql.is_empty() {
        String::new()
    } else {
        format!("WHERE {scope_sql}")
    };
    let and_scope_sql = if scope_sql.is_empty() {
        String::new()
    } else {
        format!("AND {scope_sql}")
    };

    // Keep existing rows stable until the weight rewrite finishes.
    let select_sql = format!(
        "SELECT {id_q} FROM {table_q} {where_sql} ORDER BY {weight_q} ASC, {id_q} ASC FOR UPDATE"
    );
    let current: Vec<Uuid> = if let Some((_, parent_value)) = scope.parent_column {
        sqlx::query_scalar(sqlx::AssertSqlSafe(select_sql))
            .bind(parent_value)
            .fetch_all(&mut *conn)
            .await?
    } else {
        sqlx::query_scalar(sqlx::AssertSqlSafe(select_sql))
            .fetch_all(&mut *conn)
            .await?
    };

    let persisted: HashSet<Uuid> = current.into_iter().collect();

    if submitted != persisted {
        let mut added_ids: Vec<Uuid> = submitted.difference(&persisted).copied().collect();
        let mut removed_ids: Vec<Uuid> = persisted.difference(&submitted).copied().collect();
        added_ids.sort();
        removed_ids.sort();
        return Err(ReorderError::Conflict(ReorderConflict {
            added_ids,
            removed_ids,
        }));
    }

    let rows = if ordered_ids.is_empty() {
        0
    } else {
        let result = if let Some((_, parent_value)) = scope.parent_column {
            // Scoped: $1 = parent value, $2 = ordered ids.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table_q} SET {weight_q} = u.ord \
                 FROM (SELECT * FROM unnest($2::uuid[]) WITH ORDINALITY) AS u(id, ord) \
                 WHERE {table_q}.{id_q} = u.id AND {scope_sql}"
            )))
            .bind(parent_value)
            .bind(ordered_ids)
            .execute(conn)
            .await?
        } else {
            // Unscoped: $1 = ordered ids.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table_q} SET {weight_q} = u.ord \
                 FROM (SELECT * FROM unnest($1::uuid[]) WITH ORDINALITY) AS u(id, ord) \
                 WHERE {table_q}.{id_q} = u.id {and_scope_sql}"
            )))
            .bind(ordered_ids)
            .execute(conn)
            .await?
        };
        result.rows_affected()
    };

    Ok(rows)
}

fn build_scope_sql(table_q: &str, scope: ReorderScope<'_>) -> String {
    let mut clauses = Vec::new();
    if let Some((col, _)) = scope.parent_column {
        clauses.push(format!("{table_q}.{} = $1", col.quoted()));
    }
    if let Some(col) = scope.not_deleted_column {
        clauses.push(format!("{table_q}.{} IS NULL", col.quoted()));
    }
    clauses.join(" AND ")
}

#[cfg(test)]
#[path = "tests/reorder_tests.rs"]
mod tests;
