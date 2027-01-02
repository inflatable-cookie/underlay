//! History and key rotation against real Postgres.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgPool;
use underlay_privacy::{messages_by_time, Held, RemoveOld};
use uuid::Uuid;

use super::consent::agreed;
use super::product::{address, bench, committed, event, settings, started_with, ANN, BO, LINK};
use super::{canonical, held};
use crate::{EventKind, HashKey, KeyUse, Recipient, StopCheck, Subject};

const TO: &str = "ann@example.com";
const NEWS: &str = "newsletter";

pub(super) fn rules() -> BTreeMap<&'static str, Arc<dyn RemoveOld>> {
    let mut rules = BTreeMap::new();
    messages_by_time(30, &mut rules);
    rules
}

async fn remove(pool: &PgPool, class: &str, cutoff: DateTime<Utc>, held: Held) -> i64 {
    let mut tx = pool.begin().await.unwrap();
    let removed = rules()[class]
        .remove(&mut tx, cutoff, &held, 100)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    removed
}

async fn message_time(pool: &PgPool, message: Uuid, at: DateTime<Utc>) {
    sqlx::query("UPDATE delivery.message SET status_at = $2 WHERE id = $1")
        .bind(message)
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
}

async fn exists(pool: &PgPool, message: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM delivery.message WHERE id = $1)")
        .bind(message)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn history_keeps_live_work_and_late_event_matches_and_leaves_links_and_claims() {
    let bench = bench().await;
    let pool = bench.pool();
    let cutoff = Utc::now() - TimeDelta::days(30);
    let before = cutoff - TimeDelta::seconds(1);
    let after = cutoff + TimeDelta::seconds(1);
    let gone = bench.message(Some(ANN), TO, NEWS, "sent").await;
    let young = bench.message(Some(ANN), TO, NEWS, "sent").await;
    let attempted = bench.message(Some(ANN), TO, NEWS, "sent").await;
    let eventful = bench.message(Some(ANN), TO, NEWS, "sent").await;
    let unsettled = bench.message(Some(ANN), TO, NEWS, "sent").await;
    let reserved = bench.message(Some(ANN), TO, NEWS, "sent").await;

    bench
        .delivery
        .record_event(&event(EventKind::Delivered, "recent", Some(eventful), TO))
        .await
        .unwrap();
    bench
        .delivery
        .record_event(&event(EventKind::Delivered, "aging", Some(gone), TO))
        .await
        .unwrap();
    sqlx::query("UPDATE delivery.provider_event SET received_at = $2 WHERE message_id = $1")
        .bind(gone)
        .bind(before)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE delivery.attempt SET finished_at = $2 WHERE message_id = $1")
        .bind(attempted)
        .bind(after)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE delivery.attempt SET finished_at = NULL, outcome = NULL WHERE message_id = $1",
    )
    .bind(unsettled)
    .execute(pool)
    .await
    .unwrap();
    for (id, at) in [
        (unsettled, before),
        (gone, before),
        (young, after),
        (attempted, before),
        (eventful, before),
        (reserved, before),
    ] {
        message_time(pool, id, at).await;
    }
    let mut waiting = Vec::new();
    for status in ["listed", "queued", "sending", "unknown", "later_word"] {
        let id = bench.message(Some(ANN), TO, NEWS, status).await;
        message_time(pool, id, before).await;
        waiting.push(id);
    }

    let link = committed!(bench, |conn| bench.delivery.unsubscribe_link(
        conn,
        gone,
        &Recipient::person(ANN, Some(address(TO))),
        NEWS
    ))
    .unwrap();
    // unsubscribe_link is also for mail the app sends itself; attach it as the worker would.
    sqlx::query("UPDATE delivery.unsubscribe_token SET message_id = $1")
        .bind(gone)
        .execute(pool)
        .await
        .unwrap();
    for (message, key, state) in [(gone, "once", "used"), (reserved, "waiting", "reserved")] {
        sqlx::query(
            "INSERT INTO delivery.throttle_claim (id, person_id, throttle_key, message_id, state, reserved_at)
             VALUES ($1, $2, $3, $4, $5, now())",
        )
        .bind(Uuid::new_v4()).bind(ANN).bind(key).bind(message).bind(state)
        .execute(pool).await.unwrap();
    }

    let clean = |held| remove(pool, "delivery.messages", cutoff, Held::People(held));
    assert_eq!(clean(vec![ANN]).await, 0);
    assert_eq!(clean(vec![]).await, 1);
    assert!(!exists(pool, gone).await);
    for id in [young, attempted, eventful, reserved, unsettled]
        .into_iter()
        .chain(waiting)
    {
        assert!(exists(pool, id).await, "{id}");
    }
    assert_eq!(bench.count("delivery.attempt").await, 10);
    assert_eq!(bench.count("delivery.provider_event").await, 1);
    assert_eq!(
        bench
            .count("delivery.throttle_claim WHERE message_id IS NULL AND throttle_key = 'once'")
            .await,
        1
    );
    assert_eq!(
        bench
            .count("delivery.unsubscribe_token WHERE message_id IS NULL")
            .await,
        1
    );
    assert!(bench
        .delivery
        .unsubscribe(link.url.as_str().strip_prefix(LINK).unwrap())
        .await
        .is_ok());

    let count = bench.acme.changes.lock().unwrap().len();
    let complaint = event(EventKind::Complaint, "late", Some(gone), TO);
    assert_eq!(
        bench.delivery.record_event(&complaint).await.unwrap(),
        crate::EventResult::Applied
    );
    assert_eq!(bench.acme.changes.lock().unwrap().len(), count);
    assert_eq!(
        bench
            .count("delivery.suppression WHERE reason = 'complaint' AND address IS NULL")
            .await,
        1
    );
    assert_eq!(
        bench
            .count("delivery.provider_event WHERE message_id IS NULL")
            .await,
        1
    );
    sqlx::query("UPDATE delivery.provider_event SET received_at = $1 WHERE message_id IS NULL")
        .bind(before)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(clean(vec![BO]).await, 0, "an unmatched event names nobody");
    assert_eq!(clean(vec![]).await, 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn link_and_in_app_dates_are_independent_of_email_history() {
    let bench = bench().await;
    let pool = bench.pool();
    let date = Utc::now();
    let cutoff = date - TimeDelta::days(30);
    let after = date + TimeDelta::seconds(1);
    let before = date - TimeDelta::seconds(1);
    let email = bench.message(Some(ANN), TO, NEWS, "sent").await;
    for (end, target) in [(before, "old"), (after, "new")] {
        let link = committed!(bench, |conn| bench.delivery.unsubscribe_link(
            conn,
            Uuid::new_v4(),
            &Recipient::person(ANN, Some(address(TO))),
            NEWS
        ))
        .unwrap();
        sqlx::query("UPDATE delivery.unsubscribe_token SET expires_at = $1 WHERE id = (
                SELECT id FROM delivery.unsubscribe_token WHERE expires_at > $2 ORDER BY created_at DESC LIMIT 1)")
            .bind(end).bind(after).execute(pool).await.unwrap();
        assert!(link.expires_at > after);
        sqlx::query(
            "INSERT INTO delivery.click (id, message_id, link, first_at, last_at, count, expires_at)
             VALUES ($1, $2, $3, $4, $4, 1, $5)",
        )
        .bind(Uuid::new_v4()).bind(email).bind(target).bind(cutoff).bind(end)
        .execute(pool).await.unwrap();
    }
    message_time(pool, email, cutoff - TimeDelta::seconds(1)).await;
    for (class, at) in [("delivery.tokens", date), ("delivery.messages", cutoff)] {
        assert_eq!(remove(pool, class, at, Held::People(vec![ANN])).await, 0);
        assert_eq!(remove(pool, class, at, Held::People(vec![])).await, 1);
    }
    assert!(exists(pool, email).await);
    assert_eq!(bench.count("delivery.click WHERE link = 'new'").await, 1);
    assert_eq!(bench.count("delivery.unsubscribe_token").await, 1);

    assert_eq!(
        remove(
            pool,
            "delivery.messages",
            cutoff + TimeDelta::seconds(2),
            Held::People(vec![])
        )
        .await,
        2,
        "the click expires and the old parent can then go"
    );
    assert!(!exists(pool, email).await);

    for (offset, status) in [(-1, "sent"), (1, "sent"), (-1, "queued")] {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO delivery.message
                (id, dedupe_hash, dedupe_key_id, channel, kind, purpose, person_id, expires_at, status, status_at)
             VALUES ($1, uuid_send($1), 'dedupe-1', 'in_app', 'optional', 'newsletter', $2, now(), $3, $4)",
        )
        .bind(id).bind(ANN).bind(status).bind(cutoff + TimeDelta::seconds(offset))
        .execute(pool).await.unwrap();
    }
    let clean = |held| remove(pool, "delivery.in_app", cutoff, held);
    assert_eq!(clean(Held::Everyone).await, 0);
    assert_eq!(clean(Held::People(vec![])).await, 1);
    assert_eq!(
        bench
            .count("delivery.message WHERE channel = 'in_app'")
            .await,
        2
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn concurrent_batches_skip_locked_rows_and_restart_after_a_killed_backend() {
    let bench = bench().await;
    let pool = bench.pool();
    let cutoff = Utc::now() - TimeDelta::days(30);
    let mut ids = Vec::new();
    // The middle row is newest. The last row will have a locked child.
    for age in [3, 1, 2] {
        let id = bench.message(Some(ANN), TO, NEWS, "sent").await;
        message_time(pool, id, cutoff - TimeDelta::days(age)).await;
        ids.push(id);
    }
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("SELECT FROM delivery.attempt WHERE message_id = $1 FOR UPDATE")
        .bind(ids[2])
        .execute(&mut *lock)
        .await
        .unwrap();
    let rules = rules();
    let rule = &rules["delivery.messages"];
    let nobody = Held::People(vec![]);
    let mut killed = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *killed)
        .await
        .unwrap();
    assert_eq!(
        rule.remove(&mut killed, cutoff, &nobody, 1).await.unwrap(),
        1
    );
    let newest_went: bool =
        sqlx::query_scalar("SELECT NOT EXISTS (SELECT FROM delivery.message WHERE id = $1)")
            .bind(ids[1])
            .fetch_one(&mut *killed)
            .await
            .unwrap();
    assert!(newest_went, "the newest unlocked row goes first");
    let (a, b) = tokio::join!(
        remove(pool, "delivery.messages", cutoff, nobody.clone()),
        remove(pool, "delivery.messages", cutoff, nobody.clone()),
    );
    assert_eq!(a + b, 1);
    assert!(exists(pool, ids[2]).await);
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 1000)")
        .bind(pid)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(terminated);
    assert!(killed.commit().await.is_err());
    lock.rollback().await.unwrap();
    assert_eq!(remove(pool, "delivery.messages", cutoff, nobody).await, 2);
    assert_eq!(bench.count("delivery.message").await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn rehash_moves_addresses_keeps_the_oldest_stop_and_counts_unmovable_rows() {
    let bench = bench().await;
    let pool = bench.pool();
    agreed(&bench, Some(ANN), TO, NEWS, None).await;
    let message = bench.message(Some(ANN), TO, NEWS, "sent").await;
    let gone = event(
        EventKind::HardBounce,
        "unmatched",
        None,
        "other@example.com",
    );
    bench.delivery.record_event(&gone).await.unwrap();

    let old_stop = Uuid::from_u128(1);
    let new_stop = Uuid::from_u128(2);
    let key = HashKey::new("address-2", KeyUse::Address, [b'b'; 32]).unwrap();
    let keys = held(Some(key));
    let hashes = keys.address_hashes(&canonical(TO));
    let delivery = started_with(
        pool,
        keys,
        bench.acme.clone(),
        bench.provider.clone(),
        settings(0),
    )
    .await
    .unwrap();
    delivery.promote_key("address-2").await.unwrap();
    let earlier = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap() - TimeDelta::days(2);
    let later = earlier + TimeDelta::days(1);
    for (id, hash, at, to) in [
        (old_stop, &hashes[0], earlier, TO),
        (new_stop, &hashes[1], later, "ANN@EXAMPLE.COM"),
    ] {
        sqlx::query(
            "INSERT INTO delivery.suppression
               (id, address, address_key_id, address_hash, scope, reason, source, created_at, stopped_at)
             VALUES ($1, $2, $3, $4, 'all', 'hard_bounce', 'staff', $5, $5)",
        ).bind(id).bind(to).bind(hash.key_id()).bind(hash.hash().as_slice()).bind(at)
        .execute(pool).await.unwrap();
    }
    let (one, two) = tokio::join!(delivery.rehash_addresses(), delivery.rehash_addresses());
    for stats in [one.unwrap(), two.unwrap()] {
        assert_eq!(
            stats["address-1"], 2,
            "only the unmatched event and its stop"
        );
    }
    let stops: Vec<(Uuid, String, DateTime<Utc>, Option<String>)> = sqlx::query_as(
        "SELECT id, address_key_id, stopped_at, release_reason FROM delivery.suppression
         WHERE id IN ($1, $2) ORDER BY id",
    )
    .bind(old_stop)
    .bind(new_stop)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        stops,
        [
            (old_stop, "address-2".into(), later, None),
            (new_stop, "address-2".into(), later, Some("merged".into()))
        ]
    );
    for table in ["message", "attempt", "consent_record"] {
        assert_eq!(
            bench
                .count(&format!(
                    "delivery.{table} WHERE address_key_id = 'address-2'"
                ))
                .await,
            1
        );
    }
    assert_eq!(
        committed!(bench, |conn| delivery.check_stops(
            conn,
            &Recipient::person(ANN, Some(address(TO))),
            NEWS
        ))
        .unwrap(),
        StopCheck::Stopped
    );
    assert_eq!(
        delivery.remove_key("address-1").await.unwrap_err().code(),
        "delivery.key_in_use"
    );
    assert!(exists(pool, message).await);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_erasure_loses_its_subject_only_after_all_kinds_and_the_last_clearance_window() {
    let bench = bench().await;
    let subject = Subject::person(ANN).with_address(address(TO));
    let id = Uuid::new_v4();
    let _ = committed!(bench, |conn| bench
        .delivery
        .start_erasure(conn, id, &subject))
    .unwrap();
    bench
        .run("UPDATE delivery.erasure SET started_at = now() - interval '60 days'")
        .await;
    for kind in [
        crate::EraseKind::Messages,
        crate::EraseKind::InApp,
        crate::EraseKind::Stops,
        crate::EraseKind::Consent { keep_until: None },
        crate::EraseKind::Tokens,
    ] {
        let _ = committed!(bench, |conn| bench.delivery.erase(conn, id, kind)).unwrap();
    }
    bench
        .run("UPDATE delivery.erasure_kind SET cleared_at = now() - interval '31 days'")
        .await;
    let key = HashKey::new("address-2", KeyUse::Address, [b'b'; 32]).unwrap();
    let delivery = started_with(
        bench.pool(),
        held(Some(key)),
        bench.acme.clone(),
        bench.provider.clone(),
        settings(0),
    )
    .await
    .unwrap();
    delivery.promote_key("address-2").await.unwrap();
    let compact = || delivery.compact_erasures();
    compact().await.unwrap();
    assert_eq!(
        bench
            .count("delivery.erasure WHERE person_id IS NOT NULL")
            .await,
        1
    );
    let _ = committed!(bench, |conn| delivery.erase(
        conn,
        id,
        crate::EraseKind::Throttles
    ))
    .unwrap();
    bench.run("UPDATE delivery.erasure_kind SET cleared_at = now() - interval '30 days' + interval '1 minute'
               WHERE kind = 'throttles'").await;
    compact().await.unwrap();
    assert_eq!(bench.count("delivery.erasure_address").await, 1);
    bench.run("UPDATE delivery.erasure_kind SET cleared_at = now() - interval '30 days' - interval '1 minute'
               WHERE kind = 'throttles'").await;
    let waiting = bench.message(None, TO, NEWS, "listed").await;
    let unrelated = bench
        .message(None, "unrelated@example.com", NEWS, "listed")
        .await;
    delivery.rehash_addresses().await.unwrap();
    bench
        .run("UPDATE delivery.message SET created_at = now() - interval '61 days'")
        .await;
    compact().await.unwrap();
    assert_eq!(
        bench.count("delivery.erasure_address").await,
        1,
        "a waiting contact can still join"
    );
    sqlx::query("DELETE FROM delivery.message WHERE id = $1")
        .bind(waiting)
        .execute(bench.pool())
        .await
        .unwrap();
    let late = event(EventKind::Complaint, "late-erasure", None, TO);
    delivery.record_event(&late).await.unwrap();
    compact().await.unwrap();
    assert_eq!(
        bench.count("delivery.erasure_address").await,
        1,
        "recent events extend the match window"
    );
    bench
        .run("UPDATE delivery.provider_event SET received_at = now() - interval '31 days'")
        .await;
    let (a, b) = tokio::join!(compact(), compact());
    a.unwrap();
    b.unwrap();
    assert_eq!(
        bench
            .count("delivery.erasure WHERE person_id IS NULL AND subject_cleared_at IS NOT NULL")
            .await,
        1
    );
    assert_eq!(bench.count("delivery.erasure_address").await, 0);
    assert!(exists(bench.pool(), unrelated).await);
    assert_eq!(bench.count("delivery.erasure_kind").await, 6);
    let repeat = committed!(bench, |conn| delivery.start_erasure(conn, id, &subject)).unwrap();
    assert!(repeat.repeated && repeat.tables.is_empty());
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_shared_schedule_waits_for_confirmation_and_leaves_a_held_message_until_release() {
    use std::time::Duration;

    use underlay_db::audit::AuditTable;
    use underlay_privacy::{
        parts, AlertSink, ExportSettings, Kind, LeadsTo, NewHold, OutsideLog, Period, Privacy,
        PrivacyAlert, PrivacySettings, ReadyExport, Register, Table, Tables, TellReady, EXPORTS,
        PRIVACY_DOOR_SQL, PRIVACY_TABLES_SQL,
    };
    use underlay_storage::blob::{BlobAdapter, LocalAdapter, LocalConfig};

    use crate::{
        DELIVERY_LIFT_SQL, DELIVERY_LIST_SQL, DELIVERY_RETENTION_SQL, DELIVERY_SOURCE_SQL,
        DELIVERY_TABLES_SQL, DELIVERY_TOTALS_SQL,
    };

    struct Product;
    impl AlertSink for Product {
        fn raise(&self, _: PrivacyAlert) {}
    }
    #[async_trait::async_trait]
    impl TellReady for Product {
        async fn export_ready(
            &self,
            _: &mut sqlx::PgConnection,
            _: ReadyExport,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            unreachable!("the test does not ask for an export")
        }
    }

    let db = super::database::database(&[
        DELIVERY_TABLES_SQL, DELIVERY_LIST_SQL, DELIVERY_LIFT_SQL, DELIVERY_RETENTION_SQL,
        DELIVERY_TOTALS_SQL, DELIVERY_SOURCE_SQL, PRIVACY_TABLES_SQL, PRIVACY_DOOR_SQL,
        "CREATE TABLE public.audit_log (
            id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
            occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
            user_id UUID, action TEXT NOT NULL, resource_type TEXT NOT NULL, resource_id UUID NOT NULL,
            details JSONB NOT NULL DEFAULT '{}', correlation_id TEXT, ip_address TEXT
        )",
    ]).await;
    let pool = db.pool();
    super::database::seed(pool).await;
    for (who, id) in [(ANN, 1_u128), (BO, 2)] {
        sqlx::query(
            "INSERT INTO delivery.message
                (id, dedupe_hash, dedupe_key_id, channel, kind, purpose, person_id, expires_at, status, status_at)
             VALUES ($1, uuid_send($1), 'dedupe-1', 'email', 'optional', 'newsletter', $2,
                     now() - interval '31 days', 'sent', now() - interval '31 days')",
        ).bind(Uuid::from_u128(id)).bind(who).execute(pool).await.unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        LocalAdapter::new(LocalConfig::new(dir.path(), "https://acme.example"))
            .await
            .unwrap(),
    );
    let mut privacy_settings = PrivacySettings {
        restore: Default::default(),
        audit: AuditTable::parse("public.audit_log").unwrap(),
        log: OutsideLog::new(store.clone(), &[&[b'r'; 32]]).unwrap(),
        oldest_backup_days: 30,
        settling: Duration::from_secs(3600),
        stores: [(EXPORTS, store as Arc<dyn BlobAdapter>)].into(),
        deleted_elsewhere: vec![],
        own_code: Default::default(),
        exports: ExportSettings {
            reply_within_days: 30,
            how_to_ask: "Write to support".into(),
            copies_elsewhere: "The mail provider has your address".into(),
            ready: Arc::new(Product),
        },
    };
    let register = Register::new(vec![
        parts::privacy(Period::Months(72)),
        parts::sqlx_migrations(),
        messages_by_time(settings(0).history_days, &mut privacy_settings.own_code),
        Tables {
            part: "audit",
            plain: vec![Table::new("public.audit_log", LeadsTo::Nobody)
                .columns("id occurred_at user_id action resource_type resource_id details correlation_id ip_address", Kind::Plain)],
            ..Tables::default()
        },
    ]);
    let privacy = Privacy::start(pool.clone(), register, privacy_settings, Arc::new(Product))
        .await
        .unwrap();
    assert!(privacy.paused_by().is_empty(), "{:?}", privacy.paused_by());
    let hold = privacy
        .place_hold(NewHold {
            class: "delivery.messages".into(),
            person: Some(ANN),
            reason: "legal_claim".into(),
            case_ref: None,
            review_on: Utc::now().date_naive() + TimeDelta::days(1),
            future_rows: false,
            by: BO,
        })
        .await
        .unwrap();
    privacy.run_schedule().await.unwrap();
    let dry = privacy
        .runs_to_confirm()
        .await
        .unwrap()
        .into_iter()
        .find(|run| run.class == "delivery.messages")
        .unwrap();
    assert_eq!((dry.dry_run, dry.found, dry.held), (true, 2, 1));
    assert!(exists(pool, Uuid::from_u128(2)).await);
    privacy.confirm_run(dry.id, BO).await.unwrap();
    privacy.run_schedule().await.unwrap();
    assert!(exists(pool, Uuid::from_u128(1)).await);
    assert!(!exists(pool, Uuid::from_u128(2)).await);
    privacy.end_hold(hold.id, BO, "claim ended").await.unwrap();
    privacy.run_schedule().await.unwrap();
    assert!(!exists(pool, Uuid::from_u128(1)).await);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_token_with_no_owner_joins_the_erasure_of_its_message() {
    let bench = bench().await;
    let message = bench.message(Some(ANN), TO, NEWS, "sent").await;
    let erasure = Uuid::new_v4();
    let link = committed!(bench, |conn| bench.delivery.unsubscribe_link(
        conn,
        message,
        &Recipient::contact(address(TO)),
        NEWS
    ))
    .unwrap();
    sqlx::query("UPDATE delivery.unsubscribe_token SET message_id = $1")
        .bind(message)
        .execute(bench.pool())
        .await
        .unwrap();
    let _ = committed!(bench, |conn| bench.delivery.forget_person(
        conn,
        erasure,
        &Subject::person(ANN),
        None
    ))
    .unwrap();
    let stored = bench.rows("unsubscribe_token").await.remove(0);
    assert!(stored["address"].is_null());
    assert_eq!(stored["erasure_id"], erasure.to_string());
    bench.delivery.unsubscribe(&link.token()).await.unwrap();
    assert_eq!(bench.count("delivery.consent_record").await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn starting_requires_at_least_thirty_days_of_history() {
    let bench = bench().await;
    let mut how = settings(0);
    how.history_days = 29;
    let result = started_with(
        bench.pool(),
        held(None),
        bench.acme.clone(),
        bench.provider.clone(),
        how,
    )
    .await;
    assert!(matches!(result, Err(crate::StartError::ShortHistory)));
    bench.done().await;
}
