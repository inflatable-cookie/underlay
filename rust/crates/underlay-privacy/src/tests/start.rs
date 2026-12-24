//! What happens when the app starts on a database its register does not match.

use super::bench::{acme as product, Bench};
use super::{database, decided, findings, owned, run, underlay, PRIVACY_SQL};
use crate::{PrivacyAlert, Problem, Register, SchemaCheckError, StartError};

const ACME: &str = "
    CREATE TABLE acme.answer (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID);";

fn acme(class: &'static str) -> Register {
    product(vec![decided(class, owned("acme.answer"))])
}

/// Start, and check that it alerts exactly when it pauses.
async fn start(bench: &mut Bench, register: Register) -> Vec<(String, Problem)> {
    let settings = bench.settings(0);
    bench.restart(register, settings).await.unwrap();
    let paused = bench.privacy.paused_by().to_vec();
    let raised = bench.alerts();
    if paused.is_empty() {
        assert!(raised.is_empty());
    } else {
        assert_eq!(raised, [PrivacyAlert::RegisterDiffers(paused.clone())]);
    }
    paused.into_iter().map(|f| (f.at, f.problem)).collect()
}

/// Rolling back leaves a newer schema than the build knows.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_previous_build_starts_and_works_on_a_newer_schema_but_pauses() {
    let mut bench = Bench::with(acme("answers"), &[ACME]).await;
    assert_eq!(start(&mut bench, acme("answers")).await, []);

    run(
        bench.pool(),
        "ALTER TABLE acme.answer ADD COLUMN phone TEXT;
         ALTER TABLE privacy.request ADD COLUMN later TEXT;
         CREATE TABLE acme.later (id UUID)",
    )
    .await;
    let not_listed = |at: &str| (at.to_owned(), Problem::NotListed);
    assert_eq!(
        start(&mut bench, acme("answers")).await,
        [
            not_listed("acme.answer.phone"),
            not_listed("acme.later"),
            not_listed("privacy.request.later"),
        ]
    );
    // It goes on using the tables it knows.
    run(
        bench.pool(),
        "INSERT INTO acme.answer (person_id) VALUES (gen_random_uuid());
         INSERT INTO privacy.request (kind, person_id, asked_by, received_at, due_at)
         VALUES ('export', gen_random_uuid(), 'person', now(), now())",
    )
    .await;

    // The next build knows them, and is not paused.
    run(
        bench.pool(),
        "ALTER TABLE acme.answer DROP COLUMN phone;
         ALTER TABLE privacy.request DROP COLUMN later;
         DROP TABLE acme.later",
    )
    .await;
    assert_eq!(start(&mut bench, acme("answers")).await, []);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_live_hold_or_unfinished_step_for_an_unknown_class_pauses_until_it_is_renamed() {
    let mut bench = Bench::with(acme("answers"), &[ACME]).await;
    run(
        bench.pool(),
        "INSERT INTO privacy.hold
             (class, tables, scope, reason, review_on, placed_by, placed_at)
         VALUES ('secret case', '{}', 'class', 'dispute', now(), gen_random_uuid(), now());
         WITH asked AS (
             INSERT INTO privacy.request (kind, person_id, asked_by, received_at, due_at)
             VALUES ('deletion', gen_random_uuid(), 'person', now(), now()) RETURNING id
         )
         INSERT INTO privacy.step (request_id, class) SELECT id, 'old step' FROM asked",
    )
    .await;
    // The names are what a row holds, so they are not repeated.
    let unknown = |at: &str| (at.to_owned(), Problem::UnknownClass);
    assert_eq!(
        start(&mut bench, acme("answers")).await,
        [unknown("privacy.hold.class"), unknown("privacy.step.class")]
    );
    let renamed = acme("answers")
        .renamed("answers", "secret case")
        .renamed("answers", "old step");
    assert_eq!(start(&mut bench, renamed).await, []);

    // An ended hold and a finished step hold nothing up.
    run(
        bench.pool(),
        "UPDATE privacy.hold
         SET ended_by = placed_by, ended_at = now(), end_reason = 'settled';
         UPDATE privacy.step SET state = 'done', action = 'nothing', counts = '{}',
             register_hash = '\\x01', cleared_at = now(), done_at = now()",
    )
    .await;
    assert_eq!(start(&mut bench, acme("answers")).await, []);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn it_does_not_start_without_the_migrations_or_with_a_bad_setting() {
    let mut bench = Bench::with(acme("answers"), &[ACME]).await;
    let mut starts = async |change: fn(&mut crate::PrivacySettings)| {
        let mut settings = bench.settings(0);
        change(&mut settings);
        bench.restart(acme("answers"), settings).await
    };
    starts(|_| {}).await.unwrap();
    for change in [
        (|s| s.settling = std::time::Duration::ZERO) as fn(&mut crate::PrivacySettings),
        |s| s.oldest_backup_days = 0,
        // Proof is kept for 72 months, and must outlive the log.
        |s| s.oldest_backup_days = 72 * 28 - 7,
        |s| s.deleted_elsewhere = vec!["acme.unknown"],
        // It has no period, so no schedule would ever delete it.
        |s| s.deleted_elsewhere = vec!["answers"],
        // A month is all the law gives.
        |s| s.exports.reply_within_days = 31,
        |s| s.exports.reply_within_days = 0,
        |s| drop(s.stores.remove(crate::EXPORTS)),
    ] {
        let error = starts(change).await.unwrap_err();
        assert!(matches!(error, StartError::Settings(_)), "{error}");
    }
    let log = bench.log.clone();
    assert!(crate::OutsideLog::new(log.clone(), &[]).is_err());
    assert!(crate::OutsideLog::new(log, &[&[1; 32], &[2; 31]]).is_err());

    bench
        .run("ALTER TABLE privacy.restore_mark DROP COLUMN shut_at")
        .await;
    let settings = bench.settings(0);
    let error = bench.restart(acme("answers"), settings).await.unwrap_err();
    assert!(
        matches!(error, StartError::Schema(SchemaCheckError::Missing(_))),
        "{error}"
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn it_does_not_start_without_a_store_that_a_column_names() {
    let mut bench = Bench::new().await;
    let mut settings = bench.settings(0);
    settings.stores.clear();
    let register = bench.privacy.register().clone();
    let error = bench.restart(register, settings).await.unwrap_err();
    assert!(matches!(error, StartError::Settings(_)), "{error}");
    bench.done().await;
}

/// A build whose database lacks whole parts still gets an answer.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_part_whose_tables_are_missing_is_named_once_for_each_table() {
    let db = database(&[PRIVACY_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    let found = findings(&mut conn, &Register::new(underlay())).await;
    assert!(found.contains(&("auth.users".to_owned(), Problem::Gone)));
    assert!(found.iter().all(|(_, problem)| *problem == Problem::Gone));
    drop(conn);
    db.cleanup().await.unwrap();
}
