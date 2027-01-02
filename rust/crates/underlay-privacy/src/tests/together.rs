//! What goes with an old row, and a hold on any part of it.

use uuid::Uuid;

use super::bench::{acme, answer, answers, Bench, BY};
use super::{decided, owned};
use crate::{
    CanHold, Class, Kind, LeadsTo, Limit, OnBlank, OnDelete, Period, PrivacyAlert, Register, Table,
};

const ANN: Uuid = Uuid::from_u128(0xa1);
const BOB: Uuid = Uuid::from_u128(0xb0b);

/// Notes hang on an answer, tags on a note, with or without a key, and stamps on a tag.
fn tables(tag_key: &str) -> String {
    format!(
        "CREATE TABLE acme.answer (
             id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID,
             written_at TIMESTAMPTZ, reply_to UUID REFERENCES acme.answer (id), words TEXT,
             file_key TEXT, photo_key TEXT);
         CREATE TABLE acme.note (id UUID PRIMARY KEY, person_id UUID,
             answer_id UUID REFERENCES acme.answer (id));
         CREATE TABLE acme.tag (id UUID PRIMARY KEY, note_id UUID {tag_key});
         CREATE TABLE acme.stamp (id UUID PRIMARY KEY, tag_id UUID REFERENCES acme.tag (id));"
    )
}

fn on(table: &'static str, key: &'static str, parent: &'static str) -> Table {
    Table::new(table, LeadsTo::Row { key, table: parent })
        .columns("id", Kind::Plain)
        .columns(key, Kind::Plain)
}

fn with(name: &'static str, parent: &'static str, table: Table) -> Class {
    let mut class = decided(name, table);
    class.limit = Limit::WithRow(parent);
    class.hold = CanHold::Yes;
    class
}

fn blanked_answer() -> Table {
    let mut answer = answer();
    for column in &mut answer.columns {
        if !matches!(column.kind, Kind::Plain) {
            column.on_blank = Some(OnBlank::Cleared);
        }
    }
    answer
}

fn classes() -> Vec<Class> {
    let mut old = answers(30);
    // Someone else's note can hang on a row that a request only blanks.
    old.on_delete = OnDelete::Blank;
    old.after = vec!["acme.notes"];
    old.tables = vec![blanked_answer().columns("photo_key", Kind::Plain)];
    let notes = owned("acme.note").columns("answer_id", Kind::Plain);
    let mut tag = on("acme.tag", "note_id", "acme.note");
    tag.columns[1].kind = Kind::MayLose;
    let mut tags = with("acme.tags", "acme.notes", tag);
    tags.tables.push(on("acme.stamp", "tag_id", "acme.tag"));
    let mut notes = with("acme.notes", "acme.answers", notes);
    notes.after = vec!["acme.tags"];
    vec![old, notes, tags]
}

async fn run(bench: &Bench) -> Option<Uuid> {
    bench.privacy.run_schedule().await.unwrap();
    let waiting = bench.privacy.runs_to_confirm().await.unwrap();
    waiting.first().map(|run| run.id)
}

/// Past every first dry run.
async fn trusted(register: Register, sql: &str) -> Bench {
    let bench = Bench::with(register, &[sql]).await;
    bench.privacy.run_schedule().await.unwrap();
    for waiting in bench.privacy.runs_to_confirm().await.unwrap() {
        bench.privacy.confirm_run(waiting.id, BY).await.unwrap();
    }
    assert_eq!(run(&bench).await, None);
    bench.alerts();
    bench
}

/// Ann's old answer, with a note by `person`, its tag and the tag's stamp.
async fn chain(bench: &Bench, person: Option<Uuid>) {
    let person = person.map_or("NULL".to_owned(), |person| format!("'{person}'"));
    bench
        .run(format!(
            "INSERT INTO acme.answer (id, person_id, written_at)
                 VALUES ('{ANN}', '{ANN}', now() - interval '40 days');
             INSERT INTO acme.note VALUES ('{ANN}', {person}, '{ANN}');
             INSERT INTO acme.tag VALUES ('{ANN}', '{ANN}');
             INSERT INTO acme.stamp VALUES ('{ANN}', '{ANN}');"
        ))
        .await;
}

