//! Step 5: clean-up of old proof, staff and person reads, and table notes in exports.

use std::collections::BTreeSet;
use std::io::{Read, Seek};

use uuid::Uuid;

use super::bench::{audit_table, new_hold, Bench, BY};
use super::deleting::{ANN as OFFICE_ANN, CAT};
use super::exports::{bench as export_bench, notes, proved, time, unzip, ANN, BOB};
use super::going_back::{restore, Backup};
use super::office::Office;
use super::requests::{code, desk, nameless, Desk};
use crate::export::Subject;
use crate::{
    ExportAccess, Identity, KnownAs, KnownAsKind, NewRequest, PrivacyAlert, PrivacyError, Register,
    RequestFilter, RequestGroup, RequestKind, RequestPage,
};

use RequestKind::{Deletion, Export};

const READER: Uuid = Uuid::from_u128(0x57af);

async fn confirm_all(privacy: &crate::Privacy) {
    privacy.run_schedule().await.unwrap();
    for waiting in privacy.runs_to_confirm().await.unwrap() {
        privacy.confirm_run(waiting.id, BY).await.unwrap();
    }
    privacy.run_schedule().await.unwrap();
}

/// Old proof goes through the schedule, obeying dry-run, 20-row/10% stop, holds, the shut
/// door, and keeping anything an unfinished deletion, live hold, or restore still needs.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn old_proof_is_cleaned_up_respecting_holds_stops_door_and_unfinished_work() {
    let mut office = Office::open().await;
    office.join(OFFICE_ANN, "ann").await;
    office.join(CAT, "cat").await;

    // First run of proof classes only counts until confirmed.
    confirm_all(office.privacy()).await;
    office.bench().alerts();

    // 1. Live hold is never deleted even if placed 10 years ago, and is not undated.
    let live_hold = office
        .bench()
        .hold("acme.answers", Some(OFFICE_ANN))
        .await
        .unwrap()
        .id;
    office
        .bench()
        .run(format!(
            "UPDATE privacy.hold SET placed_at = now() - interval '10 years',
                 logged_at = now() - interval '10 years', created_at = now() - interval '10 years'
             WHERE id = '{live_hold}'"
        ))
        .await;

    // 2. Old ended hold whose log entry has expired IS deleted; a recently restored ended
    // hold is kept so a restore does not lose it.
    let old_hold = office
        .bench()
        .hold("acme.answers", Some(CAT))
        .await
        .unwrap()
        .id;
    office
        .privacy()
        .end_hold(old_hold, BY, "done")
        .await
        .unwrap();
    let restored_hold = office.bench().hold("acme.answers", None).await.unwrap().id;
    office
        .privacy()
        .end_hold(restored_hold, BY, "done")
        .await
        .unwrap();
    office
        .bench()
        .run(format!(
            "UPDATE privacy.hold SET placed_at = now() - interval '8 years',
                 ended_at = now() - interval '7 years',
                 logged_at = now() - interval '8 years',
                 created_at = now() - interval '8 years'
             WHERE id = '{old_hold}';
             UPDATE privacy.hold SET placed_at = now() - interval '8 years',
                 ended_at = now() - interval '7 years',
                 logged_at = now() - interval '8 years',
                 created_at = now() - interval '2 days'
             WHERE id = '{restored_hold}'"
        ))
        .await;
    // The old hold remains while its outside log entry remains.
    office.privacy().run_schedule().await.unwrap();
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.hold WHERE id = '{old_hold}'"))
            .await,
        1
    );
    // Remove the outside log entry for `old_hold`.
    let old_key = format!("privacy-log/hold/{old_hold}/1");
    office.bench().log.files.lock().unwrap().remove(&old_key);

    // 3. Unfinished deletion stays, and is not counted as undated.
    let blocker = office
        .bench()
        .hold("acme.answers", Some(CAT))
        .await
        .unwrap()
        .id;
    let unfinished = office.waited(CAT).await;
    office.run(unfinished).await;
    office.bench().run(format!("UPDATE privacy.request SET started_at = now() - interval '8 years', received_at = now() - interval '8 years', due_at = now() - interval '8 years' WHERE id = '{unfinished}'")).await;
    office.privacy().run_schedule().await.unwrap();
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.request WHERE id = '{unfinished}'"))
            .await,
        1
    );

    // 4. Old closed request with no pending file removal goes; one with a pending file
    // removal is blocked.
    let old_req = office.desk.ask(Export, OFFICE_ANN).await.unwrap().id;
    office.privacy().build_export(old_req).await.unwrap();
    let blocked_req = office.desk.ask(Export, OFFICE_ANN).await.unwrap().id;
    office.privacy().build_export(blocked_req).await.unwrap();
    office
        .bench()
        .run(format!(
            "UPDATE privacy.request SET closed_at = now() - interval '7 years',
                 received_at = now() - interval '7 years', due_at = now() - interval '7 years'
             WHERE id IN ('{old_req}', '{blocked_req}');
             INSERT INTO privacy.file_removal (store, storage_key, request_id)
             VALUES ('privacy-exports', 'still-removing', '{blocked_req}')"
        ))
        .await;

    // 5. Old finished schedule_run goes; an unfinished one stays.
    office
        .bench()
        .run(
            "INSERT INTO privacy.schedule_run (class, rule, cutoff, dry_run, started_at,
                 finished_at, result)
             VALUES ('acme.old', 'r', now() - interval '7 years', FALSE,
                 now() - interval '7 years', now() - interval '7 years', 'done');
             INSERT INTO privacy.schedule_run (class, rule, cutoff, dry_run, started_at)
             VALUES ('acme.active', 'r', now() - interval '7 years', FALSE,
                 now() - interval '7 years')",
        )
        .await;

    office.privacy().run_schedule().await.unwrap();

    // Live hold, blocker, and recently-restored ended hold stay; old ended hold is gone.
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.hold WHERE id = '{live_hold}'"))
            .await,
        1
    );
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.hold WHERE id = '{blocker}'"))
            .await,
        1
    );
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.hold WHERE id = '{restored_hold}'"))
            .await,
        1
    );
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.hold WHERE id = '{old_hold}'"))
            .await,
        0
    );

    // Unfinished deletion and blocked request stay; old closed request is gone.
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.request WHERE id = '{unfinished}'"))
            .await,
        1
    );
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.request WHERE id = '{blocked_req}'"))
            .await,
        1
    );
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.request WHERE id = '{old_req}'"))
            .await,
        0
    );

    // Old finished schedule_run is gone; unfinished schedule_run stays.
    assert_eq!(
        office
            .bench()
            .count("privacy.schedule_run WHERE class = 'acme.old'")
            .await,
        0
    );
    assert_eq!(
        office
            .bench()
            .count("privacy.schedule_run WHERE class = 'acme.active'")
            .await,
        1
    );

    // Neither live holds nor unfinished deletions produced an `undated` count.
    let alerts = office.bench().alerts();
    assert!(
        !alerts.iter().any(|alert| matches!(
            alert,
            PrivacyAlert::RowsLeft {
                class: "privacy.holds" | "privacy.requests",
                undated,
                ..
            } if *undated > 0
        )),
        "unexpected undated alert: {alerts:?}"
    );

    // 6. 20-row and 10% stop applies to proof clean-up.
    office
        .bench()
        .run(format!(
            "INSERT INTO privacy.hold (class, tables, scope, reason, review_on, placed_by,
                 placed_at, ended_by, ended_at, end_reason, created_at)
             SELECT 'acme.answers', ARRAY['acme.answer'], 'class', 'bulk', '2020-01-01',
                 '{BY}', now() - interval '8 years', '{BY}', now() - interval '7 years',
                 'done', now() - interval '8 years'
             FROM generate_series(1, 25)"
        ))
        .await;
    office.privacy().run_schedule().await.unwrap();
    assert_eq!(
        office
            .bench()
            .count("privacy.hold WHERE reason = 'bulk'")
            .await,
        25
    );
    let waiting = office.privacy().runs_to_confirm().await.unwrap();
    let hold_run = waiting
        .iter()
        .find(|run| run.class == "privacy.holds")
        .expect("25 old holds must stop as too_many");
    assert!(!hold_run.dry_run);
    office.privacy().confirm_run(hold_run.id, BY).await.unwrap();

    // 7. Shut door stops proof clean-up.
    office.restart_at(1).await;
    assert_eq!(
        code(office.privacy().run_schedule().await),
        "privacy.restoring"
    );
    assert_eq!(
        office
            .bench()
            .count("privacy.hold WHERE reason = 'bulk'")
            .await,
        25
    );

    office.done().await;
}

