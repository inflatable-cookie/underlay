//! Provider events, on real Postgres beside the previous build's data.

use serde_json::Value;
use underlay_email::ProviderEvent;

use super::product::{address, bench, event, ANN};
use crate::{DeliveryAlert, EventKind, EventResult, MessageStatus, StopCheck};

const ANNS: &str = "ann@example.com";

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_order_of_events_ends_the_same_and_repeats_change_nothing() {
    let bench = bench().await;
    let kinds = [
        EventKind::Delivered,
        EventKind::HardBounce,
        EventKind::Complaint,
    ];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let message = bench.message(Some(ANN), ANNS, "newsletter", "sent").await;
        for turn in order {
            let one = event(
                kinds[turn],
                &format!("{message}-{turn}"),
                Some(message),
                ANNS,
            );
            for expected in [EventResult::Applied, EventResult::Repeated] {
                assert_eq!(bench.delivery.record_event(&one).await.unwrap(), expected);
            }
        }
        assert_eq!(bench.status(message).await, "complained", "{order:?}");
    }
    // A bounce for one message leaves another to the same address alone.
    let other = bench
        .message(Some(ANN), ANNS, "newsletter", "delivered")
        .await;
    assert_eq!(bench.count("delivery.suppression").await, 2);
    assert_eq!(bench.count("delivery.provider_event").await, 18);
    assert_eq!(bench.acme.changes.lock().unwrap().len(), 18);
    assert_eq!(bench.status(other).await, "delivered");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_status_moves_only_where_the_table_says() {
    let bench = bench().await;
    use EventKind as E;
    for (from, kind, to) in [
        ("sending", E::Delivered, "delivered"),
        ("queued", E::HardBounce, "bounced"),
        ("takeover", E::Delivered, "delivered"),
        ("old_sender", E::SoftBounce, "sent"),
        ("unknown", E::Unsubscribed, "sent"),
        ("failed", E::Delivered, "delivered"),
        ("failed", E::SoftBounce, "failed"),
        ("failed", E::Unsubscribed, "failed"),
        ("sent", E::SoftBounce, "sent"),
        ("delivered", E::Unsubscribed, "delivered"),
        ("bounced", E::Delivered, "bounced"),
        ("sent", E::ProviderBlocked, "failed"),
        ("unknown", E::ProviderBlocked, "failed"),
        ("sending", E::ProviderBlocked, "failed"),
        ("delivered", E::ProviderBlocked, "delivered"),
        ("failed", E::ProviderUnblocked, "failed"),
        ("cancelled", E::Delivered, "cancelled"),
        ("later_word", E::Delivered, "later_word"),
    ] {
        let message = bench.message(Some(ANN), ANNS, "newsletter", from).await;
        let one = event(kind, &format!("{message}"), Some(message), ANNS);
        bench.delivery.record_event(&one).await.unwrap();
        assert_eq!(bench.status(message).await, to, "{from} {kind}");
        let change = bench.acme.changes.lock().unwrap().pop().unwrap();
        assert_eq!(change.status_changed, from != to);
        assert_eq!(change.status, MessageStatus::parse(to));
        assert_eq!(change.person_id, Some(ANN));
    }
    assert_eq!(
        bench.count("delivery.attempt WHERE outcome IS NULL").await,
        0
    );
    let blocked = |alert: &&DeliveryAlert| matches!(alert, DeliveryAlert::ProviderBlocked { .. });
    assert_eq!(
        bench
            .acme
            .alerts
            .lock()
            .unwrap()
            .iter()
            .filter(blocked)
            .count(),
        4
    );
    // Its own list is not a new bounce or complaint.
    assert_eq!(
        bench
            .count("delivery.suppression WHERE reason = 'complaint'")
            .await,
        0
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_provider_holding_a_code_adds_no_stop() {
    let bench = bench().await;
    let code = bench.message(Some(ANN), ANNS, "sign_in", "sent").await;
    let held = event(EventKind::ProviderBlocked, "held", Some(code), ANNS);
    bench.delivery.record_event(&held).await.unwrap();
    assert_eq!(bench.status(code).await, "failed");
    assert_eq!(bench.count("delivery.suppression").await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_same_key_with_other_content_changes_nothing_and_alerts() {
    let bench = bench().await;
    let message = bench.message(Some(ANN), ANNS, "newsletter", "sent").await;
    let one = event(EventKind::Delivered, "e1", Some(message), ANNS);
    bench.delivery.record_event(&one).await.unwrap();
    let other = ProviderEvent::new("postmark", EventKind::HardBounce, "e1", "other")
        .with_message_id(Some(message))
        .with_recipient(Some(address(ANNS)));
    let result = bench.delivery.record_event(&other).await.unwrap();
    assert_eq!(result, EventResult::Conflict);
    assert_eq!(bench.status(message).await, "delivered");
    assert_eq!(bench.count("delivery.suppression").await, 0);
    let alerts = bench.acme.alerts.lock().unwrap().clone();
    let provider = "postmark";
    assert_eq!(alerts, [DeliveryAlert::EventConflict { provider }]);
    // The same key from another provider is another event.
    let elsewhere = ProviderEvent::new("ses", EventKind::Delivered, "e1", "e1");
    let result = bench.delivery.record_event(&elsewhere).await.unwrap();
    assert_eq!(result, EventResult::Applied);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_event_delivered_many_times_at_once_is_applied_once() {
    let bench = bench().await;
    let message = bench
        .message(Some(ANN), ANNS, "newsletter", "sending")
        .await;
    // One names nobody, so no address or person lock makes them take turns.
    for one in [
        event(EventKind::Complaint, "e1", Some(message), ANNS),
        ProviderEvent::new("postmark", EventKind::Delivered, "e2", "e2"),
    ] {
        let calls = (0..6).map(|_| {
            let (delivery, one) = (bench.delivery.clone(), one.clone());
            tokio::spawn(async move { delivery.record_event(&one).await.unwrap() })
        });
        let mut applied = 0;
        for call in calls.collect::<Vec<_>>() {
            applied += usize::from(call.await.unwrap() == EventResult::Applied);
        }
        assert_eq!(applied, 1);
    }
    assert_eq!(bench.count("delivery.provider_event").await, 2);
    assert_eq!(bench.acme.changes.lock().unwrap().len(), 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_match_is_by_id_and_no_match_stops_by_hash_only() {
    let bench = bench().await;
    let message = bench.message(Some(ANN), ANNS, "newsletter", "sent").await;
    let by_provider = ProviderEvent::new("postmark", EventKind::Unsubscribed, "e1", "e1")
        .with_provider_message_id(Some(format!("pm-{message}")));
    bench.delivery.record_event(&by_provider).await.unwrap();
    let stops = bench.rows("suppression").await;
    assert_eq!(stops[0]["scope"], "purpose:newsletter");
    assert_eq!(stops[0]["person_id"], ANN.to_string());
    assert_eq!(stops[0]["address"], ANNS, "the attempt says where it went");

    // The same provider ID from another provider is somebody else's.
    for (number, kind, scope) in [
        (2, EventKind::HardBounce, "all"),
        (3, EventKind::Complaint, "optional"),
        (4, EventKind::Unsubscribed, "optional"),
    ] {
        let to = format!("person{number}@example.com");
        let lost = ProviderEvent::new("ses", kind, format!("e{number}"), "body")
            .with_provider_message_id(Some(format!("pm-{message}")))
            .with_recipient(Some(address(&to)));
        bench.delivery.record_event(&lost).await.unwrap();
        let stop = bench.rows("suppression").await.pop().unwrap();
        assert_eq!(stop["scope"], scope);
        assert_eq!(stop["address"], Value::Null);
        assert_eq!(stop["message_id"], Value::Null);
        assert_eq!(
            bench.check(None, &to, "newsletter").await,
            StopCheck::Stopped
        );
    }
    assert_eq!(bench.acme.changes.lock().unwrap().len(), 1);
    let stored = serde_json::to_string(&bench.rows("provider_event").await).unwrap();
    assert!(!stored.contains("example.com"));

    // Service mail cannot be turned off, so this turns the rest off.
    let code = bench
        .message(None, "code@example.com", "sign_in", "sent")
        .await;
    let off = event(
        EventKind::Unsubscribed,
        "e5",
        Some(code),
        "code@example.com",
    );
    bench.delivery.record_event(&off).await.unwrap();
    assert_eq!(
        bench.rows("suppression").await.pop().unwrap()["scope"],
        "optional"
    );
    assert_eq!(
        bench.check(None, "code@example.com", "sign_in").await,
        StopCheck::Clear
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_failure_at_the_last_step_stores_nothing_and_the_next_try_does_it_all() {
    let bench = bench().await;
    let message = bench
        .message(Some(ANN), ANNS, "newsletter", "sending")
        .await;
    let bounce = event(EventKind::HardBounce, "e1", Some(message), ANNS);
    bench
        .acme
        .fails
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let error = bench.delivery.record_event(&bounce).await.unwrap_err();
    assert_eq!(error.code(), "delivery.product_failed");
    assert_eq!(bench.status(message).await, "sending");
    for table in ["provider_event", "suppression"] {
        assert!(bench.rows(table).await.is_empty());
    }
    bench
        .acme
        .fails
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let result = bench.delivery.record_event(&bounce).await.unwrap();
    assert_eq!(result, EventResult::Applied);
    assert_eq!(bench.status(message).await, "bounced");
    assert_eq!(bench.count("delivery.suppression").await, 1);
    bench.done().await;
}
