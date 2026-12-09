//! Postgres storage for short-lived authentication state.

use chrono::{Duration, Utc};
use serde::{de::DeserializeOwned, Serialize};
use sqlx::{PgConnection, Row};

use underlay_core::{RawUuid, Uuid};
use underlay_db::QualifiedTableName;

const DEFAULT_AUTH_STATE_TABLE: &str = "auth.auth_state";

fn validate_table_name(table: &str) -> Result<QualifiedTableName, AuthStateError> {
    QualifiedTableName::parse(table)
        .map_err(|_| AuthStateError::InvalidTableName(table.to_string()))
}

#[derive(Debug, Clone)]
pub struct AuthStateStore {
    pool: sqlx::PgPool,
    table: QualifiedTableName,
}

impl AuthStateStore {
    /// Create a store using the default `auth.auth_state` table.
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool,
            table: QualifiedTableName::parse(DEFAULT_AUTH_STATE_TABLE)
                .expect("default auth state table name is a valid SQL identifier"),
        }
    }

    /// Create a store with a custom (schema-qualified) table name, for
    /// consumers whose auth-state table does not live in the `auth` schema.
    ///
    /// The name is validated and quoted via [`QualifiedTableName`].
    pub fn with_table(
        pool: sqlx::PgPool,
        table: impl Into<String>,
    ) -> Result<Self, AuthStateError> {
        let table = validate_table_name(&table.into())?;
        Ok(Self { pool, table })
    }

    /// Create a short-lived auth state row.
    ///
    /// This stores state in `auth.auth_state` with a PostgreSQL-generated random
    /// UUIDv4 (`gen_random_uuid()`) and returns the generated handle.
    pub async fn create(
        &self,
        user_id: Option<Uuid>,
        state_type: &str,
        state: serde_json::Value,
        ttl: Duration,
    ) -> Result<Uuid, AuthStateError> {
        let mut tx = self.pool.begin().await.map_err(AuthStateError::Db)?;
        let result = self
            .create_in_tx(&mut tx, user_id, state_type, state, ttl)
            .await?;
        tx.commit().await.map_err(AuthStateError::Db)?;
        Ok(result)
    }

    /// Create a short-lived auth state row within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns a database error if the row cannot be created.
    pub async fn create_in_tx(
        &self,
        conn: &mut PgConnection,
        user_id: Option<Uuid>,
        state_type: &str,
        state: serde_json::Value,
        ttl: Duration,
    ) -> Result<Uuid, AuthStateError> {
        let now = Utc::now();
        let expires_at = now + ttl;

        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            r#"
            INSERT INTO {} (id, user_id, state_type, state, created_at, expires_at)
            VALUES (gen_random_uuid(), $1, $2, $3, $4, $5)
            RETURNING id
            "#,
            self.table.quoted()
        )))
        .bind(user_id.map(|u| u.into_inner()))
        .bind(state_type)
        .bind(state)
        .bind(now)
        .bind(expires_at)
        .fetch_one(conn)
        .await
        .map_err(AuthStateError::Db)?;

        let id = row
            .try_get::<RawUuid, _>("id")
            .map_err(AuthStateError::Db)?;

        Ok(Uuid::from(id))
    }

    pub async fn create_user<T: Serialize>(
        &self,
        user_id: Uuid,
        state_type: &str,
        state: T,
        ttl: Duration,
    ) -> Result<Uuid, AuthStateError> {
        let state = serde_json::to_value(state).map_err(AuthStateError::Encode)?;
        self.create(Some(user_id), state_type, state, ttl).await
    }

    /// Create user-bound auth state within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns an error if encoding or inserting the state fails.
    pub async fn create_user_in_tx<T: Serialize>(
        &self,
        conn: &mut PgConnection,
        user_id: Uuid,
        state_type: &str,
        state: T,
        ttl: Duration,
    ) -> Result<Uuid, AuthStateError> {
        let state = serde_json::to_value(state).map_err(AuthStateError::Encode)?;
        self.create_in_tx(conn, Some(user_id), state_type, state, ttl)
            .await
    }

    pub async fn create_public<T: Serialize>(
        &self,
        state_type: &str,
        state: T,
        ttl: Duration,
    ) -> Result<Uuid, AuthStateError> {
        let state = serde_json::to_value(state).map_err(AuthStateError::Encode)?;
        self.create(None, state_type, state, ttl).await
    }

    /// Create public auth state within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns an error if encoding or inserting the state fails.
    pub async fn create_public_in_tx<T: Serialize>(
        &self,
        conn: &mut PgConnection,
        state_type: &str,
        state: T,
        ttl: Duration,
    ) -> Result<Uuid, AuthStateError> {
        let state = serde_json::to_value(state).map_err(AuthStateError::Encode)?;
        self.create_in_tx(conn, None, state_type, state, ttl).await
    }

    pub async fn load(
        &self,
        state_id: Uuid,
        user_id: Option<Uuid>,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        let now = Utc::now();

        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            r#"
            SELECT state
            FROM {}
            WHERE id = $1 AND user_id IS NOT DISTINCT FROM $2 AND state_type = $3 AND expires_at > $4
            "#,
            self.table.quoted()
        )))
        .bind(state_id.into_inner())
        .bind(user_id.map(|u| u.into_inner()))
        .bind(state_type)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(AuthStateError::Db)?;

        row.map(|r| {
            r.try_get::<serde_json::Value, _>("state")
                .map_err(AuthStateError::Db)
        })
        .transpose()
    }

    pub async fn load_user(
        &self,
        state_id: Uuid,
        user_id: Uuid,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        self.load(state_id, Some(user_id), state_type).await
    }

    pub async fn load_public(
        &self,
        state_id: Uuid,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        self.load(state_id, None, state_type).await
    }

    pub async fn update_public(
        &self,
        state_id: Uuid,
        state_type: &str,
        state: serde_json::Value,
    ) -> Result<(), AuthStateError> {
        let mut tx = self.pool.begin().await.map_err(AuthStateError::Db)?;
        self.update_public_in_tx(&mut tx, state_id, state_type, state)
            .await?;
        tx.commit().await.map_err(AuthStateError::Db)?;
        Ok(())
    }

    /// Update unexpired public auth state within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns an error if the state is invalid, expired, or the update fails.
    pub async fn update_public_in_tx(
        &self,
        conn: &mut PgConnection,
        state_id: Uuid,
        state_type: &str,
        state: serde_json::Value,
    ) -> Result<(), AuthStateError> {
        let now = Utc::now();

        let result = sqlx::query(sqlx::AssertSqlSafe(format!(
            r#"
            UPDATE {}
            SET state = $3
            WHERE id = $1 AND user_id IS NULL AND state_type = $2 AND expires_at > $4
            "#,
            self.table.quoted()
        )))
        .bind(state_id.into_inner())
        .bind(state_type)
        .bind(state)
        .bind(now)
        .execute(conn)
        .await
        .map_err(AuthStateError::Db)?;

        if result.rows_affected() == 0 {
            return Err(AuthStateError::InvalidOrExpired);
        }

        Ok(())
    }

    pub async fn delete(&self, state_id: Uuid) -> Result<(), AuthStateError> {
        let mut tx = self.pool.begin().await.map_err(AuthStateError::Db)?;
        self.delete_in_tx(&mut tx, state_id).await?;
        tx.commit().await.map_err(AuthStateError::Db)?;
        Ok(())
    }

    /// Delete auth state within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns a database error if the deletion fails.
    pub async fn delete_in_tx(
        &self,
        conn: &mut PgConnection,
        state_id: Uuid,
    ) -> Result<(), AuthStateError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            r#"
            DELETE FROM {}
            WHERE id = $1
            "#,
            self.table.quoted()
        )))
        .bind(state_id.into_inner())
        .execute(conn)
        .await
        .map_err(AuthStateError::Db)?;

        Ok(())
    }

    /// Delete expired rows from this store's table and return the number removed.
    ///
    /// # Errors
    ///
    /// Returns a database error if the deletion fails.
    pub async fn purge_expired(&self) -> Result<u64, AuthStateError> {
        let result = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {} WHERE expires_at <= $1",
            self.table.quoted()
        )))
        .bind(Utc::now())
        .execute(&self.pool)
        .await
        .map_err(AuthStateError::Db)?;

        Ok(result.rows_affected())
    }

    pub async fn consume(
        &self,
        state_id: Uuid,
        user_id: Option<Uuid>,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        let mut tx = self.pool.begin().await.map_err(AuthStateError::Db)?;
        let result = self
            .consume_in_tx(&mut tx, state_id, user_id, state_type)
            .await?;
        tx.commit().await.map_err(AuthStateError::Db)?;
        Ok(result)
    }

    /// Consume unexpired matching auth state within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns a database error if the state cannot be read or deleted.
    pub async fn consume_in_tx(
        &self,
        conn: &mut PgConnection,
        state_id: Uuid,
        user_id: Option<Uuid>,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        let now = Utc::now();

        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            r#"
            DELETE FROM {}
            WHERE id = $1 AND user_id IS NOT DISTINCT FROM $2 AND state_type = $3 AND expires_at > $4
            RETURNING state
            "#,
            self.table.quoted()
        )))
        .bind(state_id.into_inner())
        .bind(user_id.map(|u| u.into_inner()))
        .bind(state_type)
        .bind(now)
        .fetch_optional(conn)
        .await
        .map_err(AuthStateError::Db)?;

        row.map(|r| {
            r.try_get::<serde_json::Value, _>("state")
                .map_err(AuthStateError::Db)
        })
        .transpose()
    }

    pub async fn consume_public(
        &self,
        state_id: Uuid,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        self.consume(state_id, None, state_type).await
    }

    /// Consume public auth state within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns a database error if the state cannot be read or deleted.
    pub async fn consume_public_in_tx(
        &self,
        conn: &mut PgConnection,
        state_id: Uuid,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        self.consume_in_tx(conn, state_id, None, state_type).await
    }

    pub async fn consume_user(
        &self,
        state_id: Uuid,
        user_id: Uuid,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        self.consume(state_id, Some(user_id), state_type).await
    }

    /// Consume user-bound auth state within an existing transaction.
    ///
    /// Row locks last until the caller's transaction ends.
    ///
    /// # Errors
    ///
    /// Returns a database error if the state cannot be read or deleted.
    pub async fn consume_user_in_tx(
        &self,
        conn: &mut PgConnection,
        state_id: Uuid,
        user_id: Uuid,
        state_type: &str,
    ) -> Result<Option<serde_json::Value>, AuthStateError> {
        self.consume_in_tx(conn, state_id, Some(user_id), state_type)
            .await
    }

    pub async fn consume_public_typed<T: DeserializeOwned>(
        &self,
        state_id: Uuid,
        state_type: &str,
    ) -> Result<Option<T>, AuthStateError> {
        let Some(value) = self.consume_public(state_id, state_type).await? else {
            return Ok(None);
        };

        let parsed = serde_json::from_value(value).map_err(AuthStateError::Decode)?;
        Ok(Some(parsed))
    }

    pub async fn load_public_typed<T: DeserializeOwned>(
        &self,
        state_id: Uuid,
        state_type: &str,
    ) -> Result<Option<T>, AuthStateError> {
        let Some(value) = self.load_public(state_id, state_type).await? else {
            return Ok(None);
        };

        let parsed = serde_json::from_value(value).map_err(AuthStateError::Decode)?;
        Ok(Some(parsed))
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AuthStateError {
    #[error("invalid or expired auth state")]
    InvalidOrExpired,
    #[error("failed to encode auth state")]
    Encode(#[source] serde_json::Error),
    #[error("failed to decode auth state")]
    Decode(#[source] serde_json::Error),
    #[error("database error")]
    Db(#[source] sqlx::Error),
    #[error("invalid auth-state table name: {0}")]
    InvalidTableName(String),
}

#[cfg(test)]
#[path = "tests/integration.rs"]
mod integration;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_name_validation_accepts_safe_and_rejects_unsafe() {
        assert!(validate_table_name("auth.auth_state").is_ok());
        assert!(validate_table_name("accounts.auth_state").is_ok());
        for bad in [
            "auth state",
            "auth_state; DROP TABLE x",
            "",
            "auth_state--",
            "s'",
        ] {
            assert!(
                validate_table_name(bad).is_err(),
                "expected {bad:?} rejected"
            );
        }
    }
}
