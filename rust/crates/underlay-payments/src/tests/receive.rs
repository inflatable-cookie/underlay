//! Receiving, checking and finishing events.

use chrono::Utc;
use serde_json::{json, Value};

use super::{main_account, start, Bench, OldHandler};
use crate::testing::{EventSigner, Play, ScriptedStripe};
use crate::{
    AccountMustBe, AccountName, EventFilter, EventId, EventStatus, PaymentError, Received,
    MAX_EVENT_BYTES,
};
use uuid::Uuid;

fn row(kind: &str, object: Option<&str>, status: &str) -> (String, Option<String>, String) {
    (kind.into(), object.map(Into::into), status.into())
}

async fn proved(bench: &Bench) -> i32 {
    sqlx::query_scalar("SELECT cardinality(proved_secrets) FROM payment.account")
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_event_is_stored_and_finished_once_however_often_it_is_sent() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    for _ in 0..3 {
        assert_eq!(bench.deliver(&body, &OldHandler::default()).await, 200);
    }
    assert_eq!(bench.fulfilled().await, 1);
    assert_eq!(
        bench.events().await,
        [row(
            "checkout.session.completed",
            Some("cs_test_1"),
            "applied"
        )]
    );
    // Old code finished it. Our own rows do not include it.
    let (source, unsettled, late): (String, bool, i64) = sqlx::query_as(
        "SELECT source, settled_at IS NULL AND payment_id IS NULL,
                abs(extract(epoch FROM received_at - occurred_at))::bigint
         FROM payment.provider_event",
    )
    .fetch_one(bench.pool())
    .await
    .unwrap();
    assert!(source == "webhook" && unsettled && late < 60);
    assert_eq!(bench.alerts.take(), Vec::<&str>::new());
    bench.db.cleanup().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn deliveries_at_the_same_moment_take_turns_and_the_work_happens_once() {
    let bench = Bench::start().await;
    let handler = OldHandler {
        fails: false,
        takes_ms: 20,
    };
    for round in 1..=10 {
        let body = bench.checkout();
        let (a, b, c, d) = tokio::join!(
            bench.deliver(&body, &handler),
            bench.deliver(&body, &handler),
            bench.deliver(&body, &handler),
            bench.deliver(&body, &handler),
        );
        assert_eq!([a, b, c, d], [200; 4]);
        assert_eq!(bench.fulfilled().await, round);
    }
    bench.db.cleanup().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn when_the_first_of_two_deliveries_fails_the_second_does_the_work() {
    let bench = Bench::start().await;
    let fails = OldHandler {
        fails: true,
        takes_ms: 300,
    };
    let works = OldHandler::default();
    let body = bench.checkout();
    let second = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        bench.deliver(&body, &works).await
    };
    let (first, second) = tokio::join!(bench.deliver(&body, &fails), second);
    assert_eq!((first, second), (503, 200));
    assert_eq!(bench.fulfilled().await, 1);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_failed_handler_gets_the_event_again_and_never_a_200_before_it_is_done() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    let fails = OldHandler {
        fails: true,
        takes_ms: 0,
    };
    for _ in 0..2 {
        assert_eq!(bench.deliver(&body, &fails).await, 503);
        assert_eq!(bench.fulfilled().await, 0);
        assert_eq!(bench.events().await[0].2, "received");
    }
    assert_eq!(bench.deliver(&body, &OldHandler::default()).await, 200);
    assert_eq!(bench.deliver(&body, &fails).await, 200);
    assert_eq!(bench.fulfilled().await, 1);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn kinds_nobody_uses_are_ignored_and_the_products_own_keep_no_object() {
    let bench = Bench::start().await;
    let works = OldHandler::default();
    for (kind, object) in [
        ("balance.available", json!({ "object": "balance" })),
        ("customer.updated", json!({ "id": "cus_1" })),
        ("payout.paid", json!({ "id": "po_1" })),
        ("customer.subscription.updated", json!({ "id": "sub_1" })),
    ] {
        let body = bench.stripe.make_event(kind, object);
        assert_eq!(bench.deliver(&body, &works).await, 200);
        assert_eq!(bench.deliver(&body, &works).await, 200);
    }
    assert_eq!(
        bench.events().await,
        [
            row("balance.available", None, "ignored"),
            row("customer.updated", None, "ignored"),
            row("payout.paid", None, "applied"),
            row("customer.subscription.updated", Some("sub_1"), "applied"),
        ]
    );
    assert_eq!(bench.fulfilled().await, 2);
    assert_eq!(bench.alerts.take(), Vec::<&str>::new());
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn signed_events_that_are_not_for_this_account_are_refused_and_alert() {
    let bench = Bench::start().await;
    let works = OldHandler::default();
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
        assert_eq!(bench.deliver(&event(changes), &works).await, 400, "{alert}");
        assert_eq!(bench.alerts.take(), [alert]);
    }
    assert_eq!(bench.events().await, []);
    // An event may name our own account.
    let ours = event(json!({ "account": bench.stripe.account_id() }));
    assert_eq!(bench.deliver(&ours, &works).await, 200);
    // Nothing is parsed before the signature passes.
    let unsigned = bench
        .payments
        .receive_with(&main_account(), "", b"not an event", &works)
        .await;
    assert!(matches!(unsigned, Err(PaymentError::SignatureRefused)));
    assert_eq!(bench.alerts.take(), Vec::<&str>::new());
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn refused_signatures_and_large_bodies_alert_once() {
    let bench = Bench::start().await;
    let works = OldHandler::default();
    let body = bench.checkout();
    let old = bench
        .stripe
        .signer()
        .sign_at(&body, Utc::now().timestamp() - 301);
    for turn in 1..=25 {
        let refused = bench
            .payments
            .receive_with(&main_account(), &old, &body, &works)
            .await
            .unwrap_err();
        assert_eq!(refused.http_status(), 401);
        let alerts = bench.alerts.take();
        assert_eq!(alerts.len(), usize::from(turn == 10), "{turn}");
    }
    let full = vec![b' '; MAX_EVENT_BYTES];
    assert_eq!(bench.deliver(&full, &works).await, 400);
    assert_eq!(bench.alerts.take(), ["payments.event_unreadable"]);
    let over = vec![b' '; MAX_EVENT_BYTES + 1];
    for _ in 0..3 {
        assert_eq!(bench.deliver(&over, &works).await, 413);
    }
    assert_eq!(bench.alerts.take(), ["payments.event_too_large"]);
    assert_eq!(bench.events().await, []);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_secret_is_proved_once_by_an_event_our_key_can_find() {
    let bench = Bench::start().await;
    let works = OldHandler::default();
    let body = bench.checkout();
    // Stripe cannot be asked, so nothing is stored and Stripe tries again.
    bench.stripe.set_down(true);
    assert_eq!(bench.deliver(&body, &works).await, 503);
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
    assert_eq!(bench.deliver(&body, &works).await, 200);
    assert_eq!(bench.deliver(&bench.checkout(), &works).await, 200);
    assert_eq!((asked(&bench), proved(&bench).await), (before + 1, 1));
    // Once proved, Stripe is not needed.
    bench.stripe.set_down(true);
    assert_eq!(bench.deliver(&bench.checkout(), &works).await, 200);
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
    let works = OldHandler::default();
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
        let (payments, works) = (&bench.payments, &works);
        async move {
            let result = payments
                .receive_with(&main_account(), &signature, &body, works)
                .await;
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
    assert_eq!(bench.deliver(&bench.checkout(), &works).await, 200);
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
        .receive_with(&main_account(), &header, &body, &OldHandler::default())
        .await
        .unwrap();
    assert_eq!(proved(&bench).await, 2);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_same_id_with_another_kind_or_object_changes_nothing_and_alerts() {
    let bench = Bench::start().await;
    let fails = OldHandler {
        fails: true,
        takes_ms: 0,
    };
    let body = bench.checkout();
    assert_eq!(bench.deliver(&body, &fails).await, 503);
    let event: Value = serde_json::from_slice(&body).unwrap();
    for (key, value) in [
        ("type", json!("checkout.session.expired")),
        ("data", json!({ "object": { "id": "cs_test_2" } })),
    ] {
        let mut other = event.clone();
        other[key] = value;
        let other = other.to_string().into_bytes();
        assert_eq!(bench.deliver(&other, &OldHandler::default()).await, 200);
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
    assert_eq!(bench.fulfilled().await, 0);
    // The real one is still waiting, and is finished when it comes again.
    assert_eq!(bench.deliver(&body, &OldHandler::default()).await, 200);
    assert_eq!(bench.fulfilled().await, 1);
    bench.db.cleanup().await.unwrap();
}

async fn stored(bench: &Bench) -> EventId {
    let body = bench.checkout();
    let signature = bench.stripe.signer().sign(&body);
    let received = bench
        .payments
        .receive(&main_account(), &signature, &body)
        .await;
    let Ok(Received::New(event)) = received else {
        panic!("{received:?}");
    };
    assert_eq!(event.object_id.as_deref(), Some("cs_test_1"));
    let again = bench
        .payments
        .receive(&main_account(), &signature, &body)
        .await;
    assert_eq!(again.unwrap(), Received::Unfinished(event.clone()));
    event.id
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_event_is_finished_only_by_the_transaction_that_claimed_it() {
    let bench = Bench::start().await;
    let (payments, pool) = (&bench.payments, bench.pool());
    let (event, other) = (stored(&bench).await, stored(&bench).await);
    let refused = |result: Result<(), PaymentError>| {
        assert!(
            matches!(result, Err(PaymentError::NotClaimed)),
            "{result:?}"
        );
    };

    let mut tx = pool.begin().await.unwrap();
    refused(payments.finish_event(&mut tx, event).await);
    assert!(payments.claim_event(&mut tx, event).await.unwrap());
    refused(payments.finish_event(&mut tx, other).await);
    // The wait is put back as the product had it.
    let wait: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(wait, "0");
    tx.rollback().await.unwrap();

    // Outside a transaction a claim would hold nothing.
    let mut conn = pool.acquire().await.unwrap();
    let loose = payments.claim_event(&mut conn, event).await;
    assert!(matches!(loose, Err(PaymentError::WrongIsolation)));
    refused(payments.finish_event(&mut conn, event).await);

    let mut tx = pool.begin().await.unwrap();
    for event in [event, other] {
        assert!(payments.claim_event(&mut tx, event).await.unwrap());
    }
    for event in [event, other] {
        payments.finish_event(&mut tx, event).await.unwrap();
        refused(payments.finish_event(&mut tx, event).await);
        assert!(!payments.claim_event(&mut tx, event).await.unwrap());
    }
    tx.commit().await.unwrap();

    for level in ["REPEATABLE READ", "SERIALIZABLE"] {
        let mut tx = pool.begin().await.unwrap();
        let set = format!("SET TRANSACTION ISOLATION LEVEL {level}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(set))
            .execute(&mut *tx)
            .await
            .unwrap();
        let refused = payments.claim_event(&mut tx, event).await;
        assert!(matches!(refused, Err(PaymentError::WrongIsolation)));
    }
    let nowhere = EventId(Uuid::from_u128(1));
    drop(conn);
    let mut tx = pool.begin().await.unwrap();
    let unknown = payments.claim_event(&mut tx, nowhere).await;
    assert!(matches!(unknown, Err(PaymentError::EventUnknown)));
    drop(tx);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_second_delivery_waits_five_seconds_at_most() {
    let bench = Bench::start().await;
    let event = stored(&bench).await;
    let mut first = bench.pool().begin().await.unwrap();
    assert!(bench.payments.claim_event(&mut first, event).await.unwrap());
    let mut second = bench.pool().begin().await.unwrap();
    let started = std::time::Instant::now();
    let busy = bench
        .payments
        .claim_event(&mut second, event)
        .await
        .unwrap_err();
    assert!(matches!(busy, PaymentError::Busy) && busy.http_status() == 503);
    let waited = started.elapsed().as_secs();
    assert!((4..=8).contains(&waited), "{waited}");
    drop((first, second));
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_status_from_a_later_build_is_not_guessed_at() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    let fails = OldHandler {
        fails: true,
        takes_ms: 0,
    };
    bench.deliver(&body, &fails).await;
    sqlx::raw_sql("UPDATE payment.provider_event SET status = 'parked'")
        .execute(bench.pool())
        .await
        .unwrap();
    assert_eq!(bench.deliver(&body, &OldHandler::default()).await, 503);
    // One a later step gave up on can still be finished by old code.
    sqlx::raw_sql("UPDATE payment.provider_event SET status = 'stuck', reason = 'not_ours'")
        .execute(bench.pool())
        .await
        .unwrap();
    assert_eq!(bench.deliver(&body, &OldHandler::default()).await, 200);
    assert_eq!(bench.fulfilled().await, 1);
    bench.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn staff_can_list_events_newest_first() {
    let bench = Bench::start().await;
    let (works, fails) = (
        OldHandler::default(),
        OldHandler {
            fails: true,
            takes_ms: 0,
        },
    );
    bench.deliver(&bench.checkout(), &works).await;
    bench.deliver(&bench.checkout(), &fails).await;
    let payout = bench
        .stripe
        .make_event("payout.paid", json!({ "id": "po_1" }));
    bench.deliver(&payout, &works).await;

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
    assert_eq!(json["status"], "applied");
    assert!(json["id"].is_string());
    bench.db.cleanup().await.unwrap();
}