async fn left(bench: &Bench) -> [i64; 4] {
    [
        bench.count("acme.answer").await,
        bench.count("acme.note").await,
        bench.count("acme.tag").await,
        bench.count("acme.stamp").await,
    ]
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_old_row_stays_while_anything_that_goes_with_it_is_held() {
    let key = "REFERENCES acme.note (id)";
    for key in ["", key, &format!("{key} ON DELETE SET NULL")] {
        let bench = trusted(acme(classes()), &tables(key)).await;
        // Whose note it is, and what is held for Bob.
        for (person, class) in [
            (Some(BOB), "acme.notes"),
            (Some(BOB), "acme.tags"),
            (None, "acme.notes"),
            (None, "acme.tags"),
        ] {
            chain(&bench, person).await;
            let hold = bench.hold(class, Some(BOB)).await.unwrap();
            assert_eq!(run(&bench).await, None);
            assert_eq!(left(&bench).await, [1; 4], "{person:?} {class} {key}");
            let blocked = "privacy.schedule_run WHERE blocked = 1 AND deleted = 0";
            assert_eq!(bench.count(blocked).await, 1, "{person:?} {class} {key}");
            bench
                .run("DELETE FROM privacy.schedule_run WHERE blocked = 1")
                .await;
            let ended = bench.privacy.end_hold(hold.id, BY, "settled");
            ended.await.unwrap();
            assert_eq!(run(&bench).await, None);
            assert_eq!(left(&bench).await, [0; 4], "{person:?} {class} {key}");
        }
        bench.done().await;
    }
}

/// Someone else's hold keeps nothing of this.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_on_someone_else_lets_the_whole_chain_go() {
    let bench = trusted(acme(classes()), &tables("")).await;
    chain(&bench, Some(BOB)).await;
    let person = Uuid::from_u128(0xc);
    bench
        .run(format!(
            "INSERT INTO acme.note (id, person_id) VALUES ('{person}', '{person}')"
        ))
        .await;
    bench.hold("acme.notes", Some(person)).await.unwrap();
    assert_eq!(run(&bench).await, None);
    assert_eq!(left(&bench).await, [0, 1, 0, 0], "only their own note");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_change_to_what_goes_along_only_counts_first() {
    let mut bench = trusted(acme(classes()), &tables("")).await;
    chain(&bench, Some(BOB)).await;
    let mut changed = classes();
    changed[2].tables[1] = on("acme.stamp", "tag_id", "acme.tag").condition("id IS NOT NULL");
    let settings = bench.settings(0);
    bench.restart(acme(changed), settings).await.unwrap();
    assert!(run(&bench).await.is_some());
    assert_eq!(left(&bench).await, [1; 4]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn classes_run_in_the_order_they_ask_for() {
    let mut classes = classes();
    classes.truncate(2);
    classes[1].after.clear();
    classes[1].limit = Limit::After(Period::Days(30));
    classes[1].tables[0] = owned("acme.note")
        .columns("answer_id", Kind::Plain)
        .columns("at", Kind::Plain)
        .counts_from("at");
    let sql = "CREATE TABLE acme.answer (
            id UUID PRIMARY KEY, person_id UUID, written_at TIMESTAMPTZ,
            reply_to UUID REFERENCES acme.answer (id), words TEXT, file_key TEXT, photo_key TEXT);
        CREATE TABLE acme.note (id UUID PRIMARY KEY, person_id UUID, at TIMESTAMPTZ,
            answer_id UUID REFERENCES acme.answer (id));";
    let bench = trusted(acme(classes), sql).await;
    bench
        .run(format!(
            "INSERT INTO acme.answer (id, written_at) VALUES ('{ANN}', now() - interval '1 year');
             INSERT INTO acme.note VALUES ('{ANN}', '{ANN}', now() - interval '1 year', '{ANN}')"
        ))
        .await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.note").await, 0);
    assert_eq!(bench.count("acme.answer").await, 0, "one run was enough");
    bench.done().await;
}

/// A product keeps a column of its own on a row that goes by time.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_on_columns_keeps_their_row_and_their_file_goes_with_it() {
    let photo = Table::new("acme.answer", LeadsTo::Person("person_id"))
        .columns("photo_key", Kind::File { store: "files" }.blanked())
        .columns_only();
    let mut photos = decided("acme.photos", photo);
    photos.on_delete = OnDelete::Blank;
    photos.hold = CanHold::Yes;
    let mut register = classes();
    register[0].tables = vec![blanked_answer()];
    register.push(photos);
    let bench = trusted(acme(register), &tables("")).await;
    chain(&bench, Some(BOB)).await;
    bench
        .run("UPDATE acme.answer SET file_key = 'one', photo_key = 'two'")
        .await;
    let hold = bench.hold("acme.photos", Some(ANN)).await.unwrap().id;
    assert_eq!(run(&bench).await, None);
    assert_eq!(left(&bench).await, [1; 4]);
    bench.privacy.end_hold(hold, BY, "settled").await.unwrap();
    assert_eq!(run(&bench).await, None);
    assert_eq!(left(&bench).await, [0; 4]);
    let both = "privacy.file_removal WHERE storage_key IN ('one', 'two')";
    assert_eq!(bench.count(both).await, 2);
    bench.done().await;
}

/// More files than the database has locks for.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_with_very_many_files_can_go() {
    let bench = Bench::new().await;
    bench.privacy.run_schedule().await.unwrap();
    for waiting in bench.privacy.runs_to_confirm().await.unwrap() {
        bench.privacy.confirm_run(waiting.id, BY).await.unwrap();
    }
    assert_eq!(run(&bench).await, None);
    bench
        .run(
            "WITH old AS (INSERT INTO acme.answer (written_at)
                 VALUES (now() - interval '40 days') RETURNING id)
             INSERT INTO acme.mark (answer_id, file_key)
             SELECT id, 'file ' || n FROM old, generate_series(1, 30000) AS n",
        )
        .await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 0);
    assert_eq!(bench.count("privacy.file_removal").await, 30000);
    bench.done().await;
}

