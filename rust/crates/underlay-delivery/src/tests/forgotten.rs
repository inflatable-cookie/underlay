//! A contact deleted by an address given with no time: that marks no row, and still nothing
//! that waits for them is sent. On real Postgres.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde_json::json;
use tokio::sync::Notify;
use underlay_email::DeliveryOutcome;
use uuid::Uuid;

use super::erasure::Holds;
use super::groups::{cancel, queue as queue_list, sweep};
use super::held;
use super::lists::{forget_erasures, open_bench, ERASURE, READER};
use super::product::{accepted, address, committed, settings, started_with, Act, Bench};
use super::send::{code, everything, refused, try_later, unknown};
use crate::{
    CodeOutcome, DeliveryError, EraseKind, OptionalMessage, Recipient, ServiceMessage, Subject,
    SubjectAddress, Template, Throttle,
};

const OTHER: &str = "other@example.com";

fn template() -> Template {
    Template::new("receipt", "1", json!({ "order": "A-1" }))
}

fn offer(to: &str) -> OptionalMessage {
    let who = Recipient::contact(address(to));
    OptionalMessage::new("offers", who, Utc::now(), template())
}

async fn queue_offer(bench: &Bench, to: &str) -> Uuid {
    let queued = committed!(bench, |conn| bench.delivery.queue_optional(
        conn,
        to,
        &offer(to)
    ));
    queued.unwrap().id
}

fn subject() -> Subject {
    Subject::contact(SubjectAddress::new(address(READER)))
}

async fn forget(bench: &Bench) {
    let _ = committed!(bench, |conn| bench.delivery.forget_person(
        conn,
        ERASURE,
        &subject(),
        None
    ))
    .unwrap();
}

/// How often the provider was called for this address.
fn calls(bench: &Bench, to: &str) -> usize {
    let calls = bench.provider.calls.lock().unwrap();
    calls.iter().filter(|(_, called, _)| called == to).count()
}

