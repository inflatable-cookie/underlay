//! Integration tests for the audit writer/query helpers against a real Postgres.
//!
//! `#[ignore]`d by default (needs a database). Run with:
//!
//! ```bash
//! UNDERLAY_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres \
//!   effigy rust:test:db -- -p underlay-db -- audit::integration
//! ```

use serde_json::json;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use tracing::instrument::WithSubscriber;
use uuid::Uuid;

use underlay_testing::TestDb;

use super::entry::{AuditAction, AuditEntry};
use super::query::{
    count_audit_logs_from_table, get_audit_log_by_id_from_table, list_audit_logs_from_table,
    AuditLogFilters,
};
use super::tables::AuditTable;
use super::writer::append_audit_log_to_table;

struct Fixture {
    db: TestDb,
    table: AuditTable,
}

#[derive(Clone, Default)]
struct TraceOutput(Arc<Mutex<Vec<u8>>>);

impl Write for TraceOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Create the audit-log table in this test's isolated schema (matches the
/// crate's documented example migration).
async fn setup() -> Fixture {
    let db = TestDb::new().await;
    let schema = db.schema_name().to_string();

    sqlx::query(sqlx::AssertSqlSafe(format!(
        r#"
        CREATE TABLE {schema}.audit_log (
            id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
            occurred_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            user_id UUID,
            action TEXT NOT NULL,
            resource_type TEXT NOT NULL,
            resource_id UUID NOT NULL,
            details JSONB NOT NULL DEFAULT '{{}}',
            correlation_id TEXT,
            ip_address TEXT
        )
        "#
    )))
    .execute(db.pool())
    .await
    .expect("create audit_log");

    let table = AuditTable::parse(format!("{schema}.audit_log")).expect("valid table");
    Fixture { db, table }
}

fn filters() -> AuditLogFilters {
    AuditLogFilters {
        limit: 50,
        ..Default::default()
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn append_returns_stored_row_and_get_by_id_round_trips() {
    let fx = setup().await;
    let user = Uuid::now_v7();
    let resource = Uuid::now_v7();

    let entry = AuditEntry::new(Some(user), AuditAction::Update, "invoice", resource)
        .with_details(json!({ "field": "total" }))
        .with_correlation_id("corr-1")
        .with_ip_address("203.0.113.9");

    let row = append_audit_log_to_table(fx.db.pool(), &fx.table, entry)
        .await
        .expect("append");

    assert_eq!(row.user_id, Some(user));
    assert_eq!(row.action, "update");
    assert_eq!(row.resource_type, "invoice");
    assert_eq!(row.resource_id, resource);
    assert_eq!(row.details, json!({ "field": "total" }));
    assert_eq!(row.correlation_id.as_deref(), Some("corr-1"));

    let fetched = get_audit_log_by_id_from_table(fx.db.pool(), &fx.table, row.id)
        .await
        .expect("get_by_id");
    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().id, row.id);

    // Unknown id yields None.
    let missing = get_audit_log_by_id_from_table(fx.db.pool(), &fx.table, Uuid::now_v7())
        .await
        .expect("get_by_id missing");
    assert!(missing.is_none());
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn executor_append_shares_commit_and_rollback_with_the_mutation() {
    let fx = setup().await;
    fx.db
        .load_fixture("CREATE TABLE invoices (id uuid PRIMARY KEY)")
        .await
        .unwrap();
    // With one subscriber alive, tracing asks only the thread that reaches a log
    // call first, and another test's thread would switch it off for good.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let pool = fx.db.pool();

    for commit in [false, true] {
        let id = Uuid::now_v7();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO invoices (id) VALUES ($1)")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();

        let output = TraceOutput::default();
        let writer = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let row = append_audit_log_to_table(
            &mut *tx,
            &fx.table,
            AuditEntry::new(None, AuditAction::Create, "invoice", id),
        )
        .with_subscriber(subscriber)
        .await
        .unwrap();

        let trace = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert!(trace.contains("Audit log INSERT statement succeeded"));
        assert!(get_audit_log_by_id_from_table(pool, &fx.table, row.id)
            .await
            .unwrap()
            .is_none());
        if commit {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        let invoice_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM invoices WHERE id = $1)")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(invoice_exists, commit);
        let stored = get_audit_log_by_id_from_table(pool, &fx.table, row.id)
            .await
            .unwrap();
        assert_eq!(stored.map(|row| row.resource_id), commit.then_some(id));
    }

    fx.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn list_and_count_apply_filters() {
    let fx = setup().await;
    let alice = Uuid::now_v7();
    let bob = Uuid::now_v7();

    for (user, action, resource_type) in [
        (Some(alice), AuditAction::Create, "invoice"),
        (Some(alice), AuditAction::Delete, "invoice"),
        (Some(bob), AuditAction::Create, "customer"),
        (None, AuditAction::Login, "session"),
    ] {
        append_audit_log_to_table(
            fx.db.pool(),
            &fx.table,
            AuditEntry::new(user, action, resource_type, Uuid::now_v7()),
        )
        .await
        .expect("append");
    }

    // No filter -> all four.
    let all = list_audit_logs_from_table(fx.db.pool(), &fx.table, filters())
        .await
        .expect("list all");
    assert_eq!(all.len(), 4);
    assert_eq!(
        count_audit_logs_from_table(fx.db.pool(), &fx.table, &filters())
            .await
            .unwrap(),
        4
    );

    // Filter by user.
    let by_user = AuditLogFilters {
        user_id: Some(alice),
        ..filters()
    };
    let alice_rows = list_audit_logs_from_table(fx.db.pool(), &fx.table, by_user.clone())
        .await
        .expect("list by user");
    assert_eq!(alice_rows.len(), 2);
    assert!(alice_rows.iter().all(|r| r.user_id == Some(alice)));
    assert_eq!(
        count_audit_logs_from_table(fx.db.pool(), &fx.table, &by_user)
            .await
            .unwrap(),
        2
    );

    // Filter by action.
    let by_action = AuditLogFilters {
        action: Some("create".to_string()),
        ..filters()
    };
    let creates = list_audit_logs_from_table(fx.db.pool(), &fx.table, by_action.clone())
        .await
        .expect("list by action");
    assert_eq!(creates.len(), 2);
    assert!(creates.iter().all(|r| r.action == "create"));

    // Filter by resource_type.
    let by_resource = AuditLogFilters {
        resource_type: Some("customer".to_string()),
        ..filters()
    };
    assert_eq!(
        count_audit_logs_from_table(fx.db.pool(), &fx.table, &by_resource)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn list_orders_newest_first_and_paginates() {
    let fx = setup().await;
    let user = Uuid::now_v7();

    for _ in 0..5 {
        append_audit_log_to_table(
            fx.db.pool(),
            &fx.table,
            AuditEntry::new(Some(user), AuditAction::Update, "doc", Uuid::now_v7()),
        )
        .await
        .expect("append");
    }

    let page = list_audit_logs_from_table(
        fx.db.pool(),
        &fx.table,
        AuditLogFilters {
            limit: 2,
            offset: 0,
            ..Default::default()
        },
    )
    .await
    .expect("list page");
    assert_eq!(page.len(), 2);
    // Newest first.
    assert!(page[0].occurred_at >= page[1].occurred_at);

    let next = list_audit_logs_from_table(
        fx.db.pool(),
        &fx.table,
        AuditLogFilters {
            limit: 2,
            offset: 2,
            ..Default::default()
        },
    )
    .await
    .expect("list next page");
    assert_eq!(next.len(), 2);
    // Disjoint from the first page.
    assert!(next.iter().all(|r| !page.iter().any(|p| p.id == r.id)));
}
