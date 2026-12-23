//! Each check, foreign key and unique index refuses the row it exists for, and
//! allows every state a request, step, hold, run and file goes through.

use std::collections::BTreeSet;

use serde_json::{json, Value};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use super::database;
use crate::PRIVACY_TABLES_SQL;

const REQUEST: Uuid = Uuid::from_u128(0xa1);
const PERSON: Uuid = Uuid::from_u128(0xb1);
const STAFF: Uuid = Uuid::from_u128(0xc1);
const ERASURE: Uuid = Uuid::from_u128(0xe1);
const RUN: Uuid = Uuid::from_u128(0xf1);
const TIME: &str = "2026-01-01T00:00:00Z";

fn with(base: &Value, changes: Value) -> Value {
    let mut row = base.clone();
    let changes = changes.as_object().unwrap().clone();
    row.as_object_mut().unwrap().extend(changes);
    row
}

/// Insert a JSON object, so columns left out take their defaults.
async fn insert(conn: &mut PgConnection, table: &str, row: &Value) -> Result<(), sqlx::Error> {
    let columns: Vec<_> = row.as_object().unwrap().keys().cloned().collect();
    let columns = columns.join(", ");
    let sql = format!(
        "INSERT INTO privacy.{table} ({columns})
         SELECT {columns} FROM jsonb_populate_record(NULL::privacy.{table}, $1)"
    );
    let insert = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(row);
    insert.execute(conn).await.map(drop)
}

/// Which rule refused the row, or `None` if it was stored. Nothing is kept.
async fn refused_by(conn: &mut PgConnection, table: &str, row: &Value) -> Option<String> {
    let mut tx = conn.begin().await.unwrap();
    let result = insert(&mut tx, table, row).await;
    tx.rollback().await.unwrap();
    result.err().map(|error| {
        let error = error.into_database_error().expect("a database refusal");
        error.constraint().unwrap_or(error.message()).to_owned()
    })
}

fn received(kind: &str) -> Value {
    json!({ "kind": kind, "person_id": Uuid::from_u128(0xb2), "asked_by": "person",
            "received_at": TIME, "due_at": TIME })
}

fn checked(kind: &str) -> Value {
    let changes = json!({ "state": "checked", "checked_at": TIME, "check_method": "code" });
    with(&received(kind), changes)
}

fn approved() -> Value {
    with(
        &checked("deletion"),
        json!({ "state": "approved", "approved_at": TIME, "register_hash": "\\x01",
                "notice_ids": [STAFF] }),
    )
}

fn started(state: &str) -> Value {
    with(
        &approved(),
        json!({ "state": state, "start_after": TIME, "prepared_at": TIME, "started_at": TIME,
                "erasure_id": Uuid::from_u128(0xe2) }),
    )
}

fn deleted() -> Value {
    with(
        &started("done"),
        json!({ "logged_at": TIME, "log_parts": 1, "closed_at": TIME, "close_reason": "done",
                "person_id": null, "subject_cleared_at": TIME }),
    )
}

fn closed(base: &Value, state: &str) -> Value {
    let changes = json!({ "state": state, "closed_at": TIME, "close_reason": "asked" });
    with(base, changes)
}

fn step() -> Value {
    json!({ "request_id": REQUEST, "class": "acme.answers" })
}

fn cleared() -> Value {
    with(
        &step(),
        json!({ "state": "cleared", "action": "deleted", "counts": { "acme.answer": 2 },
                "register_hash": "\\x01", "cleared_at": TIME }),
    )
}

fn hold(scope: &str) -> Value {
    let person = (scope == "person").then_some(PERSON);
    json!({ "class": "acme.answers", "tables": ["acme.answer"], "scope": scope,
            "person_id": person, "reason": "dispute", "case_ref": "42",
            "review_on": "2026-06-01", "placed_by": STAFF, "placed_at": TIME })
}

fn ended(scope: &str) -> Value {
    let changes = json!({ "ended_by": STAFF, "ended_at": TIME, "end_reason": "settled",
                          "case_ref": null });
    with(&hold(scope), changes)
}

