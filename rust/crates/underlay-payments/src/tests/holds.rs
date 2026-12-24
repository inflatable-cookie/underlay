//! A legal hold pauses both clean-ups, with the real `Privacy` as the guard.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::{PgConnection, PgPool};
use tempfile::TempDir;
use underlay_db::audit::AuditTable;
use underlay_privacy::{
    parts, ExportSettings, NewHold, OutsideLog, Period, PlacedHold, Privacy, PrivacyAlert,
    PrivacyResult, PrivacySettings, ReadyExport, Register, TellReady, EXPORTS, PRIVACY_DOOR_SQL,
    PRIVACY_TABLES_SQL,
};
use underlay_storage::blob::{BlobAdapter, LocalAdapter, LocalConfig};
use uuid::Uuid;

use super::cleanup::{db_now, insert_event, insert_payment};
use super::count;
use super::shop::Shop;
use crate::cleanup::CleanUpJob;
use crate::jobs::CLEAN_UP;
use crate::{KeepSettings, RestoreNumber, RECOMMENDED_PAYMENT_DAYS};

const ANN: Uuid = Uuid::from_u128(0xa1);
const BO: Uuid = Uuid::from_u128(0xb0);
const STAFF: Uuid = Uuid::from_u128(0x57aff);

struct Quiet;

impl underlay_privacy::AlertSink for Quiet {
    fn raise(&self, _: PrivacyAlert) {}
}

#[async_trait]
impl TellReady for Quiet {
    async fn export_ready(
        &self,
        _: &mut PgConnection,
        _: ReadyExport,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }
}

async fn start_privacy(pool: &PgPool, folder: &TempDir) -> Privacy {
    let config = LocalConfig::new(folder.path(), "http://acme.example/files");
    let store: Arc<dyn BlobAdapter> = Arc::new(LocalAdapter::new(config).await.unwrap());
    let payments = if crate::rows::HAS_SUBSCRIPTIONS {
        parts::payments_with_subscriptions()
    } else {
        parts::payments()
    };
    let register = Register::new(vec![parts::privacy(Period::Months(72)), payments]);
    let settings = PrivacySettings {
        restore: RestoreNumber::default(),
        audit: AuditTable::parse("product.audit_log").unwrap(),
        log: OutsideLog::new(store.clone(), &[&[7; 32]]).unwrap(),
        oldest_backup_days: 30,
        settling: Duration::from_secs(3600),
        stores: BTreeMap::from([(EXPORTS, store)]),
        deleted_elsewhere: Vec::new(),
        own_code: BTreeMap::new(),
        exports: ExportSettings {
            reply_within_days: 30,
            how_to_ask: "Write to help@acme.example".into(),
            copies_elsewhere: "Our bank".into(),
            ready: Arc::new(Quiet),
        },
    };
    Privacy::start(pool.clone(), register, settings, Arc::new(Quiet))
        .await
        .unwrap()
}

async fn hold(privacy: &Privacy, person: Option<Uuid>) -> PrivacyResult<PlacedHold> {
    let new = NewHold {
        class: "payment.link".into(),
        person,
        reason: "legal_claim".into(),
        case_ref: None,
        review_on: NaiveDate::from_ymd_opt(2999, 1, 1).unwrap(),
        future_rows: false,
        by: STAFF,
    };
    privacy.place_hold(new).await
}

/// A shop with the `privacy` tables, whose clean-ups are both on. It has no guard yet.
async fn open() -> (Shop, TempDir) {
    let mut shop = Shop::open().await;
    sqlx::raw_sql(PRIVACY_TABLES_SQL)
        .execute(shop.pool())
        .await
        .unwrap();
    sqlx::raw_sql(PRIVACY_DOOR_SQL)
        .execute(shop.pool())
        .await
        .unwrap();
    restart(&mut shop, None).await;
    (shop, tempfile::tempdir().unwrap())
}

async fn restart(shop: &mut Shop, guard: Option<Privacy>) {
    let mut settings = shop.settings();
    settings.keep = KeepSettings {
        remove_old_payments: true,
        ..KeepSettings::new(RECOMMENDED_PAYMENT_DAYS)
    };
    settings.delete_guard = guard.map(|guard| Arc::new(guard) as _);
    shop.restart_with(settings).await;
    shop.alerts.take();
}

