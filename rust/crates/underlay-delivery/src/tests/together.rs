//! How the parts work together: checks that only matter when something changes between a
//! message being queued, sent and answered. On real Postgres.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde_json::json;
use tokio::sync::Notify;
use uuid::Uuid;

use super::consent::agreed;
use super::groups::{self, news_with, queue_by, GROUP, NEWS};
use super::held;
use super::product::{
    address, bench, committed, event, settings, started_with, Acme, Act, Bench, ANN,
};
use super::send::{clear, code, queue, try_later, unknown};
use crate::{
    Channel, CodeOutcome, EventKind, Purpose, PurposeList, PurposeRule, PurposeShape, Recipient,
    ServiceMessage, Subject, SubjectAddress, Template,
};

const TO: &str = "ann@example.com";
const ERASURE: Uuid = Uuid::from_u128(0xe1);

async fn until_sent(bench: &Bench, count: usize) {
    while bench.provider.sent() < count {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn reason(bench: &Bench, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, reason FROM delivery.message WHERE id = $1")
        .bind(id)
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn workers_that_take_one_message_at_the_same_moment_make_one_attempt() {
    let bench = bench().await;
    let other = bench.process(0).await;
    *bench.acme.slow.lock().unwrap() = Duration::from_millis(10);
    for round in 1..=10 {
        let id = queue(&bench, &format!("receipt {round}")).await;
        let (one, two) = (&bench.delivery, &other);
        let all = tokio::join!(
            one.send_queued(id),
            two.send_queued(id),
            one.send_queued(id),
            two.send_queued(id),
        );
        let all = [all.0, all.1, all.2, all.3].map(|sent| sent.expect("it finds it taken"));
        assert_eq!(all.iter().flatten().count(), 1);
        assert_eq!(bench.provider.sent(), round);
    }
    bench.done().await;
}

/// The code is held in memory, so the start of a deletion cannot take it back itself.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_code_between_tries_stops_when_its_person_is_deleted() {
    let bench = bench().await;
    bench.provider.will([try_later()]);
    let deleted = async {
        until_sent(&bench, 1).await;
        let who = Subject::person(ANN);
        let started = committed!(bench, |conn| bench
            .delivery
            .start_erasure(conn, ERASURE, &who));
        started.map(drop).unwrap();
    };
    let (sent, ()) = tokio::join!(bench.delivery.send_code(code(Some(ANN), TO)), deleted);
    assert_eq!(sent.unwrap(), CodeOutcome::NotSent);
    assert_eq!(bench.provider.sent(), 1);
    bench.done().await;
}

/// A cancel during a restore hold only marks the group, so the check is what counts.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_message_queued_in_a_cancelled_group_is_not_sent() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), TO, NEWS, None).await;
    groups::queue(&bench, &[Recipient::person(ANN, None)]).await;
    bench
        .run(
            "UPDATE delivery.message SET status = 'queued';
             UPDATE delivery.message_group SET cancelled_at = now()",
        )
        .await;
    bench.work().await;
    assert_eq!(bench.provider.sent(), 0);
    let cancelled = "delivery.message WHERE status = 'cancelled' AND reason = 'group_cancelled'";
    assert_eq!(bench.count(cancelled).await, 1);
    bench.done().await;
}

/// Optional mail does not become service mail, which nobody can stop, and service mail does
/// not go out as optional mail with no way to stop it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_waiting_message_does_not_change_kind_with_its_purpose() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), TO, NEWS, None).await;
    groups::queue(&bench, &[Recipient::person(ANN, None)]).await;
    let paid = queue(&bench, "a").await;

    let optional = || PurposeShape::optional(PurposeRule::NeedsConsent, &[Channel::Email]);
    let service = || PurposeShape::service(&[Channel::Email]);
    let mut acme = Acme::new();
    acme.list = PurposeList::new(
        2,
        vec![
            Purpose::new("sign_in", optional()).asking_with("news"),
            Purpose::new(NEWS, service()).loosened_from(optional()),
            Purpose::new("offers", optional()).asking_with("offers"),
        ],
    );
    let newer = started_with(
        bench.pool(),
        held(None),
        Arc::new(acme),
        bench.provider.clone(),
        settings(0),
    )
    .await
    .unwrap();
    bench.work_as(&newer).await;
    assert_eq!(bench.provider.sent(), 0);
    let changed = (Some("purpose_changed".to_owned()), "skipped".to_owned());
    let (status, why) = reason(&bench, paid).await;
    assert_eq!((why, status), changed);
    let skipped = "delivery.message WHERE reason = 'purpose_changed'";
    assert_eq!(bench.count(skipped).await, 2);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_message_made_for_one_address_goes_to_no_other() {
    let bench = bench().await;
    *bench.acme.moves_to.lock().unwrap() = Some("bo@example.com");
    let template = Template::new("receipt", "1", json!({}));
    let who = Recipient::contact(address(TO));
    let message = ServiceMessage::new("a", "sign_in", who, Utc::now(), template);
    let id = committed!(bench, |conn| bench.delivery.queue(conn, &message))
        .unwrap()
        .id;
    bench.work().await;
    assert_eq!(
        reason(&bench, id).await,
        ("skipped".into(), Some("address_changed".into()))
    );
    let sent = bench.delivery.send_code(code(Some(ANN), TO)).await;
    assert_eq!(sent.unwrap(), CodeOutcome::NotSent);
    assert_eq!(bench.provider.sent(), 0);
    bench.done().await;
}

/// The event is certain. What the call heard afterwards is not.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_late_answer_does_not_undo_what_an_event_proved() {
    let bench = bench().await;
    let id = queue(&bench, "a").await;
    let gate = Arc::new(Notify::new());
    let act = Act::Hold(gate.clone(), unknown());
    bench.provider.script.lock().unwrap().push_back(act);
    let told = async {
        until_sent(&bench, 1).await;
        let delivered = event(EventKind::Delivered, "d", Some(id), TO);
        bench.delivery.record_event(&delivered).await.unwrap();
        gate.notify_one();
    };
    tokio::join!(bench.work(), told);
    assert_eq!(bench.status(id).await, "delivered");
    let settled = "delivery.attempt WHERE outcome = 'accepted'";
    assert_eq!(bench.count(settled).await, 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_unsubscribe_that_waits_for_a_deletion_puts_no_address_back() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), TO, NEWS, None).await;
    let who = Recipient::person(ANN, Some(address(TO)));
    let link = committed!(bench, |conn| bench.delivery.unsubscribe_link(
        conn,
        Uuid::from_u128(1),
        &who,
        NEWS
    ))
    .unwrap();
    let mut tx = bench.pool().begin().await.unwrap();
    let whole = Subject::person(ANN).with_address(SubjectAddress::new(address(TO)));
    let gone = bench
        .delivery
        .forget_person(&mut tx, ERASURE, &whole, None)
        .await;
    gone.map(drop).unwrap();
    let pressed = tokio::spawn({
        let (delivery, token) = (bench.delivery.clone(), link.token());
        async move { delivery.unsubscribe(&token).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!pressed.is_finished(), "it waits for the deletion");
    tx.commit().await.unwrap();
    pressed.await.unwrap().unwrap();
    for table in ["suppression", "consent_record", "unsubscribe_token"] {
        let named = format!("delivery.{table} WHERE address IS NOT NULL OR person_id IS NOT NULL");
        assert_eq!(bench.count(&named).await, 0, "{table}");
    }
    let stop = "delivery.suppression WHERE scope = 'purpose:newsletter' AND released_at IS NULL";
    assert_eq!(bench.count(stop).await, 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn neither_body_may_leave_out_the_way_to_stop() {
    let bench = bench().await;
    agreed(&bench, None, "reader@example.com", NEWS, Some(Utc::now())).await;
    let who = [Recipient::contact(address("reader@example.com"))];
    for body in ["no_link", "no_text_link"] {
        clear(&bench).await;
        let message = news_with(json!({ body: ["reader@example.com"] }));
        queue_by(&bench, &bench.delivery, GROUP, &message, &who)
            .await
            .unwrap();
        bench.work().await;
        assert_eq!(bench.provider.sent(), 0, "{body}");
    }
    bench.done().await;
}
