//! Database tests are `#[ignore]`d by default because they need Postgres:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-payments
//! ```

mod asking;
mod catch_up;
#[cfg(feature = "subscriptions")]
mod catching_up_on_subscriptions_by_published_description;
mod checks;
mod cleanup;
#[cfg(feature = "subscriptions")]
mod club;
mod database;
mod event;
mod holds;
mod killed;
mod messages;
mod money;
mod moves;
mod objects;
mod people;
mod privacy;
mod races;
mod receive;
mod refusals;
mod replay;
mod review;
#[cfg(feature = "subscriptions")]
mod second_subscription_by_published_description;
mod shop;
mod staff;
mod start;
#[cfg(feature = "subscriptions")]
mod subscribing_by_published_description;
#[cfg(feature = "subscriptions")]
mod subscription_races_by_published_description;
#[cfg(feature = "subscriptions")]
mod subscriptions_by_published_description;
#[cfg(feature = "axum")]
mod web;

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::{PgConnection, PgPool, SqlSafeStr};
use underlay_db::audit::AuditTable;
use underlay_testing::{TestDatabase, TestDbServer};

use crate::testing::ScriptedStripe;
use crate::{
    AccountName, AccountSettings, AlertSink, KeepSettings, PaymentAlert, PaymentSettings,
    PaymentSetupError, Payments, RestoreNumber, RECOMMENDED_PAYMENT_DAYS,
};

/// Every migration this build needs.
#[cfg(not(feature = "subscriptions"))]
const TABLES: &str = concat!(
    include_str!("../../migrations/0001_create_payment_tables.sql"),
    "\n",
    include_str!("../../migrations/0003_add_payment_uncollectible.sql"),
    "\n",
    include_str!("../../migrations/0004_add_list_indexes.sql")
);
#[cfg(feature = "subscriptions")]
const TABLES: &str = concat!(
    include_str!("../../migrations/0001_create_payment_tables.sql"),
    "\n",
    include_str!("../../migrations/0002_create_subscription_tables.sql"),
    "\n",
    include_str!("../../migrations/0003_add_payment_uncollectible.sql"),
    "\n",
    include_str!("../../migrations/0004_add_list_indexes.sql"),
    "\n",
    include_str!("../../migrations/0005_add_subscription_payment_index.sql")
);

/// What a product already has: an audit table, and somewhere to note its work.
const PRODUCT_TABLES: &str = "
    CREATE SCHEMA product;
    CREATE TABLE product.audit_log (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
        user_id UUID, action TEXT NOT NULL, resource_type TEXT NOT NULL, resource_id UUID NOT NULL,
        details JSONB NOT NULL DEFAULT '{}', correlation_id TEXT, ip_address TEXT
    );";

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
        product: Arc::new(shop::Hook::default()),
        restore_number: RestoreNumber::default(),
        audit: AuditTable::parse("product.audit_log").unwrap(),
        delete_guard: None,
        keep: KeepSettings::new(RECOMMENDED_PAYMENT_DAYS),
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
        let mut files = vec![PRODUCT_TABLES, TABLES];
        files.extend(shop::JOB_TABLES);
        let db = database(&files).await;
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
    async fn deliver(&self, body: &[u8]) -> u16 {
        let signature = self.stripe.signer().sign(body);
        self.payments
            .receive(&main_account(), &signature, body)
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
