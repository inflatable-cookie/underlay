//! Receiving, checking and finishing events.

use chrono::Utc;
use serde_json::{json, Value};

use super::{main_account, start, Bench};
use crate::testing::{EventSigner, Play, ScriptedStripe};
use crate::{AccountMustBe, AccountName, EventFilter, EventStatus, PaymentError, MAX_EVENT_BYTES};

fn row(kind: &str, object: Option<&str>, status: &str) -> (String, Option<String>, String) {
    (kind.into(), object.map(Into::into), status.into())
}

async fn proved(bench: &Bench) -> i32 {
    sqlx::query_scalar("SELECT cardinality(proved_secrets) FROM payment.account")
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn concurrent_deliveries_store_one_event_and_one_job() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    let (a, b, c, d) = tokio::join!(
        bench.deliver(&body),
        bench.deliver(&body),
        bench.deliver(&body),
        bench.deliver(&body),
    );
    assert_eq!([a, b, c, d], [200; 4]);
    assert_eq!(
        bench.events().await,
        [row(
            "checkout.session.completed",
            Some("cs_test_1"),
            "received"
        )]
    );
    assert_eq!(super::count(bench.pool(), "platform.job").await, 1);
    let (source, unsettled, late): (String, bool, i64) = sqlx::query_as(
        "SELECT source, settled_at IS NULL AND payment_id IS NULL,
                abs(extract(epoch FROM received_at - occurred_at))::bigint
         FROM payment.provider_event",
    )
    .fetch_one(bench.pool())
    .await
    .unwrap();
    assert!(source == "webhook" && unsettled && late < 60);
    assert!(bench.alerts.take().is_empty());
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn unsupported_kinds_are_ignored_and_keep_no_object() {
    let bench = Bench::start().await;
    for (kind, object) in [
        ("balance.available", json!({ "object": "balance" })),
        ("customer.updated", json!({ "id": "cus_1" })),
        ("payout.paid", json!({ "id": "po_1" })),
        ("customer.subscription.updated", json!({ "id": "sub_1" })),
    ] {
        let body = bench.stripe.make_event(kind, object);
        assert_eq!(bench.deliver(&body).await, 200);
        assert_eq!(bench.deliver(&body).await, 200);
    }
    assert_eq!(
        bench.events().await,
        [
            row("balance.available", None, "ignored"),
            row("customer.updated", None, "ignored"),
            row("payout.paid", None, "ignored"),
            if cfg!(feature = "subscriptions") {
                row("customer.subscription.updated", Some("sub_1"), "received")
            } else {
                row("customer.subscription.updated", None, "ignored")
            },
        ]
    );
    assert_eq!(
        super::count(bench.pool(), "platform.job").await,
        i64::from(cfg!(feature = "subscriptions"))
    );
    assert_eq!(bench.alerts.take(), Vec::<&str>::new());
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn signed_events_that_are_not_for_this_account_are_refused_and_alert() {
    let bench = Bench::start().await;
    let event = |changes: Value| {
        let mut event: Value = serde_json::from_slice(&bench.checkout()).unwrap();
        event
            .as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        bench.stripe.add_event(event)
    };
    for (changes, alert) in [
        (json!({ "livemode": true }), "payments.event_wrong_mode"),
        (
            json!({ "account": "acct_other" }),
            "payments.event_wrong_account",
        ),
        (json!({ "livemode": "maybe" }), "payments.event_unreadable"),
        (
            json!({ "data": { "object": {} } }),
            "payments.event_unreadable",
        ),
    ] {
        assert_eq!(bench.deliver(&event(changes)).await, 400, "{alert}");
        assert_eq!(bench.alerts.take(), [alert]);
    }
    assert_eq!(bench.events().await, []);
    // An event may name our own account.
    let ours = event(json!({ "account": bench.stripe.account_id() }));
    assert_eq!(bench.deliver(&ours).await, 200);
    // Nothing is parsed before the signature passes.
    let unsigned = bench
        .payments
        .receive(&main_account(), "", b"not an event")
        .await;
    assert!(matches!(unsigned, Err(PaymentError::SignatureRefused)));
    assert_eq!(bench.alerts.take(), Vec::<&str>::new());
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn refused_signatures_and_large_bodies_alert_once() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    let old = bench
        .stripe
        .signer()
        .sign_at(&body, Utc::now().timestamp() - 301);
    for turn in 1..=25 {
        let refused = bench
            .payments
            .receive(&main_account(), &old, &body)
            .await
            .unwrap_err();
        assert_eq!(refused.http_status(), 401);
        let alerts = bench.alerts.take();
        assert_eq!(alerts.len(), usize::from(turn == 10), "{turn}");
    }
    let full = vec![b' '; MAX_EVENT_BYTES];
    assert_eq!(bench.deliver(&full).await, 400);
    assert_eq!(bench.alerts.take(), ["payments.event_unreadable"]);
    let over = vec![b' '; MAX_EVENT_BYTES + 1];
    for _ in 0..3 {
        assert_eq!(bench.deliver(&over).await, 413);
    }
    assert_eq!(bench.alerts.take(), ["payments.event_too_large"]);
    assert_eq!(bench.events().await, []);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_secret_is_proved_once_by_an_event_our_key_can_find() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    // Stripe cannot be asked, so nothing is stored and Stripe tries again.
    bench.stripe.set_down(true);
    assert_eq!(bench.deliver(&body).await, 503);
    assert_eq!((bench.events().await.len(), proved(&bench).await), (0, 0));
    assert_eq!(bench.alerts.take(), Vec::<&str>::new());
    bench.stripe.set_down(false);

    let asked = |bench: &Bench| {
        let seen = bench.stripe.seen();
        seen.iter()
            .filter(|path| path.starts_with("/v1/events/"))
            .count()
    };
    let before = asked(&bench);
    assert_eq!(bench.deliver(&body).await, 200);
    assert_eq!(bench.deliver(&bench.checkout()).await, 200);
    assert_eq!((asked(&bench), proved(&bench).await), (before + 1, 1));
    // Once proved, Stripe is not needed.
    bench.stripe.set_down(true);
    assert_eq!(bench.deliver(&bench.checkout()).await, 200);
    bench.stripe.set_down(false);

    // Starting again finds nothing unproved.
    let accounts = vec![bench.stripe.settings(main_account())];
    start(&bench.db, &bench.alerts, accounts).await.unwrap();
    assert_eq!(bench.alerts.take(), Vec::<&str>::new());
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_secret_from_someone_elses_account_is_never_believed() {
    let mut bench = Bench::start().await;
    let theirs = ScriptedStripe::start().await;
    let key = "scripted_key_ours";
    bench.stripe.add_key(key);
    let secrets = [bench.stripe.signing_secret(), theirs.signing_secret()];
    let mistaken = bench
        .stripe
        .settings_with(main_account(), AccountMustBe::Test, key, &secrets);
    bench.payments = start(&bench.db, &bench.alerts, vec![mistaken])
        .await
        .unwrap();
    bench.alerts.take();
    let deliver = |body: Vec<u8>| {
        let signature = theirs.signer().sign(&body);
        let payments = &bench.payments;
        async move {
            let result = payments.receive(&main_account(), &signature, &body).await;
            result.map_or_else(|error| error.http_status(), |()| 200)
        }
    };
    let their_event = theirs.make_event("invoice.paid", json!({ "id": "in_theirs" }));
    assert_eq!(deliver(their_event).await, 400);
    assert_eq!(bench.alerts.take(), ["payments.event_not_ours"]);

    // Nor when it borrows the ID of an event we do have.
    let ours: Value = serde_json::from_slice(&bench.checkout()).unwrap();
    for (key, value) in [
        ("type", json!("checkout.session.expired")),
        ("data", json!({ "object": { "id": "cs_test_2" } })),
    ] {
        let mut forged = ours.clone();
        forged[key] = value;
        assert_eq!(deliver(forged.to_string().into_bytes()).await, 400);
        assert_eq!(bench.alerts.take(), ["payments.event_not_ours"]);
    }
    // A key that may not read events cannot prove anything.
    let id = ours["id"].as_str().unwrap();
    bench
        .stripe
        .play(&format!("/v1/events/{id}"), Play::Reply(403, "{}".into()));
    assert_eq!(deliver(ours.to_string().into_bytes()).await, 503);
    assert_eq!(bench.alerts.take(), ["payments.key_refused"]);
    assert_eq!((bench.events().await.len(), proved(&bench).await), (0, 0));

    // Proving ours says nothing about theirs.
    assert_eq!(bench.deliver(&bench.checkout()).await, 200);
    let their_event = theirs.make_event("invoice.paid", json!({ "id": "in_theirs" }));
    assert_eq!(deliver(their_event).await, 400);
    assert_eq!(proved(&bench).await, 1);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn both_secrets_are_proved_when_both_signed() {
    let mut bench = Bench::start().await;
    let next = "scripted_signing_secret_that_comes_next";
    bench.stripe.add_key("scripted_key_ours");
    let settings = bench.stripe.settings_with(
        main_account(),
        AccountMustBe::Test,
        "scripted_key_ours",
        &[bench.stripe.signing_secret(), next],
    );
    bench.payments = start(&bench.db, &bench.alerts, vec![settings])
        .await
        .unwrap();
    let body = bench.checkout();
    let time = Utc::now().timestamp();
    let second = EventSigner::new(next).sign_at(&body, time);
    let header = format!(
        "{},{}",
        bench.stripe.signer().sign_at(&body, time),
        second.split_once(',').unwrap().1
    );
    bench
        .payments
        .receive(&main_account(), &header, &body)
        .await
        .unwrap();
    assert_eq!(proved(&bench).await, 2);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_same_id_with_another_kind_or_object_changes_nothing_and_alerts() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    assert_eq!(bench.deliver(&body).await, 200);
    let event: Value = serde_json::from_slice(&body).unwrap();
    for (key, value) in [
        ("type", json!("checkout.session.expired")),
        ("data", json!({ "object": { "id": "cs_test_2" } })),
    ] {
        let mut other = event.clone();
        other[key] = value;
        let other = other.to_string().into_bytes();
        assert_eq!(bench.deliver(&other).await, 200);
        assert_eq!(bench.alerts.take(), ["payments.event_differs"]);
    }
    assert_eq!(
        bench.events().await,
        [row(
            "checkout.session.completed",
            Some("cs_test_1"),
            "received"
        )]
    );
    // A repeated webhook does not add another job.
    assert_eq!(bench.deliver(&body).await, 200);
    assert_eq!(super::count(bench.pool(), "platform.job").await, 1);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_status_from_a_later_build_is_not_guessed_at() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    bench.deliver(&body).await;
    sqlx::raw_sql("UPDATE payment.provider_event SET status = 'parked'")
        .execute(bench.pool())
        .await
        .unwrap();
    assert_eq!(bench.deliver(&body).await, 503);
    // A known stuck status can be acknowledged. Support may replay it.
    sqlx::raw_sql("UPDATE payment.provider_event SET status = 'stuck', reason = 'not_ours'")
        .execute(bench.pool())
        .await
        .unwrap();
    assert_eq!(bench.deliver(&body).await, 200);
    assert_eq!(super::count(bench.pool(), "platform.job").await, 1);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn staff_can_list_events_newest_first() {
    let bench = Bench::start().await;
    bench.deliver(&bench.checkout()).await;
    sqlx::query(
        "UPDATE payment.provider_event
         SET status = 'applied', settled_at = now(), next_attempt_at = NULL",
    )
    .execute(bench.pool())
    .await
    .unwrap();
    bench.deliver(&bench.checkout()).await;
    let payout = bench
        .stripe
        .make_event("payout.paid", json!({ "id": "po_1" }));
    bench.deliver(&payout).await;

    let kinds = |page: &crate::EventPage| -> Vec<String> {
        page.events.iter().map(|event| event.kind.clone()).collect()
    };
    let list = |filter: EventFilter, limit, offset| {
        let payments = bench.payments.clone();
        async move { payments.list_events(&filter, limit, offset).await.unwrap() }
    };
    let all = list(EventFilter::default(), 50, 0).await;
    assert_eq!(all.total, 3);
    assert_eq!(
        kinds(&all),
        [
            "payout.paid",
            "checkout.session.completed",
            "checkout.session.completed"
        ]
    );
    assert_eq!(all.events[0].account, "main");
    let last = list(EventFilter::default(), 2, 2).await;
    assert_eq!((last.events, last.total), (all.events[2..].to_vec(), 3));

    let waiting = EventFilter {
        status: Some(EventStatus::Received),
        ..Default::default()
    };
    let waiting = list(waiting, 50, 0).await;
    assert_eq!((kinds(&waiting).len(), waiting.total), (1, 1));
    let event_id = Some(all.events[0].event_id.clone());
    let one = list(
        EventFilter {
            event_id,
            ..Default::default()
        },
        50,
        0,
    )
    .await;
    assert_eq!(one.events, all.events[..1]);
    let kind = Some("payout.paid".to_owned());
    assert_eq!(
        list(
            EventFilter {
                kind,
                ..Default::default()
            },
            50,
            0
        )
        .await
        .total,
        1
    );
    let account = AccountName::new("other").ok();
    assert_eq!(
        list(
            EventFilter {
                account,
                ..Default::default()
            },
            50,
            0
        )
        .await
        .total,
        0
    );

    let json = serde_json::to_value(&all.events[0]).unwrap();
    assert_eq!(json["status"], "ignored");
    assert_eq!(all.events[2].status, "applied");
    assert!(json["id"].is_string());
    bench.db.cleanup().await.unwrap();
}
