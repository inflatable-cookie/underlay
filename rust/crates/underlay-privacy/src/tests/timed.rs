//! Deleting what is older than its class allows, and nothing else.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use super::bench::{acme, answers, Bench, Storage, BY};
use super::{decided, owned};
use crate::{
    Held, Kind, LeadsTo, Limit, OldRows, OnDelete, Period, PrivacyAlert, RemoveOld, Table,
};

const ANN: Uuid = Uuid::from_u128(0xa1);

/// Run the schedule, and give the ID of the run that waits, if one does.
async fn run(bench: &Bench) -> Option<Uuid> {
    bench.privacy.run_schedule().await.unwrap();
    let waiting = bench.privacy.runs_to_confirm().await.unwrap();
    waiting.first().map(|run| run.id)
}

async fn confirm(bench: &Bench, run: Uuid) {
    bench.privacy.confirm_run(run, BY).await.unwrap();
}

/// Past the first dry run, with nothing old in the class yet.
async fn trusted() -> Bench {
    let bench = Bench::new().await;
    bench.privacy.run_schedule().await.unwrap();
    for waiting in bench.privacy.runs_to_confirm().await.unwrap() {
        confirm(&bench, waiting.id).await;
    }
    assert_eq!(run(&bench).await, None);
    bench.alerts();
    bench
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn kept_invoice_waits_for_younger_seat() {
    let invoice = Table::new("acme.invoice", LeadsTo::Nobody)
        .columns("id made_at", Kind::Plain)
        .counts_from("made_at");
    let seat = Table::new("acme.seat", LeadsTo::Person("person_id"))
        .columns("id invoice_id made_at", Kind::Plain)
        .columns("person_id", Kind::Person)
        .counts_from("made_at");
    let mut class = decided("acme.invoices", invoice);
    class.tables.push(seat);
    class.on_delete = OnDelete::Keep { reason: "law" };
    class.limit = Limit::After(Period::Days(30));
    let sql = "CREATE TABLE acme.invoice (id UUID PRIMARY KEY, made_at TIMESTAMPTZ);
        CREATE TABLE acme.seat (id UUID PRIMARY KEY, invoice_id UUID NOT NULL REFERENCES acme.invoice(id) ON DELETE RESTRICT, person_id UUID, made_at TIMESTAMPTZ);";
    let bench = Bench::with(acme(vec![class]), &[sql]).await;
    bench.privacy.run_schedule().await.unwrap();
    for waiting in bench.privacy.runs_to_confirm().await.unwrap() {
        confirm(&bench, waiting.id).await;
    }
    assert_eq!(run(&bench).await, None);
    bench.alerts();
    bench.run("INSERT INTO acme.invoice VALUES ('00000000-0000-0000-0000-000000000001', now() - interval '40 days');
        INSERT INTO acme.seat VALUES ('00000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000001', NULL, now() - interval '5 days');").await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.invoice").await, 1);
    assert_eq!(bench.count("acme.seat").await, 1);
    assert!(bench
        .alerts()
        .iter()
        .any(|alert| matches!(alert, PrivacyAlert::RowsLeft { blocked: 1, .. })));
    bench
        .run("UPDATE acme.seat SET made_at = now() - interval '31 days'")
        .await;
    for _ in 0..2 {
        assert_eq!(run(&bench).await, None);
    }
    assert_eq!(bench.count("acme.invoice").await, 0);
    assert_eq!(bench.count("acme.seat").await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_new_rule_only_counts_until_it_is_confirmed_and_is_used_once() {
    let bench = Bench::new().await;
    bench.answers(Some(ANN), 60, 31).await;
    bench.answers(Some(ANN), 340, 29).await;
    let dry = run(&bench).await.unwrap();
    let class = "acme.answers";
    let alert = PrivacyAlert::RunNeedsConfirming { run: dry, class };
    assert!(bench.alerts().contains(&alert));
    assert_eq!(bench.count("acme.answer").await, 400);
    let waiting = &bench.privacy.runs_to_confirm().await.unwrap()[0];
    assert!(waiting.dry_run);
    assert_eq!((waiting.total, waiting.found), (400, 60));

    // Another day passes, and it still only counts.
    let dry = run(&bench).await.unwrap();
    assert_eq!(bench.count("acme.answer").await, 400);
    for waiting in bench.privacy.runs_to_confirm().await.unwrap() {
        confirm(&bench, waiting.id).await;
    }
    confirm(&bench, dry).await;
    // More became old since. Only what was counted may go.
    bench.answers(Some(ANN), 50, 40).await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 390);
    let audited = "acme.audit_log WHERE action = 'privacy.run_confirmed'
        AND details ->> 'class' = 'acme.answers'";
    assert_eq!(bench.count(audited).await, 1);

    // The rule is trusted now, but 50 of 390 is too many, and the run is used.
    assert!(run(&bench).await.is_some());
    assert_eq!(bench.count("acme.answer").await, 390);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_wrong_period_in_a_class_of_400_deletes_nothing() {
    let mut bench = trusted().await;
    bench.answers(Some(ANN), 400, 10).await;
    assert_eq!(run(&bench).await, None);
    // Someone writes 3 days for 30.
    let settings = bench.settings(0);
    bench
        .restart(acme(vec![answers(3)]), settings)
        .await
        .unwrap();
    for _ in 0..3 {
        assert!(run(&bench).await.is_some());
    }
    assert_eq!(bench.count("acme.answer").await, 400);
    // Put right again, it needs nobody.
    let settings = bench.settings(0);
    bench
        .restart(acme(vec![answers(30)]), settings)
        .await
        .unwrap();
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 400);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn more_than_20_rows_and_a_tenth_of_the_class_waits_for_someone() {
    // Old rows, all rows, and whether they go at once.
    for (old, all, goes) in [(20, 20, true), (21, 210, true), (21, 209, false)] {
        let bench = trusted().await;
        bench.answers(Some(ANN), old, 31).await;
        bench.answers(Some(ANN), all - old, 1).await;
        let waits = run(&bench).await;
        let left = if goes { all - old } else { all };
        assert_eq!(
            bench.count("acme.answer").await,
            i64::from(left),
            "{old} of {all}"
        );
        assert_eq!(waits.is_none(), goes);
        if let Some(waits) = waits {
            confirm(&bench, waits).await;
            assert_eq!(run(&bench).await, None);
            assert_eq!(bench.count("acme.answer").await, i64::from(all - old));
        }
        bench.done().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn only_strictly_older_rows_with_a_date_go_and_the_rest_is_reported() {
    let bench = trusted().await;
    bench.answers(Some(ANN), 1, 31).await;
    bench
        .run(
            "INSERT INTO acme.answer (words, written_at) VALUES
                 ('later', now() - interval '30 days' + interval '1 minute'),
                 ('before', now() - interval '30 days' - interval '1 minute'),
                 ('undated', NULL), ('ahead', now() + interval '1 day')",
        )
        .await;
    assert_eq!(run(&bench).await, None);
    let left = "acme.answer WHERE words IN ('later', 'undated', 'ahead')";
    assert_eq!(bench.count("acme.answer").await, 3);
    assert_eq!(bench.count(left).await, 3);
    let class = "acme.answers";
    let alert = PrivacyAlert::RowsLeft {
        class,
        undated: 1,
        blocked: 0,
    };
    assert_eq!(bench.alerts(), [alert]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_another_needs_stays_until_both_are_old() {
    let bench = trusted().await;
    let answer = |id: u8, days: u8, on: &str| {
        format!(
            "INSERT INTO acme.answer (id, written_at, reply_to)
             VALUES ('00000000-0000-0000-0000-0000000000{id:02}',
                 now() - interval '{days} days', {on});"
        )
    };
    let first = "'00000000-0000-0000-0000-000000000001'";
    bench
        .run(answer(1, 40, "NULL") + &answer(2, 5, first))
        .await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 2);
    let class = "acme.answers";
    let alert = PrivacyAlert::RowsLeft {
        class,
        undated: 0,
        blocked: 1,
    };
    assert_eq!(bench.alerts(), [alert]);
    bench
        .run("UPDATE acme.answer SET written_at = written_at - interval '30 days'")
        .await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn rows_that_hang_on_an_old_one_go_with_it_and_so_do_the_files() {
    let bench = trusted().await;
    bench
        .run(
            "WITH old AS (INSERT INTO acme.answer (written_at, file_key)
                 VALUES (now() - interval '40 days', 'one') RETURNING id)
             INSERT INTO acme.mark (answer_id, file_key)
             SELECT id, key FROM old, unnest(ARRAY['two', 'three', NULL]) AS key;
             WITH new AS (INSERT INTO acme.answer (written_at) VALUES (now()) RETURNING id)
             INSERT INTO acme.mark (answer_id, file_key) SELECT id, 'three' FROM new",
        )
        .await;
    for name in ["one", "two", "three"] {
        bench.files.save(name, b"x");
    }
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 1);
    assert_eq!(bench.count("acme.mark").await, 1);
    assert_eq!(bench.count("privacy.file_removal").await, 3);
    bench
        .run("UPDATE privacy.file_removal SET created_at = now() - interval '1 day'")
        .await;
    bench.privacy.watch().await.unwrap();
    // A row that stays names the third.
    assert_eq!(bench.files.names(), ["three"]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn held_rows_stay_and_go_at_the_next_run_after_the_hold_ends() {
    let bench = trusted().await;
    bench.answers(Some(ANN), 2, 40).await;
    bench.answers(Some(BY), 3, 40).await;
    bench.answers(None, 4, 40).await;
    let hold = bench.hold("acme.answers", Some(ANN)).await.unwrap().id;
    assert_eq!(run(&bench).await, None);
    let theirs = format!("acme.answer WHERE person_id = '{ANN}'");
    assert_eq!(bench.count(&theirs).await, 2);
    // One that names nobody might be theirs.
    assert_eq!(bench.count("acme.answer WHERE person_id IS NULL").await, 4);
    assert_eq!(bench.count("acme.answer").await, 6);
    let counted = "privacy.schedule_run WHERE found = 9 AND held = 6 AND deleted = 3";
    assert_eq!(bench.count(counted).await, 1);
    bench.privacy.end_hold(hold, BY, "settled").await.unwrap();
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 0);
    bench.done().await;
}

/// A crash leaves an unfinished run, with whole batches deleted.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_crash_is_carried_on_within_its_count_and_sees_a_new_hold() {
    let bench = trusted().await;
    bench.answers(Some(ANN), 1200, 40).await;
    let dry = run(&bench).await.unwrap();
    confirm(&bench, dry).await;
    // The third batch fails, as if the app had stopped.
    bench
        .run("ALTER TABLE privacy.schedule_run ADD CONSTRAINT stop CHECK (deleted < 1200)")
        .await;
    bench.privacy.run_schedule().await.unwrap();
    let class = "acme.answers";
    assert!(bench.alerts().contains(&PrivacyAlert::RunFailed { class }));
    assert_eq!(bench.count("acme.answer").await, 200);
    let unfinished = "privacy.schedule_run WHERE finished_at IS NULL AND deleted = 1000";
    assert_eq!(bench.count(unfinished).await, 1);
    bench
        .run("ALTER TABLE privacy.schedule_run DROP CONSTRAINT stop")
        .await;

    let hold = bench.hold("acme.answers", Some(ANN)).await.unwrap().id;
    bench.answers(Some(BY), 250, 40).await;
    assert_eq!(run(&bench).await, None);
    // 200 were left of the 1200 it may delete.
    assert_eq!(bench.count("acme.answer").await, 250);
    let theirs = format!("acme.answer WHERE person_id = '{ANN}'");
    assert_eq!(bench.count(&theirs).await, 200);
    let done = "privacy.schedule_run WHERE result = 'done' AND deleted = 1200";
    assert_eq!(bench.count(done).await, 1);
    bench.privacy.end_hold(hold, BY, "settled").await.unwrap();
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_unfinished_run_of_another_rule_fails_and_the_new_rule_only_counts() {
    let mut bench = trusted().await;
    bench.answers(Some(ANN), 5, 40).await;
    bench
        .run(
            "INSERT INTO privacy.schedule_run (class, rule, cutoff, dry_run, started_at, found)
             VALUES ('acme.answers', 'After(Days(1))', now(), FALSE, now(), 5)",
        )
        .await;
    let settings = bench.settings(0);
    bench
        .restart(acme(vec![answers(7)]), settings)
        .await
        .unwrap();
    assert!(run(&bench).await.is_some());
    assert_eq!(bench.count("acme.answer").await, 5);
    assert_eq!(
        bench
            .count("privacy.schedule_run WHERE result = 'failed'")
            .await,
        1
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn two_schedules_at_once_delete_no_more_than_was_counted() {
    let bench = trusted().await;
    bench.answers(Some(ANN), 1300, 40).await;
    let dry = run(&bench).await.unwrap();
    confirm(&bench, dry).await;
    bench.answers(Some(ANN), 300, 40).await;
    let (one, two) = tokio::join!(bench.privacy.run_schedule(), bench.privacy.run_schedule());
    one.unwrap();
    two.unwrap();
    let failed = |alert: &PrivacyAlert| matches!(alert, PrivacyAlert::RunFailed { .. });
    assert!(!bench.alerts().iter().any(failed));
    assert_eq!(bench.count("acme.answer").await, 300);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_run_that_does_not_wait_cannot_be_confirmed() {
    let bench = trusted().await;
    bench.answers(Some(ANN), 1, 40).await;
    assert_eq!(run(&bench).await, None);
    let real: Uuid = sqlx::query_scalar("SELECT id FROM privacy.schedule_run WHERE deleted = 1")
        .fetch_one(bench.pool())
        .await
        .unwrap();
    let error = bench.privacy.confirm_run(real, BY).await.unwrap_err();
    assert_eq!(error.code(), "privacy.not_confirmable");
    let error = bench.privacy.confirm_run(BY, BY).await.unwrap_err();
    assert_eq!(error.code(), "privacy.not_found");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_schedule_that_has_stopped_is_noticed() {
    let bench = trusted().await;
    let class = "acme.answers";
    let ran = async |bench: &Bench, ago: &str| {
        let sql = format!(
            "UPDATE privacy.schedule_run SET started_at = now() - interval '{ago}',
                 finished_at = now() - interval '{ago}'"
        );
        bench.run(sql).await;
        bench.privacy.watch().await.unwrap();
    };
    ran(&bench, "47 hours").await;
    assert_eq!(bench.alerts(), []);
    ran(&bench, "49 hours").await;
    assert!(bench.alerts().contains(&PrivacyAlert::NotRunning { class }));
    // It may never have run at all. Then it counts from when it was first seen, so one
    // added long after the first start gets its 2 days.
    let bench2 = Bench::new().await;
    bench2
        .run("UPDATE privacy.restore_mark SET created_at = now() - interval '9 days'")
        .await;
    bench2.privacy.watch().await.unwrap();
    assert_eq!(bench2.alerts(), []);
    // Another class runs all the time, and says nothing about this one.
    bench2
        .run(
            "UPDATE privacy.restore_mark SET timed_since =
                 jsonb_build_object('acme.answers', now() - interval '3 days');
             INSERT INTO privacy.schedule_run (class, rule, cutoff, dry_run, started_at,
                 finished_at, result)
             VALUES ('acme.other', 'x', now(), FALSE, now(), now(), 'done')",
        )
        .await;
    bench2.privacy.watch().await.unwrap();
    assert_eq!(bench2.alerts(), [PrivacyAlert::NotRunning { class }]);
    // Storage failing does not hide it, or the other way round.
    bench2.log.does(Storage::Fails);
    bench2.privacy.watch().await.unwrap_err();
    assert_eq!(bench2.alerts(), [PrivacyAlert::LogUnread]);
    bench.done().await;
    bench2.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn nothing_runs_while_the_register_differs() {
    let bench = trusted().await;
    bench.run("ALTER TABLE acme.answer ADD phone TEXT").await;
    let error = bench.privacy.run_schedule().await.unwrap_err();
    assert_eq!(error.code(), "privacy.paused");
    assert!(matches!(
        bench.alerts()[..],
        [PrivacyAlert::RegisterDiffers(_)]
    ));
    bench.done().await;
}

/// Deletes for everyone at once, so for nobody while anyone is held.
struct Own;

#[async_trait]
impl RemoveOld for Own {
    async fn count(
        &self,
        conn: &mut PgConnection,
        _: DateTime<Utc>,
        held: &Held,
    ) -> Result<OldRows, sqlx::Error> {
        let total = sqlx::query_scalar("SELECT count(*) FROM acme.note")
            .fetch_one(conn)
            .await?;
        let free = *held == Held::People(Vec::new());
        Ok(OldRows {
            total,
            found: total,
            held: if free { 0 } else { total },
            ..OldRows::default()
        })
    }

    async fn remove(
        &self,
        conn: &mut PgConnection,
        _: DateTime<Utc>,
        held: &Held,
        at_most: i64,
    ) -> Result<i64, sqlx::Error> {
        assert!(*held == Held::People(Vec::new()), "nothing was left");
        let done =
            sqlx::query("DELETE FROM acme.note WHERE id IN (SELECT id FROM acme.note LIMIT $1)")
                .bind(at_most)
                .execute(conn)
                .await?;
        Ok(i64::try_from(done.rows_affected()).unwrap())
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_class_may_bring_its_own_code_or_be_left_to_an_older_job() {
    let sql = "CREATE TABLE acme.note (id UUID DEFAULT gen_random_uuid(), person_id UUID,
        at TIMESTAMPTZ DEFAULT now() - interval '9 days');
        INSERT INTO acme.note (person_id) SELECT gen_random_uuid() FROM generate_series(1, 5);";
    let mut class = decided("acme.notes", owned("acme.note"));
    class.tables[0] = owned("acme.note")
        .columns("at", crate::Kind::Plain)
        .counts_from("at");
    class.limit = Limit::After(Period::Days(3));
    class.hold = crate::CanHold::Yes;
    let mut bench = Bench::with(acme(vec![class.clone()]), &[sql]).await;

    let mut settings = bench.settings(0);
    settings.deleted_elsewhere = vec!["acme.notes"];
    bench
        .restart(acme(vec![class.clone()]), settings)
        .await
        .unwrap();
    bench.privacy.run_schedule().await.unwrap();
    assert_eq!(
        bench
            .count("privacy.schedule_run WHERE class = 'acme.notes'")
            .await,
        0
    );

    let mut settings = bench.settings(0);
    settings.own_code = BTreeMap::from([("acme.notes", Arc::new(Own) as Arc<dyn RemoveOld>)]);
    bench.restart(acme(vec![class]), settings).await.unwrap();
    let hold = bench.hold("acme.notes", None).await.unwrap().id;
    bench.privacy.run_schedule().await.unwrap();
    for waiting in bench.privacy.runs_to_confirm().await.unwrap() {
        confirm(&bench, waiting.id).await;
    }
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.note").await, 5);
    bench.privacy.end_hold(hold, BY, "settled").await.unwrap();
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.note").await, 0);
    bench.done().await;
}

/// Holds, deletes, the schedule and files, all at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn everything_at_once_ends_with_no_deadlock_and_no_held_row_lost() {
    let bench = trusted().await;
    for n in 0..8 {
        bench.answers(Some(Uuid::from_u128(n)), 100, 40).await;
    }
    bench
        .run("UPDATE acme.answer SET file_key = id::text")
        .await;
    let dry = run(&bench).await.unwrap();
    confirm(&bench, dry).await;
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..8 {
        let privacy = bench.privacy.clone();
        tasks.spawn(async move {
            match n % 4 {
                0 => {
                    let new = super::bench::new_hold("acme.answers", Some(Uuid::from_u128(n)));
                    match privacy.place_hold(new).await {
                        Ok(placed) => Some((n, placed.rows)),
                        Err(error) => {
                            assert_eq!(error.code(), "privacy.covers_nothing");
                            None
                        }
                    }
                }
                1 => {
                    privacy.run_schedule().await.unwrap();
                    None
                }
                2 => {
                    privacy.watch().await.unwrap();
                    None
                }
                _ => {
                    // An app's own delete, with its file.
                    let mut tx = privacy.pool().begin().await.unwrap();
                    let person = Uuid::from_u128(n);
                    crate::DeleteGuard::may_delete(&privacy, &mut tx, "acme.answers", Some(person))
                        .await
                        .unwrap();
                    let gone: Vec<String> = sqlx::query_scalar(
                        "DELETE FROM acme.answer WHERE id IN (SELECT id FROM acme.answer
                             WHERE person_id = $1 ORDER BY id FOR UPDATE) RETURNING file_key",
                    )
                    .bind(person)
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap();
                    for key in gone {
                        crate::drop_file(&mut tx, "files", &key).await.unwrap();
                    }
                    tx.commit().await.unwrap();
                    None
                }
            }
        });
    }
    while let Some(done) = tasks.join_next().await {
        if let Some((person, rows)) = done.unwrap() {
            let theirs = format!(
                "acme.answer WHERE person_id = '{}'",
                Uuid::from_u128(person)
            );
            assert_eq!(bench.count(&theirs).await, rows);
        }
    }
    let failed = bench.alerts().into_iter();
    assert_eq!(
        failed
            .filter(|a| matches!(a, PrivacyAlert::RunFailed { .. }))
            .count(),
        0
    );
    let left = bench.count("acme.answer").await;
    assert_eq!(bench.count("privacy.file_removal").await, 800 - left);
    bench.done().await;
}
