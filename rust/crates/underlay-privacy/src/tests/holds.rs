//! A hold always wins: over every delete, and over one at the same moment.

use std::time::Duration;

use uuid::Uuid;

use super::bench::{acme, answer, answers, mark, new_hold, Bench, Storage, BY};
use super::decided;
use crate::{DeleteGuard, Limit, OnDelete, Period, PrivacyError, Table};

const ANN: Uuid = Uuid::from_u128(0xa1);
const BOB: Uuid = Uuid::from_u128(0xb0b);
const HELD: Result<(), &str> = Err("privacy.held");

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_stops_deletes_for_its_person_and_for_rows_that_name_nobody() {
    let bench = Bench::new().await;
    bench.answers(Some(ANN), 2, 1).await;
    bench.answers(None, 3, 1).await;
    bench.answers(Some(BOB), 1, 1).await;
    assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, Ok(()));
    assert_eq!(bench.may_delete("acme.answers", None).await, Ok(()));

    let placed = bench.hold("acme.answers", Some(ANN)).await.unwrap();
    assert_eq!((placed.rows, placed.nameless), (2, 3));
    assert_eq!(placed.covers, ["acme.answers"]);
    assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, HELD);
    assert_eq!(bench.may_delete("acme.answers", None).await, HELD);
    assert_eq!(bench.may_delete("acme.answers", Some(BOB)).await, Ok(()));

    let everyone = bench.hold("acme.answers", None).await.unwrap();
    assert_eq!(everyone.rows, 6);
    assert_eq!(bench.may_delete("acme.answers", Some(BOB)).await, HELD);
    let live = bench.privacy.live_holds().await.unwrap();
    assert_eq!(live.len(), 2);
    assert!(live.iter().all(|hold| hold.logged_at.is_some()));

    for hold in [placed.id, everyone.id, everyone.id] {
        bench.privacy.end_hold(hold, BY, "settled").await.unwrap();
    }
    assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, Ok(()));
    // The case number of a hold on nobody in particular goes at once.
    let kept = "privacy.hold WHERE case_ref IS NOT NULL AND scope = 'person'";
    assert_eq!(bench.count(kept).await, 1);
    assert_eq!(
        bench.count("privacy.hold WHERE case_ref IS NOT NULL").await,
        1
    );
    let audited = "acme.audit_log WHERE action IN ('privacy.hold_placed', 'privacy.hold_ended')
        AND user_id IS NOT NULL AND details::text !~ '00a1|case 42'";
    assert_eq!(bench.count(audited).await, 4);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_is_refused_where_it_would_do_nothing() {
    let mut cannot = decided(
        "acme.notes",
        Table::new("acme.note", crate::LeadsTo::Nobody),
    );
    cannot.tables[0] = super::owned("acme.note");
    let note = "CREATE TABLE acme.note (id UUID, person_id UUID);
        CREATE SCHEMA auth; CREATE TABLE auth.users (id UUID, status TEXT);";
    let register = acme(vec![answers(30), cannot]);
    let mut parts = register.parts.clone();
    parts.push(crate::Tables {
        part: "sign-in",
        plain: vec![Table::new("auth.users", crate::LeadsTo::Nobody)
            .columns("id status", crate::Kind::Plain)],
        ..crate::Tables::default()
    });
    let bench = Bench::with(
        crate::Register::new(parts),
        &[
            "CREATE TABLE acme.answer (
                id UUID PRIMARY KEY, person_id UUID, written_at TIMESTAMPTZ,
                reply_to UUID REFERENCES acme.answer (id), words TEXT, file_key TEXT);
             CREATE TABLE acme.mark (id UUID, answer_id UUID REFERENCES acme.answer (id),
                file_key TEXT);",
            note,
        ],
    )
    .await;
    let code = |result: crate::PrivacyResult<crate::PlacedHold>| result.unwrap_err().code();
    assert_eq!(
        code(bench.hold("acme.notes", None).await),
        "privacy.cannot_hold"
    );
    assert_eq!(
        code(bench.hold("acme.none", None).await),
        "privacy.unknown_class"
    );
    assert_eq!(
        code(bench.hold("acme.answers", None).await),
        "privacy.covers_nothing"
    );
    assert_eq!(
        code(bench.hold("acme.answers", Some(ANN)).await),
        "privacy.covers_nothing"
    );
    let later = |person| crate::NewHold {
        future_rows: true,
        ..new_hold("acme.answers", person)
    };
    let privacy = &bench.privacy;
    // Nobody has this ID, so it is a mistake.
    let nobody = privacy.place_hold(later(Some(ANN))).await;
    assert_eq!(code(nobody), "privacy.covers_nothing");
    bench
        .run(format!(
            "INSERT INTO auth.users VALUES ('{ANN}', 'active'), ('{BOB}', 'deleted')"
        ))
        .await;
    assert_eq!(
        code(privacy.place_hold(later(Some(BOB))).await),
        "privacy.covers_nothing"
    );
    privacy.place_hold(later(Some(ANN))).await.unwrap();
    privacy.place_hold(later(None)).await.unwrap();
    assert_eq!(bench.count("privacy.hold").await, 2);
    bench.done().await;
}