/// Restoring from a backup taken before proof clean-up still repeats every deletion that
/// the backup lacks.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_from_a_backup_before_proof_cleanup_still_repeats_missing_deletions() {
    let mut office = Office::open().await;
    office.join(OFFICE_ANN, "ann").await;
    office.join(CAT, "cat").await;
    confirm_all(office.privacy()).await;

    // Ann was deleted long ago; her proof is older than the proof period and log has expired.
    let anns = office.waited(OFFICE_ANN).await;
    office.finish(anns).await;
    office
        .bench()
        .run(format!(
            "UPDATE privacy.request SET received_at = now() - interval '8 years',
                 due_at = now() - interval '8 years', started_at = now() - interval '8 years',
                 logged_at = now() - interval '8 years', closed_at = now() - interval '7 years',
                 created_at = now() - interval '8 years'
             WHERE id = '{anns}'"
        ))
        .await;
    office
        .bench()
        .log
        .files
        .lock()
        .unwrap()
        .retain(|key, _| !key.contains(&anns.to_string()));

    // Backup is taken BEFORE Cat is deleted and BEFORE proof clean-up runs.
    let backup = Backup::take(&office).await;

    // Cat is deleted after the backup; her deletion is recent and in the outside log.
    let cats = office.waited(CAT).await;
    office.finish(cats).await;
    office.assert_gone(CAT, "cat").await;

    // Proof clean-up deletes Ann's old proof, and keeps Cat's recent proof.
    office.privacy().run_schedule().await.unwrap();
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.request WHERE id = '{anns}'"))
            .await,
        0
    );
    assert_eq!(
        office
            .bench()
            .count(&format!("privacy.request WHERE id = '{cats}'"))
            .await,
        1
    );

    // Restore from the backup taken before clean-up: Cat's deletion must still be repeated.
    backup.put_back().await;
    office.restart_at(1).await;
    restore(&office).await;
    office.finish(cats).await;
    office.assert_gone(CAT, "cat").await;

    backup.drop().await;
    office.done().await;
}

