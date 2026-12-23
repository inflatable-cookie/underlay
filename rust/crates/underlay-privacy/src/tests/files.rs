//! A file is never deleted while a row names it, and never left when none does.

use std::time::Duration;

use super::bench::{Bench, Storage};
use crate::{drop_file, name_file, PrivacyAlert};

const NAMED: &str = "INSERT INTO acme.answer (file_key) VALUES ('a')";
const WAITS: &str = "privacy.file_removal";
const GOING: &str = "privacy.file_removal WHERE removing_at IS NOT NULL";

/// One file, named by nothing, whose settling time is over.
async fn dropped() -> Bench {
    let bench = Bench::new().await;
    bench.files.save("a", b"words");
    drop_it(&bench).await;
    settle(&bench).await;
    bench
}

async fn drop_it(bench: &Bench) {
    let mut tx = bench.pool().begin().await.unwrap();
    drop_file(&mut tx, "files", "a").await.unwrap();
    tx.commit().await.unwrap();
}

async fn settle(bench: &Bench) {
    bench
        .run("UPDATE privacy.file_removal SET created_at = now() - interval '61 minutes'")
        .await;
}

async fn try_to_name(bench: &Bench) -> Result<(), &'static str> {
    let mut tx = bench.pool().begin().await.unwrap();
    let named = name_file(&mut tx, "files", "a").await;
    named.map_err(|error| error.code())?;
    sqlx::query(NAMED).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    Ok(())
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_file_goes_once_nothing_names_it_and_the_settling_time_is_over() {
    let bench = Bench::new().await;
    bench.files.save("a", b"words");
    drop_it(&bench).await;
    bench.privacy.remove_files().await.unwrap();
    assert_eq!(bench.files.names(), ["a"], "it has not settled");
    settle(&bench).await;
    // Dropped again, so the time starts again.
    drop_it(&bench).await;
    bench.privacy.remove_files().await.unwrap();
    assert_eq!(bench.files.names(), ["a"]);
    settle(&bench).await;
    bench.privacy.remove_files().await.unwrap();
    assert!(bench.files.names().is_empty());
    assert_eq!(bench.count(WAITS).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_file_that_any_row_names_stays() {
    for table in ["answer", "mark"] {
        let bench = dropped().await;
        bench.run(NAMED).await;
        if table == "mark" {
            bench
                .run(
                    "UPDATE acme.answer SET file_key = NULL;
                     INSERT INTO acme.mark (answer_id, file_key) SELECT id, 'a' FROM acme.answer",
                )
                .await;
        }
        bench.privacy.remove_files().await.unwrap();
        assert_eq!(bench.files.names(), ["a"], "{table}");
        assert_eq!(bench.count(WAITS).await, 0);
        // The last row that names it queues it again.
        drop_it(&bench).await;
        bench
            .run("DELETE FROM acme.mark; DELETE FROM acme.answer")
            .await;
        settle(&bench).await;
        bench.privacy.remove_files().await.unwrap();
        assert!(bench.files.names().is_empty());
        bench.done().await;
    }
}

/// A row is being saved while the job looks.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_saved_while_the_job_looks_is_seen_or_refused() {
    let bench = dropped().await;
    let mut naming = bench.pool().begin().await.unwrap();
    name_file(&mut naming, "files", "a").await.unwrap();
    let job = {
        let privacy = bench.privacy.clone();
        tokio::spawn(async move { privacy.remove_files().await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!job.is_finished());
    sqlx::query(NAMED).execute(&mut *naming).await.unwrap();
    naming.commit().await.unwrap();
    job.await.unwrap().unwrap();
    assert_eq!(bench.files.names(), ["a"]);

    bench.run("DELETE FROM acme.answer").await;
    drop_it(&bench).await;
    settle(&bench).await;
    bench.files.does(Storage::Fails);
    bench.privacy.remove_files().await.unwrap();
    // Storage may have been called, so the file can never be named again.
    assert_eq!(try_to_name(&bench).await, Err("privacy.file_going"));
    // Nor does dropping it again start over.
    drop_it(&bench).await;
    assert_eq!(bench.count(GOING).await, 1);
    bench.done().await;
}

/// The job has the lock first.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_saved_after_the_job_looked_is_refused() {
    let bench = dropped().await;
    let mut job = bench.pool().begin().await.unwrap();
    let locks = (0..256).map(|n| format!("privacy.file:{n}"));
    let locks: Vec<_> = locks.collect();
    let locks: Vec<_> = locks.iter().map(String::as_str).collect();
    underlay_db::lock_named(&mut job, &locks, underlay_db::LockSide::Alone)
        .await
        .unwrap();
    let going = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        sqlx::query("UPDATE privacy.file_removal SET removing_at = now()")
            .execute(&mut *job)
            .await
            .unwrap();
        job.commit().await.unwrap();
    };
    let (named, ()) = tokio::join!(try_to_name(&bench), going);
    assert_eq!(named, Err("privacy.file_going"));
    bench.done().await;
}

/// Each is also a crash on one side of the call: `Fails` before it, and
/// `LosesAnswers` after it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_file_storage_did_not_delete_is_tried_again_and_alerts_after_five_tries() {
    for storage in [Storage::Fails, Storage::Hangs, Storage::LosesAnswers] {
        let bench = dropped().await;
        bench.files.does(storage);
        for _ in 0..4 {
            bench.privacy.remove_files().await.unwrap();
        }
        assert_eq!(bench.count(GOING).await, 1);
        assert_eq!(bench.alerts(), []);
        bench.privacy.remove_files().await.unwrap();
        let store = "files".to_owned();
        assert_eq!(bench.alerts(), [PrivacyAlert::FileNotDeleted { store }]);
        bench.files.does(Storage::Works);
        bench.privacy.remove_files().await.unwrap();
        assert!(bench.files.names().is_empty());
        assert_eq!(bench.count(WAITS).await, 0);
        bench.done().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn no_file_goes_while_the_register_differs_or_the_door_is_shut() {
    for (sql, code) in [
        (
            "ALTER TABLE acme.answer ADD photo_key TEXT",
            "privacy.paused",
        ),
        (
            "UPDATE privacy.restore_mark SET shut_at = now()",
            "privacy.restoring",
        ),
    ] {
        let bench = dropped().await;
        bench.run(sql).await;
        let error = bench.privacy.remove_files().await.unwrap_err();
        assert_eq!(error.code(), code);
        assert_eq!(bench.files.names(), ["a"]);
        bench.done().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn naming_and_dropping_need_a_transaction() {
    let bench = Bench::new().await;
    let mut conn = bench.pool().acquire().await.unwrap();
    let named = name_file(&mut conn, "files", "a").await.unwrap_err();
    let dropped = drop_file(&mut conn, "files", "a").await.unwrap_err();
    assert_eq!(named.code(), "privacy.wrong_isolation");
    assert_eq!(dropped.code(), "privacy.wrong_isolation");
    drop(conn);
    bench.done().await;
}
