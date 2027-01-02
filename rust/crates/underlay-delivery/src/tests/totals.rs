//! A group's totals, kept when its messages are cleaned up or erased. On real Postgres.

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgPool;
use underlay_privacy::Held;
use uuid::Uuid;

use super::clicks::sent;
use super::database::{database, insert, seed};
use super::erasure::{erase, start};
use super::product::{bench, committed, Bench, ANN, BO};
use crate::{
    check_schema, DeliveryError, EraseKind, GroupCounts, MessageStatus, Subject, DELIVERY_LIFT_SQL,
    DELIVERY_LIST_SQL, DELIVERY_RETENTION_SQL, DELIVERY_SOURCE_SQL, DELIVERY_TABLES_SQL,
    DELIVERY_TOTALS_SQL,
};

const GROUP: Uuid = Uuid::from_u128(0x91);
const OTHER: Uuid = Uuid::from_u128(0x92);

fn cutoff() -> DateTime<Utc> {
    Utc::now() - TimeDelta::days(30)
}

/// Old enough to go at [`cutoff`].
fn old() -> DateTime<Utc> {
    cutoff() - TimeDelta::days(1)
}

async fn remove(pool: &PgPool, class: &str, held: Held, at_most: i64) -> i64 {
    let mut tx = pool.begin().await.unwrap();
    let removed = super::retention::rules()[class]
        .remove(&mut tx, cutoff(), &held, at_most)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    removed
}

/// Everything that is due, in one batch each.
async fn clean_up(pool: &PgPool) -> i64 {
    let mut removed = 0;
    for class in ["delivery.messages", "delivery.in_app"] {
        removed += remove(pool, class, Held::People(vec![]), 1000).await;
    }
    removed
}

struct New {
    group: Uuid,
    person: Uuid,
    channel: &'static str,
    status: &'static str,
    reason: Option<&'static str>,
    clicked: bool,
    read: bool,
    at: DateTime<Utc>,
}

impl New {
    fn email(status: &'static str) -> Self {
        New {
            group: GROUP,
            person: ANN,
            channel: "email",
            status,
            reason: None,
            clicked: false,
            read: false,
            at: old(),
        }
    }

    fn in_app(read: bool) -> Self {
        New {
            channel: "in_app",
            read,
            ..New::email("sent")
        }
    }

    fn because(self, reason: &'static str) -> Self {
        New {
            reason: Some(reason),
            ..self
        }
    }

    fn clicked(self) -> Self {
        New {
            clicked: true,
            ..self
        }
    }

    fn of(self, person: Uuid) -> Self {
        New { person, ..self }
    }

    /// Stored as a message of the group. A clicked one has a click that has expired.
    async fn add(self, pool: &PgPool) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO delivery.message_group (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(self.group)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO delivery.message
                (id, dedupe_hash, dedupe_key_id, channel, kind, purpose, person_id, group_id,
                 expires_at, status, reason, status_at, clicked, read_at)
             VALUES ($1, uuid_send($1), 'dedupe-1', $2, 'optional', 'newsletter', $3, $4,
                 '2099-01-01T00:00:00Z', $5, $6, $7, $8, CASE WHEN $9 THEN $7 END)",
        )
        .bind(id)
        .bind(self.channel)
        .bind(self.person)
        .bind(self.group)
        .bind(self.status)
        .bind(self.reason)
        .bind(self.at)
        .bind(self.clicked)
        .bind(self.read)
        .execute(pool)
        .await
        .unwrap();
        if self.clicked && self.channel == "email" {
            sqlx::query(
                "INSERT INTO delivery.click (id, message_id, link, first_at, last_at, count, expires_at)
                 VALUES ($1, $2, 'https://acme.example/', $3, $3, 1, $3)",
            )
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(self.at)
            .execute(pool)
            .await
            .unwrap();
        }
        id
    }
}

async fn counts(bench: &Bench, group: Uuid) -> GroupCounts {
    committed!(bench, |conn| bench.delivery.group_counts(conn, group)).unwrap()
}

async fn left_out(bench: &Bench, group: Uuid) -> usize {
    let found = committed!(bench, |conn| bench
        .delivery
        .group_left_out(conn, group, None))
    .unwrap();
    found.len()
}

