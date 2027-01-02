//! Messages in the app: seen by their person only, and never after a no.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::json;
use uuid::Uuid;

use super::consent::{agreed, withdraw, FORGET_CONSENT};
use super::held;
use super::product::{
    address, app_bench, app_purposes, app_purposes_with, committed, settings, started_with, Acme,
    Bench, ANN, BO,
};
use super::send::{clear, receipt};
use super::stops::suppress;
use crate::{
    Channel, Delivery, DeliveryResult, InAppMessage, MessageKind, OptionalMessage, PurposeRule,
    PurposeShape, Queued, Recipient, ShownInApp, Stop, StopOwner, Subject, SuppressionSource,
    Template, Throttle,
};

const TO: &str = "ann@example.com";
const OLD: &str = "old@example.com";
const OFFERS: &str = "offers";

pub(super) fn message(key: &str, purpose: &str, person: Uuid) -> InAppMessage {
    message_at(key, purpose, person, Utc::now())
}

fn message_at(key: &str, purpose: &str, person: Uuid, at: DateTime<Utc>) -> InAppMessage {
    let template = Template::new("receipt", "1", json!({ "class": "pottery" }));
    InAppMessage::new(key, purpose, person, at, template)
}

async fn queue_by(
    bench: &Bench,
    delivery: &Delivery,
    message: &InAppMessage,
) -> DeliveryResult<Queued> {
    committed!(bench, |conn| delivery.queue_in_app(conn, message))
}

pub(super) async fn queue(bench: &Bench, message: InAppMessage) -> Uuid {
    let queued = queue_by(bench, &bench.delivery, &message).await;
    queued.unwrap().id
}

async fn seen(bench: &Bench, person: Uuid) -> Vec<ShownInApp> {
    let mut conn = bench.pool().acquire().await.unwrap();
    bench.delivery.in_app(&mut conn, person).await.unwrap()
}

async fn read(bench: &Bench, person: Uuid, id: Uuid) -> bool {
    committed!(bench, |conn| bench.delivery.mark_read(conn, person, id)).unwrap()
}