/// The same, asking a `Privacy` that has started.
async fn guarded() -> (Shop, Privacy, TempDir) {
    let (mut shop, folder) = open().await;
    let privacy = start_privacy(shop.pool(), &folder).await;
    restart(&mut shop, Some(privacy.clone())).await;
    (shop, privacy, folder)
}

/// An old payment of each person's with an old event, and three old events that name
/// nobody. All are due to go.
async fn fill(shop: &Shop) {
    let old = db_now(shop).await - chrono::Duration::days(3000);
    for (number, person) in [ANN, BO].into_iter().enumerate() {
        let id = insert_payment(shop, "paid", old, Some(old), &[]).await;
        sqlx::query("UPDATE payment.payment SET person_id = $2 WHERE id = $1")
            .bind(id)
            .bind(person)
            .execute(shop.pool())
            .await
            .unwrap();
        let event = format!("evt_paid_{number}");
        let kind = "payment_intent.succeeded";
        insert_event(shop, &event, kind, "applied", Some(id), old, Some(old)).await;
    }
    for number in 0..3 {
        let event = format!("evt_other_{number}");
        insert_event(shop, &event, "customer.created", "ignored", None, old, None).await;
    }
    shop.sql("UPDATE payment.account SET caught_up_to = now()")
        .await;
}

/// How many events and payments there are.
async fn left(shop: &Shop) -> (i64, i64) {
    (
        count(shop.pool(), "payment.provider_event").await,
        count(shop.pool(), "payment.payment").await,
    )
}

/// Every clean-up job: its status and how often it was tried.
async fn jobs(shop: &Shop) -> Vec<(String, i32)> {
    sqlx::query_as("SELECT status, attempts FROM platform.job WHERE job_type = $1")
        .bind(CLEAN_UP)
        .fetch_all(shop.pool())
        .await
        .unwrap()
}

async fn next_day(shop: &Shop) {
    shop.sql("UPDATE platform.job SET finished_at = finished_at - interval '25 hours'")
        .await;
}

async fn refusal(shop: &Shop) -> &'static str {
    let removed = shop.payments.remove_old_payments().await;
    removed.unwrap_err().code()
}

/// Wait until something in this database waits for a lock that `which` describes.
async fn someone_waits(shop: &Shop, which: &'static str) {
    let sql = format!(
        "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND {which}
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))"
    );
    for _ in 0..200 {
        let waits: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.clone()))
            .fetch_one(shop.pool())
            .await
            .unwrap();
        if waits {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nobody waits for a lock where {which}");
}

/// Run `work`, and stop its first batch after it has deleted but before it commits. A
/// hold on `person` that is placed meanwhile must wait for the batch, and then stands.
async fn hold_while_running<T: Send + 'static>(
    shop: &Shop,
    privacy: &Privacy,
    person: Option<Uuid>,
    work: impl std::future::Future<Output = T> + Send + 'static,
) -> T {
    // It stops the batch at its audit row, and nobody who only reads.
    let mut pause = shop.pool().begin().await.unwrap();
    sqlx::query("LOCK TABLE product.audit_log IN SHARE MODE")
        .execute(&mut *pause)
        .await
        .unwrap();
    let running = tokio::spawn(work);
    someone_waits(shop, "relation = 'product.audit_log'::regclass").await;
    let privacy = privacy.clone();
    let holding = tokio::spawn(async move { hold(&privacy, person).await });
    someone_waits(shop, "locktype = 'advisory'").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!holding.is_finished() && !running.is_finished());
    pause.commit().await.unwrap();
    holding.await.unwrap().unwrap();
    running.await.unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn clean_up_waits_for_holds_the_door_and_the_log_then_carries_on() {
    let (shop, privacy, _folder) = guarded().await;
    fill(&shop).await;

    let mut days = 0;
    for person in [Some(ANN), None] {
        let placed = hold(&privacy, person).await.unwrap();
        pauses(&shop, "privacy.held", &mut days).await;
        let ended = privacy.end_hold(placed.id, STAFF, "settled").await;
        ended.unwrap();
    }
    for (code, stop, go) in [
        (
            "privacy.restoring",
            "UPDATE privacy.restore_mark SET shut_at = now()",
            "UPDATE privacy.restore_mark SET shut_at = NULL",
        ),
        (
            "privacy.log_unread",
            "UPDATE privacy.restore_mark SET log_read_at = now() - interval '3 hours'",
            "UPDATE privacy.restore_mark SET log_read_at = now()",
        ),
    ] {
        shop.sql(stop).await;
        pauses(&shop, code, &mut days).await;
        shop.sql(go).await;
    }

    shop.sweep().await;
    assert_eq!(left(&shop).await, (0, 2));
    let removed = shop.payments.remove_old_payments().await.unwrap();
    assert_eq!(removed.payments, 2);
    shop.close().await;
}

