//! Automations: a throttle is spent once and only on what was sent, and quiet hours delay
//! without losing or repeating. On real Postgres, except for the clock changes.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveTime, TimeDelta, Utc};
use jiff::{tz::TimeZoneDatabase, Timestamp};
use serde_json::json;
use tokio::sync::Notify;
use underlay_email::{DeliveryOutcome, EventKind};
use uuid::Uuid;

use super::consent::{agreed, withdraw, FORGET_CONSENT};
use super::held;
use super::locks::next_key;
use super::product::{
    accepted, address, app_bench, committed, event, settings, started_with, Act, Bench, ANN,
};
use super::send::{clear, code, not_ready, receipt, refused, try_later, unknown};
use crate::{
    CodeOutcome, Delivery, DeliveryResult, GroupMessage, MessageKind, OptionalMessage, Queued,
    QuietHours, Recipient, Subject, Template, Throttle,
};

const TO: &str = "ann@example.com";
const CONTACT: &str = "reader@example.com";
const CLAIMS: &str = "delivery.throttle_claim";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn ann() -> Recipient {
    Recipient::person(ANN, None)
}

fn group_offer() -> GroupMessage {
    GroupMessage::new(
        "offers",
        Utc::now(),
        Template::new("receipt", "1", json!({})),
    )
}

fn offer(who: Recipient) -> OptionalMessage {
    offer_at(who, Utc::now())
}

fn offer_at(who: Recipient, happened_at: DateTime<Utc>) -> OptionalMessage {
    OptionalMessage::new(
        "offers",
        who,
        happened_at,
        Template::new("receipt", "1", json!({})),
    )
}

/// The database's clock, which restores and expiry are judged by. A host clock that runs
/// behind it would otherwise make a new message look older than the restore.
async fn db_now(bench: &Bench) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

async fn queue_by(
    bench: &Bench,
    delivery: &Delivery,
    key: &str,
    message: &OptionalMessage,
) -> DeliveryResult<Queued> {
    committed!(bench, |conn| delivery.queue_optional(conn, key, message))
}

async fn queue(bench: &Bench, key: &str) -> Uuid {
    let queued = queue_by(bench, &bench.delivery, key, &offer(ann())).await;
    queued.unwrap().id
}

/// Queue one and let the workers have it.
async fn send(bench: &Bench, key: &str) -> Uuid {
    let id = queue(bench, key).await;
    bench.work().await;
    id
}

