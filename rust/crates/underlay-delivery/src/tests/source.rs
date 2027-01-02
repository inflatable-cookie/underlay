//! What a message was sent for, on real Postgres.

use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

use super::consent::agreed;
use super::erasure::{erase, start};
use super::groups::{news, queue_by, GROUP, NEWS};
use super::in_app::{self, message};
use super::product::{app_bench, bench, committed, Bench, ANN};
use super::send::receipt;
use crate::{EraseKind, OptionalMessage, Recipient, ServiceMessage, Subject, Template};

const TO: &str = "ann@example.com";

async fn service(bench: &Bench, message: &ServiceMessage) -> Uuid {
    let queued = committed!(bench, |conn| bench.delivery.queue(conn, message));
    queued.unwrap().id
}

/// The channel, kind and group of every message for this source.
async fn sent_for(bench: &Bench, source: &str) -> Vec<(String, String, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT channel, kind, group_id FROM delivery.message
         WHERE source_id = $1 ORDER BY channel, kind",
    )
    .bind(source)
    .fetch_all(bench.pool())
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_way_to_queue_a_message_keeps_its_source() {
    let bench = app_bench().await;
    for purpose in [NEWS, "offers"] {
        agreed(&bench, Some(ANN), TO, purpose, None).await;
    }
    let _ = service(&bench, &receipt("a").from_source("one")).await;
    let _ = service(&bench, &receipt("b")).await;
    let campaign = news().from_source("two");
    let who = [Recipient::person(ANN, None)];
    let queued = queue_by(&bench, &bench.delivery, GROUP, &campaign, &who).await;
    assert_eq!(queued.unwrap().queued, 1);
    let template = Template::new("receipt", "1", json!({}));
    let offer = OptionalMessage::new("offers", who[0].clone(), Utc::now(), template);
    let offer = offer.from_source("three");
    let queued = committed!(bench, |conn| bench
        .delivery
        .queue_optional(conn, "offer", &offer));
    assert!(queued.unwrap().new);
    let shown = message("shown", "offers", ANN).from_source("three");
    let _ = in_app::queue(&bench, shown).await;

    let email = |kind: &str, group| ("email".to_owned(), kind.to_owned(), group);
    assert_eq!(sent_for(&bench, "one").await, [email("service", None)]);
    let group = Some(GROUP);
    assert_eq!(sent_for(&bench, "two").await, [email("optional", group)]);
    let app = ("in_app".to_owned(), "optional".to_owned(), None);
    let both = [email("optional", None), app];
    assert_eq!(sent_for(&bench, "three").await, both);
    let without = "delivery.message WHERE source_id IS NULL";
    assert_eq!(bench.count(without).await, 1, "none unless it is given");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn deleting_a_person_leaves_what_their_message_was_sent_for() {
    let bench = bench().await;
    let id = service(&bench, &receipt("a").from_source("one")).await;
    bench.work().await;
    assert_eq!(bench.status(id).await, "sent");
    let _ = start(&bench, 1, &Subject::person(ANN)).await.unwrap();
    let _ = erase(&bench, 1, EraseKind::Messages).await.unwrap();
    let left = "delivery.message WHERE source_id = 'one' AND person_id IS NULL
        AND address IS NULL AND address_hash IS NULL AND inputs IS NULL";
    assert_eq!(bench.count(left).await, 1);
    bench.done().await;
}