fn schedule_run(dry_run: bool) -> Value {
    json!({ "class": "acme.answers", "rule": "24 months from answered_at", "cutoff": TIME,
            "dry_run": dry_run, "started_at": TIME })
}

fn finished(dry_run: bool, result: &str) -> Value {
    let changes = json!({ "finished_at": TIME, "result": result });
    with(&schedule_run(dry_run), changes)
}

fn confirmed(base: &Value) -> Value {
    with(base, json!({ "confirmed_by": STAFF, "confirmed_at": TIME }))
}

fn file() -> Value {
    json!({ "request_id": REQUEST, "storage_key": "random-2" })
}

fn removal() -> Value {
    json!({ "store": "uploads", "storage_key": "k-2", "request_id": REQUEST })
}

async fn seed(conn: &mut PgConnection) {
    let request = with(
        &started("running"),
        json!({ "id": REQUEST, "person_id": PERSON, "erasure_id": ERASURE }),
    );
    let live = with(&schedule_run(false), json!({ "class": "acme.live" }));
    let used = with(&finished(false, "done"), json!({ "uses_run": RUN }));
    for (table, row) in [
        ("request", request),
        ("step", with(&step(), json!({ "class": "acme.first" }))),
        (
            "schedule_run",
            with(&confirmed(&finished(true, "done")), json!({ "id": RUN })),
        ),
        ("schedule_run", used),
        ("schedule_run", live),
        (
            "export_file",
            json!({ "request_id": REQUEST, "storage_key": "random-1" }),
        ),
        (
            "file_removal",
            with(&removal(), json!({ "storage_key": "k-1" })),
        ),
    ] {
        insert(conn, table, &row).await.unwrap();
    }
}

fn allowed() -> Vec<(&'static str, Value)> {
    let stranger = json!({ "person_id": null, "known_as": [{ "kind": "address" }] });
    let again = json!({ "logged_at": null, "log_parts": 1 });
    let back = json!({ "state": "waiting", "outside_ids": { "stripe": "cus_1" } });
    let other_kind = json!({ "person_id": PERSON });
    vec![
        ("request", received("export")),
        ("request", with(&received("deletion"), stranger.clone())),
        ("request", with(&received("export"), other_kind)),
        (
            "request",
            with(
                &received("deletion"),
                json!({ "asked_by": "schedule", "rule": "left" }),
            ),
        ),
        ("request", checked("export")),
        (
            "request",
            with(&checked("export"), json!({ "state": "running" })),
        ),
        ("request", closed(&checked("export"), "done")),
        // Asked again after a change, with its warning and wait kept.
        (
            "request",
            with(
                &checked("deletion"),
                json!({ "notice_ids": [STAFF], "start_after": TIME }),
            ),
        ),
        ("request", approved()),
        (
            "request",
            with(&approved(), json!({ "approved_by": STAFF })),
        ),
        ("request", started("running")),
        ("request", with(&started("running"), again)),
        ("request", started("held")),
        ("request", deleted()),
        ("request", closed(&received("deletion"), "refused")),
        ("request", closed(&approved(), "withdrawn")),
        (
            "request",
            closed(&with(&received("deletion"), stranger), "refused"),
        ),
        ("step", step()),
        (
            "step",
            with(
                &step(),
                json!({ "state": "held", "outside_ids": {}, "calling_at": TIME }),
            ),
        ),
        ("step", cleared()),
        ("step", with(&cleared(), back)),
        (
            "step",
            with(
                &cleared(),
                json!({ "action": "kept", "kept_reason": "law" }),
            ),
        ),
        (
            "step",
            with(&cleared(), json!({ "state": "done", "done_at": TIME })),
        ),
        ("hold", hold("class")),
        ("hold", hold("person")),
        ("hold", ended("class")),
        ("hold", with(&ended("person"), json!({ "case_ref": "42" }))),
        (
            "hold",
            with(
                &ended("person"),
                json!({ "person_id": null, "person_cleared_at": TIME }),
            ),
        ),
        ("schedule_run", schedule_run(true)),
        ("schedule_run", schedule_run(false)),
        ("schedule_run", finished(true, "too_many")),
        ("schedule_run", finished(false, "failed")),
        ("schedule_run", confirmed(&finished(false, "too_many"))),
        (
            "export_file",
            with(
                &file(),
                json!({ "request_id": REQUEST, "deleted_at": TIME }),
            ),
        ),
        ("file_removal", removal()),
        (
            "file_removal",
            with(
                &removal(),
                json!({ "request_id": null, "removing_at": TIME }),
            ),
        ),
        (
            "file_removal",
            with(
                &removal(),
                json!({ "store": "other", "storage_key": "k-1" }),
            ),
        ),
    ]
}

