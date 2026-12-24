//! The outside log, and what a restored backup may not forget.

use uuid::Uuid;

use super::bench::{Bench, Storage, BY, SECRET};
use crate::{LogProblem, OutsideLog, PrivacyAlert, ShutBecause};

const ANN: Uuid = Uuid::from_u128(0xa1);

/// One logged hold on Ann.
async fn held() -> (Bench, Uuid) {
    let bench = Bench::new().await;
    bench.answers(Some(ANN), 1, 1).await;
    let hold = bench.hold("acme.answers", Some(ANN)).await.unwrap();
    (bench, hold.id)
}

fn name(hold: Uuid) -> String {
    format!("privacy-log/hold/{hold}/1")
}

/// Go back to before the hold. The mark was last seen this long ago.
async fn go_back(bench: &Bench, ago: &str) {
    bench
        .run(format!(
            "DELETE FROM privacy.hold;
             UPDATE privacy.restore_mark SET seen_at = now() - interval '{ago}',
                 log_read_at = seen_at - interval '1 minute'"
        ))
        .await;
}

fn entry(name: String, problem: LogProblem) -> PrivacyAlert {
    PrivacyAlert::LogEntry { name, problem }
}

const SHUT: Result<(), &str> = Err("privacy.restoring");
const HELD: Result<(), &str> = Err("privacy.held");

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_entry_gives_nothing_away_and_opens_with_an_older_secret() {
    let (mut bench, hold) = held().await;
    assert_eq!(bench.log.names(), [name(hold)]);
    let bytes = bench.log.files.lock().unwrap()[&name(hold)].clone();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("legal_claim") && !text.contains("case 42"));

    let register = bench.privacy.register().clone();
    let mut settings = bench.settings(0);
    settings.log = OutsideLog::new(bench.log.clone(), &[&[9; 32], SECRET]).unwrap();
    bench.restart(register.clone(), settings).await.unwrap();
    assert_eq!(bench.alerts(), []);

    // With the old secret lost the hold is still here, so only the entry is wrong.
    let mut settings = bench.settings(0);
    settings.log = OutsideLog::new(bench.log.clone(), &[&[9; 32]]).unwrap();
    bench.restart(register, settings).await.unwrap();
    let unopened = entry(name(hold), LogProblem::CannotBeOpened);
    assert_eq!(bench.alerts(), [unopened]);
    assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, HELD);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_changed_copied_or_planted_entry_is_noticed() {
    let (bench, hold) = held().await;
    let sealed = bench.log.files.lock().unwrap()[&name(hold)].clone();

    // Changed.
    let mut changed = sealed.clone();
    *changed.last_mut().unwrap() ^= 1;
    bench.log.save(&name(hold), &changed);
    bench.privacy.watch().await.unwrap();
    let wrong = entry(name(hold), LogProblem::CannotBeOpened);
    assert_eq!(bench.alerts(), [wrong]);
    assert!(bench.privacy.is_open().await);

    // Too big to read.
    bench.log.save(&name(hold), &vec![0; 65 * 1024]);
    bench.privacy.watch().await.unwrap();
    assert_eq!(bench.alerts(), [], "it is the same alert");
    bench.log.save(&name(hold), &sealed);

    // A name we never give.
    let odd = "privacy-log/hold/note.txt".to_owned();
    bench.log.save(&odd, &sealed);
    bench.privacy.watch().await.unwrap();
    assert_eq!(
        bench.alerts(),
        [entry(odd.clone(), LogProblem::CannotBeOpened)]
    );
    bench.log.files.lock().unwrap().remove(&odd);

    // The row no longer says what was logged.
    bench
        .run("UPDATE privacy.hold SET person_id = placed_by")
        .await;
    bench.privacy.watch().await.unwrap();
    assert_eq!(bench.alerts(), [entry(name(hold), LogProblem::Differs)]);
    bench
        .run(format!("UPDATE privacy.hold SET person_id = '{ANN}'"))
        .await;

    // An entry copied to another hold's name could hide one, so the door shuts.
    let other = Uuid::from_u128(5);
    bench.log.save(&name(other), &sealed);
    bench.privacy.watch().await.unwrap();
    let alerts = bench.alerts();
    assert!(alerts.contains(&entry(name(other), LogProblem::CannotBeOpened)));
    assert!(alerts.contains(&PrivacyAlert::DoorShut(ShutBecause::HoldsMissing)));
    assert_eq!(bench.may_delete("acme.answers", None).await, SHUT);
    let refused = bench.privacy.not_restored(BY).await.unwrap_err();
    assert_eq!(refused.code(), "privacy.holds_missing");
    bench.log.files.lock().unwrap().remove(&name(other));
    bench.privacy.not_restored(BY).await.unwrap();
    assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, HELD);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lost_entry_is_written_again() {
    let (bench, hold) = held().await;
    // The second is an old hold that `restore` has just put back.
    for logged in ["now()", "now() - interval '38 days'"] {
        bench
            .run(format!("UPDATE privacy.hold SET logged_at = {logged}"))
            .await;
        bench.log.files.lock().unwrap().clear();
        bench.privacy.watch().await.unwrap();
        let unlogged = "privacy.hold WHERE logged_at IS NULL";
        assert_eq!(bench.count(unlogged).await, 1, "{logged}");
        bench.privacy.watch().await.unwrap();
        assert_eq!(bench.log.names(), [name(hold)]);
    }
    // The same alert is not raised twice within a day.
    assert_eq!(bench.alerts(), [entry(name(hold), LogProblem::Gone)]);
    bench.done().await;
}