async fn ended(bench: &Bench, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, reason FROM delivery.message WHERE id = $1")
        .bind(id)
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

fn is(status: &str, reason: &str) -> (String, Option<String>) {
    (status.into(), Some(reason.into()))
}

/// No table and no callback names them.
async fn nothing_names_them(bench: &Bench, case: &str) {
    assert!(!everything(bench).await.contains(READER), "{case}");
    let tokens = "delivery.unsubscribe_token WHERE address = 'reader0@example.com'";
    assert_eq!(bench.count(tokens).await, 0, "{case}");
    let hashed = "delivery.attempt a JOIN delivery.message m ON m.id = a.message_id
        WHERE m.erasure_id IS NOT NULL
            AND (a.address_hash IS NOT NULL OR a.content_hash IS NOT NULL)";
    assert_eq!(bench.count(hashed).await, 0, "{case}");
    let told = bench.acme.changes.lock().unwrap().clone();
    let named = |to: &str| {
        told.iter()
            .filter(|change| {
                change
                    .address
                    .as_ref()
                    .is_some_and(|given| given.email == to)
            })
            .count()
    };
    assert_eq!(named(READER), 0, "{case}");
}

async fn fresh(bench: &Bench) {
    forget_erasures(bench).await;
    bench.run("DELETE FROM delivery.throttle_claim").await;
    bench.acme.changes.lock().unwrap().clear();
}

/// A hold was placed after the erasure had cleared its kinds. The message names nobody, so it
/// might be about whoever the hold is for.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_joins_late_is_not_sent_and_stays_while_a_hold_keeps_it() {
    let mut bench = open_bench().await;
    fresh(&bench).await;
    let message = queue_offer(&bench, READER).await;
    forget(&bench).await;
    let whole = "delivery.message WHERE address IS NOT NULL AND erasure_id IS NOT NULL
        AND forgotten_at IS NULL";
    // The second time the hold is on something else, so this one is over.
    for (class, left) in [("delivery.messages", 1), ("delivery.stops", 0)] {
        let mut settings = settings(0);
        settings.delete_guard = Some(Arc::new(Holds(class, Vec::new())));
        let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
        let started = started_with(bench.pool(), held(None), acme, provider, settings).await;
        bench.delivery = started.unwrap();
        bench.work().await;
        assert_eq!(ended(&bench, message).await, is("cancelled", "erased"));
        bench.delivery.sweep().await.unwrap();
        assert_eq!(bench.count(whole).await, left);
    }
    assert_eq!(calls(&bench, READER), 0);
    nothing_names_them(&bench, "after the hold").await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deleted_contact_is_not_sent_what_was_queued() {
    let bench = open_bench().await;
    for case in ["offer", "receipt", "campaign", "expired", "cancelled"] {
        fresh(&bench).await;
        let listed = case == "campaign" || case == "cancelled";
        if listed {
            let list = [READER, OTHER].map(|to| Recipient::contact(address(to)));
            assert_eq!(queue_list(&bench, &list).await.queued, 2);
            // As the first part of the list leaves them.
            bench
                .run("UPDATE delivery.message SET status = 'queued'")
                .await;
        } else {
            for to in [READER, OTHER] {
                if case == "receipt" {
                    let who = Recipient::contact(address(to));
                    let receipt = ServiceMessage::new(to, "sign_in", who, Utc::now(), template());
                    committed!(bench, |conn| bench.delivery.queue(conn, &receipt)).unwrap();
                } else {
                    queue_offer(&bench, to).await;
                }
            }
        }
        forget(&bench).await;
        match case {
            "expired" => {
                bench.run("DELETE FROM platform.job").await;
                bench
                    .run("UPDATE delivery.message SET expires_at = now()")
                    .await;
                bench.delivery.sweep().await.unwrap();
            }
            "cancelled" => assert_eq!(cancel(&bench).await, 2),
            _ => bench.work().await,
        }
        let sent = usize::from(!["expired", "cancelled"].contains(&case));
        assert_eq!(
            (calls(&bench, READER), calls(&bench, OTHER)),
            (0, sent),
            "{case}"
        );
        let theirs = "delivery.message WHERE status = 'cancelled' AND erasure_id IS NOT NULL
            AND forgotten_at IS NOT NULL AND inputs IS NULL";
        assert_eq!(bench.count(theirs).await, 1, "{case}");
        nothing_names_them(&bench, case).await;
    }

    // Whoever has the address now can still be written to.
    fresh(&bench).await;
    forget(&bench).await;
    let back = queue_offer(&bench, READER).await;
    bench.work().await;
    assert_eq!(ended(&bench, back).await, ("sent".into(), None));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deleted_contact_is_not_tried_again() {
    let bench = open_bench().await;
    let doubt = &bench.provider.refuses_duplicates;
    bench.acme.limit(Throttle::once_ever("welcome"));
    for (first, status) in [(try_later(), "cancelled"), (unknown(), "unknown")] {
        // Between two tries.
        fresh(&bench).await;
        doubt.store(true, Ordering::Relaxed);
        bench.provider.will([first.clone()]);
        let id = queue_offer(&bench, READER).await;
        bench.work().await;
        assert_eq!(ended(&bench, id).await.0, "queued");
        forget(&bench).await;
        sweep(&bench).await;
        assert_eq!(ended(&bench, id).await, is(status, "erased"));
        assert_eq!(calls(&bench, READER), 1, "{status}");
        nothing_names_them(&bench, status).await;
        assert_eq!(bench.count("delivery.throttle_claim").await, 0, "{status}");
    }

    // During a call. What the provider took has gone, and stays as it is.
    for (answer, status) in [
        (try_later(), "cancelled"),
        (unknown(), "unknown"),
        (refused(), "failed"),
        (accepted("pm-1"), "sent"),
    ] {
        fresh(&bench).await;
        let gone = matches!(answer, DeliveryOutcome::Accepted { .. });
        let gate = Arc::new(Notify::new());
        let act = Act::Hold(gate.clone(), answer);
        bench.provider.script.lock().unwrap().push_back(act);
        let id = queue_offer(&bench, READER).await;
        let during = async {
            while calls(&bench, READER) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            forget(&bench).await;
            gate.notify_one();
        };
        tokio::join!(bench.work(), during);
        assert_eq!(ended(&bench, id).await.0, status);
        sweep(&bench).await;
        assert_eq!(ended(&bench, id).await.0, status);
        assert_eq!(calls(&bench, READER), 1, "{status}");
        if !gone {
            nothing_names_them(&bench, status).await;
        }
    }

    // A code between two tries, and one that gets no other.
    for answers in [vec![try_later()], vec![try_later(); 3]] {
        fresh(&bench).await;
        let last = answers.len();
        bench.provider.will(answers);
        let sending = bench.delivery.send_code(code(None, READER));
        let during = async {
            while calls(&bench, READER) < last {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            forget(&bench).await;
        };
        let (outcome, ()) = tokio::join!(sending, during);
        assert_eq!(outcome.unwrap(), CodeOutcome::NotSent);
        assert_eq!(calls(&bench, READER), last);
        bench.provider.script.lock().unwrap().clear();
    }
    bench.done().await;
}

/// What waits joins the erasure like any other row, so a kind that is held stays.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_joins_an_erasure_late_is_cleared_with_its_kind() {
    let bench = open_bench().await;
    bench.provider.will([try_later()]);
    let id = queue_offer(&bench, READER).await;
    bench.work().await;
    let start = committed!(bench, |conn| bench.delivery.start_erasure(
        conn,
        ERASURE,
        &subject()
    ));
    let _ = start.unwrap();

    // A clear that is running now would miss it, so it has to wait.
    let mut tx = bench.pool().begin().await.unwrap();
    sqlx::query("SELECT FROM delivery.erasure FOR NO KEY UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    let busy = tokio::time::timeout(
        Duration::from_secs(1),
        bench.delivery.close(id, Some("test")),
    )
    .await
    .expect("joining must skip the locked erasure");
    assert!(matches!(busy, Err(DeliveryError::Busy)), "{busy:?}");
    tx.rollback().await.unwrap();

    sweep(&bench).await;
    assert_eq!(ended(&bench, id).await, is("cancelled", "erased"));
    assert_eq!(calls(&bench, READER), 1);
    let kept = "delivery.message WHERE erasure_id IS NOT NULL
        AND forgotten_at IS NULL AND address IS NOT NULL";
    assert_eq!(bench.count(kept).await, 1);
    for kind in [EraseKind::Messages, EraseKind::Tokens] {
        let _ = committed!(bench, |conn| bench.delivery.erase(conn, ERASURE, kind)).unwrap();
    }
    nothing_names_them(&bench, "held").await;
    bench.done().await;
}

/// Code that did not check wrote about the person after every kind was cleared.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_that_was_written_late_joins_and_is_cleared_once() {
    let bench = open_bench().await;
    let person = Uuid::from_u128(7);
    let who = Subject::person(person);
    let mark =
        async |whose| committed!(bench, |conn| bench.delivery.mark_late(conn, ERASURE, whose));
    let early = mark(person).await;
    assert!(matches!(early, Err(DeliveryError::ErasureNotStarted)));
    let first = committed!(bench, |conn| {
        bench.delivery.forget_person(conn, ERASURE, &who, None)
    });
    let _ = first.unwrap();
    let late = format!(
        "INSERT INTO delivery.throttle_claim (id, person_id, throttle_key, state, reserved_at)
         VALUES (gen_random_uuid(), '{person}', 'late', 'released', now());
         INSERT INTO delivery.consent_record (id, person_id, purpose, decision, decided_at,
             place, action, evidence, imported)
         VALUES (gen_random_uuid(), '{person}', 'offers', 'granted', now(), 'x', 'imported',
             'late', true)"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(late))
        .execute(bench.pool())
        .await
        .unwrap();
    let another = mark(Uuid::from_u128(8)).await;
    assert!(matches!(another, Err(DeliveryError::ErasureDiffers)));
    let kinds = [
        EraseKind::Throttles,
        EraseKind::Consent { keep_until: None },
    ];
    // Not marked yet, so not cleared. Then once, and nothing the next time.
    for (marks, rows) in [(false, 0), (true, 1), (true, 0)] {
        if marks {
            mark(person).await.unwrap();
        }
        for kind in kinds {
            let again = committed!(bench, |conn| bench.delivery.erase(conn, ERASURE, kind));
            let again = again.unwrap();
            assert!(again.repeated);
            let tables = again.tables.iter();
            let touched: usize = tables.map(|t| t.cleared.len() + t.deleted.len()).sum();
            assert_eq!(touched, rows, "{kind:?}");
        }
    }
    // The same stop again and again, before and after it is cleared. One stays, without a name.
    for clears in [false, false, true, false, true] {
        let stop = format!(
            "INSERT INTO delivery.suppression (id, address, address_hash, address_key_id, scope,
                 reason, source, person_id, stopped_at)
             VALUES (gen_random_uuid(), 'late@example.com', 'z', (SELECT min(id) FROM
                 delivery.hash_key WHERE use = 'address'), 'all', 'unsubscribed', 'import',
                 '{person}', now())"
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(stop))
            .execute(bench.pool())
            .await
            .unwrap();
        mark(person).await.unwrap();
        if clears {
            let erase = committed!(bench, |conn| {
                bench.delivery.erase(conn, ERASURE, EraseKind::Stops)
            });
            let _ = erase.unwrap();
            assert_eq!(bench.count("delivery.suppression").await, 1);
        }
    }
    assert!(!everything(&bench).await.contains("late"));
    bench.done().await;
}

/// A bounce of a late message names nobody. Whichever kind went first, it loses its address
/// with the message, and what support lifts after that stays lifted.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stop_that_a_late_message_caused_goes_with_it() {
    let bench = open_bench().await;
    let person = Uuid::from_u128(7);
    let who = Subject::person(person);
    let start = committed!(bench, |conn| bench
        .delivery
        .start_erasure(conn, ERASURE, &who));
    let _ = start.unwrap();
    let erase =
        async |kind| committed!(bench, |conn| bench.delivery.erase(conn, ERASURE, kind)).unwrap();
    let _ = erase(EraseKind::Stops).await;
    for number in 1..=2 {
        let key = |kind| format!("(SELECT min(id) FROM delivery.hash_key WHERE use = '{kind}')");
        let (address_key, dedupe_key) = (key("address"), key("dedupe"));
        let late = format!(
            "WITH late AS (
                 INSERT INTO delivery.message (id, dedupe_hash, dedupe_key_id, channel, kind,
                     purpose, person_id, address, address_hash, address_key_id, expires_at, status,
                     status_at)
                 VALUES (gen_random_uuid(), 'x{number}', {dedupe_key}, 'email', 'service',
                     'offers', '{person}', 'late@example.com', 'h', {address_key}, now(), 'sent',
                     now())
                 RETURNING id)
             INSERT INTO delivery.suppression (id, address, address_hash, address_key_id, scope,
                 reason, source, message_id, stopped_at)
             SELECT gen_random_uuid(), 'late@example.com', 'y{number}', {address_key}, 'all',
                 'hard_bounce', 'provider_event', id, now() FROM late"
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(late))
            .execute(bench.pool())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let marked = committed!(bench, |conn| {
            bench.delivery.mark_late(conn, ERASURE, person)
        });
        marked.unwrap();
        let done = erase(EraseKind::Messages).await;
        assert_eq!(done.repeated, number == 2);
        let mut tables = done.tables.iter();
        assert!(tables.any(|t| t.table == "suppression" && t.cleared.len() == 1));
        assert!(!everything(&bench).await.contains("late@"), "{number}");
        // Support lifts it, and that is not forgotten.
        sqlx::raw_sql(
            "UPDATE delivery.suppression SET released_at = now(), release_reason = 'mistake'",
        )
        .execute(bench.pool())
        .await
        .unwrap();
        bench.delivery.sweep().await.unwrap();
        let _ = erase(EraseKind::Messages).await;
        assert_eq!(bench.count("delivery.suppression").await, number);
    }
    bench.done().await;
}
