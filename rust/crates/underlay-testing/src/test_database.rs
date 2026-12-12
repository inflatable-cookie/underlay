use std::sync::Arc;

use sha2::{Digest, Sha256};
use sqlx::migrate::{MigrateError, Migrator};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use underlay_db::SqlIdentifier;
use uuid::Uuid;

use crate::test_db::{start_postgres, BlockingHandle, TEST_DATABASE_URL_ENV};

const TEMPLATE_PREFIX: &str = "underlay_template_";
const TEMPLATE_DIGEST_LEN: usize = 40;
const MAINTENANCE_DATABASE: &str = "postgres";

/// A Postgres server shared by a suite that needs per-test database isolation.
///
/// Use one server per suite in Docker mode. The last server or database handle
/// to drop removes the container. External servers retain their templates until
/// [`Self::clear_templates`] is called.
#[derive(Clone)]
pub struct TestDbServer {
    options: PgConnectOptions,
    _container: Option<Arc<BlockingHandle>>,
}

impl TestDbServer {
    /// Use `UNDERLAY_TEST_DATABASE_URL` when set, or start a Docker container.
    ///
    /// # Panics
    ///
    /// Panics if container mode is selected and Docker or Postgres fails to start.
    pub async fn new() -> Result<Self, sqlx::Error> {
        match std::env::var(TEST_DATABASE_URL_ENV) {
            Ok(url) if !url.trim().is_empty() => Self::from_url(&url),
            _ => Self::start_container().await,
        }
    }

    /// Use a disposable external Postgres server. The URL's database is
    /// replaced with `postgres`, the maintenance database. Connect directly
    /// with a role that can create databases and run the suite's migrations.
    pub fn from_url(url: &str) -> Result<Self, sqlx::Error> {
        Ok(Self {
            options: url
                .parse::<PgConnectOptions>()?
                .database(MAINTENANCE_DATABASE),
            _container: None,
        })
    }

    async fn start_container() -> Result<Self, sqlx::Error> {
        let (url, container) = start_postgres().await;
        let mut server = Self::from_url(&url)?;
        server._container = Some(Arc::new(container));
        Ok(server)
    }

    /// Create a fresh database with the given migrations already applied.
    ///
    /// The first call for a migration fingerprint builds the template from
    /// `template0`. Each clone starts with the template's schemas, data and
    /// migration history. PostgreSQL applies the role and server defaults to
    /// new databases, so configure any database-level settings on the clone.
    pub async fn create_database(&self, migrator: &Migrator) -> Result<TestDatabase, MigrateError> {
        let mut admin = PgConnection::connect_with(&self.options).await?;
        let role: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(&mut admin)
            .await?;
        let template = template_name(migrator, &role);
        lock_template(&mut admin, &template).await?;
        self.ensure_template(&mut admin, &template, migrator)
            .await?;

        let name = SqlIdentifier::parse(format!("underlay_test_{}", Uuid::now_v7().simple()))
            .expect("generated test database name should be valid");
        create_database(&mut admin, &name, &template).await?;
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect_lazy_with(self.options.clone().database(name.as_str()));

        Ok(TestDatabase {
            pool,
            name,
            server: self.clone(),
        })
    }

    /// Drop cached Underlay templates owned by the connecting role, including
    /// incomplete builds. Already-created test databases remain usable.
    ///
    /// Run this after suites finish on an external server to remove templates
    /// from old migration sets. Later tests rebuild any templates they need.
    pub async fn clear_templates(&self) -> Result<(), sqlx::Error> {
        let pattern = format!("^{TEMPLATE_PREFIX}[0-9a-f]{{{TEMPLATE_DIGEST_LEN}}}$");
        let mut admin = PgConnection::connect_with(&self.options).await?;
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT datname::text FROM pg_database
             WHERE datname ~ $1 AND pg_get_userbyid(datdba) = current_user",
        )
        .bind(pattern)
        .fetch_all(&mut admin)
        .await?;
        drop(admin);

