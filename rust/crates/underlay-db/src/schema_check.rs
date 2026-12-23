//! Compare a schema in the database with what its migrations should leave.

use std::collections::HashSet;

use sqlx::PgConnection;

const CATALOG: &str = include_str!("schema_check.sql");

/// Describe every table, column, constraint, index and trigger in a schema, one
/// line each, sorted.
///
/// An unvalidated constraint, an invalid index and a disabled trigger protect
/// nothing, so they are left out.
///
/// # Errors
///
/// The catalogue could not be read.
pub async fn describe_schema(
    conn: &mut PgConnection,
    schema: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let mut lines: Vec<String> = sqlx::query_scalar(CATALOG)
        .bind(schema)
        .fetch_all(conn)
        .await?;
    lines.sort();
    Ok(lines)
}

/// Which of the `expected` lines the database does not have. Reads only.
///
/// Extra columns and indexes are fine, so an older build still starts after a
/// newer migration. Rules are matched by name and index conditions by presence.
/// Their text is not compared, because Postgres may print it differently after
/// an upgrade.
///
/// # Errors
///
/// The catalogue could not be read.
pub async fn missing_from_schema(
    conn: &mut PgConnection,
    schema: &str,
    expected: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let found: HashSet<String> = describe_schema(conn, schema).await?.into_iter().collect();
    Ok(expected
        .lines()
        .filter(|line| !found.contains(*line))
        .map(str::to_owned)
        .collect())
}