/// One day's clean-up deletes nothing, and ends at its first try without an alert.
async fn pauses(shop: &Shop, code: &str, days: &mut usize) {
    // The second sweep of a day adds no job.
    shop.sweep().await;
    shop.sweep().await;
    *days += 1;
    assert_eq!(jobs(shop).await, vec![("succeeded".into(), 1); *days]);
    assert_eq!(refusal(shop).await, code);
    assert_eq!(left(shop).await, (5, 2), "{code}");
    assert!(shop.alerts.take().is_empty(), "{code}");
    next_day(shop).await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_placed_during_event_clean_up_stops_its_next_batch() {
    let (shop, privacy, _folder) = guarded().await;
    fill(&shop).await;
    let payments = shop.payments.clone();
    let batch = async move { payments.run_clean_up(CleanUpJob::default(), 2).await };
    let deleted = hold_while_running(&shop, &privacy, Some(ANN), batch).await;
    assert_eq!(deleted.unwrap(), 2);

    // The next batch is queued with a cursor. It ends there, and queues no other.
    assert_eq!(jobs(&shop).await, [("pending".into(), 0)]);
    shop.run_jobs().await;
    assert_eq!(jobs(&shop).await, [("succeeded".into(), 1)]);
    assert_eq!(left(&shop).await, (3, 2));

    let live = privacy.live_holds().await.unwrap();
    let ended = privacy.end_hold(live[0].id, STAFF, "settled").await;
    ended.unwrap();
    next_day(&shop).await;
    shop.sweep().await;
    assert_eq!(left(&shop).await, (0, 2));
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_placed_while_old_payments_go_stops_the_next_batch() {
    let (shop, privacy, _folder) = guarded().await;
    fill(&shop).await;
    let payments = shop.payments.clone();
    let work = async move { payments.remove_old_payments_batched(1).await };
    let removed = hold_while_running(&shop, &privacy, None, work).await;
    assert_eq!(removed.unwrap_err().code(), "privacy.held");
    assert_eq!(count(shop.pool(), "payment.payment").await, 1);
    shop.close().await;
}

/// Subscriptions go last, in batches of their own.
#[cfg(feature = "subscriptions")]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_placed_while_old_payments_go_keeps_old_subscriptions() {
    let (shop, privacy, _folder) = guarded().await;
    fill(&shop).await;
    shop.sql(
        "INSERT INTO payment.subscription
             (id, account_id, source, status, ended_at, created_at, updated_at)
         SELECT gen_random_uuid(), id, 'found', 'canceled', now() - interval '3000 days',
             now() - interval '3000 days', now() FROM payment.account",
    )
    .await;
    let payments = shop.payments.clone();
    let work = async move { payments.remove_old_payments().await };
    let removed = hold_while_running(&shop, &privacy, None, work).await;
    assert_eq!(removed.unwrap_err().code(), "privacy.held");
    assert_eq!(count(shop.pool(), "payment.payment").await, 0);
    assert_eq!(count(shop.pool(), "payment.subscription").await, 1);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn without_a_guard_clean_up_works_only_until_privacy_starts() {
    let (shop, folder) = open().await;
    fill(&shop).await;
    shop.sweep().await;
    assert_eq!(left(&shop).await, (0, 2));
    let removed = shop.payments.remove_old_payments().await.unwrap();
    assert_eq!(removed.payments, 2);

    fill(&shop).await;
    start_privacy(shop.pool(), &folder).await;
    let cleaned = shop.payments.run_clean_up(CleanUpJob::default(), 500).await;
    assert_eq!(cleaned.unwrap_err().code(), "privacy.not_asked");
    assert_eq!(refusal(&shop).await, "privacy.not_asked");
    assert_eq!(left(&shop).await, (5, 2));
    shop.close().await;
}
