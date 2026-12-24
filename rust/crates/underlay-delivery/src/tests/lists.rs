//! A campaign's saved list: queued in parts, whatever is killed, deleted, cancelled or
//! restored meanwhile. On real Postgres.

use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::groups::{
    called, cancel, counts, left_out, news, news_with, queue, queue_by, sweep, GROUP, NEWS,
};
use super::product::{address, bench_with, committed, event, Acme, Bench, ANN, BO};
use super::send::{clear, code};
use crate::{
    Channel, CodeOutcome, DeliveryError, EventKind, GroupMessage, MessageKind, MessageStatus,
    Purpose, PurposeList, PurposeRule, PurposeShape, Recipient, Subject, SubjectAddress, Template,
};

pub(super) const READER: &str = "reader0@example.com";
pub(super) const ERASURE: Uuid = Uuid::from_u128(0xe1);
const PART_LOCK: i64 = 918_273_645_001;

/// Nobody has to agree first, so that a list can be long.
pub(super) async fn open_bench() -> Bench {
    let open = PurposeShape::optional(PurposeRule::AllowedUntilStopped, &[Channel::Email]);
    let mut acme = Acme::new();
    acme.list = PurposeList::new(
        1,
        vec![
            Purpose::new("sign_in", PurposeShape::service(&[Channel::Email])),
            Purpose::new(NEWS, open.clone()).asking_with("news"),
            Purpose::new("offers", open).asking_with("offers"),
        ],
    );
    bench_with(acme).await
}

fn readers(count: usize) -> Vec<Recipient> {
    let to = |number| address(&format!("reader{number}@example.com"));
    (0..count)
        .map(|number| Recipient::contact(to(number)))
        .collect()
}

async fn of(bench: &Bench, status: MessageStatus) -> i64 {
    counts(bench).await.of(status)
}