/// The hold's name was taken, by someone who can write to the bucket.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_is_not_logged_by_an_entry_that_says_something_else() {
    let bench = Bench::new().await;
    bench.answers(Some(ANN), 1, 1).await;
    bench.log.does(Storage::Fails);
    bench.hold("acme.answers", Some(ANN)).await.unwrap_err();
    let hold = bench.privacy.live_holds().await.unwrap()[0].id;
    bench.log.does(Storage::Works);
    bench.log.save(&name(hold), b"planted");
    bench.privacy.watch().await.unwrap_err();
    assert!(bench
        .alerts()
        .contains(&entry(name(hold), LogProblem::Differs)));
    assert_eq!(bench.count("privacy.hold WHERE logged_at IS NULL").await, 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn nothing_is_deleted_until_the_log_was_read() {
    let (mut bench, _) = held().await;
    for storage in [Storage::Fails, Storage::Hangs] {
        bench.log.does(storage);
        bench.restart_at(0).await;
        assert_eq!(bench.alerts(), [PrivacyAlert::LogUnread]);
        // The app still serves.
        assert!(bench.privacy.is_open().await);
        assert_eq!(
            bench.may_delete("acme.answers", None).await,
            Err("privacy.log_unread")
        );
        let refused = bench.privacy.run_schedule().await.unwrap_err();
        assert_eq!(refused.code(), "privacy.log_unread");
    }
    bench.log.does(Storage::Works);
    bench.privacy.watch().await.unwrap();
    let bob = Some(Uuid::from_u128(0xb0b));
    assert_eq!(bench.may_delete("acme.answers", bob).await, Ok(()));
    bench
        .run("UPDATE privacy.restore_mark SET log_read_at = now() - interval '121 minutes'")
        .await;
    assert_eq!(
        bench.may_delete("acme.answers", bob).await,
        Err("privacy.log_unread")
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_nobody_announced_shuts_the_door_until_its_holds_are_back() {
    for (ago, because) in [
        ("1 day", ShutBecause::NotSeen),
        ("10 minutes", ShutBecause::HoldsMissing),
    ] {
        for running in [false, true] {
            let (mut bench, hold) = held().await;
            go_back(&bench, ago).await;
            if running {
                bench.privacy.watch().await.unwrap();
            } else {
                bench.restart_at(0).await;
            }
            assert!(bench.alerts().contains(&PrivacyAlert::DoorShut(because)));
            assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, SHUT);
            assert!(bench.privacy.run_schedule().await.is_err());
            let hold_now = bench.hold("acme.answers", None).await.unwrap_err();
            assert_eq!(hold_now.code(), "privacy.restoring");
            // Saying it was not restored does not help, nor does the same number.
            let refused = bench.privacy.not_restored(BY).await.unwrap_err();
            assert_eq!(refused.code(), "privacy.holds_missing");
            let refused = bench.privacy.restore(BY).await.unwrap_err();
            assert_eq!(refused.code(), "privacy.raise_number");

            bench.restart_at(1).await;
            assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, SHUT);
            assert_eq!(bench.privacy.restore(BY).await.unwrap().holds, [hold]);
            assert!(bench.privacy.is_open().await);
            assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, HELD);
            assert!(bench.privacy.restore(BY).await.unwrap().holds.is_empty());
            bench.alerts();
            bench.privacy.watch().await.unwrap();
            assert_eq!(bench.alerts(), []);
            bench.done().await;
        }
    }
}

