//! A row about two people: what the check refuses, whose holds keep it, and that a time
//! limit is otherwise unchanged. `exports.rs` proves what each of them is shown.

use uuid::Uuid;

use super::bench::{acme, Bench, BY};
use super::{decided, findings, owned, register};
use crate::{
    CanHold, Class, Export, Kind, LeadsTo, Limit, OnDelete, Period, Problem, Register, Table,
};

const ANN: Uuid = Uuid::from_u128(0xa1);
const BOB: Uuid = Uuid::from_u128(0xb0b);
const CAT: Uuid = Uuid::from_u128(0xca7);

pub(super) const EVENTS: &str = "CREATE TABLE acme.event (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(), at TIMESTAMPTZ NOT NULL DEFAULT now(),
        actor_id UUID, about_type TEXT NOT NULL CHECK (about_type IN ('account', 'course')),
        about_id UUID NOT NULL, action TEXT, actor_ip TEXT, changes TEXT);";

pub(super) fn event() -> Table {
    Table::new("acme.event", LeadsTo::Person("actor_id"))
        .also("about_id", "about_type = 'account'")
        .columns("id about_type", Kind::Plain)
        .columns("at action", Kind::Plain.exported())
        .columns("actor_id about_id", Kind::Person)
        .columns("actor_ip", Kind::Personal.exported().about_first())
        .columns("changes", Kind::Personal.exported().about_second())
        .counts_from("at")
}