/// Wait until some call waits for a lock.
async fn until_waiting(bench: &Bench) {
    let waits = "pg_stat_activity WHERE datname = current_database()
        AND wait_event_type = 'Lock'";
    let started = Instant::now();
    while bench.count(waits).await == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "calls did not reach the lock"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn until_lock_waiters_on(conn: &mut sqlx::PgConnection, at_least: i64) {
    let started = Instant::now();
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
             AND wait_event_type = 'Lock'",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        if waiting >= at_least {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "calls did not reach the lock"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn until_part_held_on(conn: &mut sqlx::PgConnection) {
    let started = Instant::now();
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
             AND wait_event_type = 'Lock' AND wait_event = 'advisory'",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "part did not reach its gate"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// One slice of the group's job, on its own.
fn slice(bench: &Bench) -> JoinHandle<()> {
    let delivery = bench.delivery.clone();
    tokio::spawn(async move { delivery.send_group(GROUP, Uuid::nil()).await.unwrap() })
}

/// Hold each part at a test-controlled lock once it has its rows.
async fn slow_parts(bench: &Bench) {
    bench
        .run(
            "CREATE FUNCTION public.slow() RETURNS TRIGGER AS $$
             BEGIN
               IF EXISTS (SELECT FROM queued_rows WHERE status = 'queued') THEN
                 PERFORM pg_advisory_xact_lock(918273645001);
               END IF;
               RETURN NULL;
             END; $$ LANGUAGE plpgsql;
             CREATE TRIGGER slow AFTER UPDATE ON delivery.message
             REFERENCING NEW TABLE AS queued_rows
             FOR EACH STATEMENT EXECUTE FUNCTION public.slow()",
        )
        .await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_worker_killed_at_any_point_loses_nobody_and_repeats_nobody() {
    let bench = open_bench().await;
    let who = readers(250);
    assert_eq!(queue(&bench, &who).await.queued, 250);
    assert_eq!(of(&bench, MessageStatus::Listed).await, 250);

    // Before the first part.
    bench.run("DELETE FROM platform.job").await;
    // In the middle of a part: it has its rows, and may not change them yet.
    let mut tx = bench.pool().begin().await.unwrap();
    sqlx::query("LOCK TABLE delivery.message IN SHARE MODE")
        .execute(&mut *tx)
        .await
        .unwrap();
    let dying = slice(&bench);
    until_waiting(&bench).await;
    dying.abort();
    assert!(dying.await.unwrap_err().is_cancelled());
    tx.rollback().await.unwrap();
    assert_eq!(of(&bench, MessageStatus::Listed).await, 250);
    assert_eq!(bench.provider.sent(), 0);

    // Between two parts. The job is gone, and only the first part was queued.
    slice(&bench).await.unwrap();
    bench.run("DELETE FROM platform.job").await;
    assert_eq!(of(&bench, MessageStatus::Listed).await, 50);
    let first = bench.provider.sent();
    assert!((1..=100).contains(&first), "{first} in one turn");
    // It does not queue more while enough of it waits.
    slice(&bench).await.unwrap();
    assert_eq!(of(&bench, MessageStatus::Listed).await, 50);
    bench.run("DELETE FROM platform.job").await;

    // Two workers go on at once, and the list is handed over again.
    bench.delivery.sweep().await.unwrap();
    let other = bench.process(0).await;
    let (_, _, again) = tokio::join!(bench.work(), bench.work_as(&other), queue(&bench, &who));
    assert_eq!((again.queued, again.repeated), (0, 250));
    sweep(&bench).await;
    let mut to = called(&bench);
    to.sort_unstable();
    to.dedup();
    assert_eq!((bench.provider.sent(), to.len()), (250, 250));
    assert_eq!(of(&bench, MessageStatus::Sent).await, 250);

    // Only the entries are left: the first call after them finds nothing due.
    clear(&bench).await;
    queue(&bench, &who[..3]).await;
    bench.run("DELETE FROM platform.job").await;
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 3);
    bench.done().await;
}

/// Ann or a contact, how a deletion names them, and whether it says when the address
/// was theirs.
fn subjects() -> [(Recipient, Subject, bool); 3] {
    let always = (
        Utc::now() - TimeDelta::days(9),
        Utc::now() + TimeDelta::days(9),
    );
    let reader = || SubjectAddress::new(address(READER));
    let contact = || Recipient::contact(address(READER));
    let ann = Recipient::person(ANN, Some(address("ann@example.com")));
    [
        (ann, Subject::person(ANN), true),
        (
            contact(),
            Subject::contact(reader().theirs(always.0, always.1)),
            true,
        ),
        (contact(), Subject::contact(reader()), false),
    ]
}

pub(super) async fn forget_erasures(bench: &Bench) {
    clear(bench).await;
    bench
        .run(
            "DELETE FROM delivery.erasure_kind; DELETE FROM delivery.erasure_address;
             DELETE FROM delivery.erasure",
        )
        .await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deletion_finds_everyone_on_a_list_however_they_meet() {
    let bench = open_bench().await;
    let named = "delivery.message WHERE person_id IS NOT NULL OR address LIKE 'reader0%'
        OR address LIKE 'ann@%' OR (erasure_id IS NOT NULL AND inputs IS NOT NULL)";
    let last = Recipient::person(BO, None);
    for (who, subject, timed) in subjects() {
        let list = [who, Recipient::contact(address("other@example.com"))];
        let forget = |delay: u64| {
            let (delivery, pool, subject) = (
                bench.delivery.clone(),
                bench.pool().clone(),
                subject.clone(),
            );
            tokio::spawn(async move {
                let mut tx = pool.begin().await.unwrap();
                let done = delivery.forget_person(&mut tx, ERASURE, &subject, None);
                let done = done.await.unwrap();
                tokio::time::sleep(Duration::from_millis(delay)).await;
                tx.commit().await.unwrap();
                done
            })
        };

        // The list is saved and not committed when the deletion comes.
        forget_erasures(&bench).await;
        let message = news();
        let mut tx = bench.pool().begin().await.unwrap();
        let saved = bench.delivery.queue_group(&mut tx, GROUP, &message, &list);
        assert_eq!(saved.await.unwrap().queued, 2);
        let deletion = forget(0);
        until_waiting(&bench).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        tx.commit().await.unwrap();
        let receipts = deletion.await.unwrap();
        let messages = &receipts[0].tables[0];
        assert_eq!(messages.cancelled.len(), usize::from(timed));
        assert_eq!(bench.count(named).await, i64::from(!timed));
        bench.work().await;
        assert_eq!(called(&bench), ["other@example.com"], "not even untimed");
        let all = counts(&bench).await;
        assert_eq!(all.because(MessageStatus::Cancelled, "erased"), 1);
        assert_eq!(all.total(), 2);
        // Whichever it was, their address is gone, and nobody is told it again.
        assert_eq!(bench.count(named).await, 0, "timed: {timed}");
        let out = left_out(&bench, None).await;
        assert!(out[0].person_id.is_none() && out[0].address.is_none());
        let told = bench.acme.changes.lock().unwrap().split_off(0);
        let ended = |change: &crate::MessageChange| change.status == Some(MessageStatus::Cancelled);
        let ended = told.iter().find(|change| ended(change));
        assert!(
            ended.is_none_or(|change| change.address.is_none()),
            "{timed}"
        );
        assert!(timed || ended.is_some(), "the product is told");

        // The deletion is done and not committed when the list comes.
        forget_erasures(&bench).await;
        let message = GroupMessage::new(
            NEWS,
            Utc::now() - TimeDelta::minutes(1),
            Template::new("receipt", "1", serde_json::json!({ "n": 1 })),
        );
        let deletion = forget(400);
        tokio::time::sleep(Duration::from_millis(150)).await;
        let queued = queue_by(&bench, &bench.delivery, GROUP, &message, &list).await;
        let queued = queued.unwrap();
        let _ = deletion.await.unwrap();
        assert_eq!((queued.queued, queued.erased), (1, 1));
        assert_eq!(bench.count(named).await, 0, "nothing of theirs is stored");
        bench.work().await;
        assert_eq!(called(&bench), ["other@example.com"]);
        let out = left_out(&bench, None).await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status, MessageStatus::Cancelled);
        assert_eq!(out[0].reason.as_deref(), Some("erased"));
        assert!(out[0].person_id.is_none() && out[0].address.is_none());
        assert!(left_out(&bench, Some(out[0].message_id)).await.is_empty());

        // The list is only saved. An export has it, and the start of a deletion ends it.
        forget_erasures(&bench).await;
        queue(&bench, &list).await;
        let mut tx = bench.pool().begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await
            .unwrap();
        let held = bench.delivery.export_subject(&mut tx, &subject).await;
        let held = held.unwrap();
        assert_eq!(held.rows.len(), usize::from(timed));
        assert!(held.rows.iter().all(|row| row.values["status"] == "listed"));
        tx.commit().await.unwrap();
        let _ = committed!(bench, |conn| bench
            .delivery
            .start_erasure(conn, ERASURE, &subject))
        .unwrap();
        let ended = i64::from(timed);
        assert_eq!(of(&bench, MessageStatus::Cancelled).await, ended);
        assert!(!timed || left_out(&bench, None).await[0].address.is_none());
        bench.work().await;
        assert_eq!(called(&bench), ["other@example.com"]);
    }

    // It meets a part, which has the rows.
    slow_parts(&bench).await;
    let theirs = "delivery.message WHERE person_id IS NOT NULL AND status <> 'cancelled'";
    for part_first in [true, false] {
        forget_erasures(&bench).await;
        queue(&bench, &[Recipient::person(ANN, None), last.clone()]).await;
        let subject = Subject::person(ANN);
        let mut tx = bench.pool().begin().await.unwrap();
        let (part, receipt);
        if part_first {
            let mut gate = bench.pool().begin().await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(PART_LOCK)
                .execute(&mut *gate)
                .await
                .unwrap();
            part = slice(&bench);
            until_part_held_on(&mut *gate).await;
            let start = bench.delivery.start_erasure(&mut tx, ERASURE, &subject);
            let release = async {
                until_lock_waiters_on(&mut *gate, 2).await;
                gate.commit().await.unwrap();
            };
            let (started, ()) = tokio::join!(start, release);
            receipt = started.unwrap();
            tx.commit().await.unwrap();
        } else {
            let start = bench.delivery.start_erasure(&mut tx, ERASURE, &subject);
            receipt = start.await.unwrap();
            let mut gate = bench.pool().begin().await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(PART_LOCK)
                .execute(&mut *gate)
                .await
                .unwrap();
            part = slice(&bench);
            until_part_held_on(&mut *gate).await;
            tx.commit().await.unwrap();
            gate.commit().await.unwrap();
        }
        assert_eq!(receipt.tables[0].cancelled.len(), 1, "{part_first}");
        part.await.unwrap();
        bench.work().await;
        assert_eq!(called(&bench), ["bo@example.com"], "{part_first}");
        assert_eq!(bench.count(theirs).await, 1);
    }
    bench.done().await;
}

/// They share the list lock until each commits, whoever is on them.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn two_groups_handed_over_at_once_take_turns_or_answer_busy() {
    let bench = open_bench().await;
    let (message, who) = (news(), readers(2));
    let next = Uuid::from_u128(0x91);
    let hand_over = || queue_by(&bench, &bench.delivery, next, &message, &who[..1]);
    let mut tx = bench.pool().begin().await.unwrap();
    let first = bench
        .delivery
        .queue_group(&mut tx, GROUP, &message, &who[1..]);
    assert_eq!(first.await.unwrap().queued, 1);
    let refused = hand_over().await;
    assert!(matches!(refused, Err(DeliveryError::Busy)));
    assert_eq!(bench.count("delivery.message").await, 0, "nothing is saved");
    let commit = async {
        until_waiting(&bench).await;
        tx.commit().await.unwrap();
    };
    let (second, ()) = tokio::join!(hand_over(), commit);
    assert_eq!(second.unwrap().queued, 1);
    bench.work().await;
    assert_eq!(bench.provider.sent(), 2);
    bench.done().await;
}

/// An address given with no time marks no row, so whatever ends the entry must clear it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deleted_contacts_address_is_not_kept_however_their_entry_ends() {
    let bench = open_bench().await;
    let subject = Subject::contact(SubjectAddress::new(address(READER)));
    let list = [READER, "other@example.com"].map(|to| Recipient::contact(address(to)));
    for ending in ["queued", "expired", "cancelled", "restored"] {
        forget_erasures(&bench).await;
        bench.acme.changes.lock().unwrap().clear();
        queue(&bench, &list).await;
        let _ = committed!(bench, |conn| bench
            .delivery
            .forget_person(conn, ERASURE, &subject, None))
        .unwrap();
        match ending {
            "expired" => {
                bench
                    .run("UPDATE delivery.message SET expires_at = now()")
                    .await;
                bench.work().await;
            }
            "cancelled" => assert_eq!(cancel(&bench).await, 2),
            "restored" => {
                let restored = bench.process(1).await;
                let found = restored.recover_stops(Utc::now()).await.unwrap();
                let release = committed!(bench, |conn| restored.release_after_restore(
                    conn,
                    MessageKind::Optional,
                    Some(&found)
                ));
                assert_eq!(release.unwrap().closed, 2);
            }
            _ => bench.work().await,
        }
        let theirs = "delivery.message WHERE address = 'reader0@example.com'";
        assert_eq!(bench.count(theirs).await, 0, "{ending}");
        let cleared = "delivery.message WHERE erasure_id IS NOT NULL
            AND forgotten_at IS NOT NULL AND inputs IS NULL";
        assert_eq!(bench.count(cleared).await, 1, "{ending}");
        let told = bench.acme.changes.lock().unwrap().clone();
        assert_eq!(told.len(), 2, "{ending}");
        let named = |to: &str| {
            let is_to = |given: &underlay_email::EmailAddress| given.email == to;
            told.iter()
                .filter(|change| change.address.as_ref().is_some_and(is_to))
                .count()
        };
        assert_eq!(
            (named(READER), named("other@example.com")),
            (0, 1),
            "{ending}"
        );
        let out = left_out(&bench, None).await;
        let is_theirs = |one: &crate::LeftOut| {
            one.address
                .as_ref()
                .is_some_and(|given| given.email == READER)
        };
        assert!(!out.iter().any(is_theirs), "{ending}");
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn cancelling_ends_a_list_that_is_being_queued() {
    let bench = open_bench().await;
    let mut gate = bench.pool().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(PART_LOCK)
        .execute(&mut *gate)
        .await
        .unwrap();
    slow_parts(&bench).await;
    let who = readers(230);
    // One part has 200 rows and has not committed. The other 30 are only listed.
    queue(&bench, &who).await;
    let part = slice(&bench);
    until_part_held_on(&mut *gate).await;
    let cancelling = cancel(&bench);
    let release = async {
        until_lock_waiters_on(&mut *gate, 2).await;
        gate.commit().await.unwrap();
    };
    let (cancelled, ()) = tokio::join!(cancelling, release);
    assert_eq!(cancelled, 230);
    part.await.unwrap();
    bench.work().await;
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 0);
    let ended = counts(&bench).await;
    let cancelled = ended.because(MessageStatus::Cancelled, "group_cancelled");
    assert_eq!((cancelled, ended.total()), (230, 230));
    let first = left_out(&bench, None).await;
    let rest = left_out(&bench, Some(first[199].message_id)).await;
    assert_eq!((first.len(), rest.len()), (200, 30));
    assert!(first[0].address.is_some());

    // The cancel is first, and not committed when the part comes.
    clear(&bench).await;
    bench.acme.changes.lock().unwrap().clear();
    queue(&bench, &who).await;
    let mut tx = bench.pool().begin().await.unwrap();
    let ended = bench.delivery.cancel_group(&mut tx, GROUP).await;
    assert_eq!(ended.unwrap(), 230);
    let part = slice(&bench);
    tokio::time::sleep(Duration::from_millis(300)).await;
    tx.commit().await.unwrap();
    part.await.unwrap();
    bench.work().await;
    assert_eq!(of(&bench, MessageStatus::Cancelled).await, 230);
    assert_eq!(bench.provider.sent(), 0);
    let told = bench.acme.changes.lock().unwrap().len();
    assert_eq!(told, 230, "each was ended once");

    // One that is queued and begins to be sent while the cancel waits for it is not
    // called cancelled, because it may arrive.
    clear(&bench).await;
    bench.run("DROP TRIGGER slow ON delivery.message").await;
    queue(&bench, &who[..2]).await;
    let mut tx = bench.pool().begin().await.unwrap();
    sqlx::query("UPDATE delivery.message SET status = 'sending' WHERE address LIKE 'reader0@%'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let cancelling = async {
        assert_eq!(cancel(&bench).await, 1);
    };
    let sending = async {
        until_waiting(&bench).await;
        tx.commit().await.unwrap();
    };
    tokio::join!(cancelling, sending);
    assert_eq!(of(&bench, MessageStatus::Sending).await, 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restored_list_is_never_sent_again() {
    let bench = open_bench().await;
    let who = readers(210);
    let mut number = 0;
    for backup in ["before", "during", "after"] {
        for meanwhile in ["nothing", "cancelled", "expired"] {
            let which = format!("{backup} {meanwhile}");
            clear(&bench).await;
            bench.run("DROP TABLE IF EXISTS backup").await;
            let old = bench.process(number).await;
            let message = news();
            let save = || queue_by(&bench, &old, GROUP, &message, &who);
            // The backup is of the list before a part, between two, and with all queued.
            assert_eq!(save().await.unwrap().queued, 210, "{which}");
            let part = "WITH part AS (SELECT id FROM delivery.message LIMIT 200)
                UPDATE delivery.message SET status = 'queued' WHERE id IN (SELECT id FROM part)";
            match backup {
                "before" => {}
                "during" => bench.run(part).await,
                _ => {
                    bench
                        .run("UPDATE delivery.message SET status = 'queued'")
                        .await
                }
            }
            bench
                .run("CREATE TABLE backup AS SELECT * FROM delivery.message")
                .await;
            // Some of it goes out. Then the database is lost.
            old.send_group(GROUP, Uuid::nil()).await.unwrap();
            let sent = bench.provider.calls.lock().unwrap().clone();
            assert!((1..=100).contains(&sent.len()), "{which}");
            bench
                .run(
                    "DELETE FROM delivery.unsubscribe_token; DELETE FROM delivery.message;
                     INSERT INTO delivery.message SELECT * FROM backup",
                )
                .await;

            number += 1;
            let restored = bench.process(number).await;
            // Another list, handed over while mail is held.
            let next = Uuid::from_u128(0x91);
            let held = queue_by(&bench, &restored, next, &news(), &who[..1]).await;
            assert_eq!(held.unwrap().queued, 1);
            match meanwhile {
                "cancelled" => {
                    let ended = committed!(bench, |conn| restored.cancel_group(conn, GROUP));
                    assert_eq!(ended.unwrap(), 0);
                }
                "expired" => {
                    bench
                        .run(
                            "UPDATE delivery.message SET expires_at = now()
                             WHERE group_id = '00000000-0000-0000-0000-000000000090'",
                        )
                        .await
                }
                _ => {}
            }
            restored.sweep().await.unwrap();
            restored.send_group(GROUP, Uuid::nil()).await.unwrap();
            bench.work_as(&restored).await;
            let same = "delivery.message m JOIN backup b ON b.id = m.id AND b.status = m.status";
            assert_eq!(bench.count(same).await, 210, "{which}: held as it was");

            // The provider tells us about one that the restore forgot.
            let (id, to, _) = &sent[0];
            let key = format!("{which} delivered");
            let told = event(EventKind::Delivered, &key, Some(*id), to);
            restored.record_event(&told).await.unwrap();
            assert_eq!(bench.status(*id).await, "delivered", "{which}");

            let found = restored.recover_stops(Utc::now()).await.unwrap();
            let kind = MessageKind::Optional;
            let (mut closed, mut finished) = (0, false);
            for _ in 0..9 {
                let step = committed!(bench, |conn| restored.release_after_restore(
                    conn,
                    kind,
                    Some(&found)
                ))
                .unwrap();
                closed += step.closed;
                finished = step.finished;
                if finished {
                    break;
                }
            }
            assert_eq!(closed, 210, "{which}");
            assert!(finished, "{which}");
            let all = counts(&bench).await;
            let ended = all.because(MessageStatus::Unknown, "restored");
            assert_eq!((ended, all.total()), (209, 210), "{which}");
            bench.later().await;
            restored.sweep().await.unwrap();
            bench.work_as(&restored).await;
            assert_eq!(
                bench.provider.sent(),
                sent.len(),
                "{which}: none goes again"
            );

            // From before the restore, and as if it had not been in the backup.
            let lost = Uuid::from_u128(0x92);
            let again = queue_by(&bench, &restored, lost, &message, &who).await;
            assert!(matches!(again, Err(DeliveryError::Expired)), "{which}");
        }
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_list_that_cannot_be_ended_holds_up_no_other() {
    let bench = open_bench().await;
    let broken = Uuid::from_u128(0x91);
    let template = || Template::new("receipt", "1", serde_json::json!({}));
    let offers = GroupMessage::new("offers", Utc::now(), template());
    let queued = queue_by(&bench, &bench.delivery, broken, &offers, &readers(220)).await;
    assert_eq!(queued.unwrap().queued, 220);
    bench
        .run("UPDATE delivery.message SET expires_at = now()")
        .await;
    *bench.acme.fails_for.lock().unwrap() = Some("offers");
    queue(&bench, &readers(5)).await;
    // Nor does one that no process can render.
    let lost = Uuid::from_u128(0x92);
    let queued = queue_by(&bench, &bench.delivery, lost, &news(), &readers(2)).await;
    assert_eq!(queued.unwrap().queued, 2);
    bench
        .run(
            "UPDATE delivery.message SET template_key = 'lost'
             WHERE group_id = '00000000-0000-0000-0000-000000000092'",
        )
        .await;
    let started = Instant::now();
    bench.work().await;
    assert!(started.elapsed() < Duration::from_secs(30), "it ends");
    assert_eq!(of(&bench, MessageStatus::Sent).await, 5);
    assert_eq!(bench.provider.sent(), 5);
    let failed = "platform.job WHERE status = 'failed'";
    assert_eq!(bench.count(failed).await, 0);
    let stuck = "delivery.message WHERE purpose = 'offers' AND status = 'listed'";
    assert_eq!(bench.count(stuck).await, 220);

    // One whose change fails keeps back only itself.
    *bench.acme.fails_for.lock().unwrap() = Some(READER);
    sweep(&bench).await;
    assert_eq!(bench.count(stuck).await, 1);
    *bench.acme.fails_for.lock().unwrap() = None;
    sweep(&bench).await;
    let all = committed!(bench, |conn| bench.delivery.group_counts(conn, broken)).unwrap();
    assert_eq!((all.of(MessageStatus::Expired), all.total()), (220, 220));
    let told = bench.acme.changes.lock().unwrap().clone();
    let expired = |change: &&crate::MessageChange| change.status == Some(MessageStatus::Expired);
    assert_eq!(told.iter().filter(expired).count(), 220);

    // What was queued still goes when the next part cannot be.
    clear(&bench).await;
    queue(&bench, &readers(3)).await;
    bench
        .run(
            "UPDATE delivery.message SET status = 'queued' WHERE address LIKE 'reader0@%';
             CREATE FUNCTION public.broken() RETURNS TRIGGER AS $$
             BEGIN RAISE EXCEPTION 'broken'; END; $$ LANGUAGE plpgsql;
             CREATE TRIGGER broken BEFORE UPDATE ON delivery.message FOR EACH ROW
             WHEN (OLD.status = 'listed') EXECUTE FUNCTION public.broken()",
        )
        .await;
    slice(&bench).await.unwrap();
    assert_eq!(called(&bench), [READER]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_sign_in_code_does_not_wait_for_a_list_of_20_000() {
    let bench = open_bench().await;
    let mut who = readers(19_999);
    who.push(Recipient::person(ANN, None));
    let send = || async {
        // Someone on the list with an account, and one without.
        let started = Instant::now();
        for to in [code(Some(ANN), "ann@example.com"), code(None, READER)] {
            let sent = bench.delivery.send_code(to).await.unwrap();
            assert_eq!(sent, CodeOutcome::Accepted);
        }
        started.elapsed() / 2
    };
    let mut alone = Vec::new();
    for _ in 0..20 {
        alone.push(send().await);
    }
    let (delivery, pool) = (bench.delivery.clone(), bench.pool().clone());
    let saving = tokio::spawn(async move {
        let started = Instant::now();
        let mut tx = pool.begin().await.unwrap();
        let message = news_with(serde_json::json!({ "issue": 7 }));
        let queued = delivery.queue_group(&mut tx, GROUP, &message, &who).await;
        assert_eq!(queued.unwrap().queued, 20_000);
        let saved = started.elapsed();
        // The product is slow to commit.
        tokio::time::sleep(Duration::from_millis(500)).await;
        tx.commit().await.unwrap();
        saved
    });
    let mut during = Vec::new();
    while !saving.is_finished() {
        during.push(send().await);
    }
    let saved = saving.await.unwrap();
    alone.sort_unstable();
    during.sort_unstable();
    let middle = |times: &[Duration]| times[times.len() / 2];
    println!(
        "saving 20,000 took {saved:?}; a code took {:?} alone (longest {:?}), and {:?} meanwhile \
         (longest {:?} of {})",
        middle(&alone),
        alone[alone.len() - 1],
        middle(&during),
        during[during.len() - 1],
        during.len()
    );
    assert!(during[during.len() - 1] < Duration::from_secs(1));
    assert!(during.len() > 5, "it was not measured");
    assert_eq!(of(&bench, MessageStatus::Listed).await, 20_000);
    // It is queued in short parts, and a code does not wait for those either.
    let sent: DateTime<Utc> = Utc::now();
    let part = slice(&bench);
    while !part.is_finished() {
        assert!(send().await < Duration::from_secs(1));
    }
    part.await.unwrap();
    assert!(Utc::now() - sent < TimeDelta::seconds(20));
    assert_eq!(of(&bench, MessageStatus::Listed).await, 19_800);
    bench.done().await;
}