/// Whichever comes first, the other sees it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_and_a_delete_at_the_same_moment_take_turns() {
    let bench = Bench::new().await;
    bench.answers(Some(ANN), 1, 1).await;
    bench.answers(Some(BOB), 1, 1).await;

    // The delete asked first, so the hold waits, then finds the row gone.
    let mut deleting = bench.pool().begin().await.unwrap();
    let asked = bench
        .privacy
        .may_delete(&mut deleting, "acme.answers", Some(ANN));
    asked.await.unwrap();
    let hold = {
        let privacy = bench.privacy.clone();
        tokio::spawn(async move {
            privacy
                .place_hold(new_hold("acme.answers", Some(ANN)))
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!hold.is_finished());
    sqlx::query("DELETE FROM acme.answer WHERE person_id = $1")
        .bind(ANN)
        .execute(&mut *deleting)
        .await
        .unwrap();
    deleting.commit().await.unwrap();
    let late = hold.await.unwrap().unwrap_err();
    assert!(matches!(late, PrivacyError::CoversNothing), "{late}");

    // The hold is being placed, so the delete waits, then is refused.
    let mut placing = bench.pool().begin().await.unwrap();
    let lock = underlay_db::LockSide::Alone;
    underlay_db::lock_named(&mut placing, &[underlay_db::HOLD_LOCK], lock)
        .await
        .unwrap();
    let delete = async { bench.may_delete("acme.answers", Some(BOB)).await };
    let place = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        sqlx::query(
            "INSERT INTO privacy.hold (class, tables, scope, person_id, reason, review_on,
                 placed_by, placed_at)
             VALUES ('acme.answers', '{}', 'person', $1, 'x', now(), $1, now())",
        )
        .bind(BOB)
        .execute(&mut *placing)
        .await
        .unwrap();
        placing.commit().await.unwrap();
    };
    assert_eq!(tokio::join!(delete, place).0, HELD);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn asking_needs_a_transaction_that_sees_new_holds_and_gives_up_after_five_seconds() {
    let bench = Bench::new().await;
    let mut conn = bench.pool().acquire().await.unwrap();
    let outside = bench.privacy.may_delete(&mut conn, "acme.answers", None);
    assert_eq!(outside.await.unwrap_err().code(), "privacy.wrong_isolation");
    let mut tx = bench.pool().begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    let frozen = bench.privacy.may_delete(&mut tx, "acme.answers", None);
    assert_eq!(frozen.await.unwrap_err().code(), "privacy.wrong_isolation");

    let mut placing = bench.pool().begin().await.unwrap();
    let lock = underlay_db::LockSide::Alone;
    underlay_db::lock_named(&mut placing, &[underlay_db::HOLD_LOCK], lock)
        .await
        .unwrap();
    assert_eq!(
        bench.may_delete("acme.answers", None).await,
        Err("privacy.busy")
    );

    // The caller's own wait is put back, and an error never quotes a row.
    let mut tx2 = bench.pool().begin().await.unwrap();
    let wait = "SELECT set_config('lock_timeout', '7s', TRUE)";
    sqlx::query(wait).execute(&mut *tx2).await.unwrap();
    crate::name_file(&mut tx2, "files", "a").await.unwrap();
    let wait: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&mut *tx2)
        .await
        .unwrap();
    assert_eq!(wait, "7s");
    let error = sqlx::query("SELECT 'zephyrine'::int")
        .execute(&mut *tx2)
        .await
        .unwrap_err();
    let error = PrivacyError::from(error);
    assert!(!format!("{error} {error:?}").contains("zephyrine"));
    assert!(error.to_string().contains("22P02"), "{error}");
    drop(tx2);
    drop((conn, tx, placing));
    bench.done().await;
}