/// Live messages, and what the totals hold, of a group.
async fn live_and_kept(bench: &Bench, group: Uuid) -> (i64, i64) {
    let live = format!("delivery.message WHERE group_id = '{group}'");
    let kept: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(count), 0)::bigint FROM delivery.group_total WHERE group_id = $1",
    )
    .bind(group)
    .fetch_one(bench.pool())
    .await
    .unwrap();
    (bench.count(&live).await, kept)
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn totals_are_the_same_before_and_after_clean_up_for_every_status_and_reason() {
    let bench = bench().await;
    let pool = bench.pool();
    // Two of each, one of them clicked. Those that clean-up leaves are marked `live`.
    let gone: [(&str, Option<&str>); 10] = [
        ("sent", None),
        ("delivered", None),
        ("bounced", None),
        ("complained", None),
        ("failed", Some("refused")),
        ("skipped", Some("address_unusable")),
        ("skipped", Some("no_consent")),
        ("cancelled", Some("group_cancelled")),
        ("cancelled", Some("erased")),
        ("expired", None),
    ];
    let live = ["listed", "queued", "sending", "unknown"];
    for (status, reason) in gone {
        for message in [New::email(status), New::email(status).clicked()] {
            let message = match reason {
                Some(reason) => message.because(reason),
                None => message,
            };
            message.add(pool).await;
        }
    }
    for status in live {
        New::email(status).add(pool).await;
        New::email(status).clicked().add(pool).await;
    }

    let before = counts(&bench, GROUP).await;
    assert_eq!((before.total(), before.clicked, before.read), (28, 14, 0));
    assert_eq!(
        before.because(MessageStatus::Skipped, "address_unusable"),
        2
    );
    assert_eq!(before.because(MessageStatus::Cancelled, "erased"), 2);
    assert_eq!(before.of(MessageStatus::Cancelled), 4);
    assert_eq!(left_out(&bench, GROUP).await, 14);

    assert_eq!(
        clean_up(pool).await,
        20 + 14,
        "twenty messages, and their clicks"
    );
    assert_eq!(counts(&bench, GROUP).await, before);
    assert_eq!(live_and_kept(&bench, GROUP).await, (8, 20));
    assert_eq!(bench.count("delivery.click").await, 0);
    assert_eq!(
        left_out(&bench, GROUP).await,
        2,
        "only people still on file"
    );

    // The same again changes nothing, and nothing is counted twice.
    assert_eq!(clean_up(pool).await, 0);
    assert_eq!(counts(&bench, GROUP).await, before);
    assert_eq!(counts(&bench, OTHER).await.total(), 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn read_is_a_part_of_sent_and_survives_clean_up() {
    let bench = bench().await;
    let pool = bench.pool();
    for read in [true, true, true, false, false] {
        New::in_app(read).add(pool).await;
    }
    New::in_app(false).of(BO).because("shown").add(pool).await;
    New {
        status: "skipped",
        ..New::in_app(false)
    }
    .add(pool)
    .await;
    let before = counts(&bench, GROUP).await;
    assert_eq!(before.read, 3);
    assert_eq!(
        before.of(MessageStatus::Sent),
        6,
        "read messages are still sent"
    );
    assert_eq!((before.total(), before.clicked), (7, 0));

    assert_eq!(clean_up(pool).await, 7);
    assert_eq!(counts(&bench, GROUP).await, before);
    assert_eq!(live_and_kept(&bench, GROUP).await, (0, 7));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_click_that_expires_before_its_message_or_with_it_still_counts() {
    let bench = bench().await;
    let pool = bench.pool();
    let [(ann, link), (bo, other)] = sent(&bench).await;
    for link in [&link, &other] {
        bench.delivery.click(link).await.unwrap();
    }
    let flagged = bench
        .count("delivery.message WHERE clicked AND group_id IS NOT NULL")
        .await;
    assert_eq!(flagged, 2, "counting a click marks the message");
    let group = sqlx::query_scalar("SELECT group_id FROM delivery.message WHERE id = $1")
        .bind(ann)
        .fetch_one(pool)
        .await
        .unwrap();
    let before = counts(&bench, group).await;
    assert_eq!((before.clicked, before.total()), (2, 2));

    // Ann's click ends while her message is young: only the click goes.
    sqlx::query("UPDATE delivery.click SET expires_at = $2 WHERE message_id = $1")
        .bind(ann)
        .bind(old())
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        remove(pool, "delivery.messages", Held::People(vec![]), 100).await,
        1
    );
    assert_eq!(bench.count("delivery.click").await, 1);
    assert_eq!(counts(&bench, group).await, before);

    // Bo's click and message end together, in one batch.
    sqlx::query("UPDATE delivery.click SET expires_at = $1 WHERE message_id = $2")
        .bind(old())
        .bind(bo)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE delivery.message SET status_at = $1 WHERE id = ANY($2)")
        .bind(old())
        .bind(vec![ann, bo])
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE delivery.attempt SET finished_at = $1")
        .bind(old())
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        remove(pool, "delivery.messages", Held::People(vec![]), 100).await,
        3
    );
    assert_eq!(live_and_kept(&bench, group).await, (0, 2));
    assert_eq!(counts(&bench, group).await, before);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn erasing_someone_in_a_group_changes_no_count() {
    let bench = bench().await;
    let pool = bench.pool();
    // In-app messages are deleted with their person.
    for message in [
        New::in_app(true),
        New::in_app(false),
        New::in_app(true).of(BO),
    ] {
        message.add(pool).await;
    }
    let before = counts(&bench, GROUP).await;
    assert_eq!((before.total(), before.read), (3, 2));
    let who = Subject::person(ANN);
    let _ = start(&bench, 1, &who).await.unwrap();
    let receipt = erase(&bench, 1, EraseKind::InApp).await.unwrap();
    assert_eq!(receipt.tables[0].deleted.len(), 2);
    assert_eq!(counts(&bench, GROUP).await, before);
    assert_eq!(live_and_kept(&bench, GROUP).await, (1, 2));
    // Their clean-up of what is left adds the rest, once.
    assert_eq!(clean_up(pool).await, 1);
    assert_eq!(counts(&bench, GROUP).await, before);
    assert_eq!(live_and_kept(&bench, GROUP).await, (0, 3));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn erasing_an_email_recipient_keeps_the_clicked_total() {
    let bench = bench().await;
    let [(ann, link), (_, other)] = sent(&bench).await;
    for link in [&link, &other] {
        bench.delivery.click(link).await.unwrap();
    }
    let group = sqlx::query_scalar("SELECT group_id FROM delivery.message WHERE id = $1")
        .bind(ann)
        .fetch_one(bench.pool())
        .await
        .unwrap();
    let before = counts(&bench, group).await;
    assert_eq!(before.clicked, 2);
    let _ = start(&bench, 1, &Subject::person(ANN)).await.unwrap();
    let _ = erase(&bench, 1, EraseKind::Messages).await.unwrap();
    assert_eq!(bench.count("delivery.click").await, 1, "her click is gone");
    assert_eq!(counts(&bench, group).await, before);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_held_message_stays_and_a_batch_that_rolls_back_keeps_nothing() {
    let bench = bench().await;
    let pool = bench.pool();
    New::email("sent").add(pool).await;
    New::email("sent").clicked().of(BO).add(pool).await;
    let before = counts(&bench, GROUP).await;

    // Ann's is held, so only Bo's can go.
    assert_eq!(
        remove(pool, "delivery.messages", Held::People(vec![ANN]), 100).await,
        2
    );
    assert_eq!(live_and_kept(&bench, GROUP).await, (1, 1));
    assert_eq!(counts(&bench, GROUP).await, before);
    assert_eq!(
        remove(pool, "delivery.messages", Held::Everyone, 100).await,
        0
    );
    assert_eq!(live_and_kept(&bench, GROUP).await, (1, 1));

    // Gone with the batch's own transaction, so it goes in neither place.
    let mut tx = pool.begin().await.unwrap();
    let held = Held::People(vec![]);
    let removed = super::retention::rules()["delivery.messages"]
        .remove(&mut tx, cutoff(), &held, 100)
        .await
        .unwrap();
    assert_eq!(removed, 1);
    tx.rollback().await.unwrap();
    assert_eq!(live_and_kept(&bench, GROUP).await, (1, 1));
    assert_eq!(counts(&bench, GROUP).await, before);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn batches_and_an_erasure_at_once_neither_deadlock_nor_lose_a_count() {
    let bench = bench().await;
    let pool = bench.pool();
    for number in 0..60 {
        // Bo's, so the erasure of Ann leaves them due.
        let message = New::email(if number % 2 == 0 { "sent" } else { "delivered" }).of(BO);
        let message = if number % 3 == 0 {
            message.clicked()
        } else {
            message
        };
        message.add(pool).await;
    }
    for number in 0..40 {
        let who = if number < 10 { ANN } else { BO };
        New::in_app(number % 4 == 0).of(who).add(pool).await;
    }
    let before = counts(&bench, GROUP).await;
    assert_eq!((before.total(), before.clicked, before.read), (100, 20, 10));
    let _ = start(&bench, 1, &Subject::person(ANN)).await.unwrap();

    // Two clean-ups of the same group, one of them with the erasure of in-app messages.
    let held = || Held::People(vec![]);
    let erasing = async {
        loop {
            match erase(&bench, 1, EraseKind::InApp).await {
                Err(DeliveryError::Busy) => (),
                other => break other.unwrap(),
            }
        }
    };
    let (first, second, receipt) = tokio::join!(
        remove(pool, "delivery.messages", held(), 25),
        remove(pool, "delivery.messages", held(), 25),
        erasing,
    );
    assert!(first + second > 0);
    assert_eq!(receipt.tables[0].deleted.len(), 10);
    assert_eq!(counts(&bench, GROUP).await, before);

    // Then both kinds of batch, and two of one, until nothing is left.
    loop {
        let (email, one, two) = tokio::join!(
            remove(pool, "delivery.messages", held(), 25),
            remove(pool, "delivery.in_app", held(), 25),
            remove(pool, "delivery.in_app", held(), 25),
        );
        assert_eq!(counts(&bench, GROUP).await, before);
        if email + one + two == 0 {
            break;
        }
    }
    assert_eq!(live_and_kept(&bench, GROUP).await, (0, 100));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_erasure_that_clears_two_kinds_in_one_transaction_never_holds_up_a_clean_up() {
    let bench = bench().await;
    let pool = bench.pool();
    // Ann's in-app messages and an email, and Bo's in-app messages, all due.
    New::in_app(true).add(pool).await;
    New::in_app(false).add(pool).await;
    New::email("sent").add(pool).await;
    for number in 0..5 {
        New::in_app(number == 0).of(BO).add(pool).await;
    }
    let before = counts(&bench, GROUP).await;
    assert_eq!(before.total(), 8);
    let _ = start(&bench, 1, &Subject::person(ANN)).await.unwrap();

    // The erasure has cleared the in-app kind and is not finished. A clean-up of the same
    // group still goes through, and does not wait for the totals the erasure added.
    let mut tx = pool.begin().await.unwrap();
    let id = Uuid::from_u128(1);
    let _ = bench
        .delivery
        .erase(&mut tx, id, EraseKind::InApp)
        .await
        .unwrap();
    let cleaned = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        remove(pool, "delivery.in_app", Held::People(vec![]), 100),
    )
    .await
    .expect("the clean-up waited for the erasure");
    assert_eq!(cleaned, 5);
    let _ = bench
        .delivery
        .erase(&mut tx, id, EraseKind::Messages)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(counts(&bench, GROUP).await, before);
    assert_eq!(live_and_kept(&bench, GROUP).await, (1, 7));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn several_groups_are_read_at_once_and_agree_with_one_at_a_time() {
    let bench = bench().await;
    let pool = bench.pool();
    New::email("sent").clicked().add(pool).await;
    New::email("skipped").add(pool).await;
    New {
        group: OTHER,
        ..New::in_app(true)
    }
    .add(pool)
    .await;
    clean_up(pool).await;
    New::email("queued").add(pool).await;

    let nobody = Uuid::from_u128(0x99);
    let all = committed!(bench, |conn| bench
        .delivery
        .group_counts_for(conn, &[GROUP, OTHER, nobody, GROUP]))
    .unwrap();
    assert_eq!(all.len(), 3);
    for group in [GROUP, OTHER, nobody] {
        assert_eq!(all[&group], counts(&bench, group).await);
    }
    assert_eq!(all[&GROUP].total(), 3);
    assert_eq!((all[&OTHER].read, all[&OTHER].total()), (1, 1));
    assert_eq!(all[&nobody].total(), 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_migration_marks_old_clicks_and_keeps_what_is_there() {
    let before = [
        DELIVERY_TABLES_SQL,
        DELIVERY_LIST_SQL,
        DELIVERY_LIFT_SQL,
        DELIVERY_RETENTION_SQL,
    ];
    let db = database(&before).await;
    let pool = db.pool();
    seed(pool).await;
    let group = GROUP;
    sqlx::query("INSERT INTO delivery.message_group (id) VALUES ($1)")
        .bind(group)
        .execute(pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let mut ids = Vec::new();
    for (number, (status, clicked)) in [("sent", true), ("sent", false), ("skipped", false)]
        .into_iter()
        .enumerate()
    {
        let id = Uuid::from_u128(0xd00 + number as u128);
        ids.push(id);
        let row = serde_json::json!({
            "id": id, "dedupe_hash": format!("\\x0{number}"), "dedupe_key_id": "dedupe-1",
            "channel": "email", "kind": "optional", "purpose": "newsletter",
            "person_id": ANN, "group_id": group, "expires_at": "2099-01-01T00:00:00Z",
            "status": status, "status_at": "2026-01-01T00:00:00Z",
        });
        insert(&mut conn, "message", &row).await.unwrap();
        if clicked {
            let click = serde_json::json!({
                "id": Uuid::from_u128(0xe00), "message_id": id, "count": 1,
                "link": "https://acme.example/", "first_at": "2026-01-01T00:00:00Z",
                "last_at": "2026-01-01T00:00:00Z",
            });
            insert(&mut conn, "click", &click).await.unwrap();
        }
    }
    drop(conn);

    for _ in 0..2 {
        sqlx::raw_sql(DELIVERY_TOTALS_SQL)
            .execute(pool)
            .await
            .unwrap();
        let flagged: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM delivery.message WHERE clicked")
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(flagged, [ids[0]], "only the message with a click");
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM delivery.group_total")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(kept, 0);
    }
    sqlx::raw_sql(DELIVERY_SOURCE_SQL)
        .execute(pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    check_schema(&mut conn).await.unwrap();
    drop(conn);
    db.cleanup().await.unwrap();
}
