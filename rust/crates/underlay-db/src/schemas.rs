use std::borrow::Borrow;

use crate::{DbPool, IdentifierError, SqlIdentifier};

#[derive(Debug, Clone, Copy)]
pub struct DestructiveGuard {
    allowed: bool,
}

impl DestructiveGuard {
    pub fn disallow() -> Self {
        Self { allowed: false }
    }

    pub fn allow() -> Self {
        Self { allowed: true }
    }

    pub fn is_allowed(&self) -> bool {
        self.allowed
    }
}

/// Validate a Postgres schema identifier.
pub fn validate_schema_name(schema: &str) -> bool {
    SqlIdentifier::parse(schema).is_ok()
}

/// Parse a Postgres schema identifier into the shared typed SQL identifier.
pub fn parse_schema_name(schema: &str) -> Result<SqlIdentifier, IdentifierError> {
    SqlIdentifier::parse(schema)
}

/// Drop typed schema identifiers (CASCADE) in a safe, guarded way.
///
/// The whole batch runs in one transaction: if any statement fails, no schema
/// in the batch is dropped.
///
/// This helper is intended for local/dev reset tooling.
pub async fn drop_schema_identifiers<S, I>(
    pool: &DbPool,
    guard: DestructiveGuard,
    schemas: I,
) -> Result<(), sqlx::Error>
where
    I: IntoIterator<Item = S>,
    S: Borrow<SqlIdentifier>,
{
    ensure_allowed(guard)?;
    let schemas: Vec<SqlIdentifier> = schemas
        .into_iter()
        .map(|schema| schema.borrow().clone())
        .collect();
    drop_schema_batch(pool, &schemas).await
}

fn ensure_allowed(guard: DestructiveGuard) -> Result<(), sqlx::Error> {
    if guard.is_allowed() {
        Ok(())
    } else {
        Err(sqlx::Error::Protocol(
            "destructive operations are not allowed".into(),
        ))
    }
}

async fn drop_schema_batch(pool: &DbPool, schemas: &[SqlIdentifier]) -> Result<(), sqlx::Error> {
    if schemas.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for schema in schemas {
        let sql = format!("DROP SCHEMA IF EXISTS {} CASCADE", schema.quoted());
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

/// Drop schemas (CASCADE) in a safe, guarded way.
///
/// Every name is validated before any DDL runs, and the batch runs in one
/// transaction: an invalid name or a failing statement leaves all schemas in
/// place.
///
/// This helper is intended for local/dev reset tooling.
pub async fn drop_schemas<S, I>(
    pool: &DbPool,
    guard: DestructiveGuard,
    schemas: I,
) -> Result<(), sqlx::Error>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    ensure_allowed(guard)?;
    let schemas = schemas
        .into_iter()
        .map(|schema| {
            parse_schema_name(schema.as_ref())
                .map_err(|err| sqlx::Error::Protocol(format!("invalid schema name: {err}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    drop_schema_batch(pool, &schemas).await
}

#[cfg(test)]
#[path = "tests/schemas_tests.rs"]
mod tests;