async fn row(bench: &Bench, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, reason FROM delivery.message WHERE id = $1")
        .bind(id)
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

/// The state of a message's own claim.
async fn claim(bench: &Bench, message: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT state FROM delivery.throttle_claim WHERE message_id = $1")
        .bind(message)
        .fetch_optional(bench.pool())
        .await
        .unwrap()
}

async fn sweep(bench: &Bench) {
    bench.later().await;
    bench.delivery.sweep().await.unwrap();
    bench.work().await;
}

async fn fresh(bench: &Bench) {
    clear(bench).await;
    bench.run("DELETE FROM delivery.throttle_claim").await;
    bench.run("DELETE FROM delivery.erasure_kind; DELETE FROM delivery.erasure_address; DELETE FROM delivery.erasure").await;
    bench.run(FORGET_CONSENT).await;
    agreed(bench, Some(ANN), TO, "offers", None).await;
    *bench.acme.quiet.lock().unwrap() = None;
    bench.acme.limit(Throttle::once_ever("welcome"));
}

fn skipped(why: &str) -> (String, Option<String>) {
    ("skipped".into(), Some(why.into()))
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_automation_is_queued_once_and_gives_way_to_receipts() {
    let bench = app_bench().await;
    fresh(&bench).await;
    bench.acme.limit(None);
    let other = bench.process(0).await;
    let message = offer(ann());
    let (one, two) = tokio::join!(
        queue_by(&bench, &bench.delivery, "a", &message),
        queue_by(&bench, &other, "a", &message),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one.id, two.id);
    assert_ne!(one.new, two.new);
    let sent = committed!(bench, |conn| bench.delivery.queue(conn, &receipt("b"))).unwrap();
    bench.work().await;
    let calls = bench.provider.calls.lock().unwrap().clone();
    let order: Vec<_> = calls.iter().map(|(id, ..)| *id).collect();
    assert_eq!(order, [sent.id, one.id], "the receipt goes first");

    // The job is lost, and the sweep finds the message.
    let id = queue(&bench, "c").await;
    bench.run("DELETE FROM platform.job").await;
    sweep(&bench).await;
    assert_eq!(bench.status(id).await, "sent");

    // A purpose of the other kind is refused here too.
    let wrong = OptionalMessage::new(
        "sign_in",
        ann(),
        Utc::now(),
        Template::new("receipt", "1", json!({})),
    );
    let error = queue_by(&bench, &bench.delivery, "d", &wrong).await;
    assert_eq!(error.unwrap_err().code(), "delivery.not_optional");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_throttle_is_spent_only_on_what_may_have_been_sent() {
    let bench = app_bench().await;
    for (answers, status, state, again) in [
        (vec![accepted("1")], "sent", "used", "skipped"),
        (vec![unknown()], "unknown", "reserved", "skipped"),
        (vec![refused()], "failed", "released", "sent"),
        // Its own claim does not stop a retry.
        (vec![try_later(), accepted("1")], "sent", "used", "skipped"),
        (vec![try_later(), refused()], "failed", "released", "sent"),
        (
            vec![try_later(), unknown()],
            "unknown",
            "reserved",
            "skipped",
        ),
        (
            vec![try_later(), try_later(), try_later(), try_later()],
            "failed",
            "released",
            "sent",
        ),
        (vec![not_ready(), accepted("1")], "sent", "used", "skipped"),
    ] {
        fresh(&bench).await;
        let calls = answers.len();
        bench.provider.will(answers);
        let first = send(&bench, "first").await;
        for call in 1..calls {
            assert_eq!(claim(&bench, first).await.unwrap(), "reserved", "{call}");
            sweep(&bench).await;
        }
        assert_eq!(bench.provider.sent(), calls);
        assert_eq!(bench.status(first).await, status);
        assert_eq!(claim(&bench, first).await.unwrap(), state, "{status}");
        assert_eq!(bench.count(CLAIMS).await, 1);
        let second = send(&bench, "second").await;
        assert_eq!(bench.status(second).await, again, "after {status}");
        if again == "skipped" {
            assert_eq!(row(&bench, second).await, skipped("throttled"));
            assert_eq!(claim(&bench, second).await, None);
        }
    }

    // While the first waits for its retry, nobody knows yet, so a second does not go.
    fresh(&bench).await;
    bench.provider.will([try_later()]);
    let first = send(&bench, "first").await;
    let second = send(&bench, "second").await;
    assert_eq!(bench.status(second).await, "skipped");
    // Every end without a send gives it back.
    withdraw(&bench, Some(ANN), TO, "offers").await.unwrap();
    sweep(&bench).await;
    assert_eq!(bench.status(first).await, "skipped");
    assert_eq!(claim(&bench, first).await.unwrap(), "released");

    fresh(&bench).await;
    bench.provider.will([try_later()]);
    let first = send(&bench, "first").await;
    bench
        .run("UPDATE delivery.message SET expires_at = now() - interval '1 second'")
        .await;
    bench.run("DELETE FROM platform.job").await;
    sweep(&bench).await;
    assert_eq!(bench.status(first).await, "expired");
    assert_eq!(claim(&bench, first).await.unwrap(), "released");

    for (answer, status, state) in [
        (try_later(), "cancelled", "released"),
        (unknown(), "unknown", "reserved"),
    ] {
        fresh(&bench).await;
        let group = Uuid::from_u128(0x90);
        let doubt = status == "unknown";
        bench
            .provider
            .refuses_duplicates
            .store(doubt, Ordering::Relaxed);
        bench.provider.will([answer]);
        let (offer, who) = (group_offer(), [ann()]);
        let _ = committed!(bench, |conn| bench
            .delivery
            .queue_group(conn, group, &offer, &who))
        .unwrap();
        bench.work().await;
        committed!(bench, |conn| bench.delivery.cancel_group(conn, group)).unwrap();
        bench
            .provider
            .refuses_duplicates
            .store(false, Ordering::Relaxed);
        let found = format!(
            "{CLAIMS} c JOIN delivery.message m ON m.id = c.message_id
            WHERE c.state = '{state}' AND m.status = '{status}'"
        );
        assert_eq!(bench.count(&found).await, 1, "{status}");
    }

    // A check that fails later takes nothing: the stream is paused, or the template broken.
    fresh(&bench).await;
    bench.provider.will([not_ready()]);
    bench.acme.limit(None);
    send(&bench, "pauses it").await;
    bench.acme.limit(Throttle::once_ever("welcome"));
    let id = send(&bench, "paused").await;
    assert_eq!(bench.status(id).await, "queued");
    assert_eq!(bench.count(CLAIMS).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_the_provider_says_later_settles_a_throttle() {
    let bench = app_bench().await;
    for (answer, kind, status, state) in [
        (unknown(), EventKind::Delivered, "delivered", "used"),
        (unknown(), EventKind::ProviderBlocked, "failed", "released"),
        (accepted("1"), EventKind::HardBounce, "bounced", "used"),
        (
            accepted("1"),
            EventKind::ProviderBlocked,
            "failed",
            "released",
        ),
        // It had arrived after all.
        (refused(), EventKind::Delivered, "delivered", "used"),
    ] {
        fresh(&bench).await;
        bench.provider.will([answer]);
        let id = send(&bench, "first").await;
        let told = event(kind, "e", Some(id), TO);
        bench.delivery.record_event(&told).await.unwrap();
        assert_eq!(bench.status(id).await, status);
        assert_eq!(claim(&bench, id).await.unwrap(), state, "{status}");
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn once_ever_holds_with_two_workers_a_crash_at_each_point_and_years_later() {
    let bench = app_bench().await;
    let other = bench.process(0).await;

    // Different events, so different messages, for a person and for a contact.
    for who in [ann(), Recipient::contact(address(CONTACT))] {
        for round in 0..10 {
            fresh(&bench).await;
            agreed(&bench, None, CONTACT, "offers", Some(Utc::now())).await;
            let mut ids = Vec::new();
            for key in ["a", "b", "c", "d"] {
                let queued = queue_by(&bench, &bench.delivery, key, &offer(who.clone())).await;
                ids.push(queued.unwrap().id);
            }
            let sent = tokio::join!(
                bench.delivery.send_queued(ids[0]),
                other.send_queued(ids[1]),
                bench.work(),
                bench.work_as(&other),
            );
            sent.0.unwrap();
            sent.1.unwrap();
            assert_eq!(bench.provider.sent(), 1, "round {round}");
            let left_out = "delivery.message WHERE reason = 'throttled'";
            assert_eq!(bench.count(left_out).await, 3);
        }
        // Years later the message is long gone, and the app has another name for the event,
        // and may have changed its mind about how often.
        bench
            .run(
                "DELETE FROM delivery.message;
                 UPDATE delivery.throttle_claim SET reserved_at = now() - interval '9 years'",
            )
            .await;
        for throttle in [
            Throttle::once_ever("welcome"),
            Throttle::once_per("welcome", DAY),
        ] {
            bench.acme.limit(throttle);
            let id = Uuid::now_v7().to_string();
            let queued = queue_by(&bench, &bench.delivery, &id, &offer(who.clone())).await;
            bench.work().await;
            let found = row(&bench, queued.unwrap().id).await;
            assert_eq!(found, skipped("throttled"));
        }
    }

    // A contact's claim is found under a new hash key too.
    let keys = held(Some(next_key()));
    let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
    let new = started_with(bench.pool(), keys, acme, provider, settings(0));
    let new = new.await.unwrap();
    new.promote_key("address-2").await.unwrap();
    let who = Recipient::contact(address("READER@example.com"));
    let queued = queue_by(&bench, &new, "new key", &offer(who))
        .await
        .unwrap();
    bench.work_as(&new).await;
    assert_eq!(row(&bench, queued.id).await, skipped("throttled"));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_crash_at_any_point_sends_once_ever_at_most_once() {
    let bench = app_bench().await;

    // Before the check commits, nothing is taken.
    fresh(&bench).await;
    let id = queue(&bench, "first").await;
    *bench.acme.slow.lock().unwrap() = Duration::from_millis(300);
    let checking = tokio::spawn({
        let delivery = bench.delivery.clone();
        async move { delivery.send_queued(id).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    checking.abort();
    let _ = checking.await;
    *bench.acme.slow.lock().unwrap() = Duration::ZERO;
    assert_eq!(bench.count(CLAIMS).await, 0);
    sweep(&bench).await;
    assert_eq!(
        (bench.status(id).await.as_str(), bench.provider.sent()),
        ("sent", 1)
    );

    // During the call. The provider has it, and nobody hears the answer.
    fresh(&bench).await;
    let id = queue(&bench, "first").await;
    let gate = Arc::new(Notify::new());
    let act = Act::Hold(gate.clone(), accepted("never heard"));
    bench.provider.script.lock().unwrap().push_back(act);
    let dying = tokio::spawn({
        let delivery = bench.delivery.clone();
        async move { delivery.send_queued(id).await }
    });
    while bench.provider.sent() < 1 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    dying.abort();
    for key in ["second", "third"] {
        let next = send(&bench, key).await;
        assert_eq!(row(&bench, next).await, skipped("throttled"));
        sweep(&bench).await;
        assert_eq!(bench.status(id).await, "unknown");
        assert_eq!(claim(&bench, id).await.unwrap(), "reserved");
    }
    assert_eq!(bench.provider.sent(), 1);

    // After the call, when no result can be written.
    fresh(&bench).await;
    let id = queue(&bench, "first").await;
    bench.acme.fails.store(true, Ordering::Relaxed);
    bench.work().await;
    bench.acme.fails.store(false, Ordering::Relaxed);
    let next = send(&bench, "second").await;
    assert_eq!(row(&bench, next).await, skipped("throttled"));
    sweep(&bench).await;
    assert_eq!(claim(&bench, id).await.unwrap(), "reserved");
    assert_eq!(bench.provider.sent(), 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restored_backup_does_not_send_once_ever_again() {
    let bench = app_bench().await;
    fresh(&bench).await;
    // One was waiting when the backup was made, so no claim is in it. One had its claim.
    let waiting = queue(&bench, "first").await;
    let contact = Recipient::contact(address(CONTACT));
    agreed(&bench, None, CONTACT, "offers", Some(Utc::now())).await;
    let theirs = queue_by(&bench, &bench.delivery, "theirs", &offer(contact.clone())).await;
    let theirs = theirs.unwrap().id;
    let restored = bench.process(1).await;
    bench.work_as(&restored).await;
    assert_eq!((bench.provider.sent(), bench.count(CLAIMS).await), (0, 0));

    // Since then she has said no, or has nothing left to be told. It may still have gone.
    bench.acme.unwanted.lock().unwrap().replace("has_left");
    let lost = restored.recover_stops(Utc::now()).await.unwrap();
    let kind = MessageKind::Optional;
    let released = committed!(bench, |conn| restored.release_after_restore(
        conn,
        kind,
        Some(&lost)
    ));
    assert_eq!(released.unwrap().closed, 2);
    bench.acme.unwanted.lock().unwrap().take();
    for id in [waiting, theirs] {
        assert_eq!(bench.status(id).await, "unknown");
        assert_eq!(claim(&bench, id).await.unwrap(), "reserved");
    }
    for (key, who) in [("next", ann()), ("next, theirs", contact)] {
        let happened_at = db_now(&bench).await;
        let next = queue_by(&bench, &restored, key, &offer_at(who, happened_at))
            .await
            .unwrap();
        bench.work_as(&restored).await;
        assert_eq!(row(&bench, next.id).await, skipped("throttled"));
    }
    assert_eq!(bench.provider.sent(), 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn once_per_period_counts_from_the_last_send_and_ends_with_the_person() {
    let bench = app_bench().await;
    fresh(&bench).await;
    bench.acme.limit(Throttle::once_per("weekly", 7 * DAY));
    let back = |days: i64| {
        let sql = format!(
            "UPDATE delivery.throttle_claim SET reserved_at = reserved_at - interval '{days} days',
                 ends_at = ends_at - interval '{days} days'"
        );
        let pool = bench.pool().clone();
        async move {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&pool)
                .await
                .unwrap()
        }
    };
    let first = send(&bench, "1").await;
    back(6).await;
    let early = send(&bench, "2").await;
    // One about something else has its own limit.
    bench.acme.limit(Throttle::once_per("other", 7 * DAY));
    let other = send(&bench, "3").await;
    bench.acme.limit(Throttle::once_per("weekly", 7 * DAY));
    back(2).await;
    // A longer time counts at once, also for what was sent before.
    bench.acme.limit(Throttle::once_per("weekly", 30 * DAY));
    let longer = send(&bench, "4").await;
    bench.acme.limit(Throttle::once_ever("weekly"));
    let ever = send(&bench, "5").await;
    bench.acme.limit(Throttle::once_per("weekly", 7 * DAY));
    let due = send(&bench, "6").await;
    for (id, status) in [
        (first, "sent"),
        (early, "skipped"),
        (other, "sent"),
        (longer, "skipped"),
        (ever, "skipped"),
        (due, "sent"),
    ] {
        assert_eq!(bench.status(id).await, status);
    }

    // A retry starts the time again.
    fresh(&bench).await;
    bench.acme.limit(Throttle::once_per("weekly", 7 * DAY));
    bench.provider.will([try_later()]);
    let id = send(&bench, "1").await;
    back(8).await;
    sweep(&bench).await;
    assert_eq!(claim(&bench, id).await.unwrap(), "used");
    let again = send(&bench, "2").await;
    assert_eq!(bench.status(again).await, "skipped");

    // It never makes it shorter, whatever the rule is by then.
    for longer in [
        Throttle::once_ever("weekly"),
        Throttle::once_per("weekly", 30 * DAY),
    ] {
        fresh(&bench).await;
        bench.acme.limit(longer);
        bench.provider.will([try_later()]);
        let id = send(&bench, "1").await;
        bench.acme.limit(Throttle::once_per("weekly", 7 * DAY));
        sweep(&bench).await;
        assert_eq!(claim(&bench, id).await.unwrap(), "used");
        back(8).await;
        let again = send(&bench, "2").await;
        assert_eq!(bench.status(again).await, "skipped");
    }

    // The longest time there is does not break anything.
    bench.acme.limit(Throttle::once_per("rare", Duration::MAX));
    let id = send(&bench, "3").await;
    assert_eq!(bench.status(id).await, "sent");

    // Service messages take no notice.
    bench.acme.limit(Throttle::once_ever("welcome"));
    for key in ["r1", "r2"] {
        committed!(bench, |conn| bench.delivery.queue(conn, &receipt(key))).unwrap();
    }
    let sent = bench.provider.sent();
    bench.work().await;
    assert_eq!(bench.provider.sent(), sent + 2);

    // A contact who was deleted and came back is somebody new.
    let who = Recipient::contact(address(CONTACT));
    agreed(&bench, None, CONTACT, "offers", Some(Utc::now())).await;
    let queued = queue_by(&bench, &bench.delivery, "c1", &offer(who.clone())).await;
    bench.work().await;
    assert_eq!(bench.status(queued.unwrap().id).await, "sent");
    let (now, day) = (Utc::now(), TimeDelta::days(1));
    let theirs = crate::SubjectAddress::new(address(CONTACT)).theirs(now - day, now + day);
    let id = Uuid::from_u128(7);
    let subject = Subject::contact(theirs);
    let _ = committed!(bench, |conn| bench
        .delivery
        .start_erasure(conn, id, &subject))
    .unwrap();
    agreed(&bench, None, CONTACT, "offers", Some(Utc::now())).await;
    let back = queue_by(&bench, &bench.delivery, "c2", &offer(who)).await;
    bench.work().await;
    assert_eq!(bench.status(back.unwrap().id).await, "sent");
    bench.done().await;
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

fn clock(hour: u32, minute: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
}

#[test]
fn quiet_hours_end_at_the_right_moment_whatever_the_clocks_do() {
    let (night, morning) = (clock(21, 0), clock(8, 0));
    let london = Some("Europe/London");
    for (from, until, zone, now, end) in [
        // Winter and summer, before and after midnight, and the two ends.
        (night, morning, london, "2026-01-10T20:59:59Z", None),
        (
            night,
            morning,
            london,
            "2026-01-10T21:00:00Z",
            Some("2026-01-11T08:00:00Z"),
        ),
        (
            night,
            morning,
            london,
            "2026-07-10T20:00:00Z",
            Some("2026-07-11T07:00:00Z"),
        ),
        (
            night,
            morning,
            london,
            "2026-07-11T06:59:59Z",
            Some("2026-07-11T07:00:00Z"),
        ),
        (night, morning, london, "2026-07-11T07:00:00Z", None),
        // The night the clocks go forward is an hour shorter, and the other one longer.
        (
            night,
            morning,
            london,
            "2026-03-28T22:00:00Z",
            Some("2026-03-29T07:00:00Z"),
        ),
        (
            night,
            morning,
            london,
            "2026-10-24T22:00:00Z",
            Some("2026-10-25T08:00:00Z"),
        ),
        // They end at a time that is skipped, 01:30, so at 02:00, which is 01:00 UTC.
        (
            night,
            clock(1, 30),
            london,
            "2026-03-28T22:00:00Z",
            Some("2026-03-29T01:00:00Z"),
        ),
        // Or at one that comes twice: the first, then the second once that has passed.
        (
            night,
            clock(1, 30),
            london,
            "2026-10-24T22:00:00Z",
            Some("2026-10-25T00:30:00Z"),
        ),
        (night, clock(1, 30), london, "2026-10-25T00:45:00Z", None),
        (
            night,
            clock(1, 30),
            london,
            "2026-10-25T01:10:00Z",
            Some("2026-10-25T01:30:00Z"),
        ),
        // A whole day was skipped here: 30 December 2011.
        (
            night,
            morning,
            Some("Pacific/Apia"),
            "2011-12-30T08:00:00Z",
            Some("2011-12-30T10:00:00Z"),
        ),
        // Within one day, as outside working hours at lunch.
        (
            clock(12, 0),
            clock(13, 0),
            london,
            "2026-01-10T12:30:00Z",
            Some("2026-01-10T13:00:00Z"),
        ),
        (
            clock(12, 0),
            clock(13, 0),
            london,
            "2026-01-10T13:00:00Z",
            None,
        ),
        (
            clock(12, 0),
            clock(13, 0),
            london,
            "2026-01-10T11:00:00Z",
            None,
        ),
        // The same moment elsewhere. Without a zone we know, the product's own counts.
        (
            night,
            morning,
            Some("Asia/Tokyo"),
            "2026-01-10T12:00:00Z",
            Some("2026-01-10T23:00:00Z"),
        ),
        (
            night,
            morning,
            None,
            "2026-01-10T21:00:00Z",
            Some("2026-01-11T07:00:00Z"),
        ),
        (
            night,
            morning,
            Some("Mars/Base"),
            "2026-01-10T21:00:00Z",
            Some("2026-01-11T07:00:00Z"),
        ),
        (
            night,
            morning,
            Some(""),
            "2026-01-10T21:00:00Z",
            Some("2026-01-11T07:00:00Z"),
        ),
        // What a browser says when it does not know.
        (
            night,
            morning,
            Some("Etc/Unknown"),
            "2026-01-10T21:00:00Z",
            Some("2026-01-11T07:00:00Z"),
        ),
        // No time at all.
        (night, night, london, "2026-01-10T21:00:00Z", None),
    ] {
        let hours = QuietHours::new(from, until, zone, "Europe/Paris").unwrap();
        assert_eq!(hours.end_after(at(now)), end.map(at), "{zone:?} at {now}");
    }
    // The product must name a zone that there is.
    for home in ["", "Mars/Base", "Etc/Unknown"] {
        assert!(QuietHours::new(night, morning, None, home).is_err());
    }
}

/// Quiet from an hour ago until `minutes` from now, in this zone.
fn quiet(bench: &Bench, minutes: i64, zone: &str) {
    let time = |minutes| {
        let then = Utc::now() + TimeDelta::minutes(minutes);
        let there = TimeZoneDatabase::bundled().get(zone).unwrap();
        let offset = there.to_offset(Timestamp::from_second(then.timestamp()).unwrap());
        (then + TimeDelta::seconds(offset.seconds().into())).time()
    };
    let hours = QuietHours::new(time(-60), time(minutes), Some(zone), "UTC").unwrap();
    bench.acme.quiet.lock().unwrap().replace(hours);
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn quiet_hours_delay_what_is_optional_and_nothing_else() {
    let bench = app_bench().await;
    fresh(&bench).await;
    quiet(&bench, 60, "Asia/Tokyo");
    let id = send(&bench, "first").await;
    assert_eq!(
        row(&bench, id).await,
        ("queued".into(), Some("quiet_hours".into()))
    );
    let hour = "delivery.message m JOIN platform.job j ON j.payload ->> 'message_id' = m.id::text
        WHERE m.not_before BETWEEN now() + interval '59 minutes' AND now() + interval '61 minutes'
            AND j.scheduled_for = m.not_before AND j.status = 'pending'";
    assert_eq!(bench.count(hour).await, 1, "one job, for when they end");
    // It has taken no throttle while it waits, so it stops nothing else.
    assert_eq!(bench.count(CLAIMS).await, 0);

    // A receipt and a code go at once.
    committed!(bench, |conn| bench.delivery.queue(conn, &receipt("r"))).unwrap();
    bench.work().await;
    let sent = bench.delivery.send_code(code(Some(ANN), TO)).await.unwrap();
    assert_eq!((sent, bench.provider.sent()), (CodeOutcome::Accepted, 2));

    // The sweep and a second job leave it. When the time comes they have moved, and it is
    // quiet there too. Then it is not.
    bench.delivery.sweep().await.unwrap();
    bench.delivery.send_queued(id).await.unwrap();
    assert_eq!(bench.count(hour).await, 1);
    quiet(&bench, 60, "America/New_York");
    sweep(&bench).await;
    assert_eq!(bench.status(id).await, "queued");
    assert_eq!(bench.count(hour).await, 1);
    bench.acme.quiet.lock().unwrap().take();
    sweep(&bench).await;
    assert_eq!(
        (bench.status(id).await.as_str(), bench.provider.sent()),
        ("sent", 3)
    );
    assert_eq!(claim(&bench, id).await.unwrap(), "used");

    // Everything is asked again after the wait.
    fresh(&bench).await;
    quiet(&bench, 60, "UTC");
    let id = send(&bench, "first").await;
    withdraw(&bench, Some(ANN), TO, "offers").await.unwrap();
    bench.acme.quiet.lock().unwrap().take();
    sweep(&bench).await;
    assert_eq!(bench.status(id).await, "skipped");
    assert_eq!(bench.provider.sent(), 0);

    // It would be too late: it ends now, and a retry that may have arrived is unknown.
    for (answer, status) in [(None, "expired"), (Some(unknown()), "unknown")] {
        fresh(&bench).await;
        let doubt = &bench.provider.refuses_duplicates;
        doubt.store(answer.is_some(), Ordering::Relaxed);
        let soon = offer(ann()).until(Utc::now() + TimeDelta::minutes(30));
        let queued = queue_by(&bench, &bench.delivery, "first", &soon).await;
        let id = queued.unwrap().id;
        let tried = answer.is_some();
        if tried {
            bench.provider.will(answer);
            bench.work().await;
            assert_eq!(bench.status(id).await, "queued");
        }
        quiet(&bench, 60, "UTC");
        bench.later().await;
        bench.work().await;
        let ended = (status.to_owned(), Some("quiet_hours".to_owned()));
        assert_eq!(row(&bench, id).await, ended);
        assert_eq!(claim(&bench, id).await, tried.then(|| "reserved".into()));
        assert_eq!(bench.provider.sent(), usize::from(tried));
        doubt.store(false, Ordering::Relaxed);
    }

    // A campaign waits too, and the sweep wakes it.
    fresh(&bench).await;
    quiet(&bench, 60, "UTC");
    let (group, offer, who) = (Uuid::from_u128(0x90), group_offer(), [ann()]);
    let _ = committed!(bench, |conn| bench
        .delivery
        .queue_group(conn, group, &offer, &who))
    .unwrap();
    bench.work().await;
    bench.delivery.sweep().await.unwrap();
    assert_eq!(
        bench.count("platform.job WHERE status = 'pending'").await,
        0
    );
    bench.acme.quiet.lock().unwrap().take();
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_paused_stream_tests_with_an_automation_and_holds_up_no_other_kind() {
    let bench = app_bench().await;
    fresh(&bench).await;
    bench.acme.limit(None);
    bench.provider.will([DeliveryOutcome::NotReady {
        reason: underlay_email::OutcomeReason::Credentials,
    }]);
    for key in ["a", "b", "c"] {
        queue(&bench, key).await;
    }
    bench.work().await;
    assert_eq!(bench.provider.sent(), 1);
    bench.later().await;
    bench.run("DELETE FROM platform.job").await;
    // A receipt that waits for a worker is no reason to leave the test out.
    committed!(bench, |conn| bench.delivery.queue(conn, &receipt("r"))).unwrap();
    bench.delivery.sweep().await.unwrap();
    assert_eq!(
        bench.count("platform.job WHERE status = 'pending'").await,
        2
    );
    bench.work().await;
    assert_eq!(bench.provider.sent(), 3);
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 5);
    bench.done().await;
}
