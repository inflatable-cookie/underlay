//! Click links: signed, counted, and gone with the person. On real Postgres.

use std::time::{Duration, Instant};

use chrono::{TimeDelta, Utc};
use uuid::Uuid;

use super::consent::FORGET_CONSENT;
use super::erasure::export;
use super::product::{bench, committed, settings, started_with, Bench, ANN, BO, CLICK, SHOP};
use super::send::clear;
use super::{held, product};
use crate::clicks::MessageLinks;
use crate::{
    ClickSettings, ClickSettingsError, Delivery, DeliveryResult, GroupMessage, Recipient, Subject,
    Template,
};

const NEWS: &str = "newsletter";
const GROUP: Uuid = Uuid::from_u128(0x90);
const CLICK_LOCK: i64 = 233;

async fn until_lock_waiters(bench: &Bench, at_least: i64) {
    let started = Instant::now();
    while bench
        .count(
            "pg_stat_activity WHERE datname = current_database()
             AND wait_event_type = 'Lock'",
        )
        .await
        < at_least
    {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "calls did not reach the lock"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn secret(letter: u8) -> ClickSettings {
    ClickSettings::new(vec![letter; 32], CLICK).unwrap()
}

/// Ann and Bo were sent a campaign. The messages, and the token in each.
pub(super) async fn sent(bench: &Bench) -> [(Uuid, String); 2] {
    for (person, to) in [(ANN, "ann@example.com"), (BO, "bo@example.com")] {
        super::consent::agreed(bench, Some(person), to, NEWS, None).await;
    }
    let who = [ANN, BO].map(|person| Recipient::person(person, None));
    let template = Template::new("receipt", "1", serde_json::json!({}));
    let news = GroupMessage::new(NEWS, Utc::now(), template);
    committed!(bench, |conn| bench
        .delivery
        .queue_group(conn, GROUP, &news, &who))
    .unwrap();
    bench.work().await;
    let calls = bench.provider.calls.lock().unwrap().clone();
    ["ann@example.com", "bo@example.com"].map(|to| {
        let (id, _, text) = calls.iter().find(|(_, sent, _)| sent == to).unwrap();
        let link = text.lines().find_map(|line| line.strip_prefix(CLICK));
        (*id, link.unwrap().to_owned())
    })
}

async fn with(bench: &Bench, clicks: Option<ClickSettings>) -> Delivery {
    let mut how = settings(0);
    how.clicks = clicks;
    let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
    started_with(bench.pool(), held(None), acme, provider, how)
        .await
        .unwrap()
}

/// Every click as its link and count.
async fn stored(bench: &Bench) -> Vec<(Uuid, String, i32)> {
    sqlx::query_as("SELECT message_id, link, count FROM delivery.click ORDER BY message_id")
        .fetch_all(bench.pool())
        .await
        .unwrap()
}

async fn clicked(bench: &Bench) -> i64 {
    committed!(bench, |conn| bench.delivery.group_counts(conn, GROUP))
        .unwrap()
        .clicked
}

fn code<T: std::fmt::Debug>(result: DeliveryResult<T>) -> &'static str {
    result.unwrap_err().code()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_scanner_or_a_repeat_changes_no_count_of_messages() {
    let bench = bench().await;
    let [(ann, link), (bo, other)] = sent(&bench).await;
    assert_eq!(clicked(&bench).await, 0);
    assert_eq!(bench.delivery.read_click_link(&link).unwrap(), SHOP);
    assert_eq!(
        bench.count("delivery.click").await,
        0,
        "HEAD counts nothing"
    );

    let all = tokio::join!(
        bench.delivery.click(&link),
        bench.delivery.click(&link),
        bench.delivery.click(&link),
        bench.delivery.click(&link),
    );
    for target in [all.0, all.1, all.2, all.3] {
        assert_eq!(target.unwrap(), SHOP);
    }
    assert_eq!(stored(&bench).await, [(ann, SHOP.into(), 4)]);
    assert_eq!(clicked(&bench).await, 1, "one message, however often");
    bench.delivery.click(&other).await.unwrap();
    assert_eq!(clicked(&bench).await, 2);
    assert_eq!(bench.status(bo).await, "sent", "a click proves no delivery");

    // The count stops at the most it can hold.
    bench
        .run("UPDATE delivery.click SET count = 2147483647")
        .await;
    bench.delivery.click(&link).await.unwrap();
    assert_eq!(stored(&bench).await[0].2, i32::MAX);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_link_leads_only_where_we_signed_it_to() {
    let bench = bench().await;
    let [(_, link), (_, other)] = sent(&bench).await;
    // Each character changed, then cut, extended, joined and nonsense.
    for at in 0..link.len() {
        let mut bad = link.clone().into_bytes();
        bad[at] = if bad[at] == b'0' { b'1' } else { b'0' };
        let bad = String::from_utf8(bad).unwrap();
        assert_eq!(
            code(bench.delivery.read_click_link(&bad)),
            "delivery.token_unknown"
        );
    }
    let evil = product::hex(b".evil.example");
    for bad in [
        String::new(),
        "é".repeat(60),
        "zz".repeat(80),
        link[..link.len() - 2].to_owned(),
        link[..64].to_owned(),
        link[1..].to_owned(),
        format!("{link}{evil}"),
        format!("{}{}", &link[..64], &other[64..]),
        "ab".repeat(100_000),
    ] {
        assert_eq!(
            code(bench.delivery.click(&bad).await),
            "delivery.token_unknown"
        );
    }
    assert_eq!(bench.count("delivery.click").await, 0);

    // Another secret, an earlier one that is still read, and none.
    let changed = with(&bench, Some(secret(b'n'))).await;
    assert_eq!(code(changed.click(&link).await), "delivery.token_unknown");
    let both = with(&bench, Some(secret(b'n').also_reading(vec![b'c'; 32]))).await;
    assert_eq!(both.click(&link).await.unwrap(), SHOP);
    let none = with(&bench, None).await;
    assert_eq!(code(none.click(&link).await), "delivery.no_click_settings");
    bench.done().await;
}

#[test]
fn a_link_is_the_same_each_time_and_ends() {
    let settings = secret(b'c');
    let links = |queued_at, clicks| MessageLinks {
        message: Uuid::from_u128(7),
        queued_at,
        unsubscribe: None,
        clicks,
    };
    let now = Utc::now();
    let recent = links(now, Some(&settings));
    assert_eq!(recent.click(SHOP).unwrap(), recent.click(SHOP).unwrap());
    assert!(recent.unsubscribe().is_none());
    assert!(!format!("{recent:?} {settings:?}").contains("99, 99"));
    for bad in [
        "http://acme.example/",
        "https://",
        "https:///acme.example",
        "javascript:alert(1)",
        "//acme.example",
        "https://acme.example/\r\nSet-Cookie: a",
        "https://acme.example/a b",
        "https://\\evil.example",
        &format!("https://acme.example/{}", "x".repeat(1000)),
    ] {
        assert_eq!(
            code(recent.click(bad)),
            "delivery.bad_click_target",
            "{bad}"
        );
    }
    assert_eq!(
        code(links(now, None).click(SHOP)),
        "delivery.no_click_settings"
    );
    // The rest of what a token says is read from it, so its end cannot be moved.
    let day = TimeDelta::days(1);
    for (age, ended) in [(day * 89, false), (day * 91, true)] {
        let link = links(now - age, Some(&settings)).click(SHOP).unwrap();
        let read = settings.read(link.strip_prefix(CLICK).unwrap());
        assert_eq!(read.is_err(), ended);
        if ended {
            assert_eq!(code(read), "delivery.token_expired");
        }
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn bad_click_settings_stop_the_start() {
    use ClickSettingsError::{BadLife, BadUrl, SecretTooShort};
    let new = |length, url| ClickSettings::new(vec![1; length], url).unwrap_err();
    assert_eq!(new(31, CLICK), SecretTooShort);
    for url in [
        "",
        "http://acme.example/c/",
        "https://acme.example",
        "https:///c/",
        "https://acme.example/#",
        "https://acme.example/a b/",
    ] {
        assert_eq!(new(32, url), BadUrl, "{url}");
    }
    for life in [TimeDelta::zero(), TimeDelta::days(366)] {
        assert_eq!(secret(b'c').lasting(life).unwrap_err(), BadLife);
    }
    let bench = bench().await;
    for (clicks, says) in [
        (secret(b'u'), "used for something else"),
        (secret(b'e'), "used for something else"),
        (
            secret(b'c').also_reading(vec![b'a'; 32]),
            "used for something else",
        ),
        (secret(b'c').also_reading(vec![b'x'; 8]), "shorter than 32"),
    ] {
        let mut how = settings(0);
        how.clicks = Some(clicks);
        let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
        let started = started_with(bench.pool(), held(None), acme, provider, how).await;
        let error = started.unwrap_err().to_string();
        assert!(error.contains(says), "{error}");
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_link_still_works_when_counting_fails() {
    let bench = bench().await;
    let [(ann, link), _] = sent(&bench).await;
    // Someone holds the message.
    let mut tx = bench.pool().begin().await.unwrap();
    sqlx::query("SELECT FROM delivery.message WHERE id = $1 FOR UPDATE")
        .bind(ann)
        .execute(&mut *tx)
        .await
        .unwrap();
    let started = Instant::now();
    assert_eq!(bench.delivery.click(&link).await.unwrap(), SHOP);
    assert!(started.elapsed() < Duration::from_secs(2));
    // Postgres gives up as well, though the message is still held.
    let busy = "pg_stat_activity WHERE datname = current_database() AND state = 'active'
        AND query LIKE 'INSERT INTO delivery.click%'";
    while bench.count(busy).await > 0 {
        assert!(started.elapsed() < Duration::from_secs(4), "still busy");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tx.rollback().await.unwrap();

    bench.run("ALTER TABLE delivery.click RENAME TO away").await;
    assert_eq!(bench.delivery.click(&link).await.unwrap(), SHOP);
    bench.run("ALTER TABLE delivery.away RENAME TO click").await;
    assert_eq!(bench.count("delivery.click").await, 0);

    // The message itself is gone.
    clear(&bench).await;
    assert_eq!(bench.delivery.click(&link).await.unwrap(), SHOP);
    let closed = bench.delivery.clone();
    let pool = bench.pool().clone();
    bench.done().await;
    pool.close().await;
    assert_eq!(
        closed.click(&link).await.unwrap(),
        SHOP,
        "no database at all"
    );
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deleted_persons_clicks_go_and_none_comes_back() {
    let bench = bench().await;
    let [(ann, link), (bo, other)] = sent(&bench).await;
    for link in [&link, &link, &other] {
        bench.delivery.click(link).await.unwrap();
    }
    let who = Subject::person(ANN);
    let shown = export(&bench, &who).await;
    let rows: Vec<_> = shown
        .rows
        .iter()
        .filter(|row| row.table == "click")
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values["link"], SHOP);
    assert_eq!(rows[0].values["count"], 2);
    assert_eq!(rows[0].values["message_id"], ann.to_string());

    // Started, and held for now: nothing more is stored about them.
    let id = Uuid::from_u128(1);
    let _ = committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who)).unwrap();
    assert_eq!(bench.delivery.click(&link).await.unwrap(), SHOP);
    assert_eq!(stored(&bench).await[0].2, 2);

    let click: Uuid = sqlx::query_scalar("SELECT id FROM delivery.click WHERE message_id = $1")
        .bind(ann)
        .fetch_one(bench.pool())
        .await
        .unwrap();
    let kind = crate::EraseKind::Messages;
    let receipt = committed!(bench, |conn| bench.delivery.erase(conn, id, kind)).unwrap();
    let table = receipt.tables.iter().find(|table| table.table == "click");
    assert_eq!(table.unwrap().deleted, [click]);
    assert_eq!(bench.delivery.click(&link).await.unwrap(), SHOP);
    assert_eq!(stored(&bench).await, [(bo, SHOP.into(), 1)]);
    assert_eq!(
        clicked(&bench).await,
        2,
        "a total names nobody, so it stays"
    );
    assert!(export(&bench, &who)
        .await
        .rows
        .iter()
        .all(|row| row.table != "click"));

    // A click that has read the message, and is not stored yet, when they are deleted.
    clear(&bench).await;
    bench.run(FORGET_CONSENT).await;
    let forget_all = "DELETE FROM delivery.unsubscribe_token; DELETE FROM delivery.erasure_kind;
        DELETE FROM delivery.erasure";
    bench.run(forget_all).await;
    let [(_, link), _] = sent(&bench).await;
    let mut gate = bench.pool().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CLICK_LOCK)
        .execute(&mut *gate)
        .await
        .unwrap();
    bench
        .run(
            "CREATE FUNCTION slow() RETURNS trigger LANGUAGE plpgsql
                 AS $$ BEGIN PERFORM pg_advisory_xact_lock(233); RETURN NEW; END $$;
             CREATE TRIGGER slow BEFORE INSERT ON delivery.click
                 FOR EACH ROW EXECUTE FUNCTION slow()",
        )
        .await;
    let delivery = bench.delivery.clone();
    let token = link.clone();
    let clicked = tokio::spawn(async move { delivery.click_with_test_time(&token).await });
    until_lock_waiters(&bench, 1).await;
    let forget = async {
        let _ = committed!(bench, |conn| bench
            .delivery
            .forget_person(conn, id, &who, None))
        .unwrap();
    };
    let release = async {
        // Both the click trigger and erasure are waiting. The test controls when the
        // click continues, so scheduling delays cannot make the observation miss it.
        until_lock_waiters(&bench, 2).await;
        gate.commit().await.unwrap();
    };
    let (clicked, (), ()) = tokio::join!(clicked, forget, release);
    assert_eq!(clicked.unwrap().unwrap(), SHOP);
    assert_eq!(stored(&bench).await, []);
    bench
        .run("DROP TRIGGER slow ON delivery.click; DROP FUNCTION slow()")
        .await;

    // Clicks that meet a deletion.
    for round in 0..20_u32 {
        clear(&bench).await;
        bench.run(FORGET_CONSENT).await;
        bench.run(forget_all).await;
        let [(_, link), _] = sent(&bench).await;
        let forget = async {
            tokio::time::sleep(Duration::from_micros(u64::from(round) * 200)).await;
            let _ = committed!(bench, |conn| bench
                .delivery
                .forget_person(conn, id, &who, None))
            .unwrap();
        };
        let clicks = async {
            for _ in 0..4 {
                bench.delivery.click(&link).await.unwrap();
            }
        };
        tokio::join!(forget, clicks);
        assert_eq!(stored(&bench).await, [], "round {round}");
    }
    bench.done().await;
}

#[cfg(feature = "axum")]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_route_counts_a_get_and_sends_nobody_astray() {
    use axum::body::Body;
    use axum::extract::{Path, State};
    use axum::http::{Method, Request};
    use axum::routing::get;
    use tower::ServiceExt;

    let bench = bench().await;
    let [(_, link), _] = sent(&bench).await;
    let route = get(
        |State(delivery): State<Delivery>, method: Method, Path(token): Path<String>| async move {
            crate::follow_click(&delivery, &method, &token).await
        },
    );
    let app = axum::Router::new()
        .route("/c/{token}", route)
        .with_state(bench.delivery.clone());
    let ask = |method: &str, token: &str| {
        let request = Request::builder().method(method).uri(format!("/c/{token}"));
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    for (method, count) in [("HEAD", 0), ("GET", 1), ("GET", 1)] {
        let reply = ask(method, &link).await.unwrap();
        assert_eq!(reply.status(), 302);
        assert_eq!(reply.headers()["location"], SHOP);
        assert_eq!(reply.headers()["cache-control"], "no-store");
        assert_eq!(reply.headers()["referrer-policy"], "no-referrer");
        assert_eq!(bench.count("delivery.click").await, count);
    }
    let reply = ask("GET", &link[2..]).await.unwrap();
    assert_eq!(reply.status(), 404);
    assert!(reply.headers().get("location").is_none());
    bench.done().await;
}
