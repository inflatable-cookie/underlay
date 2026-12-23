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
    let dry = run(&bench).await.unwrap();
    bench.privacy.confirm_run(dry, BY).await.unwrap();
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
    assert!(!bench.privacy.delete_batch(class, &rows).await.unwrap());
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
