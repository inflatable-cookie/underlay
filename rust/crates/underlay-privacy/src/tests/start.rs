//! What happens when the app starts on a database its register does not match.

use std::sync::Mutex;

use super::{database, decided, findings, owned, run, underlay};
use crate::{
    parts, AlertSink, Period, Privacy, PrivacyAlert, Problem, Register, SchemaCheckError, Tables,
    PRIVACY_TABLES_SQL,
};

#[derive(Default)]
struct Alerts(Mutex<Vec<PrivacyAlert>>);

impl AlertSink for Alerts {
    fn raise(&self, alert: PrivacyAlert) {
        self.0.lock().unwrap().push(alert);
    }
}

const ACME: &str = "CREATE SCHEMA acme;
    CREATE TABLE acme.answer (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID);";

fn acme(class: &'static str) -> Register {
    Register::new(vec![
        parts::privacy(Period::Months(72)),
        Tables {
            part: "acme",
            classes: vec![decided(class, owned("acme.answer"))],
            ..Tables::default()
        },
    ])
}

/// Start, and check that it alerts exactly when it pauses.
async fn start(conn: &mut sqlx::PgConnection, register: Register) -> Vec<(String, Problem)> {
    let alerts = Alerts::default();
    let privacy = Privacy::start(conn, register, &alerts).await.unwrap();
    let paused = privacy.paused_by().to_vec();
    let raised = alerts.0.into_inner().unwrap();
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
    let db = database(&[ACME, PRIVACY_TABLES_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    assert_eq!(start(&mut conn, acme("answers")).await, []);

    run(
        db.pool(),
        "ALTER TABLE acme.answer ADD COLUMN phone TEXT;
         ALTER TABLE privacy.request ADD COLUMN later TEXT;
         CREATE TABLE acme.later (id UUID)",
    )
    .await;
    let not_listed = |at: &str| (at.to_owned(), Problem::NotListed);
    assert_eq!(
        start(&mut conn, acme("answers")).await,
        [
            not_listed("acme.answer.phone"),
            not_listed("acme.later"),
            not_listed("privacy.request.later"),
        ]
    );
    // It goes on using the tables it knows.
    run(
        db.pool(),
        "INSERT INTO acme.answer (person_id) VALUES (gen_random_uuid());
         INSERT INTO privacy.request (kind, person_id, asked_by, received_at, due_at)
         VALUES ('export', gen_random_uuid(), 'person', now(), now())",
    )
    .await;

    // The next build knows them, and is not paused.
    run(
        db.pool(),
        "ALTER TABLE acme.answer DROP COLUMN phone;
         ALTER TABLE privacy.request DROP COLUMN later;
         DROP TABLE acme.later",
    )
    .await;
    assert_eq!(start(&mut conn, acme("answers")).await, []);
    drop(conn);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_live_hold_or_unfinished_step_for_an_unknown_class_pauses_until_it_is_renamed() {
    let db = database(&[ACME, PRIVACY_TABLES_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    run(
        db.pool(),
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
        start(&mut conn, acme("answers")).await,
        [unknown("privacy.hold.class"), unknown("privacy.step.class")]
    );
    let renamed = acme("answers")
        .renamed("answers", "secret case")
        .renamed("answers", "old step");
    assert_eq!(start(&mut conn, renamed).await, []);

    // An ended hold and a finished step hold nothing up.
    run(
        db.pool(),
        "UPDATE privacy.hold
         SET ended_by = placed_by, ended_at = now(), end_reason = 'settled';
         UPDATE privacy.step SET state = 'done', action = 'nothing', counts = '{}',
             register_hash = '\\x01', cleared_at = now(), done_at = now()",
    )
    .await;
    assert_eq!(start(&mut conn, acme("answers")).await, []);
    drop(conn);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn it_does_not_start_without_the_migration() {
    let db = database(&[ACME]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    let error = Privacy::start(&mut conn, acme("answers"), &Alerts::default())
        .await
        .unwrap_err();
    assert!(matches!(error, SchemaCheckError::Missing(_)), "{error}");
    drop(conn);
    db.cleanup().await.unwrap();
}

/// A build whose database lacks whole parts still gets an answer.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_part_whose_tables_are_missing_is_named_once_for_each_table() {
    let db = database(&[PRIVACY_TABLES_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    let found = findings(&mut conn, &Register::new(underlay())).await;
    assert!(found.contains(&("auth.users".to_owned(), Problem::Gone)));
    assert!(found.iter().all(|(_, problem)| *problem == Problem::Gone));
    drop(conn);
    db.cleanup().await.unwrap();
}
