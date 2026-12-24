//! Erasure, receipts and export, on real Postgres.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{json, Value};
use sqlx::PgConnection;
use underlay_db::{DeleteGuard, DeleteRefused};
use uuid::Uuid;

use super::database::insert;
use super::held;
use super::product::{
    address, bench, committed, event, hex, settings, started_with, Bench, ANN, BO,
};
use super::stops::suppress;
use crate::export::EXPORTED;
use crate::{
    DeliveryError, EraseKind, ErasureReceipt, EventKind, FoundBy, Stop, StopCheck, StopOwner,
    Subject, SubjectAddress, SubjectExport, SuppressionSource,
};

const SHARED: &str = "shared@example.com";

fn ann() -> Subject {
    Subject::person(ANN).with_address(today())
}

/// Confirmed as theirs for everything a test adds.
fn today() -> SubjectAddress {
    let (now, day) = (Utc::now(), TimeDelta::days(1));
    SubjectAddress::new(address(SHARED)).theirs(now - day, now + day)
}

fn off(owner: StopOwner) -> Stop {
    let source = SuppressionSource::Preferences;
    Stop::unsubscribed(address(SHARED), "newsletter", owner, source)
}

pub(super) async fn start(
    bench: &Bench,
    id: u128,
    who: &Subject,
) -> Result<ErasureReceipt, DeliveryError> {
    let id = Uuid::from_u128(id);
    committed!(bench, |conn| bench.delivery.start_erasure(conn, id, who))
}

pub(super) async fn erase(
    bench: &Bench,
    id: u128,
    kind: EraseKind,
) -> Result<ErasureReceipt, DeliveryError> {
    let id = Uuid::from_u128(id);
    committed!(bench, |conn| bench.delivery.erase(conn, id, kind))
}

pub(super) async fn export(bench: &Bench, who: &Subject) -> SubjectExport {
    let begin = "BEGIN ISOLATION LEVEL REPEATABLE READ";
    let mut tx = bench.pool().begin_with(begin).await.unwrap();
    bench.delivery.export_subject(&mut tx, who).await.unwrap()
}

/// Ann and Bo share an inbox. A contact there cannot be told from either.
async fn filled(bench: &Bench) -> [Uuid; 4] {
    let queued = bench
        .message(Some(ANN), SHARED, "newsletter", "queued")
        .await;
    let sending = bench
        .message(Some(ANN), "ann@example.com", "sign_in", "sending")
        .await;
    let contact = bench.message(None, SHARED, "newsletter", "sent").await;
    let bos = bench
        .message(Some(BO), SHARED, "newsletter", "queued")
        .await;
    for (key, message) in [("a", sending), ("b", bos)] {
        let soft = event(EventKind::SoftBounce, key, Some(message), SHARED);
        bench.delivery.record_event(&soft).await.unwrap();
    }
    let lost = event(EventKind::Complaint, "c", None, SHARED);
    bench.delivery.record_event(&lost).await.unwrap();
    for owner in [
        StopOwner::Person(ANN),
        StopOwner::Contact,
        StopOwner::Person(BO),
    ] {
        suppress(bench, off(owner)).await.unwrap();
    }
    bench
        .run(
            "UPDATE delivery.message SET status = 'queued' WHERE purpose = 'newsletter'
              AND person_id IS NOT NULL;
              UPDATE delivery.message SET status = 'sending' WHERE purpose = 'sign_in'",
        )
        .await;
    [queued, sending, contact, bos]
}

async fn everything(bench: &Bench) -> Vec<Vec<Value>> {
    let mut all = Vec::new();
    for table in ["message", "click", "suppression", "throttle_claim"] {
        all.push(bench.rows(table).await);
    }
    all
}