/// The hold lock is taken, so a wait here would keep every new hold waiting too.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_locked_row_that_goes_along_is_not_waited_for_for_long() {
    let bench = trusted(acme(classes()), &tables("")).await;
    chain(&bench, Some(BOB)).await;
    let mut busy = bench.pool().begin().await.unwrap();
    sqlx::query("SELECT FROM acme.tag FOR UPDATE")
        .execute(&mut *busy)
        .await
        .unwrap();
    assert_eq!(run(&bench).await, None);
    let class = "acme.answers";
    assert_eq!(bench.alerts(), [PrivacyAlert::RunFailed { class }]);
    assert_eq!(left(&bench).await, [1; 4]);
    busy.rollback().await.unwrap();
    assert_eq!(run(&bench).await, None);
    assert_eq!(left(&bench).await, [0; 4]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_build_leaves_a_run_that_another_build_began() {
    let bench = Bench::new().await;
    bench.answers(Some(ANN), 5, 40).await;
    bench
        .run(
            "INSERT INTO privacy.schedule_run (class, rule, cutoff, dry_run, started_at, found)
             VALUES ('acme.answers', 'another', now(), FALSE, now(), 5)",
        )
        .await;
    let mut conn = bench.pool().acquire().await.unwrap();
    let catalog = crate::catalog::Catalog::read(&mut conn).await.unwrap();
    drop(conn);
    let register = bench.privacy.register();
    let class = register.class("acme.answers").unwrap();
    let rows = crate::rows::Rows::new(register, &catalog, class);
    assert!(!bench
        .privacy
        .delete_batch(
            class,
            &rows,
            &crate::log::InLog::default(),
            &mut crate::tree::Position::default(),
        )
        .await
        .unwrap());
    assert_eq!(bench.count("acme.answer").await, 5);
    let still = "privacy.schedule_run WHERE finished_at IS NULL";
    assert_eq!(bench.count(still).await, 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_view_is_refreshed_once_its_rows_are_gone() {
    let mut class = classes().remove(0);
    class.after.clear();
    class.views = vec!["acme.total"];
    let view = "CREATE MATERIALIZED VIEW acme.total AS SELECT id, person_id FROM acme.answer;";
    let gone = "DROP TABLE acme.note, acme.tag, acme.stamp CASCADE;";
    let bench = trusted(acme(vec![class]), &(tables("") + gone + view)).await;
    bench.answers(Some(ANN), 2, 40).await;
    bench.run("REFRESH MATERIALIZED VIEW acme.total").await;
    assert_eq!(bench.count("acme.total").await, 2);
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.total").await, 0);
    bench.done().await;
}

/// Comments on an answer, in a thread: each may reply to one and quote another.
fn thread() -> Class {
    let comment = owned("acme.comment")
        .columns("answer_id reply_to quotes", Kind::Plain)
        .columns("file_key", Kind::File { store: "files" });
    let mut comments = with("acme.comments", "acme.answers", comment);
    for column in &mut comments.tables[0].columns {
        column.same_person = column.name == "reply_to" || column.name == "quotes";
    }
    comments.views = vec!["acme.talk"];
    comments
}

const THREAD: &str = "CREATE TABLE acme.answer (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID, written_at TIMESTAMPTZ,
        reply_to UUID REFERENCES acme.answer (id), words TEXT, file_key TEXT);
    CREATE TABLE acme.comment (id UUID PRIMARY KEY, person_id UUID,
        answer_id UUID REFERENCES acme.answer (id), reply_to UUID REFERENCES acme.comment (id),
        quotes UUID REFERENCES acme.comment (id), file_key TEXT);
    CREATE MATERIALIZED VIEW acme.talk AS SELECT id, person_id FROM acme.comment;";

fn answers_with_a_thread() -> Vec<Class> {
    let mut old = answers(30);
    old.on_delete = OnDelete::Blank;
    old.after = vec!["acme.comments"];
    old.tables = vec![blanked_answer()];
    vec![old, thread()]
}

/// An old answer with 40 comments, each a reply to the one before. The first quotes the
/// last, so they point round in a circle.
async fn talk(bench: &Bench) {
    bench
        .run(format!(
            "INSERT INTO acme.answer (id, person_id, written_at)
                 VALUES ('{ANN}', '{ANN}', now() - interval '40 days');
             INSERT INTO acme.comment (id, person_id, answer_id, file_key)
             SELECT lpad(n::text, 32, '0')::uuid, '{ANN}', '{ANN}', 'file ' || n
                 FROM generate_series(1, 40) AS n;
             UPDATE acme.comment SET reply_to = lpad((right(id::text, 4)::int - 1)::text, 32, '0')::uuid
                 WHERE id > '00000000-0000-0000-0000-000000000001';
             UPDATE acme.comment SET quotes = '00000000-0000-0000-0000-000000000040'
                 WHERE reply_to IS NULL;
             REFRESH MATERIALIZED VIEW acme.talk;"
        ))
        .await;
}

/// It stays quick however many tables the register has.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_thread_goes_with_its_answer_or_stays_whole_for_one_held_reply() {
    let mut register = acme(answers_with_a_thread());
    for n in 0..60 {
        let name: &'static str = format!("acme.other_{n}").leak();
        register
            .parts
            .last_mut()
            .unwrap()
            .plain
            .push(Table::new(name, LeadsTo::Nobody).columns("id", Kind::Plain));
    }
    let others = (0..60).map(|n| format!("CREATE TABLE acme.other_{n} (id INT);"));
    let sql = THREAD.to_owned() + &others.collect::<String>();
    let bench = trusted(register, &sql).await;
    talk(&bench).await;
    bench
        .run(format!(
            "UPDATE acme.comment SET person_id = '{BOB}'
             WHERE id = '00000000-0000-0000-0000-000000000040'"
        ))
        .await;
    let began = std::time::Instant::now();
    let hold = bench.hold("acme.comments", Some(BOB)).await.unwrap().id;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.comment").await, 40);
    let blocked = "privacy.schedule_run WHERE blocked = 1 AND deleted = 0";
    assert_eq!(bench.count(blocked).await, 1);
    bench.privacy.end_hold(hold, BY, "settled").await.unwrap();
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 0);
    assert_eq!(bench.count("acme.comment").await, 0);
    assert_eq!(bench.count("privacy.file_removal").await, 40);
    // The view is of the comments' class, not the one that ran.
    assert_eq!(bench.count("acme.talk").await, 0);
    assert!(began.elapsed().as_secs() < 10, "{:?}", began.elapsed());
    bench.done().await;
}

