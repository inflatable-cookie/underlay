//! Queued mail and codes: sent once, never after a stop, on real Postgres.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeDelta, Utc};
use serde_json::json;
use sqlx::PgConnection;
use tokio::sync::Notify;
use underlay_email::{DeliveryOutcome, EmailContent, OutcomeReason};
use underlay_jobs::ShutdownController;
use uuid::Uuid;

use super::held;
use super::product::{
    accepted, address, bench, committed, event, fresh, settings, started_with, Acme, Act, Bench,
    ANN,
};
use super::stops::suppress;
use crate::send::Next;
use crate::{
    CodeMessage, CodeOutcome, Delivery, DeliveryAlert, DeliveryError, DeliveryResult, EventKind,
    HashKey, KeyUse, MessageKind, Queued, Recipient, ServiceMessage, Stop, StopOwner, Subject,
    SuppressionSource, Template,
};

const TO: &str = "ann@example.com";
const CODE: &str = "731946";

pub(super) fn try_later() -> DeliveryOutcome {
    DeliveryOutcome::TryLater {
        reason: OutcomeReason::ProviderBusy,
        wait: None,
    }
}

pub(super) fn refused() -> DeliveryOutcome {
    DeliveryOutcome::Refused {
        reason: OutcomeReason::Recipient,
    }
}

pub(super) fn not_ready() -> DeliveryOutcome {
    DeliveryOutcome::NotReady {
        reason: OutcomeReason::Credentials,
    }
}

pub(super) fn unknown() -> DeliveryOutcome {
    DeliveryOutcome::Unknown {
        reason: OutcomeReason::ConnectionLost,
    }
}

pub(super) fn receipt(key: &str) -> ServiceMessage {
    let template = Template::new("receipt", "1", json!({ "order": "A-1" }));
    ServiceMessage::new(
        key,
        "sign_in",
        Recipient::person(ANN, None),
        Utc::now(),
        template,
    )
}

async fn queue_with(
    bench: &Bench,
    delivery: &Delivery,
    message: &ServiceMessage,
) -> DeliveryResult<Queued> {
    committed!(bench, |conn| delivery.queue(conn, message))
}

pub(super) async fn queue(bench: &Bench, key: &str) -> Uuid {
    let queued = queue_with(bench, &bench.delivery, &receipt(key)).await;
    queued.unwrap().id
}

pub(super) fn code(person: Option<Uuid>, to: &str) -> CodeMessage {
    let content = EmailContent::new("Your code", format!("Your code is {CODE}")).unwrap();
    let ends_at = Utc::now() + TimeDelta::minutes(10);
    CodeMessage::new("sign_in", person, address(to), content, ends_at)
}

async fn send_code(bench: &Bench) -> CodeOutcome {
    let sent = bench.delivery.send_code(code(Some(ANN), TO)).await;
    sent.unwrap()
}

/// The status and reason of the only code.
async fn code_row(bench: &Bench) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, reason FROM delivery.message WHERE is_code")
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

pub(super) async fn clear(bench: &Bench) {
    bench
        .run(
            "DELETE FROM delivery.provider_event; DELETE FROM delivery.suppression;
             DELETE FROM delivery.unsubscribe_token;
             DELETE FROM delivery.message; DELETE FROM delivery.message_group;
             DELETE FROM platform.job;
             DELETE FROM delivery.marker WHERE name LIKE 'paused:%'",
        )
        .await;
    bench.provider.calls.lock().unwrap().clear();
    bench.provider.script.lock().unwrap().clear();
}

