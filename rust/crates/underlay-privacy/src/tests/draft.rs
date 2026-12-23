//! The draft compiles, lists everything and decides nothing.

use super::{database, decided, findings, owned, register};
use crate::{draft, OnDelete, Problem, Register, Tables, PRIVACY_TABLES_SQL};

const ACME: &str = "CREATE SCHEMA acme;
    CREATE TABLE acme.known (id UUID, person_id UUID, extra TEXT);
    CREATE TABLE acme.note (id UUID, email TEXT);
    CREATE FUNCTION acme.audit() RETURNS TRIGGER LANGUAGE plpgsql AS 'BEGIN RETURN OLD; END';
    CREATE TRIGGER note_audit AFTER DELETE ON acme.note
        FOR EACH ROW EXECUTE FUNCTION acme.audit();
    CREATE MATERIALIZED VIEW acme.names AS SELECT email FROM acme.note;";

/// What it wrote, compiled.
fn written() -> Tables {
    use crate::{Class, Kind, LeadsTo, Table};
    include!("draft_example.rs")
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_draft_lists_what_is_missing_and_fails_until_someone_decides() {
    let db = database(&[ACME]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    let mut known = decided("known", owned("acme.known"));
    known.on_delete = OnDelete::Blank;
    known.tables[0].columns[1].on_blank = Some(crate::OnBlank::Cleared);
    let register = register(vec![known]);
    let draft_text = draft(&mut conn, &register).await.unwrap();
    assert_eq!(
        draft_text,
        include_str!("draft_example.rs"),
        "\n{draft_text}"
    );

    // Added as it is, nothing is missing any more and everything is undecided.
    let mut parts = register.parts.clone();
    parts.push(written());
    let found = findings(&mut conn, &Register::new(parts)).await;
    let at: Vec<_> = found.iter().map(|(at, _)| at.as_str()).collect();
    assert!(
        found.iter().all(|(_, p)| *p == Problem::Undecided),
        "{found:?}"
    );
    assert_eq!(
        at,
        [
            "acme.known",
            "acme.known.extra",
            "acme.names",
            "acme.note",
            "acme.note.email",
            "acme.note.id",
        ]
    );
    drop(conn);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_draft_leaves_out_what_is_registered() {
    let db = database(&[PRIVACY_TABLES_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    let register = Register::new(vec![crate::parts::privacy(crate::Period::Days(1))]);
    let empty = "Tables {\n    part: \"product\",\n    classes: vec![\n    ],\n    ..Tables::default()\n}\n";
    assert_eq!(draft(&mut conn, &register).await.unwrap(), empty);
    drop(conn);
    db.cleanup().await.unwrap();
}