/// A comment on an answer that stays is not lost because it replies to one that goes.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_goes_only_with_the_one_it_hangs_on() {
    let bench = trusted(acme(answers_with_a_thread()), THREAD).await;
    talk(&bench).await;
    bench
        .run(format!(
            "INSERT INTO acme.answer (id, written_at) VALUES ('{BOB}', now());
             INSERT INTO acme.comment (id, person_id, answer_id, reply_to)
                 VALUES ('{BOB}', '{BOB}', '{BOB}', '00000000-0000-0000-0000-000000000007')"
        ))
        .await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 2);
    assert_eq!(bench.count("acme.comment").await, 41);
    bench
        .run(format!(
            "UPDATE acme.answer SET written_at = '2020-01-01' WHERE id = '{BOB}'"
        ))
        .await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 0);
    assert_eq!(bench.count("acme.comment").await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn old_rows_that_point_at_each_other_go_together() {
    let bench = trusted(acme(answers_with_a_thread()), THREAD).await;
    let [one, two, alone] = [1, 2, 3].map(Uuid::from_u128);
    bench
        .run(format!(
            "INSERT INTO acme.answer (id, written_at) SELECT id, now() - interval '40 days'
                 FROM unnest(ARRAY['{one}', '{two}', '{alone}']::uuid[]) AS id;
             UPDATE acme.answer SET reply_to = CASE id WHEN '{one}' THEN '{two}'
                 WHEN '{two}' THEN '{one}' ELSE id END::uuid"
        ))
        .await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 0);
    let three = "privacy.schedule_run WHERE found = 3 AND blocked = 0 AND deleted = 3";
    assert_eq!(bench.count(three).await, 1);
    bench.done().await;
}