pub(super) async fn row(bench: &Bench, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, reason FROM delivery.message WHERE id = $1")
        .bind(id)
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

fn off(to: &str, all: bool) -> Stop {
    let (owner, source) = (StopOwner::Person(ANN), SuppressionSource::Preferences);
    if all {
        Stop::unsubscribed_from_all(address(to), owner, source)
    } else {
        Stop::unsubscribed(address(to), OFFERS, owner, source)
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_message_reaches_only_its_person_and_is_read_once() {
    let bench = app_bench().await;
    agreed(&bench, Some(ANN), TO, OFFERS, None).await;
    let other = bench.process(0).await;
    let offer = message("a", OFFERS, ANN);
    let (one, two) = tokio::join!(
        queue_by(&bench, &bench.delivery, &offer),
        queue_by(&bench, &other, &offer),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one.id, two.id);
    assert_ne!(one.new, two.new);
    assert!(seen(&bench, ANN).await.is_empty(), "not before its check");
    tokio::join!(bench.work(), bench.work_as(&other));
    bench.acme.changes.lock().unwrap().clear();
    // A service message needs no yes, and nothing at all goes to a provider.
    let changed = queue(&bench, message("b", "class_changed", ANN)).await;
    bench.work().await;
    assert_eq!(bench.acme.changes.lock().unwrap().len(), 1);
    assert_eq!(bench.provider.sent(), 0);
    assert_eq!(bench.count("delivery.attempt").await, 0);
    assert_eq!(bench.count("delivery.unsubscribe_token").await, 0);
    let list = seen(&bench, ANN).await;
    let ids: Vec<_> = list.iter().map(|shown| shown.id).collect();
    assert_eq!(ids, [changed, one.id], "newest first");
    assert_eq!(list[1].template.inputs["class"], "pottery");
    assert!(seen(&bench, BO).await.is_empty());

    assert!(!read(&bench, BO, one.id).await);
    assert!(!read(&bench, ANN, Uuid::from_u128(1)).await);
    assert_eq!(seen(&bench, ANN).await[1].read_at, None);
    assert!(read(&bench, ANN, one.id).await);
    let first = seen(&bench, ANN).await[1].read_at.unwrap();
    assert!(read(&bench, ANN, one.id).await);
    let again = seen(&bench, ANN).await;
    assert_eq!((again[1].read_at, again[0].read_at), (Some(first), None));

    // One that is not shown cannot be read, nor can an email.
    let waiting = queue(&bench, message("c", OFFERS, ANN)).await;
    let mail = committed!(bench, |conn| bench.delivery.queue(conn, &receipt("d"))).unwrap();
    assert!(!read(&bench, ANN, waiting).await);
    bench.work().await;
    assert!(!read(&bench, ANN, mail.id).await);
    // The end is for showing it the first time.
    bench
        .run("UPDATE delivery.message SET expires_at = now() - interval '1 day'")
        .await;
    bench.delivery.sweep().await.unwrap();
    assert_eq!(seen(&bench, ANN).await.len(), 3);

    // Once a deletion starts nobody sees or changes them.
    let (id, who) = (Uuid::from_u128(1), Subject::person(ANN));
    let _ = committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who)).unwrap();
    assert!(seen(&bench, ANN).await.is_empty());
    assert!(!read(&bench, ANN, changed).await);
    let error = queue_by(&bench, &bench.delivery, &message("e", OFFERS, ANN)).await;
    assert_eq!(error.unwrap_err().code(), "delivery.person_erased");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn everything_is_checked_again_just_before_it_is_shown() {
    let bench = app_bench().await;
    for (which, status, reason) in [
        ("never agreed", "skipped", Some("no_consent")),
        ("turned off by email", "skipped", Some("unsubscribed")),
        ("own stop at an old address", "skipped", Some("suppressed")),
        ("everything off", "skipped", Some("suppressed")),
        ("agreed since", "sent", None),
        ("agreed since everything off", "skipped", Some("suppressed")),
        ("another person's stop", "sent", None),
        ("bounce", "sent", None),
        ("not wanted", "skipped", Some("has_left")),
        ("deleted", "cancelled", Some("erased")),
        ("too late", "expired", None),
        ("throttled", "skipped", Some("throttled")),
    ] {
        clear(&bench).await;
        bench.run(FORGET_CONSENT).await;
        bench.run("DELETE FROM delivery.throttle_claim").await;
        if ![
            "never agreed",
            "agreed since",
            "agreed since everything off",
        ]
        .contains(&which)
        {
            agreed(&bench, Some(ANN), TO, OFFERS, None).await;
        }
        let id = queue(&bench, message(which, OFFERS, ANN)).await;
        match which {
            "turned off by email" => withdraw(&bench, Some(ANN), TO, OFFERS).await.unwrap(),
            "own stop at an old address" => suppress(&bench, off(OLD, false)).await.unwrap(),
            "everything off" => suppress(&bench, off(OLD, true)).await.unwrap(),
            "agreed since" | "agreed since everything off" => {
                suppress(&bench, off(OLD, which != "agreed since"))
                    .await
                    .unwrap();
                agreed(&bench, Some(ANN), TO, OFFERS, None).await;
            }
            "another person's stop" => {
                let (owner, source) = (StopOwner::Person(BO), SuppressionSource::Link);
                let stop = Stop::unsubscribed(address(TO), OFFERS, owner, source);
                suppress(&bench, stop).await.unwrap();
            }
            "bounce" => suppress(&bench, Stop::hard_bounce(address(TO)))
                .await
                .unwrap(),
            "not wanted" => *bench.acme.unwanted.lock().unwrap() = Some("has_left"),
            "deleted" => {
                let (id, who) = (Uuid::from_u128(1), Subject::person(ANN));
                let _ =
                    committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who)).unwrap();
            }
            "too late" => {
                bench
                    .run("UPDATE delivery.message SET expires_at = now() - interval '1 second'")
                    .await;
            }
            "throttled" => {
                // An email with the same limit counts too.
                bench.acme.limit(Throttle::once_ever("welcome"));
                let template = Template::new("receipt", "1", json!({}));
                let who = Recipient::person(ANN, None);
                let mail = OptionalMessage::new(OFFERS, who, Utc::now(), template);
                let mail = committed!(bench, |conn| bench
                    .delivery
                    .queue_optional(conn, "mail", &mail));
                bench.delivery.send_queued(mail.unwrap().id).await.unwrap();
            }
            _ => {}
        }
        bench.work().await;
        let found = row(&bench, id).await;
        assert_eq!(found, (status.into(), reason.map(str::to_owned)), "{which}");
        let shown = usize::from(status == "sent");
        assert_eq!(seen(&bench, ANN).await.len(), shown, "{which}");
        *bench.acme.unwanted.lock().unwrap() = None;
        bench.acme.limit(None);
        bench
            .run(
                "DELETE FROM delivery.erasure_kind; DELETE FROM delivery.message;
                  DELETE FROM delivery.suppression",
            )
            .await;
        if which == "deleted" {
            bench.run(FORGET_CONSENT).await;
            bench.run("DELETE FROM delivery.erasure").await;
        }
    }
    bench.done().await;
}