/// Staff and person reads: isolation, named reader, expired/deleted files, cleared person,
/// paging with equal times, and the shut door.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn staff_and_person_reads_respect_access_paging_and_shut_door() {
    let mut desk = desk().await;
    desk.bench
        .run(format!(
            "INSERT INTO auth.users (id, email, status)
                 VALUES ('{READER}', 'reader@example.com', 'active');
             INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata)
                 VALUES (gen_random_uuid(), '{READER}', 'password', 'x', '{{}}')"
        ))
        .await;

    // Ann's finished export (live file).
    let ann_export = desk.ready().await;
    // Ann's open deletion.
    let ann_deletion = desk.ask(Deletion, ANN).await.unwrap().id;
    // Bob's finished export (live file).
    let bob_export = desk.ask(Export, BOB).await.unwrap().id;
    desk.bench.privacy.build_export(bob_export).await.unwrap();
    // Nameless export with READER as named reader.
    let nameless_req = desk
        .bench
        .privacy
        .ask_for(nameless(vec![KnownAs::new(
            KnownAsKind::Address,
            "desk@example.com",
        )]))
        .await
        .unwrap()
        .id;
    desk.bench
        .privacy
        .confirm_identity(
            nameless_req,
            0,
            BY,
            Identity {
                method: "call".into(),
                known_as: vec![proved(
                    "desk@example.com",
                    Some(("2025-02-01", "2025-03-01")),
                )],
                reader: Some(READER),
            },
        )
        .await
        .unwrap();
    desk.bench.privacy.build_export(nameless_req).await.unwrap();

    // 1. `person_requests`: only their own, newest first, with limit and `file_until`.
    let ann_all = desk.bench.privacy.person_requests(ANN, 10).await.unwrap();
    assert_eq!(ann_all.len(), 2);
    assert_eq!(ann_all[0].id, ann_deletion);
    assert_eq!(ann_all[0].file_until, None);
    assert_eq!(ann_all[1].id, ann_export);
    assert!(ann_all[1].file_until.is_some());
    let ann_one = desk.bench.privacy.person_requests(ANN, 1).await.unwrap();
    assert_eq!(ann_one.len(), 1);
    assert_eq!(ann_one[0].id, ann_deletion);
    // Bob sees only his own, never Ann's or the nameless request.
    let bob_all = desk.bench.privacy.person_requests(BOB, 10).await.unwrap();
    assert_eq!(bob_all.len(), 1);
    assert_eq!(bob_all[0].id, bob_export);

    // 2. `export_access` shares `open_export`'s test.
    let privacy = &desk.bench.privacy;
    assert_eq!(
        privacy.export_access(ann_export, ANN).await.unwrap(),
        Some(ExportAccess::Own)
    );
    assert_eq!(privacy.export_access(ann_export, BOB).await.unwrap(), None);
    assert_eq!(
        privacy.export_access(ann_export, READER).await.unwrap(),
        None
    );
    assert_eq!(
        privacy.export_access(nameless_req, READER).await.unwrap(),
        Some(ExportAccess::NamedReader)
    );
    assert_eq!(privacy.export_access(nameless_req, BY).await.unwrap(), None);
    assert_eq!(
        privacy.export_access(nameless_req, ANN).await.unwrap(),
        None
    );
    // Non-existent ID and deletion request give the same `None`.
    assert_eq!(
        privacy.export_access(Uuid::new_v4(), ANN).await.unwrap(),
        None
    );
    assert_eq!(
        privacy.export_access(ann_deletion, ANN).await.unwrap(),
        None
    );
    // Both agree with `open_export`.
    desk.open(ANN, ann_export).await.unwrap();
    desk.open(READER, nameless_req).await.unwrap();
    assert_eq!(code(desk.open(BOB, ann_export).await), "privacy.not_found");
    assert_eq!(code(desk.open(BY, nameless_req).await), "privacy.not_found");

    // 3. `list_requests`: open vs closed, by kind, total, and `waits_for_me`.
    let closed_exports = privacy
        .list_requests(
            READER,
            &RequestFilter {
                group: RequestGroup::Closed,
                kind: Some(Export),
            },
            10,
            0,
        )
        .await
        .unwrap();
    assert_eq!(closed_exports.total, 3);
    let mine: Vec<_> = closed_exports
        .requests
        .iter()
        .filter(|r| r.waits_for_me)
        .collect();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].status.id, nameless_req);
    assert!(mine[0].status.file_until.is_some());
    // Another staff member sees `waits_for_me == false`.
    let for_by = privacy
        .list_requests(
            BY,
            &RequestFilter {
                group: RequestGroup::Closed,
                kind: Some(Export),
            },
            10,
            0,
        )
        .await
        .unwrap();
    assert!(for_by.requests.iter().all(|r| !r.waits_for_me));

    // 4. Expired file, deleted file, and request whose person is gone.
    desk.bench
        .run(format!(
            "UPDATE privacy.export_file SET expires_at = now() - interval '1 minute'
             WHERE request_id = '{bob_export}'"
        ))
        .await;
    assert_eq!(privacy.export_access(bob_export, BOB).await.unwrap(), None);
    assert_eq!(code(desk.open(BOB, bob_export).await), "privacy.not_found");
    assert_eq!(
        privacy.person_requests(BOB, 10).await.unwrap()[0].file_until,
        None
    );

    desk.bench
        .run(format!(
            "UPDATE privacy.export_file SET deleted_at = now()
             WHERE request_id = '{nameless_req}'"
        ))
        .await;
    assert_eq!(
        privacy.export_access(nameless_req, READER).await.unwrap(),
        None
    );
    let after_del = privacy
        .list_requests(
            READER,
            &RequestFilter {
                group: RequestGroup::Closed,
                kind: Some(Export),
            },
            10,
            0,
        )
        .await
        .unwrap();
    assert!(after_del.requests.iter().all(|r| !r.waits_for_me));

    // Clear Ann from her closed export (as after deletion finishes): neither Ann nor anyone
    // else can see it in `person_requests` or `export_access`.
    desk.bench
        .run(format!(
            "UPDATE privacy.request SET person_id = NULL, known_as = NULL,
                 subject_cleared_at = now()
             WHERE id = '{ann_export}'"
        ))
        .await;
    assert_eq!(privacy.export_access(ann_export, ANN).await.unwrap(), None);
    assert_eq!(
        privacy.person_requests(ANN, 10).await.unwrap().len(),
        1,
        "only the open deletion still has Ann"
    );

    // 5. Paging with equal times (requests and ended holds).
    desk.bench
        .run(
            "INSERT INTO privacy.request (kind, asked_by, state, received_at, due_at,
                 closed_at, close_reason, subject_cleared_at)
             SELECT 'deletion', 'staff', 'refused', '2025-01-01Z', '2025-01-31Z',
                 '2025-01-02Z', 'dup', '2025-01-02Z'
             FROM generate_series(1, 5)",
        )
        .await;
    let mut seen_reqs = BTreeSet::new();
    let filter = RequestFilter {
        group: RequestGroup::Closed,
        kind: Some(Deletion),
    };
    for offset in [0_u64, 2, 4] {
        let page = privacy.list_requests(BY, &filter, 2, offset).await.unwrap();
        assert_eq!(page.total, 5);
        for row in page.requests {
            assert!(
                seen_reqs.insert(row.status.id),
                "duplicate row across pages"
            );
        }
    }
    assert_eq!(seen_reqs.len(), 5);

    // 6. Holds: `hold(id)` for live & ended, `ended_holds` paging with equal times.
    let live_hold = desk
        .bench
        .privacy
        .place_hold(crate::NewHold {
            future_rows: true,
            ..new_hold("auth.records", None)
        })
        .await
        .unwrap()
        .id;
    let fetched = privacy.hold(live_hold).await.unwrap();
    assert_eq!(fetched.id, live_hold);
    assert_eq!(fetched.ended_at, None);
    assert!(matches!(
        privacy.hold(Uuid::new_v4()).await,
        Err(PrivacyError::NotFound)
    ));

    desk.bench
        .run(format!(
            "INSERT INTO privacy.hold (class, tables, scope, reason, review_on, placed_by,
                 placed_at, ended_by, ended_at, end_reason)
             SELECT 'auth.records', ARRAY['auth.session'], 'class', 'case', '2025-01-01',
                 '{BY}', '2025-01-01Z', '{BY}', '2025-01-05Z', 'closed'
             FROM generate_series(1, 5)"
        ))
        .await;
    let mut seen_holds = BTreeSet::new();
    for offset in [0_u64, 2, 4] {
        let page = privacy.ended_holds(2, offset).await.unwrap();
        assert_eq!(page.total, 5);
        for hold in page.holds {
            assert!(hold.ended_at.is_some());
            assert!(seen_holds.insert(hold.id), "duplicate hold across pages");
        }
    }
    assert_eq!(seen_holds.len(), 5);
    let one_ended = *seen_holds.iter().next().unwrap();
    assert_eq!(privacy.hold(one_ended).await.unwrap().id, one_ended);
    // `live_holds` still returns only the live hold.
    assert_eq!(privacy.live_holds().await.unwrap().len(), 1);

    // 7. Shut door refuses every new read.
    desk.bench.restart_at(1).await;
    let shut = &desk.bench.privacy;
    assert_eq!(
        code(
            shut.list_requests(BY, &RequestFilter::default(), 10, 0)
                .await
        ),
        "privacy.restoring"
    );
    assert_eq!(
        code(shut.person_requests(ANN, 10).await),
        "privacy.restoring"
    );
    assert_eq!(
        code(shut.export_access(ann_export, ANN).await),
        "privacy.restoring"
    );
    assert_eq!(code(shut.ended_holds(10, 0).await), "privacy.restoring");
    assert_eq!(code(shut.hold(live_hold).await), "privacy.restoring");

    desk.bench.done().await;
}