/// It has no key, so nothing stops it being added while its answer goes.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_held_row_saved_while_a_batch_waits_is_never_deleted() {
    let bench = trusted(acme(classes()), &tables("")).await;
    chain(&bench, Some(BOB)).await;
    let other = Uuid::from_u128(0xc);
    bench
        .run(format!(
            "INSERT INTO acme.note (id, person_id) VALUES ('{other}', '{other}');
             INSERT INTO acme.tag VALUES ('{other}', '{other}')"
        ))
        .await;
    bench.hold("acme.tags", Some(other)).await.unwrap();
    // The batch has looked for tags of the note, and waits for a stamp.
    let mut busy = bench.pool().begin().await.unwrap();
    sqlx::query("SELECT FROM acme.stamp FOR UPDATE")
        .execute(&mut *busy)
        .await
        .unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *busy)
        .await
        .unwrap();
    let batch = {
        let privacy = bench.privacy.clone();
        tokio::spawn(async move { privacy.run_schedule().await })
    };
    // Wait until the batch is actually blocked by the transaction holding the
    // stamp lock, rather than sleeping a fixed time that host load can
    // overrun. Waiting on this holder, not on any lock in the database, is
    // what proves the batch has done its tag lookup and reached the stamp.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid))",
        )
        .bind(holder)
        .fetch_one(bench.pool())
        .await
        .unwrap();
        if blocked > 0 {
            break;
        }
        assert!(
            !batch.is_finished(),
            "batch finished before blocking on the held stamp lock"
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "batch did not block on the held stamp lock within 30s"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!batch.is_finished());
    bench
        .run(format!("INSERT INTO acme.tag VALUES ('{BOB}', '{ANN}')"))
        .await;
    busy.rollback().await.unwrap();
    batch.await.unwrap().unwrap();
    assert_eq!(bench.count("acme.answer").await, 0);
    let late = format!("acme.tag WHERE id = '{BOB}'");
    assert_eq!(
        bench.count(&late).await,
        1,
        "nobody checked it, so it stays"
    );
    bench.done().await;
}