        for name in names {
            let name = SqlIdentifier::parse(name).expect("matched template name should be valid");
            let mut admin = PgConnection::connect_with(&self.options).await?;
            lock_template(&mut admin, &name).await?;
            drop_database(&mut admin, &name).await?;
        }
        Ok(())
    }

    async fn ensure_template(
        &self,
        admin: &mut PgConnection,
        template: &SqlIdentifier,
        migrator: &Migrator,
    ) -> Result<(), MigrateError> {
        let allows_connections: Option<bool> = sqlx::query_scalar(
            "SELECT datallowconn FROM pg_database
             WHERE datname = $1 AND pg_get_userbyid(datdba) = current_user",
        )
        .bind(template.as_str())
        .fetch_optional(&mut *admin)
        .await?;

        // A template becomes cloneable only after migration and disconnection.
        // Recover an unfinished build left by a cancelled test or killed runner.
        match allows_connections {
            Some(false) => return Ok(()),
            Some(true) => drop_database(admin, template).await?,
            None => {}
        }

        let template0 = SqlIdentifier::parse("template0").expect("valid Postgres template name");
        create_database(admin, template, &template0).await?;
        let built = async {
            let options = self.options.clone().database(template.as_str());
            let mut conn = PgConnection::connect_with(&options).await?;
            migrator.run(&mut conn).await?;
            conn.close().await?;
            sqlx::query(AssertSqlSafe(format!(
                "ALTER DATABASE {} ALLOW_CONNECTIONS false",
                template.quoted()
            )))
            .execute(&mut *admin)
            .await?;
            Ok(())
        }
        .await;
        if built.is_err() {
            // Preserve the migration error. The next call can retry a partial
            // build if the connection failed before this cleanup could run.
            let _ = drop_database(admin, template).await;
        }
        built
    }
}

/// A fresh clone of a migrated Postgres template.
///
/// Call [`Self::cleanup`] to drop it on an external server. In Docker mode,
/// dropping the final server or database handle removes the entire container.
pub struct TestDatabase {
    pool: PgPool,
    name: SqlIdentifier,
    server: TestDbServer,
}

impl TestDatabase {
    /// Get the SQLx connection pool for this test's database.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Get the name of this test's database.
    pub fn database_name(&self) -> &str {
        self.name.as_str()
    }

    /// Close the pool and drop the test database. Release checked-out pool
    /// connections before calling this. Cleanup can be retried on error.
    pub async fn cleanup(&self) -> Result<(), sqlx::Error> {
        self.pool.close().await;
        let mut admin = PgConnection::connect_with(&self.server.options).await?;
        drop_database(&mut admin, &self.name).await
    }
}

fn template_name(migrator: &Migrator, role: &str) -> SqlIdentifier {
    // Hash the ordered migration identities and SQLx checksums, along with
    // settings that shape the migrated database. Length prefixes separate
    // fields that can contain arbitrary bytes.
    let mut digest = Sha256::new();
    let mut field = |bytes: &[u8]| {
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    };
    field(b"underlay-test-template-v1");
    field(role.as_bytes());
    field(migrator.table_name.as_bytes());
    field(&[u8::from(migrator.no_tx)]);
    field(&(migrator.create_schemas.len() as u64).to_be_bytes());
    for schema in migrator.create_schemas.iter() {
        field(schema.as_bytes());
    }
    for migration in migrator.iter() {
        field(&migration.version.to_be_bytes());
        field(migration.description.as_bytes());
        field(migration.migration_type.suffix().as_bytes());
        field(&migration.checksum);
        field(&[u8::from(migration.no_tx)]);
    }
    let hash = hex::encode(digest.finalize());
    SqlIdentifier::parse(format!("{TEMPLATE_PREFIX}{}", &hash[..TEMPLATE_DIGEST_LEN]))
        .expect("generated template name should be valid")
}

async fn lock_template(admin: &mut PgConnection, name: &SqlIdentifier) -> Result<(), sqlx::Error> {
    // Database DDL cannot run in a transaction. A dedicated connection to the
    // same maintenance database in every binary holds the lock until it drops.
    sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
        .bind(name.as_str())
        .execute(admin)
        .await?;
    Ok(())
}

async fn create_database(
    admin: &mut PgConnection,
    name: &SqlIdentifier,
    template: &SqlIdentifier,
) -> Result<(), sqlx::Error> {
    sqlx::query(AssertSqlSafe(format!(
        "CREATE DATABASE {} TEMPLATE {}",
        name.quoted(),
        template.quoted()
    )))
    .execute(admin)
    .await?;
    Ok(())
}

async fn drop_database(admin: &mut PgConnection, name: &SqlIdentifier) -> Result<(), sqlx::Error> {
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {} WITH (FORCE)",
        name.quoted()
    )))
    .execute(admin)
    .await?;
    Ok(())
}

#[cfg(test)]
#[path = "tests/test_database_tests.rs"]
mod tests;