/// A staff request about someone with no account, due at `due`, a Postgres expression such as
/// `now() - interval '1 day'`.
async fn staff_request(desk: &Desk, kind: RequestKind, address: &str, due: &str) -> Uuid {
    let id = desk
        .bench
        .privacy
        .ask_for(NewRequest {
            kind,
            person: None,
            known_as: vec![KnownAs::new(KnownAsKind::Address, address)],
            received_at: time("2026-01-01"),
            by: BY,
        })
        .await
        .unwrap()
        .id;
    desk.bench
        .run(format!(
            "UPDATE privacy.request SET due_at = {due} WHERE id = '{id}'"
        ))
        .await;
    id
}

/// Overdue means open and due before the database's `now()`. A late request that is finished
/// and a future one are left out. Covers both kinds, the `kind` filter, the order, a second
/// page, and `limit: 0` as a count.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn overdue_requests_are_listed_and_counted_without_rows() {
    let desk = desk().await;
    let privacy = &desk.bench.privacy;
    let overdue = |kind| RequestFilter {
        group: RequestGroup::Overdue,
        kind,
    };
    let ids =
        |page: &RequestPage| -> Vec<Uuid> { page.requests.iter().map(|r| r.status.id).collect() };

    let old_deletion = staff_request(
        &desk,
        Deletion,
        "old@example.com",
        "now() - interval '3 days'",
    )
    .await;
    let new_deletion = staff_request(
        &desk,
        Deletion,
        "new@example.com",
        "now() - interval '2 days'",
    )
    .await;
    let late_export = staff_request(
        &desk,
        Export,
        "export@example.com",
        "now() - interval '1 day'",
    )
    .await;
    // Open, but due later.
    let future_deletion = staff_request(
        &desk,
        Deletion,
        "later@example.com",
        "now() + interval '10 days'",
    )
    .await;
    // Late, but already finished.
    let finished_late = staff_request(
        &desk,
        Deletion,
        "closed@example.com",
        "now() - interval '5 days'",
    )
    .await;
    desk.bench
        .run(format!(
            "UPDATE privacy.request SET state = 'refused', closed_at = now() - interval '4 days',
                 close_reason = 'dup'
             WHERE id = '{finished_late}'"
        ))
        .await;

    // Both kinds: the three open requests due in the past, soonest due first.
    let all = privacy
        .list_requests(BY, &overdue(None), 10, 0)
        .await
        .unwrap();
    assert_eq!(all.total, 3);
    assert_eq!(ids(&all), vec![old_deletion, new_deletion, late_export]);

    // The kind filter.
    let deletions = privacy
        .list_requests(BY, &overdue(Some(Deletion)), 10, 0)
        .await
        .unwrap();
    assert_eq!(deletions.total, 2);
    assert_eq!(ids(&deletions), vec![old_deletion, new_deletion]);
    let exports = privacy
        .list_requests(BY, &overdue(Some(Export)), 10, 0)
        .await
        .unwrap();
    assert_eq!(exports.total, 1);
    assert_eq!(ids(&exports), vec![late_export]);

    // A second page, with the same total.
    let first = privacy
        .list_requests(BY, &overdue(None), 2, 0)
        .await
        .unwrap();
    assert_eq!(first.total, 3);
    assert_eq!(ids(&first), vec![old_deletion, new_deletion]);
    let second = privacy
        .list_requests(BY, &overdue(None), 2, 2)
        .await
        .unwrap();
    assert_eq!(second.total, 3);
    assert_eq!(ids(&second), vec![late_export]);

    // `limit: 0` counts without returning rows.
    let counted = privacy
        .list_requests(BY, &overdue(None), 0, 0)
        .await
        .unwrap();
    assert_eq!(counted.total, 3);
    assert!(counted.requests.is_empty());
    let counted_deletions = privacy
        .list_requests(BY, &overdue(Some(Deletion)), 0, 0)
        .await
        .unwrap();
    assert_eq!(counted_deletions.total, 2);
    assert!(counted_deletions.requests.is_empty());

    // Overdue sits inside Open: the future request is open but not overdue, and the finished
    // late one is in neither.
    let open = privacy
        .list_requests(
            BY,
            &RequestFilter {
                group: RequestGroup::Open,
                kind: None,
            },
            10,
            0,
        )
        .await
        .unwrap();
    assert_eq!(open.total, 4);
    assert_eq!(
        ids(&open),
        vec![old_deletion, new_deletion, late_export, future_deletion]
    );
    assert!(!ids(&open).contains(&finished_late));

    desk.bench.run(format!("UPDATE privacy.request SET received_at = CASE id WHEN '{old_deletion}' THEN '2020-01-01'::timestamptz WHEN '{new_deletion}' THEN '2021-01-01'::timestamptz WHEN '{late_export}' THEN '2022-01-01'::timestamptz WHEN '{future_deletion}' THEN '2023-01-01'::timestamptz ELSE '2024-01-01'::timestamptz END")).await;
    let all = privacy
        .list_requests(
            BY,
            &RequestFilter {
                group: RequestGroup::All,
                kind: None,
            },
            10,
            0,
        )
        .await
        .unwrap();
    assert_eq!(
        ids(&all),
        vec![
            finished_late,
            future_deletion,
            late_export,
            new_deletion,
            old_deletion
        ]
    );
    desk.bench.done().await;
}