/// A column of ours on someone's row leads to staff. The row is still that person's.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_belongs_to_whoever_its_owner_says() {
    let staff = Table::new("acme.answer", LeadsTo::Person("photo_key"))
        .columns("photo_key", Kind::Person.blanked())
        .columns_only();
    let mut checks = decided("acme.checks", staff);
    checks.on_delete = OnDelete::Blank;
    let mut all = classes();
    all[0].tables = vec![blanked_answer()];
    let hangs = LeadsTo::Row {
        key: "answer_id",
        table: "acme.answer",
    };
    all[1].tables[0] =
        Table::new("acme.note", hangs).columns("id person_id answer_id", Kind::Plain);
    all.insert(0, checks);
    let bench = trusted(acme(all), &tables("")).await;
    chain(&bench, None).await;
    let staff = format!("UPDATE acme.answer SET photo_key = '{BY}'");
    bench.run(staff).await;
    let placed = bench.hold("acme.notes", Some(ANN)).await.unwrap();
    assert_eq!((placed.rows, placed.nameless), (1, 0));
    assert_eq!(run(&bench).await, None);
    assert_eq!(left(&bench).await, [1; 4]);
    bench.done().await;
}

/// It points at two answers, and hangs on one.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_second_key_to_an_old_row_does_not_take_a_live_one_along() {
    let mut classes = answers_with_a_thread();
    classes[1].tables[0] = on("acme.comment", "answer_id", "acme.answer")
        .columns("person_id file_key", Kind::Plain)
        .columns("reply_to quotes", Kind::Plain.same_person());
    let sql = THREAD.replace(
        "quotes UUID REFERENCES acme.comment",
        "quotes UUID REFERENCES acme.answer",
    );
    let bench = trusted(acme(classes.clone()), &sql).await;
    bench.answers(Some(ANN), 1, 1).await;
    bench
        .run(format!(
            "INSERT INTO acme.answer (id, written_at) VALUES ('{BOB}', now() - interval '40 days');
             INSERT INTO acme.comment (id, answer_id, quotes)
                 SELECT id, id, '{BOB}' FROM acme.answer WHERE id <> '{BOB}'"
        ))
        .await;
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.comment").await, 1);
    assert_eq!(bench.count("acme.answer").await, 2);
    // With nothing to say which key counts, the check refuses it.
    classes[1].tables[0].leads_to = LeadsTo::Person("person_id");
    let mut conn = bench.pool().acquire().await.unwrap();
    let found = super::findings(&mut conn, &acme(classes)).await;
    assert!(found.contains(&("acme.comment".to_owned(), crate::Problem::Undecided)));
    drop(conn);
    bench.done().await;
}

/// Each version points at the one before. The newest go first, so batches stay small.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_very_long_chain_goes_in_batches() {
    let bench = trusted(acme(answers_with_a_thread()), THREAD).await;
    bench
        .run(format!(
            "INSERT INTO acme.answer (id, written_at, reply_to)
             SELECT lpad(n::text, 32, '0')::uuid, now() - interval '40 days' + n * interval '1 s',
                 CASE WHEN n > 1 THEN lpad((n - 1)::text, 32, '0')::uuid END
             FROM generate_series(1, 3000) AS n;
             CREATE INDEX ON acme.answer (reply_to);
             INSERT INTO acme.answer (id, written_at) VALUES ('{BOB}', now())"
        ))
        .await;
    let waits = run(&bench).await.unwrap();
    bench.privacy.confirm_run(waits, BY).await.unwrap();
    bench.alerts();
    assert_eq!(run(&bench).await, None);
    assert_eq!(bench.count("acme.answer").await, 1);
    assert_eq!(bench.alerts(), []);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_run_that_another_rule_replaced_still_leaves_no_row_in_a_view() {
    let mut bench = trusted(acme(answers_with_a_thread()), THREAD).await;
    talk(&bench).await;
    // The batch is saved, and the app stops before the run is over.
    bench
        .run(
            "ALTER TABLE privacy.schedule_run ADD CONSTRAINT stop
                 CHECK (dry_run OR result IS NULL OR deleted = 0)",
        )
        .await;
    bench.privacy.run_schedule().await.unwrap();
    assert_eq!(bench.count("acme.comment").await, 0);
    assert_eq!(bench.count("acme.talk").await, 40);
    bench
        .run("ALTER TABLE privacy.schedule_run DROP CONSTRAINT stop")
        .await;
    let mut changed = answers_with_a_thread();
    changed[0].limit = Limit::After(Period::Days(31));
    let settings = bench.settings(0);
    bench.restart(acme(changed), settings).await.unwrap();
    assert!(run(&bench).await.is_some());
    assert_eq!(bench.count("acme.talk").await, 0);
    bench.done().await;
}