/// One message in the app, opened, and one throttle each, and one for the contact.
async fn limited(bench: &Bench) {
    let mut conn = bench.pool().acquire().await.unwrap();
    let shared = held(None)
        .address_hashes(&super::canonical(SHARED))
        .remove(0);
    let shared = format!("\\x{}", hex(shared.hash()));
    for (n, person) in [(1, Some(ANN)), (2, Some(BO)), (3, None)] {
        let (message, id) = (Uuid::from_u128(0xa00 + n), Uuid::from_u128(0xb00 + n));
        if person.is_some() {
            let shown = json!({
                "id": message, "dedupe_hash": format!("\\x0{n}"), "dedupe_key_id": "dedupe-1",
                "channel": "in_app", "kind": "optional", "purpose": "newsletter",
                "template_key": "receipt", "template_version": "1", "inputs": {"name": "Ann"},
                "person_id": person, "expires_at": "2099-01-01T00:00:00Z", "status": "sent",
                "status_at": "2026-01-01T00:00:00Z",
            });
            insert(&mut conn, "message", &shown).await.unwrap();
            let click = json!({
                "id": Uuid::from_u128(0xc00 + n), "message_id": message, "count": 1,
                "link": "https://acme.example/", "first_at": "2026-01-01T00:00:00Z",
                "last_at": "2026-01-01T00:00:00Z",
            });
            insert(&mut conn, "click", &click).await.unwrap();
        }
        let claim = json!({
            "id": id, "person_id": person, "throttle_key": "welcome", "state": "used",
            "address_hash": person.is_none().then_some(&shared),
            "address_key_id": person.is_none().then_some("address-1"),
            "message_id": person.map(|_| message), "reserved_at": Utc::now(),
        });
        insert(&mut conn, "throttle_claim", &claim).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn in_app_messages_and_throttles_go_with_their_person_and_are_exported() {
    let bench = bench().await;
    limited(&bench).await;
    async fn ids(bench: &Bench, table: &str) -> Vec<u128> {
        let rows = bench.rows(table).await;
        let id = |row: &Value| {
            row["id"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap()
                .as_u128()
        };
        rows.iter().map(id).collect()
    }
    let found = export(&bench, &ann()).await;
    let mut tables: Vec<_> = found
        .rows
        .iter()
        .map(|row| (row.table, row.found_by))
        .collect();
    tables.sort_unstable_by_key(|(table, found)| (*table, *found as u8));
    assert_eq!(
        tables,
        [
            ("click", FoundBy::Person),
            ("message", FoundBy::Person),
            ("throttle_claim", FoundBy::Person),
            ("throttle_claim", FoundBy::Hash),
        ]
    );
    // Without a time the contact's claim is not hers, and staff are told that it exists.
    let untimed = Subject::person(ANN).with_address(address(SHARED));
    let found = export(&bench, &untimed).await;
    assert_eq!((found.rows.len(), found.others), (3, true));

    let receipt = start(&bench, 1, &ann()).await.unwrap();
    let marked = |table| {
        let table = receipt.tables.iter().find(|t| t.table == table).unwrap();
        table.marked.iter().map(Uuid::as_u128).collect::<Vec<_>>()
    };
    assert_eq!(
        (marked("message"), marked("throttle_claim")),
        (vec![0xa01], vec![0xb01, 0xb03])
    );
    // Neither kind takes the other along, nor does clearing the emails.
    let _ = erase(&bench, 1, EraseKind::Messages).await.unwrap();
    assert_eq!(ids(&bench, "message").await, [0xa01, 0xa02]);
    let receipt = erase(&bench, 1, EraseKind::InApp).await.unwrap();
    let deleted: Vec<_> = receipt
        .tables
        .iter()
        .map(|t| (t.table, t.deleted.len()))
        .collect();
    assert_eq!(deleted, [("message", 1), ("click", 1)]);
    assert_eq!(ids(&bench, "message").await, [0xa02]);
    assert_eq!(ids(&bench, "click").await, [0xc02]);
    assert_eq!(ids(&bench, "throttle_claim").await, [0xb01, 0xb02, 0xb03]);
    let receipt = erase(&bench, 1, EraseKind::Throttles).await.unwrap();
    assert_eq!(receipt.tables[0].deleted.len(), 2);
    assert_eq!(ids(&bench, "throttle_claim").await, [0xb02]);
    for kind in [EraseKind::InApp, EraseKind::Throttles] {
        let again = erase(&bench, 1, kind).await.unwrap();
        assert!(again.repeated && again.tables.is_empty());
    }
    let found = export(&bench, &Subject::person(ANN)).await;
    assert!(found
        .rows
        .iter()
        .all(|row| row.table.starts_with("erasure")));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_erasure_marks_cancels_and_clears_only_their_rows() {
    let bench = bench().await;
    let [queued, sending, contact, bos] = filled(&bench).await;
    let error = erase(&bench, 1, EraseKind::Messages).await.unwrap_err();
    assert_eq!(error.code(), "delivery.erasure_not_started");

    let receipt = start(&bench, 1, &ann()).await.unwrap();
    let [messages, events, stops, consent, tokens, throttles] = &receipt.tables[..] else {
        panic!("{receipt:?}");
    };
    assert_eq!(messages.marked, [queued, sending, contact]);
    assert_eq!(messages.cancelled, [queued]);
    assert_eq!(
        events.marked.len(),
        2,
        "hers, and the one that named nobody"
    );
    assert_eq!(
        stops.marked.len(),
        3,
        "hers, the contact's and the complaint"
    );
    assert!(consent.marked.is_empty() && tokens.marked.is_empty());
    assert!(throttles.marked.is_empty());
    assert_eq!(bench.status(sending).await, "sending");
    assert_eq!(bench.status(bos).await, "queued");

    // Held: nothing sends to her, and every stop still stops.
    assert_eq!(
        bench.check(Some(ANN), "new@example.com", "sign_in").await,
        StopCheck::Erased
    );
    assert_eq!(
        bench.check(None, SHARED, "newsletter").await,
        StopCheck::Stopped
    );

    let before = bench.rows("message").await;
    for kind in [EraseKind::Stops, EraseKind::Messages] {
        let receipt = erase(&bench, 1, kind).await.unwrap();
        let text = serde_json::to_string(&receipt).unwrap();
        assert!(
            !text.contains('@') && !text.contains(&ANN.to_string()),
            "{text}"
        );
        let again = erase(&bench, 1, kind).await.unwrap();
        assert!(again.repeated && again.tables.is_empty());
        assert_eq!((again.at, again.kind), (receipt.at, receipt.kind));
    }
    let after = bench.rows("message").await;
    for (before, after) in before.iter().zip(&after) {
        if before["id"] == bos.to_string() {
            assert_eq!(before, after);
            continue;
        }
        for column in ["person_id", "address", "inputs"] {
            assert_eq!(after[column], Value::Null);
        }
        for column in [
            "address_hash",
            "dedupe_hash",
            "status",
            "purpose",
            "created_at",
        ] {
            assert_eq!(after[column], before[column], "{column}");
        }
    }
    let of = |rows: Vec<Value>, column: &str, id: Uuid| {
        let id = json!(id);
        rows.into_iter()
            .filter(|row| row[column] == id)
            .collect::<Vec<_>>()
    };
    for attempt in of(bench.rows("attempt").await, "message_id", sending) {
        for column in [
            "address",
            "address_hash",
            "content_hash",
            "provider_message_id",
        ] {
            assert_eq!(attempt[column], Value::Null);
        }
    }
    let erasure = Uuid::from_u128(1);
    for row in of(bench.rows("provider_event").await, "erasure_id", erasure) {
        assert_eq!(row["address_hash"], Value::Null);
        assert_ne!(row["event_hash"], Value::Null, "a repeat is still a repeat");
    }
    let stops = of(bench.rows("suppression").await, "erasure_id", erasure);
    assert_eq!(
        stops.len(),
        2,
        "her unsubscribe and the contact's became one"
    );
    for stop in stops {
        assert_eq!(
            (&stop["address"], &stop["person_id"]),
            (&Value::Null, &Value::Null)
        );
    }
    assert_eq!(
        bench.check(Some(BO), SHARED, "newsletter").await,
        StopCheck::Stopped
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_late_event_adds_only_a_stop_and_puts_no_address_back() {
    let bench = bench().await;
    let message = bench.message(Some(ANN), SHARED, "newsletter", "sent").await;
    let _ = start(&bench, 1, &ann()).await.unwrap();
    let late = event(EventKind::Unsubscribed, "held", Some(message), SHARED);
    bench.delivery.record_event(&late).await.unwrap();
    let _ = erase(&bench, 1, EraseKind::Messages).await.unwrap();
    for (key, kind) in [("b", EventKind::HardBounce), ("c", EventKind::Complaint)] {
        let late =
            event(kind, key, Some(message), SHARED).with_provider_message_id(Some("pm-1".into()));
        bench.delivery.record_event(&late).await.unwrap();
        bench.delivery.record_event(&late).await.unwrap();
    }
    let stops = bench.rows("suppression").await;
    assert_eq!(stops.len(), 3);
    for stop in &stops {
        for column in ["address", "person_id", "message_id"] {
            assert_eq!(stop[column], Value::Null);
        }
        let owned = stop["reason"] == "unsubscribed";
        assert_eq!(stop["erasure_id"].is_string(), owned);
    }
    for event in bench.rows("provider_event").await {
        assert_eq!(event["address_hash"], Value::Null);
        assert_eq!(event["provider_message_id"], Value::Null);
    }
    let changes = bench.acme.changes.lock().unwrap().clone();
    assert!(changes
        .iter()
        .all(|change| change.person_id.is_none() && change.address.is_none()));
    assert_eq!(
        bench.check(None, SHARED, "sign_in").await,
        StopCheck::Stopped
    );
    // A stop of hers added later is kept as a hash too.
    suppress(&bench, off(StopOwner::Person(ANN))).await.unwrap();
    assert_eq!(bench.rows("suppression").await.len(), 3);
    bench.done().await;
}

/// A contact's message, event and stop at the shared inbox, all from one moment.
async fn from_2020(bench: &Bench) -> BTreeSet<Uuid> {
    let contact = bench.message(None, SHARED, "newsletter", "sent").await;
    let lost = event(EventKind::Delivered, "lost", None, SHARED);
    bench.delivery.record_event(&lost).await.unwrap();
    suppress(bench, off(StopOwner::Contact)).await.unwrap();
    bench
        .run(
            "UPDATE delivery.message SET created_at = '2020-06-01T00:00:00Z';
             UPDATE delivery.provider_event SET received_at = '2020-06-01T00:00:00Z';
             UPDATE delivery.suppression SET created_at = '2020-06-01T00:00:00Z'",
        )
        .await;
    let id = |row: &Value| row["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    let mut all = BTreeSet::from([contact]);
    for table in ["provider_event", "suppression"] {
        all.extend(bench.rows(table).await.iter().map(id));
    }
    all
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_that_names_nobody_is_theirs_only_in_the_time_given() {
    let bench = bench().await;
    let unnamed = from_2020(&bench).await;
    assert_eq!(unnamed.len(), 3);
    let hers = bench.message(Some(ANN), SHARED, "sign_in", "sent").await;
    let at = |text: &str| text.parse::<DateTime<Utc>>().unwrap();
    let june = "2020-06-01T00:00:00Z";
    let time = |from, to| SubjectAddress::new(address(SHARED)).theirs(at(from), at(to));
    let cases = [
        (SubjectAddress::new(address(SHARED)), false),
        (time("2020-07-01T00:00:00Z", "2026-01-01T00:00:00Z"), false),
        (time("2020-01-01T00:00:00Z", june), false),
        (time(june, "2020-06-01T00:00:01Z"), true),
    ];
    for (given, theirs) in cases {
        let who = Subject::person(ANN).with_address(given.clone());
        let mut expected = BTreeSet::from([hers]);
        if theirs {
            expected.extend(&unnamed);
        }

        let found = export(&bench, &who).await;
        assert_eq!(found.others, !theirs);
        let main = found.rows.iter().filter(|row| row.table != "attempt");
        assert_eq!(main.map(|row| row.id()).collect::<BTreeSet<_>>(), expected);
        let contact = export(&bench, &Subject::contact(given)).await;
        assert!(contact.others, "Ann is there");
        assert_eq!(contact.rows.is_empty(), !theirs);

        let mut tx = bench.pool().begin().await.unwrap();
        let id = Uuid::from_u128(1);
        let receipts = bench.delivery.forget_person(&mut tx, id, &who, None).await;
        let receipts = receipts.unwrap();
        let marked = receipts[0].tables.iter().flat_map(|table| &table.marked);
        assert_eq!(marked.copied().collect::<BTreeSet<_>>(), expected);
        let cleared = receipts[1..].iter().flat_map(|receipt| &receipt.tables);
        let cleared = cleared.filter(|table| table.table != "attempt");
        let cleared = cleared.flat_map(|table| &table.cleared);
        assert_eq!(cleared.copied().collect::<BTreeSet<_>>(), expected);
        tx.rollback().await.unwrap();
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stop_their_message_caused_is_theirs_without_a_time() {
    let bench = bench().await;
    let message = bench.message(Some(ANN), SHARED, "sign_in", "sent").await;
    let bounce = event(EventKind::HardBounce, "a", Some(message), SHARED);
    bench.delivery.record_event(&bounce).await.unwrap();
    let who = Subject::person(ANN).with_address(address(SHARED));
    let found = export(&bench, &who).await;
    let stop = found.rows.iter().find(|row| row.table == "suppression");
    assert_eq!(stop.unwrap().found_by, FoundBy::Person);
    assert!(!found.others);
    let id = Uuid::from_u128(1);
    let _ = committed!(bench, |conn| bench
        .delivery
        .forget_person(conn, id, &who, None))
    .unwrap();
    let stop = bench.rows("suppression").await.remove(0);
    assert_eq!(
        (&stop["address"], &stop["message_id"]),
        (&Value::Null, &Value::Null)
    );
    let check = bench.check(None, SHARED, "sign_in").await;
    assert_eq!(check, StopCheck::Stopped);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_late_event_with_no_message_joins_the_erasure_given_its_address() {
    let bench = bench().await;
    let who = Subject::person(ANN).with_address(address(SHARED));
    let _ = start(&bench, 1, &who).await.unwrap();
    let late = |key: &str, kind| {
        event(kind, key, None, SHARED).with_provider_message_id(Some(format!("pm-{key}")))
    };
    let erasure = json!(Uuid::from_u128(1));

    // Held: it is kept whole, and cleared with the rest.
    let one = late("held", EventKind::Unsubscribed);
    bench.delivery.record_event(&one).await.unwrap();
    let stored = bench.rows("provider_event").await.remove(0);
    assert_eq!(stored["erasure_id"], erasure);
    assert_eq!(stored["provider_message_id"], "pm-held");
    let _ = erase(&bench, 1, EraseKind::Messages).await.unwrap();

    for (key, kind) in [
        ("b", EventKind::HardBounce),
        ("c", EventKind::Complaint),
        ("d", EventKind::Unsubscribed),
        ("e", EventKind::Delivered),
    ] {
        bench.delivery.record_event(&late(key, kind)).await.unwrap();
        let again = bench.delivery.record_event(&late(key, kind)).await.unwrap();
        assert_eq!(again, crate::EventResult::Repeated);
    }
    let events = bench.rows("provider_event").await;
    assert_eq!(events.len(), 5);
    for event in events {
        assert_eq!(event["erasure_id"], erasure);
        for column in ["provider_message_id", "address_hash", "address_key_id"] {
            assert_eq!(event[column], Value::Null, "{column}");
        }
    }

    // The same news from the product's own code, which matches events itself.
    let source = SuppressionSource::Event;
    let stop = Stop::unsubscribed_from_all(address(SHARED), StopOwner::Contact, source);
    suppress(&bench, stop).await.unwrap();
    let stops = bench.rows("suppression").await;
    assert_eq!(stops.len(), 3);
    for stop in &stops {
        assert_eq!(stop["address"], Value::Null);
        let owned = stop["reason"] == "unsubscribed";
        assert_eq!(stop["erasure_id"] == erasure, owned);
    }

    // Someone else's message there is theirs, and only its stop is kept as a hash.
    let bos = bench.message(Some(BO), SHARED, "sign_in", "sent").await;
    bench
        .run("DELETE FROM delivery.suppression WHERE reason = 'hard_bounce'")
        .await;
    let bounce = event(EventKind::HardBounce, "bo", Some(bos), SHARED);
    bench.delivery.record_event(&bounce).await.unwrap();
    let stored = bench.rows("provider_event").await.pop().unwrap();
    assert_eq!(stored["erasure_id"], Value::Null);
    assert_ne!(stored["address_hash"], Value::Null);
    let stop = bench.rows("suppression").await.pop().unwrap();
    assert_eq!(
        (&stop["reason"], &stop["address"], &stop["erasure_id"]),
        (&json!("hard_bounce"), &Value::Null, &Value::Null)
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_event_that_meets_a_clear_leaves_no_way_back_to_the_address() {
    let bench = bench().await;
    // Two erasures were given the address. Only the older one is cleared at first.
    for (id, who) in [
        (1, Subject::person(ANN).with_address(address(SHARED))),
        (2, Subject::contact(today())),
    ] {
        let _ = start(&bench, id, &who).await.unwrap();
    }
    let lost = |key: String| {
        event(EventKind::Complaint, &key, None, SHARED).with_provider_message_id(Some(key))
    };
    let first = lost("first".into());
    bench.delivery.record_event(&first).await.unwrap();
    let calls = (0..6).map(|number| {
        let (delivery, one) = (bench.delivery.clone(), lost(format!("e{number}")));
        tokio::spawn(async move { delivery.record_event(&one).await.unwrap() })
    });
    let calls: Vec<_> = calls.collect();
    let (one, two) = tokio::join!(
        erase(&bench, 1, EraseKind::Messages),
        erase(&bench, 2, EraseKind::Messages)
    );
    let _ = (one.unwrap(), two.unwrap());
    for call in calls {
        call.await.unwrap();
    }
    let events = "delivery.provider_event WHERE erasure_id IS NOT NULL
        AND provider_message_id IS NULL AND address_hash IS NULL";
    assert_eq!(bench.count(events).await, 7);
    // Cleared events of a contact are found through their erasure.
    let found = export(&bench, &Subject::contact(today())).await;
    let events = found
        .rows
        .iter()
        .filter(|row| row.table == "provider_event");
    assert_eq!(events.count(), 7);
    // One from outside the time may be about the next owner.
    bench
        .run("UPDATE delivery.provider_event SET received_at = '2020-01-01T00:00:00Z'")
        .await;
    let found = export(&bench, &Subject::contact(today())).await;
    assert!(found.rows.iter().all(|row| row.table != "provider_event"));
    assert!(found.rows.iter().any(|row| row.table == "erasure"));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn repeats_and_wrong_ids_change_nothing() {
    let bench = bench().await;
    let first = start(&bench, 1, &ann()).await.unwrap();
    // A contact who comes back at the same address is somebody new.
    let back = bench.message(None, SHARED, "newsletter", "queued").await;
    let again = start(&bench, 1, &ann()).await.unwrap();
    assert!(again.repeated && again.tables.is_empty());
    assert_eq!(again.at, first.at);
    assert_eq!(bench.status(back).await, "queued");

    for (id, who, code) in [
        (2, ann(), "delivery.erasure_exists"),
        (1, Subject::person(BO), "delivery.erasure_differs"),
        (1, Subject::person(ANN), "delivery.erasure_differs"),
        (
            1,
            ann().with_address(address("x@example.com")),
            "delivery.erasure_differs",
        ),
        (
            1,
            Subject::contact(address(SHARED)),
            "delivery.erasure_differs",
        ),
    ] {
        assert_eq!(start(&bench, id, &who).await.unwrap_err().code(), code);
    }

    // Rolled back, then done: the repeat does the whole job.
    let who = Subject::contact(today());
    let id = Uuid::from_u128(3);
    let mut tx = bench.pool().begin().await.unwrap();
    let lost = bench
        .delivery
        .forget_person(&mut tx, id, &who, None)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let kept = committed!(bench, |conn| bench
        .delivery
        .forget_person(conn, id, &who, None))
    .unwrap();
    let tables = |all: &[ErasureReceipt]| all.iter().map(|r| r.tables.clone()).collect::<Vec<_>>();
    assert_eq!(tables(&lost), tables(&kept));
    assert_eq!(kept[0].tables[0].cancelled, [back]);
    bench.done().await;
}

/// Everything but the times and the erasure's own ID.
async fn shape(bench: &Bench) -> Vec<Value> {
    let mut rows = Vec::new();
    for table in [
        "message",
        "attempt",
        "click",
        "provider_event",
        "suppression",
        "throttle_claim",
    ] {
        for mut row in bench.rows(table).await {
            let row = row.as_object_mut().unwrap();
            row.retain(|column, _| {
                !column.ends_with("_at") && !column.ends_with("id") && column != "dedupe_hash"
            });
            rows.push(json!([table, row]));
        }
    }
    rows
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_call_leaves_the_same_rows_as_separate_ones_at_once() {
    let (one, many) = tokio::join!(bench(), bench());
    for bench in [&one, &many] {
        filled(bench).await;
        limited(bench).await;
    }
    let id = Uuid::from_u128(1);
    let who = ann();
    // Two at once: one does it and the other repeats it.
    let call =
        || async { committed!(one, |conn| one.delivery.forget_person(conn, id, &who, None)) };
    let (a, b) = tokio::join!(call(), call());
    let repeated: Vec<_> = [a.unwrap(), b.unwrap()]
        .iter()
        .map(|r| r[0].repeated)
        .collect();
    assert_ne!(repeated[0], repeated[1]);
    let _ = start(&many, 1, &ann()).await.unwrap();
    let _ = erase(&many, 1, EraseKind::Stops).await.unwrap();
    let consent = EraseKind::Consent { keep_until: None };
    for kind in [
        EraseKind::Throttles,
        consent,
        EraseKind::InApp,
        EraseKind::Messages,
    ] {
        let _ = erase(&many, 1, kind).await.unwrap();
    }
    let _ = erase(&many, 1, EraseKind::Tokens).await.unwrap();
    assert_eq!(shape(&one).await, shape(&many).await);
    one.done().await;
    many.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_export_shows_their_rows_and_nobody_elses() {
    let bench = bench().await;
    let [queued, _, contact, bos] = filled(&bench).await;
    let addresses = committed!(bench, |conn| bench.delivery.subject_addresses(conn, ANN)).unwrap();
    let addresses: Vec<_> = addresses
        .iter()
        .map(|address| address.email.as_str())
        .collect();
    assert_eq!(addresses, ["ann@example.com", SHARED]);

    // An event can name an address we did not send to.
    let bounce = event(
        EventKind::HardBounce,
        "d",
        Some(queued),
        "other@example.com",
    );
    bench.delivery.record_event(&bounce).await.unwrap();
    let found = committed!(bench, |conn| bench.delivery.subject_addresses(conn, ANN)).unwrap();
    assert!(found
        .iter()
        .any(|address| address.email == "other@example.com"));

    let mut tx = bench.pool().begin().await.unwrap();
    let error = bench
        .delivery
        .export_subject(&mut tx, &ann())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "delivery.wrong_isolation");
    drop(tx);

    for cleared in [false, true] {
        if cleared {
            let id = Uuid::from_u128(1);
            let _ = committed!(bench, |conn| bench.delivery.forget_person(
                conn,
                id,
                &ann(),
                None
            ))
            .unwrap();
        }
        let found = export(&bench, &ann()).await;
        assert!(found.others, "Bo is at that address too");
        assert!(!format!("{found:?} {:?}", found.rows).contains("example"));
        let text = serde_json::to_string(&found).unwrap();
        for left_out in [
            &bos.to_string(),
            &BO.to_string(),
            "address_hash",
            "event_hash",
            "key_id",
            "others",
        ] {
            assert!(!text.contains(left_out), "{left_out}: {text}");
        }
        let by = found
            .rows
            .iter()
            .find(|row| row.values.get("id") == Some(&json!(contact)));
        let by = by.unwrap().found_by;
        assert_eq!(
            by,
            if cleared {
                FoundBy::Person
            } else {
                FoundBy::Address
            }
        );
        let tables: BTreeSet<_> = found.rows.iter().map(|row| row.table).collect();
        assert_eq!(tables.len(), if cleared { 6 } else { 4 });
    }
    // Without the person, what is left is found by its hash alone.
    let found = export(&bench, &Subject::contact(today())).await;
    assert!(found.rows.iter().any(|row| row.table == "message"));
    assert!(found.rows.iter().all(|row| row.found_by == FoundBy::Hash));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_column_is_exported_or_left_out_for_a_reason() {
    let bench = bench().await;
    let columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text FROM information_schema.columns
         WHERE table_schema = 'delivery'",
    )
    .fetch_all(bench.pool())
    .await
    .unwrap();
    for (table, column) in columns {
        let exported = EXPORTED
            .iter()
            .any(|(name, columns)| *name == table && columns.contains(&column.as_str()));
        let reason = match (table.as_str(), column.as_str()) {
            ("hash_key" | "purpose" | "marker", _) => Some("about the product, not a person"),
            ("consent_wording", _) => Some("the product's words; the record repeats them"),
            ("consent_record", "sequence" | "evidence") => Some("order, and what the server saw"),
            ("consent_record", "actor") => Some("staff; says support instead"),
            ("message_group", _) => Some("about the campaign, not a person"),
            ("group_total", _) => Some("counts of a campaign that name nobody"),
            ("erasure_address", _) => Some("only hashes; the erasure says it has some"),
            (_, column) if column.ends_with("_hash") || column.ends_with("_key_id") => {
                Some("a hash or its key; the row says one is kept")
            }
            ("consent_record", "import_key") => Some("an ID of the product's own table"),
            ("suppression", "released_by") => Some("staff; says support instead"),
            _ => None,
        };
        assert_ne!(exported, reason.is_some(), "{table}.{column}");
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_export_says_support_and_not_who() {
    let bench = bench().await;
    let mut conn = bench.pool().acquire().await.unwrap();
    insert(
        &mut conn,
        "suppression",
        &json!({
            "id": BO, "address": SHARED, "address_hash": "\\x01", "address_key_id": "address-1",
            "scope": "all", "reason": "later", "source": "staff", "person_id": ANN,
            "stopped_at": "2026-01-01T00:00:00Z", "released_at": "2026-01-02T00:00:00Z",
            "release_reason": "asked", "released_by": Uuid::from_u128(0x57aff),
        }),
    )
    .await
    .unwrap();
    drop(conn);
    let found = export(&bench, &Subject::person(ANN)).await;
    assert_eq!(found.rows[0].id(), BO);
    assert_eq!(found.rows[0].values["released_by"], "support");
    bench.done().await;
}

/// Says that these people are held. Rows that name nobody are kept with them.
#[derive(Debug)]
pub(super) struct Holds(pub(super) &'static str, pub(super) Vec<Uuid>);

#[async_trait]
impl DeleteGuard for Holds {
    async fn may_delete(
        &self,
        _: &mut PgConnection,
        class: &str,
        person: Option<Uuid>,
    ) -> Result<(), DeleteRefused> {
        if class == self.0 && person.is_none_or(|person| self.1.contains(&person)) {
            return Err(DeleteRefused::Held);
        }
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_stops_only_the_kind_it_is_on_and_changes_nothing() {
    let mut bench = bench().await;
    let _ = filled(&bench).await;
    limited(&bench).await;
    let id = Uuid::from_u128(1);
    let _ = start(&bench, 1, &ann()).await.unwrap();
    let keep_for_a_day = EraseKind::Consent {
        keep_until: Some(Utc::now() + TimeDelta::days(1)),
    };
    // Ann's own, then Bo's, who may own a row found by the address they share.
    for who in [ANN, BO] {
        for (class, kind) in [
            ("delivery.stops", EraseKind::Stops),
            ("delivery.messages", EraseKind::Messages),
            ("delivery.consent", EraseKind::Consent { keep_until: None }),
            ("delivery.consent", keep_for_a_day),
            ("delivery.tokens", EraseKind::Tokens),
            ("delivery.in_app", EraseKind::InApp),
            ("delivery.throttles", EraseKind::Throttles),
        ] {
            let mut settings = settings(0);
            settings.delete_guard = Some(Arc::new(Holds(class, vec![who])));
            let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
            let started = started_with(bench.pool(), held(None), acme, provider, settings).await;
            bench.delivery = started.unwrap();
            let before = everything(&bench).await;
            let refused = erase(&bench, 1, kind).await.unwrap_err();
            assert_eq!(refused.code(), "privacy.held");
            let whole = committed!(bench, |conn| bench.delivery.forget_person(
                conn,
                id,
                &ann(),
                None
            ));
            assert_eq!(whole.unwrap_err().code(), "privacy.held");
            assert_eq!(before, everything(&bench).await);
        }
    }
    let _ = erase(&bench, 1, EraseKind::Stops).await.unwrap();
    bench.done().await;
}