/// A table's `export_note` is shown and HTML-escaped beside its file in `index.html`,
/// including Underlay's built-in note on `delivery.consent_record`.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn export_table_note_is_shown_and_escaped() {
    // 1. Underlay's own `delivery.consent_record` note.
    let bench = export_bench().await;
    bench
        .run(format!(
            "INSERT INTO delivery.consent_wording (key, version, locale, text, published_at)
             VALUES ('lift', 1, 'en', 'Allow optional email again', now());
             INSERT INTO delivery.consent_record (id, person_id, address, address_hash,
                 address_key_id, decision, wording_key, wording_version, locale, decided_at,
                 place, action)
             VALUES (gen_random_uuid(), '{ANN}', 'ann@example.com', '\\x01', 'address-1',
                 'granted', 'lift', 1, 'en', now(), 'settings', 'lift')"
        ))
        .await;
    let built = bench
        .privacy
        .write_export(&Subject {
            request: Uuid::new_v4(),
            person: Some(ANN),
            known_as: Vec::new(),
        })
        .await
        .unwrap();
    let mut bytes = Vec::new();
    let mut file = built.file;
    file.rewind().unwrap();
    file.read_to_end(&mut bytes).unwrap();
    let files = unzip(bytes);
    let page = &files["index.html"];
    assert!(
        page.contains(
            "An entry with no purpose means you allowed optional email again. \
             It is not a yes to any one kind."
        ),
        "consent_record note missing from index.html:\n{page}"
    );
    bench.done().await;

    // 2. A custom note with HTML special characters is escaped.
    let mut class = notes();
    class.tables[0] = class.tables[0]
        .clone()
        .export_note("Use <tag> & \"quotes\" carefully.");
    let register = Register::new(vec![
        crate::parts::privacy(crate::Period::Months(72)),
        audit_table(),
        crate::Tables {
            part: "acme",
            classes: vec![class],
            ..crate::Tables::default()
        },
    ]);
    let bench = Bench::with(register, &[super::exports::NOTES]).await;
    bench
        .run(format!(
            "INSERT INTO acme.note (person_id, words) VALUES ('{ANN}', 'hello')"
        ))
        .await;
    let built = bench
        .privacy
        .write_export(&Subject {
            request: Uuid::new_v4(),
            person: Some(ANN),
            known_as: Vec::new(),
        })
        .await
        .unwrap();
    let mut bytes = Vec::new();
    let mut file = built.file;
    file.rewind().unwrap();
    file.read_to_end(&mut bytes).unwrap();
    let files = unzip(bytes);
    let page = &files["index.html"];
    assert!(
        page.contains("Use &lt;tag&gt; &amp; &quot;quotes&quot; carefully."),
        "escaped note missing from index.html:\n{page}"
    );
    assert!(!page.contains("<tag>"));
    bench.done().await;
}