/// Its entry is as old as the hold, so it can expire soon after a restore.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_entry_that_expires_after_a_restore_is_not_missed() {
    let (mut bench, hold) = held().await;
    bench
        .run("UPDATE privacy.hold SET placed_at = now() - interval '38 days'")
        .await;
    let body: serde_json::Value = sqlx::query_scalar("SELECT to_jsonb(h) FROM privacy.hold h")
        .fetch_one(bench.pool())
        .await
        .unwrap();
    let written = chrono::Utc::now() - chrono::Duration::days(38);
    let entry = serde_json::json!({ "written_at": written, "row": body });
    let sealed = bench.privacy.settings().log.seal(&name(hold), &entry);
    bench.log.save(&name(hold), &sealed);
    bench.run("DELETE FROM privacy.hold").await;
    bench.restart_at(1).await;
    // Twice at once, and it is put back once.
    let (one, two) = tokio::join!(bench.privacy.restore(BY), bench.privacy.restore(BY));
    let done = [one, two].into_iter().flatten().flat_map(|done| done.holds);
    assert_eq!(done.collect::<Vec<_>>(), [hold]);
    bench.alerts();
    bench.privacy.watch().await.unwrap();
    // A backup taken just before the restore could still be used.
    assert_eq!(bench.log.names(), [name(hold)]);
    bench
        .run("UPDATE privacy.hold SET created_at = now() - interval '38 days'")
        .await;
    for _ in 0..3 {
        bench.privacy.watch().await.unwrap();
    }
    assert!(bench.log.names().is_empty());
    assert_eq!(bench.alerts(), []);
    bench.done().await;
}

/// The schedule does not wait for the next watch to find out.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_schedule_right_after_a_quiet_restore_deletes_nothing() {
    let (bench, _) = held().await;
    bench.run("DELETE FROM privacy.hold").await;
    let error = bench.privacy.run_schedule().await.unwrap_err();
    assert_eq!(error.code(), "privacy.restoring");
    bench.done().await;
}