fn holds(register: &crate::Register, held: &str, tables: &[&str]) -> Vec<&'static str> {
    let tables: Vec<_> = tables.iter().map(|name| (*name).to_owned()).collect();
    let classes = register.classes();
    let covered = classes.filter(|class| register.covers(held, &tables, class));
    let ours = covered.filter(|class| class.name.starts_with("acme"));
    ours.map(|class| class.name).collect()
}

#[test]
fn a_hold_covers_what_its_rows_point_at_unless_that_is_only_blanked() {
    let class = |name, after: &[&'static str]| {
        let mut class = decided(name, answer());
        class.after = after.to_vec();
        class
    };
    let mut classes = vec![
        class("acme.marks", &[]),
        class("acme.answers", &["acme.marks"]),
        class("acme.course", &["acme.answers"]),
        class("acme.other", &[]),
    ];
    let all = ["acme.marks", "acme.answers", "acme.course"];
    assert_eq!(
        holds(&super::register(classes.clone()), "acme.marks", &[]),
        all
    );
    // Its rows stay, so nothing the others point at is lost.
    classes[2].on_delete = OnDelete::Blank;
    assert_eq!(
        holds(&super::register(classes.clone()), "acme.marks", &[]),
        all[..2]
    );
    // Unless they go by time.
    classes[2].limit = Limit::After(Period::Days(1));
    assert_eq!(
        holds(&super::register(classes.clone()), "acme.marks", &[]),
        all
    );
    // A class that goes with another cannot go while it is held.
    classes[1].after.clear();
    classes[0].limit = Limit::WithRow("acme.answers");
    assert_eq!(holds(&super::register(classes), "acme.marks", &[]), all);
}

