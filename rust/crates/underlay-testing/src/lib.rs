//! Testing utilities for Underlay applications
//!
//! This crate provides reusable test infrastructure to reduce boilerplate
//! in test files. It offers:
//!
//! - **TestDb** - Per-test PostgreSQL schemas
//! - **TestDbServer** - Per-test PostgreSQL databases cloned from migrated templates
//! - **TestServer** - HTTP test server with request helpers
//! - **Fixtures** - Common test data builders and helpers
//!
//! # Features
//!
//! - `db` - Database testing with Docker or an external PostgreSQL instance
//! - `server` - HTTP/API testing with in-memory server
//! - `full` - All features enabled
//!
//! # Example
//!
//! ```ignore
//! use underlay_testing::{TestDb, TestServer};
//!
//! #[tokio::test]
//! async fn test_list_users() {
//!     let db = TestDb::new().await;
//!     db.load_fixture("users.sql").await;
//!     
//!     let server = TestServer::new(app(db.pool()));
//!     let response = server.get("/v1/users").send().await;
//!     
//!     assert_eq!(response.status(), 200);
//!
//!     // Required when UNDERLAY_TEST_DATABASE_URL is set.
//!     db.cleanup().await.unwrap();
//! }
//! ```
//!
//! # Testing apps with fixed schemas
//!
//! Share one `TestDbServer` for the suite and call `TestDbServer::create_database`
//! for each test. It runs a SQLx migrator once per migration fingerprint on
//! that server, then clones the migrated database for each test. Each clone
//! includes all the migrated schemas, seed data, and SQLx migration history.
//!
//! ```ignore
//! use sqlx::migrate::Migrator;
//! use underlay_testing::TestDbServer;
//!
//! static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let server = TestDbServer::new().await?;
//! let db = server.create_database(&MIGRATOR).await?;
//! let result = sqlx::query("SELECT * FROM app.users").fetch_all(db.pool()).await;
//! db.cleanup().await?;
//! let users = result?;
//! # Ok(())
//! # }
//! ```
//!
//! Call `TestDatabase::cleanup` before asserting test results when using
//! external Postgres. Use `TestDbServer::clear_templates` to remove cached
//! templates between test runs.

mod fixtures;

#[cfg(feature = "db")]
mod test_db;

#[cfg(feature = "db")]
mod test_database;

#[cfg(feature = "server")]
mod test_server;

// Re-exports
pub use fixtures::{AuthFixtures, Fixtures, TimestampFixtures};

#[cfg(feature = "db")]
pub use test_db::{TestDb, TEST_POSTGRES_TAG};

#[cfg(feature = "db")]
pub use test_database::{TestDatabase, TestDbServer};

#[cfg(feature = "server")]
pub use test_server::{RequestBuilder, TestResponse, TestServer};