/// One class waits, a backup is restored, and the next class is not touched.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_between_two_classes_stops_the_schedule() {
    use super::bench::{acme, answers};
    let mut first = super::decided("acme.first", super::owned("acme.first"));
    first.tables[0] = super::owned("acme.first")
        .columns("at", crate::Kind::Plain)
        .counts_from("at");
    first.limit = crate::Limit::After(crate::Period::Days(30));
    let sql = "CREATE TABLE acme.first (id UUID, person_id UUID, at TIMESTAMPTZ);
        CREATE TABLE acme.answer (
            id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID, written_at TIMESTAMPTZ,
            reply_to UUID REFERENCES acme.answer (id), words TEXT, file_key TEXT);
        CREATE TABLE acme.mark (id UUID, answer_id UUID REFERENCES acme.answer (id),
            file_key TEXT);";
    let bench = Bench::with(acme(vec![first, answers(30)]), &[sql]).await;
    bench.privacy.run_schedule().await.unwrap();
    for waiting in bench.privacy.runs_to_confirm().await.unwrap() {
        bench.privacy.confirm_run(waiting.id, BY).await.unwrap();
    }
    bench.privacy.run_schedule().await.unwrap();
    bench.answers(Some(ANN), 1, 40).await;
    bench.hold("acme.answers", Some(ANN)).await.unwrap();

    let mut busy = bench.pool().begin().await.unwrap();
    let planning = ["privacy.run:acme.first"];
    underlay_db::lock_named(&mut busy, &planning, underlay_db::LockSide::Alone)
        .await
        .unwrap();
    let schedule = {
        let privacy = bench.privacy.clone();
        tokio::spawn(async move { privacy.run_schedule().await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!schedule.is_finished());
    bench.run("DELETE FROM privacy.hold").await;
    busy.rollback().await.unwrap();
    let error = schedule.await.unwrap().unwrap_err();
    assert_eq!(error.code(), "privacy.restoring");
    assert_eq!(bench.count("acme.answer").await, 1);
    bench.done().await;
}

/// The check read the log before the restore put the hold back.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_check_that_overlaps_a_restore_does_not_shut_the_door_again() {
    let (bench, _) = held().await;
    let hold: sqlx::types::JsonValue = sqlx::query_scalar("SELECT to_jsonb(h) FROM privacy.hold h")
        .fetch_one(bench.pool())
        .await
        .unwrap();
    bench.run("DELETE FROM privacy.hold").await;
    let mut restoring = bench.pool().begin().await.unwrap();
    let lock = underlay_db::LockSide::Alone;
    underlay_db::lock_named(&mut restoring, &[underlay_db::HOLD_LOCK], lock)
        .await
        .unwrap();
    let check = {
        let privacy = bench.privacy.clone();
        tokio::spawn(async move { privacy.check_log().await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!check.is_finished());
    sqlx::query(
        "INSERT INTO privacy.hold SELECT * FROM jsonb_populate_record(NULL::privacy.hold, $1)",
    )
    .bind(hold)
    .execute(&mut *restoring)
    .await
    .unwrap();
    restoring.commit().await.unwrap();
    check.await.unwrap().unwrap();
    assert_eq!(bench.alerts(), []);
    let shut = "privacy.restore_mark WHERE shut_at IS NOT NULL";
    assert_eq!(bench.count(shut).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_that_fails_leaves_the_door_shut_and_can_be_repeated() {
    let (mut bench, hold) = held().await;
    go_back(&bench, "1 minute").await;
    bench.restart_at(1).await;
    for storage in [Storage::Fails, Storage::Hangs] {
        bench.log.does(storage);
        let error = bench.privacy.restore(BY).await.unwrap_err();
        assert_eq!(error.code(), "privacy.log_unread");
    }
    bench.log.does(Storage::Works);
    bench.log.save(&name(Uuid::from_u128(5)), b"planted");
    let error = bench.privacy.restore(BY).await.unwrap_err();
    assert_eq!(error.code(), "privacy.log_entry_bad");
    bench
        .log
        .files
        .lock()
        .unwrap()
        .remove(&name(Uuid::from_u128(5)));
    bench
        .run("ALTER TABLE acme.audit_log RENAME TO hidden")
        .await;
    assert_eq!(
        bench.privacy.restore(BY).await.unwrap_err().code(),
        "privacy.paused"
    );
    bench
        .run("ALTER TABLE acme.hidden RENAME TO audit_log")
        .await;
    // It fails at its last statement. The holds are back, and the door is still shut.
    bench
        .run("ALTER TABLE acme.audit_log ADD CONSTRAINT stop CHECK (action <> 'privacy.restored')")
        .await;
    bench.privacy.restore(BY).await.unwrap_err();
    assert_eq!(bench.count("privacy.hold").await, 1);
    assert!(!bench.privacy.is_open().await);
    bench
        .run("ALTER TABLE acme.audit_log DROP CONSTRAINT stop")
        .await;
    assert!(bench.privacy.restore(BY).await.unwrap().holds.is_empty());
    let told = format!("acme.audit_log WHERE details -> 'holds' = '[\"{hold}\"]'");
    assert_eq!(bench.count(&told).await, 1);

    // A second restore of the same backup.
    go_back(&bench, "1 minute").await;
    bench
        .run("UPDATE privacy.restore_mark SET number = 0")
        .await;
    bench.restart_at(2).await;
    assert_eq!(bench.privacy.restore(BY).await.unwrap().holds, [hold]);
    assert_eq!(
        bench.count("privacy.restore_mark WHERE number = 2").await,
        1
    );
    bench.done().await;
}

/// The log does not know that a hold ended. It comes back, which is the safe side.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_that_ended_since_the_backup_is_live_again() {
    let (mut bench, hold) = held().await;
    bench.privacy.end_hold(hold, BY, "settled").await.unwrap();
    bench.privacy.watch().await.unwrap();
    assert_eq!(bench.alerts(), []);
    // The backup has it live.
    bench
        .run("UPDATE privacy.hold SET ended_at = NULL, ended_by = NULL, end_reason = NULL")
        .await;
    bench.restart_at(1).await;
    assert!(bench.privacy.restore(BY).await.unwrap().holds.is_empty());
    assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, HELD);
    bench.privacy.end_hold(hold, BY, "settled").await.unwrap();
    assert_eq!(bench.may_delete("acme.answers", Some(ANN)).await, Ok(()));

    // Or lacks it.
    go_back(&bench, "1 minute").await;
    bench.restart_at(2).await;
    assert_eq!(bench.privacy.restore(BY).await.unwrap().holds, [hold]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_app_that_was_only_off_or_lost_its_log_can_open_the_door() {
    let (mut bench, _) = held().await;
    bench
        .run("UPDATE privacy.restore_mark SET seen_at = now() - interval '7 hours'")
        .await;
    bench.restart_at(0).await;
    let shut = PrivacyAlert::DoorShut(ShutBecause::NotSeen);
    assert_eq!(bench.alerts(), [shut]);
    // Starting again does not open it.
    bench.restart_at(0).await;
    assert!(!bench.privacy.is_open().await);
    bench.privacy.not_restored(BY).await.unwrap();
    assert!(bench.privacy.is_open().await);

    bench.log.does(Storage::Fails);
    bench.restart_at(1).await;
    assert_eq!(
        bench.privacy.not_restored(BY).await.unwrap_err().code(),
        "privacy.log_unread"
    );
    let no_reason = bench.privacy.open_without_log(BY, " ").await.unwrap_err();
    assert_eq!(no_reason.code(), "privacy.reason_missing");
    bench
        .privacy
        .open_without_log(BY, "bucket lost")
        .await
        .unwrap();
    assert!(bench.privacy.is_open().await);
    let unread = Err("privacy.log_unread");
    assert_eq!(bench.may_delete("acme.answers", None).await, unread);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_entry_goes_when_no_backup_needs_it_and_is_not_missed() {
    let (bench, hold) = held().await;
    let log = &bench.privacy.settings().log;
    let mut body = log
        .open(&name(hold), &bench.log.files.lock().unwrap()[&name(hold)])
        .unwrap();
    for (days, left) in [(36, 1), (38, 0)] {
        let then = chrono::Utc::now() - chrono::Duration::days(days);
        body["written_at"] = serde_json::json!(then);
        bench.log.save(&name(hold), &log.seal(&name(hold), &body));
        bench
            .run(format!(
                "UPDATE privacy.hold SET logged_at = now() - interval '{days} days',
                     created_at = now() - interval '{days} days'"
            ))
            .await;
        // Every backup has a hold that old, so nothing writes it again.
        for _ in 0..2 {
            bench.privacy.watch().await.unwrap();
            assert_eq!(bench.log.names().len(), left);
        }
    }
    assert_eq!(bench.alerts(), []);
    bench.done().await;
}

#[cfg(feature = "axum")]
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_shut_door_answers_503_and_open_routes_go_on() {
    use axum::http::Request;
    use axum::routing::get;
    use axum::{middleware::from_fn_with_state, Router};
    use tower::ServiceExt;

    let (mut bench, _) = held().await;
    let ask = async |bench: &Bench, path: &str| {
        let door = from_fn_with_state(bench.privacy.clone(), crate::door);
        let app = Router::new()
            .route("/home", get(|| async { "home" }))
            .layer(door)
            .merge(Router::new().route("/unsubscribe", get(|| async { "done" })));
        let request = Request::get(path).body(String::new()).unwrap();
        let reply = app.oneshot(request).await.unwrap();
        let status = reply.status().as_u16();
        let body = axum::body::to_bytes(reply.into_body(), 1000).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    };
    assert_eq!(ask(&bench, "/home").await, (200, "home".into()));
    bench.restart_at(1).await;
    let (status, body) = ask(&bench, "/home").await;
    assert_eq!(status, 503);
    assert!(body.contains("\"privacy.restoring\""), "{body}");
    assert_eq!(ask(&bench, "/unsubscribe").await, (200, "done".into()));
    bench.privacy.restore(BY).await.unwrap();
    assert_eq!(ask(&bench, "/home").await.0, 200);
    bench.done().await;
}