#[test]
fn a_hold_follows_a_class_that_is_renamed_split_or_loses_a_table() {
    let class = |name, table| decided(name, table);
    let both = ["acme.answer", "acme.mark"];
    let new = |classes| super::register(classes);

    let renamed = new(vec![class("acme.new", answer())]).renamed("acme.new", "acme.old");
    assert_eq!(holds(&renamed, "acme.old", &both), ["acme.new"]);

    let split = new(vec![class("acme.a", answer()), class("acme.b", mark())])
        .renamed("acme.a", "acme.old")
        .renamed("acme.b", "acme.old");
    assert_eq!(holds(&split, "acme.old", &both), ["acme.a", "acme.b"]);

    // Nobody said that marks moved, but their table did.
    let moved = new(vec![class("acme.old", answer()), class("acme.b", mark())]);
    assert_eq!(holds(&moved, "acme.old", &both), ["acme.old", "acme.b"]);
    // A mark leads to its person through the answer, so that stays too.
    assert_eq!(
        holds(&moved, "acme.b", &["acme.mark"]),
        ["acme.old", "acme.b"]
    );

    // Nor what the moved rows now go with.
    let mut marks = class("acme.b", mark());
    marks.limit = Limit::WithRow("acme.c");
    let third = new(vec![
        class("acme.old", answer()),
        marks,
        class("acme.c", super::owned("acme.course")),
    ]);
    assert_eq!(
        holds(&third, "acme.old", &both),
        ["acme.old", "acme.b", "acme.c"]
    );

    // A shared table has not left. Its other class is not held.
    let shared = new(vec![class("acme.a", answer()), class("acme.b", answer())]);
    assert_eq!(holds(&shared, "acme.a", &["acme.answer"]), ["acme.a"]);

    // A newer build placed it, so it could be about anything.
    assert_eq!(holds(&shared, "acme.newer", &[]), ["acme.a", "acme.b"]);
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_that_storage_did_not_confirm_stands_until_the_log_has_it() {
    for storage in [Storage::Fails, Storage::Hangs, Storage::LosesAnswers] {
        let bench = Bench::new().await;
        bench.answers(Some(ANN), 1, 1).await;
        bench.log.does(storage);
        let error = bench.hold("acme.answers", Some(ANN)).await.unwrap_err();
        assert!(matches!(&error, PrivacyError::HoldNotLogged(placed) if placed.rows == 1));
        let unlogged = "privacy.hold WHERE logged_at IS NULL";
        assert_eq!(bench.count(unlogged).await, 1);
        assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, HELD);

        // It alerts after 10 minutes, not before.
        bench.privacy.watch().await.unwrap_err();
        let late = |alerts: Vec<crate::PrivacyAlert>| {
            let is_late = |alert: &crate::PrivacyAlert| {
                matches!(alert, crate::PrivacyAlert::HoldNotLogged(_))
            };
            alerts.iter().filter(|alert| is_late(alert)).count()
        };
        assert_eq!(late(bench.alerts()), 0);
        bench.log.does(storage);
        bench
            .run("UPDATE privacy.hold SET placed_at = now() - interval '11 minutes'")
            .await;
        bench.log.files.lock().unwrap().clear();
        bench.privacy.watch().await.unwrap_err();
        assert_eq!(late(bench.alerts()), 1);

        bench.log.does(Storage::Works);
        bench.privacy.watch().await.unwrap();
        assert_eq!(bench.count(unlogged).await, 0);
        assert_eq!(bench.log.names().len(), 1);
        assert_eq!(bench.alerts(), []);
        bench.done().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_review_date_that_passed_alerts_once_and_the_hold_stays() {
    let bench = Bench::new().await;
    bench.answers(Some(ANN), 1, 1).await;
    let hold = crate::NewHold {
        review_on: chrono::NaiveDate::from_ymd_opt(2020, 1, 1).unwrap(),
        ..new_hold("acme.answers", Some(ANN))
    };
    let id = bench.privacy.place_hold(hold).await.unwrap().id;
    bench.privacy.watch().await.unwrap();
    bench.privacy.watch().await.unwrap();
    assert_eq!(bench.alerts(), [crate::PrivacyAlert::HoldReviewDue(id)]);
    assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, HELD);
    bench.done().await;
}

/// A part that was given no guard is safe only while nobody can have placed a hold.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_delete_with_no_guard_is_refused_once_the_app_uses_holds() {
    let ask = async |pool: &sqlx::PgPool| {
        let mut tx = pool.begin().await.unwrap();
        let asked = underlay_db::ask_before_delete(None, &mut tx, "acme.answers", None).await;
        asked.map_err(|refused| refused.code())
    };
    let db = super::database(&[]).await;
    assert_eq!(ask(db.pool()).await, Ok(()));
    super::run(db.pool(), super::PRIVACY_SQL).await;
    assert_eq!(ask(db.pool()).await, Ok(()));
    db.cleanup().await.unwrap();
    let bench = Bench::new().await;
    assert_eq!(ask(bench.pool()).await, Err("privacy.not_asked"));
    bench.done().await;
}

/// None of them is known to be theirs, and any could be.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_can_cover_only_rows_that_name_nobody() {
    let bench = Bench::new().await;
    bench.answers(None, 3, 1).await;
    let placed = bench.hold("acme.answers", Some(ANN)).await.unwrap();
    assert_eq!((placed.rows, placed.nameless), (0, 3));
    assert_eq!(bench.may_delete("acme.answers", None).await, HELD);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_still_stops_deletes_after_its_class_is_renamed_or_split() {
    let mut bench = Bench::new().await;
    bench.answers(Some(ANN), 1, 1).await;
    bench.hold("acme.answers", Some(ANN)).await.unwrap();
    let class = |name, table| {
        let mut class = answers(30);
        class.name = name;
        class.tables = vec![table];
        class
    };
    let mut both = answers(30);
    both.name = "acme.replies";
    let renamed = acme(vec![both]).renamed("acme.replies", "acme.answers");
    let mut marks = class("acme.marks", mark());
    marks.limit = Limit::WithRow("acme.replies");
    let split = acme(vec![class("acme.replies", answer()), marks])
        .renamed("acme.replies", "acme.answers")
        .renamed("acme.marks", "acme.answers");
    for (register, names) in [
        (renamed, &["acme.replies"][..]),
        (split, &["acme.replies", "acme.marks"]),
    ] {
        let settings = bench.settings(0);
        bench.restart(register, settings).await.unwrap();
        for name in names {
            assert_eq!(bench.may_delete(name, Some(ANN)).await, HELD, "{name}");
            assert_eq!(bench.may_delete(name, Some(BOB)).await, Ok(()), "{name}");
        }
    }
    bench.done().await;
}