/// The same product with another list of purposes.
async fn with_offers(bench: &Bench, version: u32, channels: &[Channel]) -> (Arc<Acme>, Delivery) {
    let mut acme = Acme::new();
    acme.list = app_purposes(version, channels);
    let acme = Arc::new(acme);
    let provider = bench.provider.clone();
    let delivery = started_with(
        bench.pool(),
        held(None),
        acme.clone(),
        provider,
        settings(0),
    );
    (acme, delivery.await.unwrap())
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_purpose_the_product_switched_off_shows_and_sends_nothing_more() {
    let bench = app_bench().await;
    agreed(&bench, Some(ANN), TO, OFFERS, None).await;
    let shown = queue(&bench, message("a", OFFERS, ANN)).await;
    let mail = |key: &'static str| {
        let template = Template::new("receipt", "1", json!({}));
        let who = Recipient::person(ANN, None);
        let mail = OptionalMessage::new(OFFERS, who, Utc::now(), template);
        let bench = &bench;
        async move {
            let queued = committed!(bench, |conn| bench
                .delivery
                .queue_optional(conn, key, &mail));
            queued.unwrap().id
        }
    };
    let first = mail("b").await;
    // Off in the app only. The older build must not show it either.
    let (_, new) = with_offers(&bench, 2, &[Channel::Email]).await;
    bench.work().await;
    assert_eq!(
        row(&bench, shown).await,
        ("skipped".into(), Some("purpose_off".into()))
    );
    assert_eq!(bench.status(first).await, "sent");
    let refused = queue_by(&bench, &new, &message("c", OFFERS, ANN)).await;
    assert_eq!(refused.unwrap_err().code(), "delivery.purpose_unknown");

    // Off altogether.
    let second = mail("d").await;
    let mut acme = Acme::new();
    acme.list = app_purposes_with(
        3,
        PurposeShape::optional(PurposeRule::NeedsConsent, &[Channel::Email]).retired(),
    );
    let (acme, provider) = (Arc::new(acme), bench.provider.clone());
    let started = started_with(bench.pool(), held(None), acme, provider, settings(0));
    started.await.unwrap();
    bench.work().await;
    assert_eq!(
        row(&bench, second).await,
        ("skipped".into(), Some("purpose_off".into()))
    );
    assert_eq!(bench.provider.sent(), 1);
    // A purpose that never allowed the app is refused at once.
    let refused = queue_by(&bench, &bench.delivery, &message("e", "sign_in", ANN)).await;
    assert_eq!(refused.unwrap_err().code(), "delivery.purpose_unknown");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lost_job_a_paused_stream_or_a_restore_shows_nothing_twice() {
    let bench = app_bench().await;
    agreed(&bench, Some(ANN), TO, OFFERS, None).await;
    // The provider's trouble is not the app's, and a crash before the commit shows nothing.
    bench
        .run(
            "INSERT INTO delivery.marker (name, value, set_at)
             VALUES ('paused:postmark:optional', '', now()), ('paused:postmark:service', '', now())",
        )
        .await;
    let ids = [
        queue(&bench, message("a", OFFERS, ANN)).await,
        queue(&bench, message("b", "class_changed", ANN)).await,
    ];
    bench.acme.fails.store(true, Ordering::Relaxed);
    bench.work().await;
    bench.acme.fails.store(false, Ordering::Relaxed);
    assert!(seen(&bench, ANN).await.is_empty());
    bench.run("DELETE FROM platform.job").await;
    bench.later().await;
    bench.delivery.sweep().await.unwrap();
    bench.work().await;
    assert_eq!(seen(&bench, ANN).await.len(), 2);
    for id in ids {
        assert_eq!(bench.status(id).await, "sent");
    }

    let waiting = queue(&bench, message("c", OFFERS, ANN)).await;
    let restored = bench.process(1).await;
    bench.work_as(&restored).await;
    bench.later().await;
    restored.sweep().await.unwrap();
    bench.work_as(&restored).await;
    assert_eq!(bench.status(waiting).await, "queued");
    let lost = restored.recover_stops(Utc::now()).await.unwrap();
    let kind = MessageKind::Optional;
    let released = committed!(bench, |conn| restored.release_after_restore(
        conn,
        kind,
        Some(&lost)
    ));
    assert_eq!(released.unwrap().closed, 1);
    assert_eq!(
        row(&bench, waiting).await,
        ("unknown".into(), Some("restored".into()))
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_no_or_a_deletion_that_meets_a_message_is_never_followed_by_it() {
    let bench = app_bench().await;
    for round in 0..20 {
        clear(&bench).await;
        bench.run(FORGET_CONSENT).await;
        agreed(&bench, Some(ANN), TO, OFFERS, None).await;
        let queued_at = bench.now().await;
        let id = queue(&bench, message_at("a", OFFERS, ANN, queued_at)).await;
        let no = async {
            tokio::time::sleep(Duration::from_millis(round % 10)).await;
            if round < 10 {
                withdraw(&bench, Some(ANN), TO, OFFERS).await.unwrap();
            } else {
                let (id, who) = (Uuid::from_u128(1), Subject::person(ANN));
                let _ = committed!(bench, |conn| bench
                    .delivery
                    .forget_person(conn, id, &who, None))
                .unwrap();
            }
            bench.now().await
        };
        let ((), said) = tokio::join!(bench.work(), no);
        bench.work().await;
        if round < 10 {
            // Shown before the no was stored, or not at all.
            let late: bool = sqlx::query_scalar(
                "SELECT status = 'sent' AND status_at > $2 FROM delivery.message WHERE id = $1",
            )
            .bind(id)
            .bind(said)
            .fetch_one(bench.pool())
            .await
            .unwrap();
            assert!(!late, "round {round}");
        } else {
            assert_eq!(bench.count("delivery.message").await, 0, "round {round}");
        }
        bench
            .run("DELETE FROM delivery.erasure_kind; DELETE FROM delivery.suppression")
            .await;
        bench.run(FORGET_CONSENT).await;
        bench.run("DELETE FROM delivery.erasure").await;
    }
    bench.done().await;
}