pub(super) fn events(table: Table) -> Class {
    Class {
        tables: vec![table],
        on_delete: OnDelete::Keep { reason: "a test" },
        limit: Limit::After(Period::Days(30)),
        export: Export::Marked,
        hold: CanHold::Yes,
        ..Class::unsorted("acme.events")
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_check_refuses_a_second_way_that_is_wrong() {
    let db = super::database(&["CREATE SCHEMA acme", EVENTS]).await;
    super::run(
        db.pool(),
        "CREATE TABLE acme.reply (id UUID, event_id UUID, words TEXT)",
    )
    .await;
    let reply = decided(
        "acme.replies",
        Table::new("acme.reply", LeadsTo::Nobody).columns("id event_id words", Kind::Plain),
    );
    let mut reply = Class {
        on_delete: OnDelete::Keep { reason: "a test" },
        ..reply
    };
    let pool = db.pool();
    let wrong = async |table: Table, reply: &Class| {
        let mut conn = pool.acquire().await.unwrap();
        findings(&mut conn, &register(vec![events(table), reply.clone()])).await
    };
    let found = |at: &str, problem| vec![(at.to_owned(), problem)];

    assert_eq!(wrong(event(), &reply).await, []);
    for condition in [
        "about_typ = 'account'",
        "about_type =",
        "about_type = 'acount'",
        "about_type = 'account' AND about_type = 'course'",
        "FALSE",
    ] {
        assert_eq!(
            wrong(event().also("about_id", condition), &reply).await,
            found("acme.event", Problem::SecondPersonNeverApplies),
            "{condition}"
        );
    }
    let always = "about_type = 'account'";
    assert_eq!(
        wrong(event().also("abuot_id", always), &reply).await,
        found("acme.event.abuot_id", Problem::Gone)
    );
    assert_eq!(
        wrong(event().also("id", always), &reply).await,
        found("acme.event.id", Problem::Undecided)
    );
    assert_eq!(
        wrong(event().also("actor_id", always), &reply).await,
        found("acme.event", Problem::SecondPersonMisplaced)
    );
    let mut first = event();
    first.leads_to = LeadsTo::Nobody;
    let refused = wrong(first, &reply).await;
    let misplaced = ("acme.event".to_owned(), Problem::SecondPersonMisplaced);
    assert!(refused.contains(&misplaced), "{refused:?}");
    // Its own deletion would take the other person's row.
    let mut deleted = events(event());
    deleted.on_delete = OnDelete::Delete;
    let mut conn = pool.acquire().await.unwrap();
    let refused = findings(&mut conn, &register(vec![deleted, reply.clone()])).await;
    drop(conn);
    assert!(refused.contains(&misplaced), "{refused:?}");
    reply.tables[0].leads_to = LeadsTo::Row {
        key: "event_id",
        table: "acme.event",
    };
    assert!(wrong(event(), &reply).await.contains(&misplaced));
    db.cleanup().await.unwrap();
}

/// One part lists the rows, and another only the columns it added. Either may be wrong.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_second_person_in_another_parts_table_must_be_one_there_too() {
    let db = super::database(&["CREATE SCHEMA acme", EVENTS]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    let ours = || {
        let mut table = event();
        table.columns.retain(|column| column.name == "changes");
        let mut class = events(table.columns_only());
        class.name = "acme.changes";
        class.limit = Limit::None { why: "a test" };
        class
    };
    for (kind, expected) in [
        (Kind::Person, vec![]),
        (
            Kind::Personal,
            vec![("acme.event.about_id".to_owned(), Problem::Undecided)],
        ),
    ] {
        let mut theirs = event();
        theirs.also = None;
        for column in &mut theirs.columns {
            column.about = None;
            if column.name == "about_id" {
                column.kind = kind.clone();
            }
        }
        theirs.columns.retain(|column| column.name != "changes");
        let classes = vec![events(theirs), ours()];
        let found = findings(&mut conn, &register(classes)).await;
        assert_eq!(found, expected);
    }
    drop(conn);
    db.cleanup().await.unwrap();
}

/// Or an export could show one person's details to the other.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_check_wants_to_know_whom_each_exported_column_is_about() {
    let db = super::database(&[
        "CREATE SCHEMA acme",
        EVENTS,
        "CREATE TABLE acme.note (id UUID, person_id UUID, extra JSONB)",
    ])
    .await;
    let mut conn = db.pool().acquire().await.unwrap();
    let mut table = event();
    for column in &mut table.columns {
        column.about = None;
    }
    let note =
        |extra: crate::Column| decided("acme.notes", owned("acme.note").columns("extra", extra));
    let fine = Kind::Json(vec![("size", Kind::Personal)]);
    let classes = vec![events(table), note(fine.clone().exported().about_first())];
    let found = findings(&mut conn, &register(classes)).await;
    let at = |name: &str| (name.to_owned(), Problem::Undecided);
    assert_eq!(
        found,
        [
            at("acme.event.actor_ip"),
            at("acme.event.changes"),
            at("acme.note.extra")
        ]
    );
    // Keys nobody listed could not be left out.
    for (column, expected) in [
        (Kind::Personal.exported(), vec![at("acme.note.extra")]),
        (fine.exported(), vec![]),
    ] {
        let found = findings(&mut conn, &register(vec![events(event()), note(column)])).await;
        assert_eq!(found, expected);
    }
    let nobodys = Table::new("acme.note", LeadsTo::Nobody)
        .columns("id", Kind::Plain.exported())
        .columns("person_id extra", Kind::Personal);
    let mut nobodys = decided("acme.notes", nobodys);
    nobodys.on_delete = OnDelete::Keep { reason: "a test" };
    let found = findings(&mut conn, &register(vec![events(event()), nobodys])).await;
    assert_eq!(found, [("acme.note".to_owned(), Problem::LeadsToNobody)]);
    drop(conn);
    db.cleanup().await.unwrap();
}

async fn bench() -> Bench {
    let bench = Bench::with(acme(vec![events(event())]), &[EVENTS]).await;
    bench
        .run(format!(
            "INSERT INTO acme.event (actor_id, about_type, about_id, action, at)
             SELECT actor, kind, about, action, now() - interval '40 days' FROM (VALUES
                 ('{ANN}'::uuid, 'account', '{BOB}'::uuid, 'ann changed bob'),
                 ('{BOB}', 'course', '{ANN}', 'bob changed a course'),
                 (NULL, 'account', '{BOB}', 'the app changed bob'),
                 ('{CAT}', 'account', '{CAT}', 'cat changed cat')
             ) AS v (actor, kind, about, action)"
        ))
        .await;
    bench
}

async fn run_twice(bench: &Bench) -> Vec<String> {
    for _ in 0..2 {
        bench.privacy.run_schedule().await.unwrap();
        for run in bench.privacy.runs_to_confirm().await.unwrap() {
            bench.privacy.confirm_run(run.id, BY).await.unwrap();
        }
    }
    let left = "SELECT action FROM acme.event ORDER BY action";
    { sqlx::query_scalar(left).fetch_all(bench.pool()) }
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_on_either_person_keeps_the_row() {
    // The course has the same ID as Ann, and is not her.
    for (held, rows, kept) in [
        (ANN, 1, vec!["ann changed bob"]),
        (
            BOB,
            3,
            vec![
                "ann changed bob",
                "bob changed a course",
                "the app changed bob",
            ],
        ),
        (CAT, 1, vec!["cat changed cat"]),
    ] {
        let bench = bench().await;
        let placed = bench.hold("acme.events", Some(held)).await.unwrap();
        assert_eq!((placed.rows, placed.nameless), (rows, 0), "{held}");
        assert_eq!(run_twice(&bench).await, kept, "{held}");
        bench.done().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_that_neither_way_names_anyone_is_kept_by_any_hold() {
    let bench = bench().await;
    bench
        .run(format!(
            "INSERT INTO acme.event (about_type, about_id, action, at)
             VALUES ('course', '{BOB}', 'nobody', now() - interval '40 days')"
        ))
        .await;
    let placed = bench.hold("acme.events", Some(CAT)).await.unwrap();
    assert_eq!((placed.rows, placed.nameless), (1, 1));
    assert_eq!(run_twice(&bench).await, ["cat changed cat", "nobody"]);
    bench.done().await;
}

/// Someone confirmed the rule before the second way was added.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_second_way_is_no_new_rule_for_the_schedule() {
    let bench = bench().await;
    let rule = |register: &Register, catalog: &crate::catalog::Catalog| {
        let class = register.class("acme.events").unwrap();
        crate::rows::Rows::new(register, catalog, class).rule(false)
    };
    let mut conn = bench.pool().acquire().await.unwrap();
    let catalog = crate::catalog::Catalog::read(&mut conn).await.unwrap();
    let mut one_way = event();
    one_way.also = None;
    assert_eq!(
        rule(&acme(vec![events(event())]), &catalog),
        rule(&acme(vec![events(one_way)]), &catalog)
    );
    drop(conn);
    assert_eq!(run_twice(&bench).await, [""; 0]);
    bench.done().await;
}