/// `(table, row, the rule that refuses it)`.
fn refused() -> Vec<(&'static str, Value, &'static str)> {
    let mut cases = Vec::new();
    let mut add = |table, rule, rows: Vec<Value>| {
        cases.extend(rows.into_iter().map(|row| (table, row, rule)));
    };
    let deletion = received("deletion");
    let export = checked("export");
    let running = started("running");

    add(
        "request",
        "request_kind_known",
        vec![with(&deletion, json!({ "kind": "copy" }))],
    );
    add(
        "request",
        "request_asked_by_known",
        vec![with(&deletion, json!({ "asked_by": "robot" }))],
    );
    add(
        "request",
        "request_state_known",
        vec![
            with(
                &deletion,
                json!({ "state": "paused", "checked_at": TIME, "check_method": "session" }),
            ),
            with(
                &export,
                json!({ "state": "held", "checked_at": TIME, "check_method": "session" }),
            ),
        ],
    );
    let known_as = |value: Value| with(&deletion, json!({ "person_id": null, "known_as": value }));
    add(
        "request",
        "request_known_as_list",
        vec![
            known_as(json!([])),
            known_as(json!({})),
            known_as(json!("a")),
        ],
    );
    add(
        "request",
        "request_closed_when_finished",
        vec![
            with(
                &deletion,
                json!({ "closed_at": TIME, "close_reason": "asked" }),
            ),
            with(
                &closed(&deletion, "refused"),
                json!({ "close_reason": null }),
            ),
            with(&deletion, json!({ "close_reason": "asked" })),
            with(&deletion, json!({ "state": "withdrawn" })),
            with(
                &deleted(),
                json!({ "closed_at": null, "close_reason": null,
                                     "subject_cleared_at": null, "person_id": PERSON }),
            ),
        ],
    );
    add(
        "request",
        "request_started_when_running",
        vec![
            with(&running, json!({ "started_at": null, "erasure_id": null })),
            with(&running, json!({ "erasure_id": null })),
            with(&started("held"), json!({ "started_at": null })),
            with(
                &approved(),
                json!({ "started_at": TIME, "erasure_id": ERASURE, "start_after": TIME }),
            ),
            with(&approved(), json!({ "erasure_id": Uuid::from_u128(0xe3) })),
            with(&approved(), json!({ "log_parts": 1 })),
            with(&approved(), json!({ "logged_at": TIME, "log_parts": 1 })),
            with(
                &with(&export, json!({ "state": "running" })),
                json!({ "log_parts": 1 }),
            ),
            closed(&with(&running, json!({})), "withdrawn"),
        ],
    );
    add(
        "request",
        "request_logged",
        vec![
            with(&running, json!({ "log_parts": -1 })),
            with(&running, json!({ "logged_at": TIME })),
            with(&deleted(), json!({ "logged_at": null })),
        ],
    );
    let unchecked = json!({ "checked_at": null, "check_method": null });
    add(
        "request",
        "request_checked",
        vec![
            with(&deletion, json!({ "checked_at": TIME })),
            with(&deletion, json!({ "check_method": "code" })),
            with(&export, unchecked.clone()),
            with(
                &with(&export, json!({ "state": "running" })),
                unchecked.clone(),
            ),
            with(&approved(), unchecked.clone()),
            with(&running, unchecked.clone()),
            with(&deleted(), unchecked),
        ],
    );
    let unapproved = json!({ "approved_at": null });
    add(
        "request",
        "request_approved",
        vec![
            with(&deletion, json!({ "approved_at": TIME })),
            with(&checked("deletion"), json!({ "approved_at": TIME })),
            with(
                &with(&export, json!({ "state": "running" })),
                json!({ "approved_at": TIME }),
            ),
            with(&approved(), unapproved.clone()),
            with(&running, unapproved.clone()),
            with(&deleted(), unapproved),
            with(&checked("deletion"), json!({ "approved_by": STAFF })),
        ],
    );
    add(
        "request",
        "request_cooling_off",
        vec![
            with(&export, json!({ "register_hash": "\\x01" })),
            with(&export, json!({ "notice_ids": [] })),
            with(&export, json!({ "start_after": TIME })),
            with(&export, json!({ "prepared_at": TIME })),
            with(&running, json!({ "start_after": null })),
        ],
    );
    add(
        "request",
        "request_rule_when_scheduled",
        vec![
            with(&deletion, json!({ "rule": "left" })),
            with(&deletion, json!({ "asked_by": "schedule" })),
        ],
    );
    add(
        "request",
        "request_subject_cleared",
        vec![
            with(&deletion, json!({ "person_id": null })),
            with(
                &deletion,
                json!({ "person_id": null, "subject_cleared_at": TIME }),
            ),
            with(&deleted(), json!({ "person_id": PERSON })),
            with(&deleted(), json!({ "known_as": [{ "kind": "address" }] })),
            with(&deleted(), json!({ "subject_cleared_at": null })),
        ],
    );
    add(
        "request",
        "request_open_idx",
        vec![with(&deletion, json!({ "person_id": PERSON }))],
    );
    add(
        "request",
        "request_erasure_idx",
        vec![with(&running, json!({ "erasure_id": ERASURE }))],
    );

    add(
        "step",
        "step_state_known",
        vec![with(&step(), json!({ "state": "stuck" }))],
    );
    add(
        "step",
        "step_action_known",
        vec![with(&cleared(), json!({ "action": "lost" }))],
    );
    add(
        "step",
        "step_kept_with_reason",
        vec![
            with(&cleared(), json!({ "action": "kept" })),
            with(&cleared(), json!({ "kept_reason": "law" })),
            with(&step(), json!({ "kept_reason": "law" })),
        ],
    );
    add(
        "step",
        "step_counts_object",
        vec![with(&cleared(), json!({ "counts": [1] }))],
    );
    let mut half: Vec<_> = ["action", "counts", "register_hash", "cleared_at"]
        .map(|column| with(&cleared(), json!({ column: null })))
        .into();
    half.push(with(&step(), json!({ "state": "cleared" })));
    half.push(with(&step(), json!({ "state": "done", "done_at": TIME })));
    add("step", "step_cleared_with_proof", half);
    let done = with(&cleared(), json!({ "state": "done", "done_at": TIME }));
    add(
        "step",
        "step_done_holds_no_ids",
        vec![
            with(&done, json!({ "done_at": null })),
            with(&cleared(), json!({ "done_at": TIME })),
            with(&done, json!({ "outside_ids": {} })),
            with(&done, json!({ "calling_at": TIME })),
        ],
    );
    add(
        "step",
        "step_pkey",
        vec![with(&step(), json!({ "class": "acme.first" }))],
    );
    add(
        "step",
        "step_request_id_fkey",
        vec![with(&step(), json!({ "request_id": STAFF }))],
    );

    add(
        "hold",
        "hold_scope_known",
        vec![with(&hold("class"), json!({ "scope": "part" }))],
    );
    let half = ["ended_by", "ended_at", "end_reason"];
    let half = half.map(|column| with(&ended("person"), json!({ column: null })));
    add("hold", "hold_ended_by_someone", half.into());
    let gone = with(
        &ended("person"),
        json!({ "person_id": null, "person_cleared_at": TIME }),
    );
    add(
        "hold",
        "hold_on_somebody",
        vec![
            with(&hold("person"), json!({ "person_id": null })),
            with(&hold("class"), json!({ "person_id": PERSON })),
            with(&gone, json!({ "person_id": PERSON })),
        ],
    );
    let live = with(&hold("person"), json!({ "case_ref": null }));
    add(
        "hold",
        "hold_cleared_leads_to_nobody",
        vec![
            with(
                &live,
                json!({ "person_id": null, "person_cleared_at": TIME }),
            ),
            with(&ended("class"), json!({ "person_cleared_at": TIME })),
            with(&gone, json!({ "case_ref": "42" })),
            with(&ended("class"), json!({ "case_ref": "42" })),
        ],
    );

    add(
        "schedule_run",
        "schedule_run_result_known",
        vec![finished(true, "stopped")],
    );
    let counts = ["total", "found", "deleted", "held", "blocked", "undated"];
    let counts = counts.map(|column| with(&schedule_run(true), json!({ column: -1 })));
    add(
        "schedule_run",
        "schedule_run_counts_not_negative",
        counts.into(),
    );
    add(
        "schedule_run",
        "schedule_run_confirmed_when_readable",
        vec![
            with(&finished(true, "done"), json!({ "confirmed_by": STAFF })),
            with(&finished(true, "done"), json!({ "confirmed_at": TIME })),
            confirmed(&finished(true, "too_many")),
            confirmed(&finished(false, "done")),
            confirmed(&finished(false, "failed")),
            confirmed(&schedule_run(true)),
            confirmed(&schedule_run(false)),
        ],
    );
    add(
        "schedule_run",
        "schedule_run_finished_with_result",
        vec![
            with(&schedule_run(true), json!({ "finished_at": TIME })),
            with(&schedule_run(true), json!({ "result": "done" })),
            with(&schedule_run(true), json!({ "uses_run": RUN })),
        ],
    );
    let uses = |run: Uuid| with(&finished(false, "done"), json!({ "uses_run": run }));
    add(
        "schedule_run",
        "schedule_run_used_once_idx",
        vec![uses(RUN)],
    );
    add(
        "schedule_run",
        "schedule_run_uses_run_fkey",
        vec![uses(STAFF)],
    );
    let second = with(&schedule_run(false), json!({ "class": "acme.live" }));
    add(
        "schedule_run",
        "schedule_run_one_at_a_time_idx",
        vec![second],
    );

    let built = json!({ "sha256": "\\x01", "bytes": 9, "ready_at": TIME, "expires_at": TIME });
    let mut half: Vec<_> = ["sha256", "bytes", "ready_at", "expires_at"]
        .map(|column| with(&with(&file(), built.clone()), json!({ column: null })))
        .into();
    half.push(with(&file(), json!({ "ready_at": TIME })));
    add("export_file", "export_file_built_whole", half);
    add("export_file", "export_file_live_idx", vec![file()]);
    let same = with(
        &file(),
        json!({ "storage_key": "random-1", "deleted_at": TIME }),
    );
    add("export_file", "export_file_storage_key_key", vec![same]);
    let lost = with(&file(), json!({ "request_id": STAFF }));
    add("export_file", "export_file_request_id_fkey", vec![lost]);
    let same = with(&removal(), json!({ "storage_key": "k-1" }));
    add("file_removal", "file_removal_pkey", vec![same]);
    let lost = with(&removal(), json!({ "request_id": STAFF }));
    add("file_removal", "file_removal_request_id_fkey", vec![lost]);
    add(
        "restore_mark",
        "restore_mark_only_row",
        vec![json!({ "only_row": false })],
    );
    add(
        "restore_mark",
        "restore_mark_number_not_negative",
        vec![json!({ "number": -1 })],
    );
    add(
        "restore_mark",
        "restore_mark_pkey",
        vec![json!({ "number": 1 })],
    );
    cases
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_rule_refuses_the_row_it_exists_for_and_allows_every_real_state() {
    let db = database(&[PRIVACY_TABLES_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    seed(&mut conn).await;
    for (table, row) in allowed() {
        assert_eq!(
            refused_by(&mut conn, table, &row).await,
            None,
            "{table}: {row}"
        );
    }
    let mut covered = BTreeSet::new();
    for (table, row, rule) in refused() {
        let refused = refused_by(&mut conn, table, &row).await;
        assert_eq!(refused.as_deref(), Some(rule), "{table}: {row}");
        covered.insert(rule.to_owned());
    }

    // JSON null is not SQL null, and `jsonb_populate_record` turns it into one.
    for (sql, rule) in [
        (
            "INSERT INTO privacy.request (kind, known_as, asked_by, received_at, due_at)
             VALUES ('export', 'null', 'person', now(), now())",
            "request_known_as_list",
        ),
        (
            "INSERT INTO privacy.step
                 (request_id, class, action, counts, register_hash, cleared_at)
             SELECT id, 'a', 'deleted', 'null', '\\x01', now() FROM privacy.request",
            "step_counts_object",
        ),
    ] {
        let error = sqlx::query(sql).execute(&mut *conn).await.unwrap_err();
        assert_eq!(error.as_database_error().unwrap().constraint(), Some(rule));
    }

    let rules: BTreeSet<String> = sqlx::query_scalar(
        "SELECT conname::text FROM pg_constraint
         WHERE connamespace = 'privacy'::regnamespace AND contype IN ('c', 'f', 'u')
         UNION
         SELECT indexrelid::regclass::text FROM pg_index
         JOIN pg_class c ON c.oid = indrelid
         WHERE c.relnamespace = 'privacy'::regnamespace AND indisunique AND NOT indisprimary",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap()
    .into_iter()
    .map(|name: String| name.trim_start_matches("privacy.").to_owned())
    .collect();
    let untested: Vec<_> = rules.difference(&covered).collect();
    assert!(untested.is_empty(), "no refusal test for {untested:?}");
    drop(conn);
    db.cleanup().await.unwrap();
}

/// Every column the contract calls not null, by leaving it null.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_column_that_must_be_set_refuses_a_null() {
    let db = database(&[PRIVACY_TABLES_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    seed(&mut conn).await;
    let required = [
        ("request", received("export"), "id kind asked_by state version received_at due_at log_parts created_at"),
        ("step", step(), "request_id class state attempts created_at"),
        ("hold", hold("class"), "id class tables scope reason review_on placed_by placed_at created_at"),
        (
            "schedule_run",
            schedule_run(true),
            "id class rule cutoff dry_run started_at total found deleted held blocked undated created_at",
        ),
        ("export_file", file(), "id request_id storage_key created_at"),
        ("file_removal", removal(), "store storage_key attempts created_at"),
        ("restore_mark", json!({}), "only_row number created_at"),
    ];
    for (table, row, columns) in required {
        let real: BTreeSet<String> = sqlx::query_scalar(
            "SELECT attname::text FROM pg_attribute
             WHERE attrelid = ('privacy.' || $1)::regclass AND attnum > 0 AND attnotnull",
        )
        .bind(table)
        .fetch_all(&mut *conn)
        .await
        .unwrap()
        .into_iter()
        .collect();
        let columns: BTreeSet<_> = columns.split_whitespace().map(str::to_owned).collect();
        assert_eq!(real, columns, "{table}");
        for column in columns {
            let row = with(&row, json!({ column.as_str(): null }));
            let refused = refused_by(&mut conn, table, &row).await;
            let says = format!("null value in column \"{column}\"");
            assert!(
                refused.is_some_and(|r| r.starts_with(&says)),
                "{table}.{column}"
            );
        }
    }
    drop(conn);
    db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_request_takes_its_steps_and_files_but_not_while_a_file_waits() {
    let db = database(&[PRIVACY_TABLES_SQL]).await;
    let mut conn = db.pool().acquire().await.unwrap();
    seed(&mut conn).await;
    let error = sqlx::query("DELETE FROM privacy.request")
        .execute(&mut *conn)
        .await
        .unwrap_err();
    let rule = error.as_database_error().unwrap().constraint();
    assert_eq!(rule, Some("file_removal_request_id_fkey"));

    super::run(
        db.pool(),
        "DELETE FROM privacy.file_removal; DELETE FROM privacy.request;
         DELETE FROM privacy.schedule_run WHERE confirmed_at IS NOT NULL",
    )
    .await;
    let left: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM privacy.step), (SELECT count(*) FROM privacy.export_file),
             (SELECT count(*) FROM privacy.schedule_run WHERE uses_run IS NOT NULL)",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(left, (0, 0, 0));
    drop(conn);
    db.cleanup().await.unwrap();
}
