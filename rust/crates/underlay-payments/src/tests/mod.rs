//! Database tests are `#[ignore]`d by default because they need Postgres:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-payments
//! ```

mod asking;
mod checks;
#[cfg(feature = "subscriptions")]
mod club;
mod crashes;
mod database;
mod event;
mod messages;
mod money;
mod moves;
mod moving;
mod objects;
mod people;
mod privacy;
mod races;
mod receive;
mod refusals;
mod replay;
mod shop;
mod start;
#[cfg(feature = "subscriptions")]
mod subscribing_by_published_description;
#[cfg(feature = "subscriptions")]
mod subscription_moves_by_published_description;
#[cfg(feature = "subscriptions")]
mod subscriptions_by_published_description;
#[cfg(feature = "axum")]
mod web;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::{PgConnection, PgPool, SqlSafeStr};
use underlay_db::audit::AuditTable;
use underlay_testing::{TestDatabase, TestDbServer};

use crate::testing::ScriptedStripe;
use crate::{
    AccountName, AccountSettings, AlertSink, EventHandler, HookError, PaymentAlert,
    PaymentSettings, PaymentSetupError, Payments, RestoreNumber, Stage, StoredEvent,
};

/// Every migration this build needs.
#[cfg(not(feature = "subscriptions"))]
const TABLES: &str = crate::PAYMENT_TABLES_SQL;
#[cfg(feature = "subscriptions")]
const TABLES: &str = concat!(
    include_str!("../../migrations/0001_create_payment_tables.sql"),
    include_str!("../../migrations/0002_create_subscription_tables.sql")
);

/// What a product already has: an audit table, and somewhere to note its work.
const PRODUCT_TABLES: &str = "
    CREATE SCHEMA product;
    CREATE TABLE product.audit_log (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
        user_id UUID, action TEXT NOT NULL, resource_type TEXT NOT NULL, resource_id UUID NOT NULL,
        details JSONB NOT NULL DEFAULT '{}', correlation_id TEXT, ip_address TEXT
    );
    CREATE TABLE product.fulfilled (event_id TEXT NOT NULL, kind TEXT NOT NULL);";

fn migrator(files: &[&'static str]) -> Migrator {
    let files = files.iter().zip(1..).map(|(sql, version)| {
        Migration::new(
            version,
            format!("migration {version}").into(),
            MigrationType::Simple,
            sql.into_sql_str(),
            false,
        )
    });
    Migrator::with_migrations(files.collect())
}

async fn database(files: &[&'static str]) -> TestDatabase {
    let server = TestDbServer::new().await.expect("start Postgres");
    server
        .create_database(&migrator(files))
        .await
        .expect("create the database")
}

fn main_account() -> AccountName {
    AccountName::new("main").unwrap()
}

fn settings(accounts: Vec<AccountSettings>) -> PaymentSettings {
    PaymentSettings {
        accounts,
        stage: Stage::Receive,
        restore_number: RestoreNumber::default(),
        product_kinds: vec!["payout.paid".into()],
        audit: AuditTable::parse("product.audit_log").unwrap(),
        is_previous_build: false,
    }
}

/// Every alert raised so far.
#[derive(Default)]
struct Alerts(Mutex<Vec<PaymentAlert>>);

impl AlertSink for Alerts {
    fn raise(&self, alert: PaymentAlert) {
        self.0.lock().unwrap().push(alert);
    }
}

impl Alerts {
    /// Take the codes raised since the last call.
    fn take(&self) -> Vec<&'static str> {
        let alerts = std::mem::take(&mut *self.0.lock().unwrap());
        alerts.iter().map(|alert| alert.problem.code()).collect()
    }
}

/// A product with one test account, started and ready to receive.
struct Bench {
    db: TestDatabase,
    stripe: ScriptedStripe,
    alerts: Arc<Alerts>,
    payments: Payments,
}

impl Bench {
    async fn start() -> Self {
        let db = database(&[PRODUCT_TABLES, TABLES]).await;
        let stripe = ScriptedStripe::start().await;
        let alerts = Arc::new(Alerts::default());
        let payments = start(&db, &alerts, vec![stripe.settings(main_account())])
            .await
            .unwrap();
        assert_eq!(alerts.take(), ["payments.secret_unproved"]);
        Self {
            db,
            stripe,
            alerts,
            payments,
        }
    }

    fn pool(&self) -> &PgPool {
        self.db.pool()
    }

    fn checkout(&self) -> Vec<u8> {
        self.stripe
            .make_event("checkout.session.completed", json!({ "id": "cs_test_1" }))
    }

    /// Deliver a body signed as Stripe signs it.
    async fn deliver(&self, body: &[u8], handler: &dyn EventHandler) -> u16 {
        let signature = self.stripe.signer().sign(body);
        self.payments
            .receive_with(&main_account(), &signature, body, handler)
            .await
            .map_or_else(|error| error.http_status(), |()| 200)
    }

    /// `(kind, object_id, status)` of each stored event, oldest first.
    async fn events(&self) -> Vec<(String, Option<String>, String)> {
        sqlx::query_as(
            "SELECT kind, object_id, status FROM payment.provider_event ORDER BY received_at, id",
        )
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    /// How many times the product did its work.
    async fn fulfilled(&self) -> i64 {
        count(self.pool(), "product.fulfilled").await
    }
}

async fn start(
    db: &TestDatabase,
    alerts: &Arc<Alerts>,
    accounts: Vec<AccountSettings>,
) -> Result<Payments, PaymentSetupError> {
    Payments::start(db.pool().clone(), settings(accounts), alerts.clone()).await
}

async fn count(pool: &PgPool, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Every row of every table a payment event could reach, as JSON text.
async fn everything_stored(pool: &PgPool) -> Vec<String> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables
         WHERE schemaname NOT IN ('pg_catalog', 'information_schema', 'public') ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut rows = Vec::new();
    for table in tables {
        let found: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT '{table} ' || to_jsonb(t)::text FROM {table} t ORDER BY 1"
        )))
        .fetch_all(pool)
        .await
        .unwrap();
        rows.extend(found);
    }
    rows
}

/// The product's old handler. It notes that it did its work.
#[derive(Default)]
struct OldHandler {
    /// Fail after the work, with the customer's details in the cause.
    fails: bool,
    /// How long the work takes.
    takes_ms: u64,
}

#[async_trait]
impl EventHandler for OldHandler {
    async fn handle(
        &self,
        conn: &mut PgConnection,
        event: &StoredEvent,
        body: &[u8],
    ) -> Result<(), HookError> {
        sqlx::query("INSERT INTO product.fulfilled VALUES ($1, $2)")
            .bind(&event.event_id)
            .bind(&event.kind)
            .execute(conn)
            .await?;
        tokio::time::sleep(std::time::Duration::from_millis(self.takes_ms)).await;
        if self.fails {
            let body = String::from_utf8_lossy(body).into_owned();
            return Err(HookError::new("stock_unavailable").with_source(body));
        }
        Ok(())
    }
}

/// Insert a JSON object, so columns left out take their defaults.
async fn insert(conn: &mut PgConnection, table: &str, row: &Value) -> Result<(), sqlx::Error> {
    let columns: Vec<_> = row
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let columns = columns.join(", ");
    let sql = format!(
        "INSERT INTO payment.{table} ({columns})
         SELECT {columns} FROM jsonb_populate_record(NULL::payment.{table}, $1)"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(row)
        .execute(conn)
        .await
        .map(drop)
}