/// Every row outside the product's own tables, as text.
pub(super) async fn everything(bench: &Bench) -> String {
    let mut all = String::new();
    for table in [
        "delivery.message",
        "delivery.attempt",
        "delivery.marker",
        "platform.job",
        "platform.job_dead_letter",
    ] {
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT to_jsonb(t)::text FROM {table} t"
        )))
        .fetch_all(bench.pool())
        .await
        .unwrap();
        all.push_str(&rows.join("\n"));
    }
    all
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_message_is_queued_and_sent_once_however_often_anything_is_repeated() {
    let mut how = settings(0);
    how.unsubscribe = None;
    let bench = fresh(Acme::new(), how).await;
    assert_eq!(
        bench
            .count("delivery.marker WHERE name LIKE 'restore:%'")
            .await,
        0
    );
    *bench.provider.watch.lock().unwrap() = Some(bench.pool().clone());
    // The product's change and the message stand or fall together.
    let mut tx = bench.pool().begin().await.unwrap();
    bench.delivery.queue(&mut tx, &receipt("a")).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(bench.count("delivery.message").await, 0);
    assert_eq!(bench.count("platform.job").await, 0);

    let other = bench.process(0).await;
    let message = receipt("a");
    let both = tokio::join!(
        queue_with(&bench, &bench.delivery, &message),
        queue_with(&bench, &other, &message),
    );
    let (one, two) = (both.0.unwrap(), both.1.unwrap());
    assert_eq!(one.id, two.id);
    assert_ne!(one.new, two.new);
    assert_eq!(bench.count("platform.job").await, 1);
    let job = "platform.job WHERE payload = jsonb_build_object('message_id',
         (SELECT id FROM delivery.message))";
    assert_eq!(bench.count(job).await, 1, "a job holds the ID and no more");
    assert!(!everything(&bench).await.contains("ann@"));

    bench.work().await;
    assert_eq!(bench.status(one.id).await, "sent");
    assert_eq!(bench.provider.sent(), 1);
    let call = bench.provider.calls.lock().unwrap()[0].clone();
    assert_eq!(call, (one.id, TO.into(), "Thank you".into()));

    // The job again, the event again, and the sweep.
    bench.delivery.send_queued(one.id).await.unwrap();
    let again = queue_with(&bench, &other, &message).await.unwrap();
    assert_eq!(
        again,
        Queued {
            id: one.id,
            new: false
        }
    );
    bench.later().await;
    bench.delivery.sweep().await.unwrap();
    bench.work().await;
    assert_eq!(bench.provider.sent(), 1);
    let changes = bench.acme.changes.lock().unwrap().clone();
    assert_eq!(changes.len(), 1, "only the end is told: {changes:?}");

    // Two workers with one job each for the same message.
    let id = queue(&bench, "b").await;
    let gate = Arc::new(Notify::new());
    let held = Act::Hold(gate.clone(), accepted("pm-b"));
    bench.provider.script.lock().unwrap().push_back(held);
    let first = tokio::spawn({
        let delivery = bench.delivery.clone();
        async move { delivery.send_queued(id).await }
    });
    while bench.provider.sent() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    other.send_queued(id).await.unwrap();
    gate.notify_one();
    first.await.unwrap().unwrap();
    assert_eq!(bench.provider.sent(), 2);
    assert_eq!(bench.status(id).await, "sent");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_crash_at_any_point_sends_it_at_most_once() {
    let bench = bench().await;
    let sweep = || async {
        bench.later().await;
        bench.delivery.sweep().await.unwrap();
        bench.work().await;
    };

    // After the commit, with the job lost or dead.
    for lose in [
        "DELETE FROM platform.job",
        "UPDATE platform.job SET status = 'failed'",
    ] {
        clear(&bench).await;
        let id = queue(&bench, "job").await;
        bench.run(lose).await;
        bench.delivery.sweep().await.unwrap();
        bench.work().await;
        assert_eq!(bench.provider.sent(), 0, "a minute has not passed");
        sweep().await;
        assert_eq!(bench.status(id).await, "sent");
        assert_eq!(bench.provider.sent(), 1);
    }

    // The attempt is written, and the call was never made.
    clear(&bench).await;
    let id = queue(&bench, "written").await;
    let content = EmailContent::new("Receipt", "Thank you").unwrap();
    bench
        .run("ALTER TABLE delivery.marker RENAME TO marker_away")
        .await;
    let failed = bench.delivery.attempt(id, &content, Next::Retry).await;
    assert!(failed.is_err());
    bench
        .run("ALTER TABLE delivery.marker_away RENAME TO marker")
        .await;
    assert_eq!(bench.count("delivery.attempt").await, 0);
    assert_eq!(bench.status(id).await, "queued", "nothing was written");

    // During the call: the process is gone and the provider has the message.
    let gate = Arc::new(Notify::new());
    let held = Act::Hold(gate.clone(), accepted("never heard"));
    bench.provider.script.lock().unwrap().push_back(held);
    let dying = tokio::spawn({
        let delivery = bench.delivery.clone();
        async move { delivery.send_queued(id).await }
    });
    while bench.provider.sent() == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    dying.abort();
    bench.work().await;
    bench.delivery.sweep().await.unwrap();
    assert_eq!(bench.status(id).await, "sending", "its lease still runs");
    sweep().await;
    sweep().await;
    assert_eq!(bench.status(id).await, "unknown");
    assert_eq!(bench.provider.sent(), 1);

    // The provider took it, and the result could not be written.
    clear(&bench).await;
    let id = queue(&bench, "unwritten").await;
    bench.acme.fails.store(true, Ordering::Relaxed);
    bench.work().await;
    assert_eq!(bench.status(id).await, "sending");
    bench.acme.fails.store(false, Ordering::Relaxed);
    sweep().await;
    assert_eq!(bench.status(id).await, "unknown");
    assert_eq!(bench.provider.sent(), 1);
    // Its event still settles it.
    let delivered = event(EventKind::Delivered, "d", Some(id), TO);
    bench.delivery.record_event(&delivered).await.unwrap();
    assert_eq!(bench.status(id).await, "delivered");

    // A result that could be written the second time is not lost.
    clear(&bench).await;
    let id = queue(&bench, "slow").await;
    bench.acme.fails.store(true, Ordering::Relaxed);
    let mends = async {
        tokio::time::sleep(Duration::from_millis(600)).await;
        bench.acme.fails.store(false, Ordering::Relaxed);
    };
    tokio::join!(bench.work(), mends);
    assert_eq!(bench.status(id).await, "sent");

    // A lookup proves that the provider has it.
    clear(&bench).await;
    let id = queue(&bench, "found").await;
    bench.provider.finds.store(true, Ordering::Relaxed);
    bench.provider.will([unknown()]);
    bench.work().await;
    assert_eq!(bench.status(id).await, "sent");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_answer_ends_as_the_contract_says() {
    let bench = bench().await;
    let wait = |seconds| DeliveryOutcome::TryLater {
        reason: OutcomeReason::RateLimited,
        wait: Some(Duration::from_secs(seconds)),
    };
    for (script, statuses) in [
        (vec![refused()], vec!["failed"]),
        (vec![unknown()], vec!["unknown", "unknown"]),
        (vec![try_later()], vec!["queued", "sent", "sent"]),
        (
            vec![try_later(), try_later(), try_later(), try_later()],
            vec!["queued", "queued", "queued", "failed", "failed"],
        ),
        // Two weeks is past its end.
        (vec![wait(14 * 24 * 3600)], vec!["failed"]),
        (vec![wait(u64::MAX)], vec!["failed"]),
        // It uses no attempt, so four more tries are left.
        (
            vec![not_ready(), not_ready(), try_later(), try_later()],
            vec!["queued", "queued", "queued", "queued", "sent"],
        ),
    ] {
        clear(&bench).await;
        let id = queue(&bench, "one").await;
        bench.provider.will(script.clone());
        let mut calls = 0;
        for status in statuses {
            bench.work().await;
            assert_eq!(bench.status(id).await, status, "{script:?}");
            calls = bench.provider.sent();
            if status == "queued" {
                bench.work().await;
                assert_eq!(bench.provider.sent(), calls, "it waits: {script:?}");
            }
            bench.later().await;
            bench.delivery.sweep().await.unwrap();
        }
        assert!(calls <= 5);
    }

    // The waits are 1, 5 and 30 minutes, or the provider's own.
    clear(&bench).await;
    let id = queue(&bench, "waits").await;
    bench
        .provider
        .will([wait(90), try_later(), try_later(), try_later()]);
    for minutes in [1.5, 5.0, 30.0] {
        bench.work().await;
        let waits: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM not_before - now())::float8 / 60 FROM delivery.message
             WHERE id = $1",
        )
        .bind(id)
        .fetch_one(bench.pool())
        .await
        .unwrap();
        assert!((minutes - 0.2..=minutes).contains(&waits), "{waits}");
        let due = "platform.job WHERE status = 'pending' AND scheduled_for > now()";
        assert_eq!(bench.count(due).await, 1);
        bench.later().await;
    }

    // Too late, not wanted, not at home, and not a person any more.
    for (sql, unwanted, status, reason) in [
        (
            "UPDATE delivery.message SET expires_at = now()",
            None,
            "expired",
            None,
        ),
        (
            "SELECT 1",
            Some("already_paid"),
            "skipped",
            Some("already_paid"),
        ),
        (
            "UPDATE auth.users SET email = 'not,one@example.com' WHERE email LIKE 'ann@%'",
            None,
            "skipped",
            Some("address_unusable"),
        ),
        (
            "DELETE FROM auth.users WHERE email LIKE 'not%'",
            None,
            "skipped",
            Some("no_account"),
        ),
    ] {
        clear(&bench).await;
        queue(&bench, "no").await;
        bench.run(sql).await;
        *bench.acme.unwanted.lock().unwrap() = unwanted;
        bench.work().await;
        let row: (String, Option<String>) =
            sqlx::query_as("SELECT status, reason FROM delivery.message")
                .fetch_one(bench.pool())
                .await
                .unwrap();
        assert_eq!((row.0.as_str(), row.1.as_deref()), (status, reason));
        assert_eq!(bench.provider.sent(), 0);
        *bench.acme.unwanted.lock().unwrap() = None;
    }
    bench
        .run(
            "INSERT INTO auth.users (id, email) VALUES
              ('00000000-0000-0000-0000-0000000000a1', 'ann@example.com')",
        )
        .await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_repeated_job_does_not_bring_a_retry_forward() {
    let bench = bench().await;
    let id = queue(&bench, "retry").await;
    bench.provider.will([try_later()]);
    bench.work().await;
    assert_eq!(bench.status(id).await, "queued");
    assert_eq!(bench.provider.sent(), 1);

    // A second job for the same message, run before its time, does nothing.
    bench.delivery.send_queued(id).await.unwrap();
    assert_eq!(bench.status(id).await, "queued");
    assert_eq!(bench.provider.sent(), 1);

    // Its own time comes, and it goes.
    bench.later().await;
    bench.delivery.send_queued(id).await.unwrap();
    assert_eq!(bench.status(id).await, "sent");
    assert_eq!(bench.provider.sent(), 2);

    // Waiting does not keep the end of its time from closing it.
    clear(&bench).await;
    let id = queue(&bench, "expires").await;
    bench.provider.will([try_later()]);
    bench.work().await;
    bench
        .run("UPDATE delivery.message SET expires_at = now()")
        .await;
    bench.delivery.send_queued(id).await.unwrap();
    assert_eq!(bench.status(id).await, "expired");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn queue_refuses_what_may_not_be_sent() {
    let bench = bench().await;
    let now = Utc::now();
    let template = || Template::new("receipt", "1", json!({}));
    let ann = || Recipient::person(ANN, None);
    let make = |purpose: &str, at, template| ServiceMessage::new("k", purpose, ann(), at, template);
    let old = now - TimeDelta::days(31);
    for (message, code) in [
        (make("nothing", now, template()), "delivery.purpose_unknown"),
        (make("newsletter", now, template()), "delivery.not_service"),
        (
            make("sign_in", now, Template::new("other", "1", json!({}))),
            "delivery.template_unknown",
        ),
        (make("sign_in", old, template()), "delivery.expired"),
        (
            make("sign_in", now, template()).until(now),
            "delivery.expired",
        ),
    ] {
        let error = queue_with(&bench, &bench.delivery, &message)
            .await
            .unwrap_err();
        assert_eq!(error.code(), code);
    }
    // A clock that is ahead is only a clock.
    let ahead = make("sign_in", now + TimeDelta::days(3), template());
    queue_with(&bench, &bench.delivery, &ahead).await.unwrap();
    let who = Subject::person(ANN);
    let id = Uuid::from_u128(1);
    let _ = committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who)).unwrap();
    let error = queue_with(&bench, &bench.delivery, &receipt("new"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "delivery.person_erased");
    let error = bench
        .delivery
        .send_code(code(Some(ANN), TO))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "delivery.person_erased");
    // It was queued before, and goes nowhere now.
    bench.work().await;
    assert_eq!(bench.provider.sent(), 0);
    assert_eq!(
        bench
            .count("delivery.message WHERE status = 'cancelled'")
            .await,
        1
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_template_or_purpose_this_build_lacks_is_left_for_another() {
    let bench = bench().await;
    let id = queue(&bench, "a").await;
    bench.acme.no_template.store(true, Ordering::Relaxed);
    bench.work().await;
    assert_eq!(bench.status(id).await, "queued");
    bench.acme.no_template.store(false, Ordering::Relaxed);
    bench
        .run(
            "UPDATE delivery.purpose SET key = 'login' WHERE key = 'offers';
              UPDATE delivery.message SET purpose = 'login'",
        )
        .await;
    bench.later().await;
    bench.delivery.sweep().await.unwrap();
    bench.work().await;
    assert_eq!(bench.status(id).await, "queued");
    assert_eq!(bench.provider.sent(), 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stop_always_wins_and_codes_reach_whoever_only_refused_optional_mail() {
    let bench = bench().await;
    let off =
        |owner| Stop::unsubscribed_from_all(address(TO), owner, SuppressionSource::Preferences);
    for stop in [
        Stop::complaint(address(TO)),
        Stop::operator_block(address(TO), false),
        off(StopOwner::Person(ANN)),
        off(StopOwner::Contact),
    ] {
        suppress(&bench, stop).await.unwrap();
    }
    assert_eq!(send_code(&bench).await, CodeOutcome::Accepted);
    let id = queue(&bench, "a").await;
    bench.work().await;
    assert_eq!(bench.status(id).await, "sent");

    for stop in [
        Stop::hard_bounce(address(TO)),
        Stop::operator_block(address(TO), true),
    ] {
        clear(&bench).await;
        // It comes after the message is queued, and between two tries.
        let id = queue(&bench, "b").await;
        bench.provider.will([try_later()]);
        bench.work().await;
        suppress(&bench, stop).await.unwrap();
        bench.later().await;
        bench.work().await;
        assert_eq!(bench.status(id).await, "skipped");
        assert_eq!(bench.provider.sent(), 1);
        assert_eq!(send_code(&bench).await, CodeOutcome::NotSent);
        assert_eq!(code_row(&bench).await.1.as_deref(), Some("suppressed"));
        assert_eq!(bench.provider.sent(), 1);
    }

    // The address is the one in use now, unless the message was made for one.
    clear(&bench).await;
    suppress(&bench, Stop::hard_bounce(address(TO)))
        .await
        .unwrap();
    let id = queue(&bench, "moved").await;
    bench
        .run("UPDATE auth.users SET email = 'new@example.com' WHERE email = 'ann@example.com'")
        .await;
    bench.work().await;
    assert_eq!(bench.status(id).await, "sent");
    assert_eq!(bench.provider.calls.lock().unwrap()[0].1, "new@example.com");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stop_or_an_erasure_that_meets_a_send_is_never_followed_by_one() {
    let bench = bench().await;
    for round in 0..24_u32 {
        clear(&bench).await;
        bench
            .run("DELETE FROM delivery.erasure_kind; DELETE FROM delivery.erasure")
            .await;
        let id = queue(&bench, "race").await;
        let nudge = Duration::from_micros(u64::from(round) * 300);
        let erases = round % 2 == 0;
        let change = async {
            tokio::time::sleep(nudge).await;
            if erases {
                let (id, who) = (Uuid::from_u128(1), Subject::person(ANN));
                committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who)).map(drop)
            } else {
                suppress(&bench, Stop::hard_bounce(address(TO))).await
            }
        };
        let (sent, changed) = tokio::join!(bench.delivery.send_queued(id), change);
        sent.unwrap();
        changed.unwrap();
        let after = "delivery.attempt a, (
             SELECT started_at AS at FROM delivery.erasure
             UNION ALL SELECT stopped_at FROM delivery.suppression) s
             WHERE a.started_at > s.at";
        assert_eq!(bench.count(after).await, 0, "round {round}");
        let status = bench.status(id).await;
        let expected = match (bench.provider.sent(), erases) {
            (1, _) => "sent",
            (0, true) => "cancelled",
            _ => "skipped",
        };
        assert_eq!(status, expected, "round {round}");
    }

    // An erasure during a call: a refusal is not tried again.
    clear(&bench).await;
    bench.run("DELETE FROM delivery.erasure").await;
    let id = queue(&bench, "during").await;
    let gate = Arc::new(Notify::new());
    let held = Act::Hold(gate.clone(), try_later());
    bench.provider.script.lock().unwrap().push_back(held);
    let erase = async {
        while bench.provider.sent() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (id, who) = (Uuid::from_u128(1), Subject::person(ANN));
        let _ = committed!(bench, |conn| bench
            .delivery
            .forget_person(conn, id, &who, None))
        .unwrap();
        gate.notify_one();
    };
    tokio::join!(bench.work(), erase);
    assert_eq!(bench.status(id).await, "cancelled");
    assert!(!everything(&bench).await.contains("ann@"));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_code_says_plainly_whether_it_went_and_is_kept_nowhere() {
    let bench = bench().await;
    *bench.provider.watch.lock().unwrap() = Some(bench.pool().clone());
    use CodeOutcome::{Accepted, NotSent, Unknown};
    for (script, outcome, status, calls) in [
        (vec![], Accepted, "sent", 1),
        (vec![refused()], NotSent, "failed", 1),
        (vec![unknown()], Unknown, "unknown", 1),
        (vec![try_later(), try_later()], Accepted, "sent", 3),
        (
            vec![try_later(), try_later(), try_later()],
            NotSent,
            "failed",
            3,
        ),
        (vec![not_ready()], NotSent, "failed", 1),
    ] {
        clear(&bench).await;
        bench.provider.will(script.clone());
        assert_eq!(send_code(&bench).await, outcome, "{script:?}");
        assert_eq!(code_row(&bench).await.0, status, "{script:?}");
        assert_eq!(bench.provider.sent(), calls);
        assert_eq!(bench.count("platform.job").await, 0);
        assert!(bench.provider.calls.lock().unwrap()[0].2.contains(CODE));
        let kept = everything(&bench).await;
        assert!(!kept.contains(CODE), "{kept}");
        assert_eq!(
            bench
                .count("delivery.attempt WHERE content_hash IS NOT NULL")
                .await,
            0
        );
        bench.later().await;
        bench.delivery.sweep().await.unwrap();
        bench.work().await;
        assert_eq!(bench.provider.sent(), calls, "the sweep sends no code");
    }
    assert!(!format!("{:?}", code(None, TO)).contains(CODE));

    // While the stream is paused, a code fails at once.
    clear(&bench).await;
    bench.provider.will([not_ready()]);
    let _ = send_code(&bench).await;
    assert_eq!(send_code(&bench).await, NotSent);
    assert_eq!(bench.provider.sent(), 1);

    // One that has ended, and one for somebody with no account.
    clear(&bench).await;
    let content = EmailContent::new("Your code", CODE).unwrap();
    let ended = CodeMessage::new(
        "sign_in",
        None,
        address(TO),
        content.clone(),
        Utc::now() - TimeDelta::seconds(2),
    );
    assert_eq!(bench.delivery.send_code(ended).await.unwrap(), NotSent);
    let new = bench.delivery.send_code(code(None, "new@example.com"));
    assert_eq!(new.await.unwrap(), Accepted);
    let optional = CodeMessage::new("offers", None, address(TO), content, Utc::now());
    let error = bench.delivery.send_code(optional).await.unwrap_err();
    assert_eq!(error.code(), "delivery.not_service");

    // The process goes away between two tries, and during one.
    for (first, status) in [
        (Act::Say(try_later()), "failed"),
        (Act::Hold(Arc::default(), accepted("x")), "unknown"),
    ] {
        clear(&bench).await;
        bench.provider.script.lock().unwrap().push_back(first);
        let dying = tokio::time::timeout(Duration::from_millis(700), send_code(&bench));
        dying.await.unwrap_err();
        assert_eq!(code_row(&bench).await.0, "sending");
        bench.later().await;
        bench
            .run("UPDATE delivery.message SET expires_at = now()")
            .await;
        bench.delivery.sweep().await.unwrap();
        assert_eq!(code_row(&bench).await.0, status);
        bench.work().await;
        assert_eq!(bench.provider.sent(), 1);
    }

    // Somebody else holds the person for a while.
    clear(&bench).await;
    let mut tx = bench.pool().begin().await.unwrap();
    let who = [Recipient::person(ANN, None)];
    bench.delivery.lock_recipients(&mut tx, &who).await.unwrap();
    let error = bench.delivery.send_code(code(Some(ANN), TO)).await;
    assert!(matches!(error, Err(DeliveryError::Busy)));
    tx.rollback().await.unwrap();
    assert_eq!(bench.provider.sent(), 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_wrong_setting_pauses_the_stream_until_one_message_gets_through() {
    let bench = bench().await;
    for key in ["a", "b", "c"] {
        queue(&bench, key).await;
    }
    bench.provider.will([not_ready(), not_ready()]);
    bench.work().await;
    assert_eq!(bench.provider.sent(), 1, "the others wait");
    let queued = "delivery.message WHERE status = 'queued'";
    assert_eq!(bench.count(queued).await, 3);
    for (calls, waiting) in [(2, 3), (3, 2)] {
        bench.later().await;
        bench.delivery.sweep().await.unwrap();
        bench.delivery.sweep().await.unwrap();
        assert!(bench.count("platform.job WHERE status = 'pending'").await <= 1);
        bench.work().await;
        assert_eq!(bench.provider.sent(), calls, "one a minute");
        assert_eq!(bench.count(queued).await, waiting);
    }
    let alerts = bench.acme.alerts.lock().unwrap().clone();
    assert!(
        matches!(&alerts[..], [DeliveryAlert::StreamPaused { .. }]),
        "{alerts:?}"
    );
    bench.later().await;
    bench.delivery.sweep().await.unwrap();
    bench.work().await;
    assert_eq!(bench.count(queued).await, 0);
    assert_eq!(bench.provider.sent(), 5);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_event_before_the_result_settles_the_message_and_cancels_a_retry() {
    let bench = bench().await;
    // While the call is open, and the call then says it was refused.
    let id = queue(&bench, "open").await;
    let gate = Arc::new(Notify::new());
    let held = Act::Hold(gate.clone(), try_later());
    bench.provider.script.lock().unwrap().push_back(held);
    let hears = async {
        while bench.provider.sent() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let delivered = event(EventKind::Delivered, "1", Some(id), TO);
        bench.delivery.record_event(&delivered).await.unwrap();
        gate.notify_one();
    };
    tokio::join!(bench.work(), hears);
    assert_eq!(bench.status(id).await, "delivered");
    assert_eq!(
        bench.count("platform.job WHERE status = 'pending'").await,
        0
    );

    // While it waits for another try.
    let id = queue(&bench, "waiting").await;
    bench.provider.will([try_later()]);
    bench.work().await;
    let bounced = event(EventKind::HardBounce, "2", Some(id), "gone@example.com");
    bench.delivery.record_event(&bounced).await.unwrap();
    bench.later().await;
    bench.work().await;
    assert_eq!(bench.status(id).await, "bounced");
    assert_eq!(bench.provider.sent(), 2);

    // By the provider's own ID, before anyone here knew it.
    let early = |kind, key: &str| {
        event(kind, key, None, TO).with_provider_message_id(Some("pm-early".to_owned()))
    };
    for (kind, key) in [(EventKind::Delivered, "3"), (EventKind::Complaint, "4")] {
        bench
            .delivery
            .record_event(&early(kind, key))
            .await
            .unwrap();
    }
    let id = queue(&bench, "early").await;
    bench.provider.will([accepted("pm-early")]);
    bench.work().await;
    assert_eq!(bench.status(id).await, "complained");
    let applied = "delivery.provider_event WHERE message_id IS NULL OR applied_at IS NULL";
    assert_eq!(bench.count(applied).await, 0);

    // The lease ran out, and then the answer came.
    for (answer, status) in [(accepted("pm-late"), "sent"), (try_later(), "unknown")] {
        clear(&bench).await;
        let id = queue(&bench, "late").await;
        let gate = Arc::new(Notify::new());
        let held = Act::Hold(gate.clone(), answer);
        bench.provider.script.lock().unwrap().push_back(held);
        let sweeps = async {
            while bench.provider.sent() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            bench.later().await;
            bench.delivery.sweep().await.unwrap();
            assert_eq!(bench.status(id).await, "unknown");
            gate.notify_one();
        };
        tokio::join!(bench.work(), sweeps);
        bench.later().await;
        bench.delivery.sweep().await.unwrap();
        bench.work().await;
        assert_eq!(bench.status(id).await, status);
        assert_eq!(bench.provider.sent(), 1);
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_sweep_ends_what_nobody_can_send_and_one_fault_stops_nothing_else() {
    let bench = bench().await;
    // The product panics on one, and its words go nowhere.
    let id = queue(&bench, "never").await;
    *bench.acme.says.lock().unwrap() = "panic".into();
    bench.work().await;
    let rows = everything(&bench).await;
    assert!(!rows.contains("no template"), "{rows}");
    *bench.acme.says.lock().unwrap() = "Thank you".into();

    // Its end comes, a second one has lost its job, and the product's screen fails.
    let lost = queue(&bench, "lost").await;
    let job = "platform.job WHERE status = 'pending'";
    bench.run("DELETE FROM platform.job").await;
    bench.later().await;
    sqlx::query("UPDATE delivery.message SET expires_at = now() WHERE id = $1")
        .bind(id)
        .execute(bench.pool())
        .await
        .unwrap();
    bench.acme.fails.store(true, Ordering::Relaxed);
    bench.delivery.sweep().await.unwrap();
    assert_eq!(bench.status(id).await, "queued");
    assert_eq!(bench.count(job).await, 2, "the lost one has a job again");
    bench.acme.fails.store(false, Ordering::Relaxed);
    bench.run("DELETE FROM platform.job").await;
    *bench.acme.says.lock().unwrap() = "panic".into();
    bench.delivery.sweep().await.unwrap();
    assert_eq!(bench.status(id).await, "queued");
    assert_eq!(bench.count(job).await, 2, "the lost one has a job again");
    *bench.acme.says.lock().unwrap() = "Thank you".into();
    // During a restore hold nobody can say that it did not go.
    let held = bench.process(1).await;
    held.sweep().await.unwrap();
    assert_eq!(bench.status(id).await, "queued");
    bench.delivery.sweep().await.unwrap();
    assert_eq!(bench.status(id).await, "expired");
    bench.work().await;
    assert_eq!(bench.status(lost).await, "sent");
    // An attempt left open is closed even if the provider's lookup panics.
    bench.provider.finds.store(true, Ordering::Relaxed);
    bench.provider.lookup_panics.store(true, Ordering::Relaxed);
    bench
        .run(
            "UPDATE delivery.message SET status = 'sending' WHERE status = 'sent';
             UPDATE delivery.attempt SET outcome = NULL, finished_at = NULL,
                 provider_message_id = NULL, lease_until = now() - interval '1 second'",
        )
        .await;
    bench.delivery.sweep().await.unwrap();
    assert_eq!(bench.status(lost).await, "unknown");
    assert_eq!(bench.provider.sent(), 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_delay_before_the_call_does_not_add_to_its_time() {
    let bench = bench().await;
    bench
        .run(
            "CREATE FUNCTION public.slow() RETURNS trigger LANGUAGE plpgsql
                 AS 'BEGIN PERFORM pg_sleep(1); RETURN NEW; END';
             CREATE TRIGGER slow BEFORE INSERT ON delivery.attempt
                 FOR EACH ROW EXECUTE FUNCTION public.slow()",
        )
        .await;
    let content = EmailContent::new("Your code", CODE).unwrap();
    let ends_at = Utc::now() + TimeDelta::milliseconds(800);
    let code = CodeMessage::new("sign_in", Some(ANN), address(TO), content, ends_at);
    let sent = bench.delivery.send_code(code).await.unwrap();
    assert_eq!(sent, CodeOutcome::NotSent);
    assert_eq!(bench.provider.sent(), 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_process_that_slept_or_is_stopping_makes_no_call() {
    let bench = bench().await;
    let mut slow = bench.delivery.clone();
    // One call time, and a little. The product's answer takes longer than that.
    slow.lease = Duration::from_millis(10_300);
    *bench.acme.slow.lock().unwrap() = Duration::from_millis(400);
    let id = queue(&bench, "slept").await;
    slow.send_queued(id).await.unwrap();
    assert_eq!(bench.provider.sent(), 0);
    assert_eq!(bench.status(id).await, "queued", "certainly not sent");
    *bench.acme.slow.lock().unwrap() = Duration::ZERO;
    bench.later().await;
    bench.work().await;
    assert_eq!(bench.status(id).await, "sent");

    // The message ran out in between.
    *bench.acme.slow.lock().unwrap() = Duration::from_millis(600);
    let soon = receipt("soon").until(Utc::now() + TimeDelta::milliseconds(400));
    let id = queue_with(&bench, &bench.delivery, &soon).await.unwrap().id;
    bench.delivery.send_queued(id).await.unwrap();
    assert_eq!(bench.status(id).await, "expired");
    *bench.acme.slow.lock().unwrap() = Duration::ZERO;

    let stop = ShutdownController::new();
    let mut how = settings(0);
    how.shutdown = stop.receiver();
    let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
    let stopping = started_with(bench.pool(), held(None), acme, provider, how)
        .await
        .unwrap();
    let id = queue(&bench, "stopping").await;
    let gate = Arc::new(Notify::new());
    let held = Act::Hold(gate.clone(), accepted("pm-drained"));
    bench.provider.script.lock().unwrap().push_back(held);
    let signal = async {
        while bench.provider.sent() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.signal();
        gate.notify_one();
    };
    let (sent, ()) = tokio::join!(stopping.send_queued(id), signal);
    sent.unwrap();
    assert_eq!(bench.status(id).await, "sent", "an open call may finish");
    let id = queue(&bench, "stopped").await;
    stopping.send_queued(id).await.unwrap();
    assert_eq!(bench.status(id).await, "queued");
    let code = stopping.send_code(code(None, TO)).await.unwrap();
    assert_eq!(code, CodeOutcome::NotSent);
    assert_eq!(bench.provider.sent(), 2);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_unclear_answer_is_repeated_only_where_the_provider_refuses_a_second_copy() {
    let bench = bench().await;
    let refuses = &bench.provider.refuses_duplicates;
    let next = || async {
        bench.later().await;
        bench.work().await;
    };
    refuses.store(true, Ordering::Relaxed);
    let id = queue(&bench, "same").await;
    bench.provider.will([unknown()]);
    bench.work().await;
    assert_eq!(bench.status(id).await, "queued");
    next().await;
    assert_eq!(bench.status(id).await, "sent");
    assert_eq!(bench.provider.sent(), 2);

    // A refusal the second time says nothing about the first.
    clear(&bench).await;
    let id = queue(&bench, "refused").await;
    bench.provider.will([unknown(), refused()]);
    bench.work().await;
    next().await;
    assert_eq!(bench.status(id).await, "unknown");

    // Other content, a day gone, or the setting turned off again.
    for spoil in ["content", "day", "off"] {
        clear(&bench).await;
        let id = queue(&bench, spoil).await;
        bench.provider.will([unknown()]);
        bench.work().await;
        match spoil {
            "content" => *bench.acme.says.lock().unwrap() = "Something else".into(),
            "day" => {
                bench
                    .run("UPDATE delivery.attempt SET started_at = now() - interval '24 hours'")
                    .await;
            }
            _ => refuses.store(false, Ordering::Relaxed),
        }
        next().await;
        assert_eq!(bench.status(id).await, "unknown", "{spoil}");
        assert_eq!(bench.provider.sent(), 1, "{spoil}");
    }
    // The first copy went without the key, so nobody can refuse a second.
    clear(&bench).await;
    let id = queue(&bench, "off, then on").await;
    bench.provider.will([unknown()]);
    let content = EmailContent::new("Receipt", "Something else").unwrap();
    let begun = bench.delivery.attempt(id, &content, Next::Retry);
    let turn_on = async {
        while bench.provider.sent() == 0 {
            tokio::task::yield_now().await;
        }
        refuses.store(true, Ordering::Relaxed);
    };
    let _ = tokio::join!(begun, turn_on);
    next().await;
    assert_eq!(bench.status(id).await, "unknown");
    assert_eq!(bench.provider.sent(), 1);
    // Nor is a code.
    refuses.store(true, Ordering::Relaxed);
    clear(&bench).await;
    bench.provider.will([unknown()]);
    assert_eq!(send_code(&bench).await, CodeOutcome::Unknown);
    assert_eq!(bench.provider.sent(), 1);
    bench.done().await;
}

async fn release(conn: &mut PgConnection, delivery: &Delivery) -> DeliveryResult<u64> {
    let kind = MessageKind::Service;
    let released = delivery.release_after_restore(conn, kind, None).await?;
    assert!(released.finished);
    Ok(released.closed)
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn nothing_goes_after_a_restore_until_it_is_released_and_old_events_never_do() {
    let bench = bench().await;
    let before = receipt("in the backup");
    let id = queue_with(&bench, &bench.delivery, &before)
        .await
        .unwrap()
        .id;
    super::consent::agreed(&bench, Some(ANN), TO, "offers", None).await;
    let restored = bench.process(1).await;
    let during = queue(&bench, "during the hold").await;
    bench
        .run("UPDATE platform.job SET scheduled_for = NULL")
        .await;
    bench.work_as(&restored).await;
    bench.later().await;
    restored.sweep().await.unwrap();
    bench.work_as(&restored).await;
    assert_eq!(bench.status(id).await, "queued");
    let sent = restored.send_code(code(Some(ANN), TO)).await.unwrap();
    assert_eq!(sent, CodeOutcome::NotSent);
    assert_eq!(code_row(&bench).await.1.as_deref(), Some("held"));
    let who = Recipient::person(ANN, Some(address(TO)));
    let check = committed!(bench, |conn| restored.check_stops(conn, &who, "offers")).unwrap();
    assert_eq!(check, crate::StopCheck::Held);
    assert_eq!(bench.provider.sent(), 0);

    let receipt_at = |key: &str, at: chrono::DateTime<Utc>| {
        let template = Template::new("receipt", "1", json!({ "order": "A-1" }));
        ServiceMessage::new(key, "sign_in", Recipient::person(ANN, None), at, template)
    };
    let db_now = || async {
        sqlx::query_scalar::<_, chrono::DateTime<Utc>>("SELECT now()")
            .fetch_one(bench.pool())
            .await
            .unwrap()
    };
    // A replay that meets the release is refused, or closed by it.
    let old = receipt_at("replayed", db_now().await);
    let (released, replayed) = tokio::join!(
        async { committed!(bench, |conn| release(conn, &restored)) },
        queue_with(&bench, &restored, &old),
    );
    let closed = released.unwrap();
    match replayed {
        Ok(_) => assert_eq!(closed, 3),
        Err(error) => assert_eq!((error.code(), closed), ("delivery.expired", 2)),
    }
    for id in [id, during] {
        assert_eq!(bench.status(id).await, "unknown");
    }
    let again = committed!(bench, |conn| release(conn, &restored)).unwrap();
    assert_eq!(again, 0);
    let late = receipt_at("in between", db_now().await);
    let error = queue_with(
        &bench,
        &restored,
        &ServiceMessage::new(
            "older",
            "sign_in",
            Recipient::person(ANN, None),
            Utc::now() - TimeDelta::minutes(5),
            Template::new("receipt", "1", json!({})),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "delivery.expired");
    queue_with(&bench, &restored, &late).await.unwrap();
    bench.later().await;
    restored.sweep().await.unwrap();
    bench.work_as(&restored).await;
    assert_eq!(bench.provider.sent(), 1, "only what is new");

    // One that missed the new number still may not queue what came before.
    let old = ServiceMessage::new(
        "older still",
        "sign_in",
        Recipient::person(ANN, None),
        Utc::now() - TimeDelta::minutes(5),
        Template::new("receipt", "1", json!({})),
    );
    let error = queue_with(&bench, &bench.delivery, &old).await.unwrap_err();
    assert_eq!(error.code(), "delivery.expired");

    // A process with the old number is held now, and optional mail still is.
    let id = queue(&bench, "old process").await;
    bench.work().await;
    assert_eq!(bench.status(id).await, "queued");
    let check = committed!(bench, |conn| restored.check_stops(conn, &who, "offers")).unwrap();
    assert_eq!(check, crate::StopCheck::Held);
    let optional = MessageKind::Optional;
    let error = committed!(bench, |conn| restored
        .release_after_restore(conn, optional, None))
    .unwrap_err();
    assert_eq!(error.code(), "delivery.losses_not_accepted");
    let lost = restored.recover_stops(Utc::now()).await.unwrap();
    let released = committed!(bench, |conn| restored.release_after_restore(
        conn,
        optional,
        Some(&lost)
    ));
    assert!(released.unwrap().finished);
    let check = committed!(bench, |conn| restored.check_stops(conn, &who, "offers")).unwrap();
    assert_eq!(check, crate::StopCheck::Clear);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_key_change_in_the_middle_repeats_nothing() {
    let bench = bench().await;
    let next = HashKey::new("dedupe-2", KeyUse::Dedupe, vec![b'q'; 32]).unwrap();
    let mut both = Vec::new();
    for _ in 0..2 {
        let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
        let keys = held(Some(next.clone()));
        let how = settings(0);
        let process = started_with(bench.pool(), keys, acme, provider, how).await;
        both.push(process.unwrap());
    }
    let first = queue_with(&bench, &both[0], &receipt("before"))
        .await
        .unwrap();
    let message = receipt("meets");
    let (one, promoted, two) = tokio::join!(
        queue_with(&bench, &both[0], &message),
        both[1].promote_key("dedupe-2"),
        queue_with(&bench, &both[1], &message),
    );
    promoted.unwrap();
    assert_eq!(one.unwrap().id, two.unwrap().id);
    let again = queue_with(&bench, &both[0], &receipt("before"))
        .await
        .unwrap();
    assert_eq!((again.id, again.new), (first.id, false));
    bench.work_as(&both[0]).await;
    assert_eq!(bench.provider.sent(), 2);
    // A process without the new key sends nothing.
    let error = bench.delivery.send_code(code(None, TO)).await.unwrap_err();
    assert_eq!(error.code(), "delivery.keys_wrong");
    bench.done().await;
}
