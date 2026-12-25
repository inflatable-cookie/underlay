//! A deletion from the request to the empty account: who may allow it, what stops it
//! before the start, and what is left at the end.

use chrono::{Duration, Utc};
use uuid::Uuid;

use super::bench::{Storage, BY};
use super::exports::time;
use super::office::{everything_of, nick, register, Does, Mail, Office, HOST, WAIT};
use super::requests::code;
use crate::{
    Approval, Concern, KnownAs, KnownAsKind, OnDelete, PrivacyAlert, RequestKind, RequestState,
};

pub(super) const ANN: Uuid = Uuid::from_u128(0xa11);
pub(super) const CAT: Uuid = Uuid::from_u128(0xca7);

use RequestState::{Approved, Checked, Done, Running, Withdrawn};

fn stuck(request: Uuid, code: &'static str) -> PrivacyAlert {
    PrivacyAlert::DeletionStuck { request, code }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn everything_of_one_person_goes_and_nothing_of_another() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    let cats = everything_of(&office, CAT, "cat").await;

    let asked = office.desk.ask(RequestKind::Deletion, ANN).await.unwrap();
    let request = asked.id;
    assert_eq!(asked.state, Checked);
    office.privacy().run_deletion(request).await.unwrap();
    assert_eq!(office.state(request).await, Checked);
    assert_eq!(
        office.bench().alerts(),
        [PrivacyAlert::ApprovalNeeded(request)]
    );
    let plan = office.privacy().plan(request, BY).await.unwrap();
    assert!(plan.concerns.is_empty());
    // Only staff can say whether that one is hers.
    assert_eq!(plan.other_addresses, ["ann-attempt@example.com"]);
    assert!(plan.look_in.contains(&"acme.visit.remark".to_owned()));
    let rows = |class: &str| {
        let mut classes = plan.classes.iter();
        let found = classes.find(|planned| planned.class == class).unwrap();
        (found.rows, found.nameless, found.held)
    };
    assert_eq!(rows("acme.visits"), (2, 0, false));
    assert_eq!(rows("acme.answers"), (2, 0, false));
    assert_eq!(office.approve(request).await.unwrap(), Approved);
    assert_eq!(*office.acme.warned.lock().unwrap(), [["ann@example.com"]]);

    // Nothing at all happens in the time they can change their mind.
    office.pass(request, "6 days 23 hours").await;
    office.acme.calls();
    assert_eq!(office.run(request).await, Approved);
    assert_eq!(office.acme.calls(), ["concerns"]);
    office.pass(request, "2 hours").await;
    assert_eq!(office.run(request).await, Running);
    let steps = office.steps(request).await;
    assert!(
        steps.iter().all(|(_, state, _)| state == "cleared"),
        "{steps:?}"
    );
    assert_eq!(steps.len(), 20);
    // Counted only once late writers are over.
    assert_eq!(office.run(request).await, Running);
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    assert_eq!(everything_of(&office, CAT, "cat").await, cats);
    assert_eq!(office.bench().alerts(), []);

    // The proof says what was done, by which rules, and to nobody.
    let proof: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT class, action, counts::text FROM privacy.step
         WHERE class IN ('acme.answers', 'acme.crm', 'acme.left_us', 'acme.visits', 'auth.limits')
         ORDER BY class",
    )
    .fetch_all(office.bench().pool())
    .await
    .unwrap();
    let proof: Vec<_> = { proof.iter() }
        .map(|(class, action, counts)| {
            (class.as_str(), action.as_str(), counts.as_deref().unwrap())
        })
        .collect();
    assert_eq!(
        proof,
        [
            (
                "acme.answers",
                "deleted",
                r#"{"acme.mark": 1, "acme.answer": 1}"#
            ),
            ("acme.crm", "deleted", r#"{"copies": 1}"#),
            ("acme.left_us", "kept", "{}"),
            ("acme.visits", "blanked", r#"{"acme.visit": 2}"#),
            ("auth.limits", "kept", "{}"),
        ]
    );
    let told: String = sqlx::query_scalar(
        "SELECT string_agg(action, ' ' ORDER BY occurred_at, action) FROM acme.audit_log
         WHERE resource_id = $1",
    )
    .bind(request)
    .fetch_one(office.bench().pool())
    .await
    .unwrap();
    assert_eq!(
        told,
        "privacy.request_received privacy.plan_opened privacy.plan_opened \
         privacy.deletion_approved privacy.deletion_started privacy.deletion_finished"
    );
    let entries = office.bench().log.names();
    assert_eq!(entries, [format!("privacy-log/start/{request}/1")]);

    // Done again, it changes nothing.
    office.acme.calls();
    office.privacy().run_deletion(request).await.unwrap();
    office.privacy().watch().await.unwrap();
    assert_eq!(office.acme.calls(), Vec::<&str>::new());

    // The empty account goes once nothing at all names it.
    office.privacy().run_schedule().await.unwrap();
    let shell = format!("auth.users WHERE id = '{ANN}'");
    assert_eq!(office.bench().count(&shell).await, 1);
    // As contract 061 does once the history of messages is over, and Acme with its list.
    office
        .bench()
        .run("DELETE FROM acme.left_us; UPDATE delivery.erasure SET person_id = NULL")
        .await;
    office.privacy().run_schedule().await.unwrap();
    assert_eq!(office.bench().count(&shell).await, 0);

    // The other one can go too, and then nobody is left who visited.
    let request = office.waited(CAT).await;
    office.finish(request).await;
    office.assert_gone(CAT, "cat").await;
    office.done().await;
}

/// The files that a deletion leaves in the log are sealed, and hold what a restore needs.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_log_has_the_start_before_anything_is_cleared() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    // Nobody is started while it cannot be read.
    for storage in [Storage::Fails, Storage::Hangs] {
        office.bench().log.does(storage);
        office.privacy().run_deletion(request).await.unwrap_err();
        assert_eq!(office.state(request).await, Approved);
    }
    for _ in 0..2 {
        office.bench().log.does(Storage::CannotSave);
        office.privacy().run_deletion(request).await.unwrap_err();
        assert_eq!(office.state(request).await, Running);
        // Closed, and nothing more.
        let words = "acme.answer WHERE words = 'ann-answer'";
        assert_eq!(office.bench().count(words).await, 1);
        assert!(office.acme.crm.lock().unwrap().contains("ann-crm"));
        let live = format!("auth.users WHERE id = '{ANN}' AND status = 'deleted'");
        assert_eq!(office.bench().count(&live).await, 1);
    }
    // Late, somebody hears of it.
    office
        .bench()
        .run("UPDATE privacy.request SET started_at = started_at - interval '11 minutes'")
        .await;
    let _ = office.privacy().watch().await;
    let alerts = office.bench().alerts();
    assert!(
        alerts.contains(&PrivacyAlert::StartNotLogged(request)),
        "{alerts:?}"
    );
    // It was written, and nobody heard.
    office.bench().log.does(Storage::SavesAndFails);
    office.privacy().run_deletion(request).await.unwrap_err();
    office.bench().log.does(Storage::Works);
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    let entries = office.bench().log.names();
    assert_eq!(entries, [format!("privacy-log/start/{request}/1")]);
    let sealed = office.bench().log.files.lock().unwrap()[&entries[0]].clone();
    assert!(!String::from_utf8_lossy(&sealed).contains("ann"));
    let body = office
        .privacy()
        .settings()
        .log
        .open(&entries[0], &sealed)
        .unwrap();
    assert_eq!(body["row"]["request"]["person_id"], ANN.to_string());
    assert_eq!(body["row"]["outside"]["acme.crm"]["ids"][0], "ann-crm");
    let files = body["row"]["outside"]["acme.visits"]["files"].to_string();
    assert!(
        files.contains("ann/visit.jpg") && !files.contains("other/"),
        "{files}"
    );
    office.done().await;
}

/// Each of these comes after the approval and before the start.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn whoever_changes_their_mind_or_is_not_the_same_is_not_deleted() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let before = everything_of(&office, ANN, "ann").await;
    let privacy = office.privacy();

    // They take it back, and staff refuse the next.
    let request = office.waited(ANN).await;
    assert_eq!(
        code(privacy.withdraw(request, CAT).await),
        "privacy.not_found"
    );
    assert_eq!(
        privacy.withdraw(request, ANN).await.unwrap().state,
        Withdrawn
    );
    assert_eq!(office.run(request).await, Withdrawn);
    let request = office.waited(ANN).await;
    let version = privacy.request_status(request).await.unwrap().version;
    assert_eq!(
        code(privacy.refuse(request, version - 1, BY, "x").await),
        "privacy.stale"
    );
    privacy
        .refuse(request, version, BY, "contract")
        .await
        .unwrap();
    assert_eq!(office.run(request).await, RequestState::Refused);
    office.bench().run("DELETE FROM privacy.request").await;
    office
        .bench()
        .run("DELETE FROM delivery.message WHERE template_key = 'w'")
        .await;
    office.bench().run("DELETE FROM acme.audit_log").await;

    // A new address. Both it and the old one are told, and the wait starts again.
    let request = office.waited(ANN).await;
    office
        .bench()
        .run(format!(
            "UPDATE auth.users SET email = 'thief@example.com' WHERE id = '{ANN}'"
        ))
        .await;
    *office.acme.replaced.lock().unwrap() = vec!["ann@example.com".into()];
    assert_eq!(office.run(request).await, Checked);
    office.acme.warned.lock().unwrap().clear();
    office.approve(request).await.unwrap();
    assert_eq!(
        *office.acme.warned.lock().unwrap(),
        [["thief@example.com", "ann@example.com"]]
    );
    assert_eq!(office.run(request).await, Approved);
    office.pass(request, "6 days").await;
    assert_eq!(office.run(request).await, Approved);
    privacy.withdraw(request, ANN).await.unwrap();
    office
        .bench()
        .run(format!(
            "UPDATE auth.users SET email = 'ann@example.com' WHERE id = '{ANN}'"
        ))
        .await;
    office.acme.replaced.lock().unwrap().clear();

    // Closed by someone else.
    let request = office.waited(ANN).await;
    office
        .bench()
        .run(format!(
            "UPDATE auth.users SET status = 'deleted' WHERE id = '{ANN}'"
        ))
        .await;
    office.bench().alerts();
    assert_eq!(office.run(request).await, Approved);
    assert_eq!(office.bench().alerts(), [stuck(request, "account_closed")]);
    office
        .bench()
        .run(format!(
            "UPDATE auth.users SET status = 'active' WHERE id = '{ANN}'"
        ))
        .await;
    privacy.withdraw(request, ANN).await.unwrap();
    office
        .bench()
        .run(
            "DELETE FROM privacy.request; DELETE FROM acme.audit_log;
             DELETE FROM delivery.message WHERE template_key = 'w'",
        )
        .await;
    assert_eq!(everything_of(&office, ANN, "ann").await, before);
    assert!(!office.acme.calls().contains(&"stop"));

    // Once it has started, nobody can.
    let request = office.waited(ANN).await;
    office.run(request).await;
    assert_eq!(
        code(privacy.withdraw(request, ANN).await),
        "privacy.started"
    );
    let version = privacy.request_status(request).await.unwrap().version;
    assert_eq!(
        code(privacy.refuse(request, version, BY, "x").await),
        "privacy.started"
    );
    office.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_has_seven_days_to_change_their_mind_unless_the_app_says_otherwise() {
    let mut office = Office::open().await;
    let almost = [
        (None, "6 days 23 hours"),
        (Some(2), "1 day 23 hours"),
        (Some(14), "13 days 23 hours"),
        (Some(0), ""),
    ];
    for (number, (days, almost)) in almost.into_iter().enumerate() {
        office.cooling_off_days = days;
        office.restart_at(0).await;
        let person = Uuid::from_u128(0x7da5 + number as u128);
        office.join(person, &nick(number)).await;
        let request = office.ask(Some(person), Vec::new()).await;
        assert_eq!(office.approve(request).await.unwrap(), Approved);
        if days != Some(0) {
            assert_eq!(office.run(request).await, Approved, "{days:?}");
            office.pass(request, almost).await;
            assert_eq!(office.run(request).await, Approved, "{days:?}");
            office.pass(request, "2 hours").await;
        }
        assert_eq!(office.run(request).await, Running, "{days:?}");
    }
    office.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_warning_that_did_not_arrive_needs_a_person() {
    for mail in [Mail::Bounced, Mail::Nobody, Mail::Queued] {
        let office = Office::with(Approval::Nobody, Vec::new()).await;
        office.join(ANN, "ann").await;
        *office.acme.mail.lock().unwrap() = mail;
        let request = office.ask(Some(ANN), Vec::new()).await;
        let first = office.run(request).await;
        if mail == Mail::Queued {
            // It may still arrive, so nobody is asked.
            assert_eq!(first, Approved);
            office.pass(request, "30 days").await;
            assert_eq!(office.run(request).await, Approved);
            office
                .bench()
                .run(
                    "UPDATE delivery.message SET status = 'skipped', status_at = now()
                      WHERE status = 'queued'",
                )
                .await;
            assert_eq!(office.run(request).await, Checked);
        } else {
            assert_eq!(first, Checked, "{mail:?}");
        }
        assert!(office
            .bench()
            .alerts()
            .contains(&PrivacyAlert::ApprovalNeeded(request)));
        // The rule that nobody approves does not help.
        assert_eq!(office.run(request).await, Checked);
        if mail != Mail::Nobody {
            // It just happened, so whoever approves may not have seen it.
            assert_eq!(code(office.approve(request).await), "privacy.look_again");
            office
                .bench()
                .run("UPDATE delivery.message SET status_at = status_at - interval '2 minutes'")
                .await;
        }
        assert_eq!(office.approve(request).await.unwrap(), Approved);
        // The wait counts from that approval.
        assert_eq!(office.run(request).await, Approved);
        office.pass(request, "6 days").await;
        assert_eq!(office.run(request).await, Approved);
        office.pass(request, "1 day 1 hour").await;
        assert_eq!(office.run(request).await, Running, "{mail:?}");
        office.done().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_dispute_or_refund_needs_someone_who_has_seen_it() {
    let office = Office::with(Approval::Nobody, Vec::new()).await;
    office.join(ANN, "ann").await;
    // Nobody has to allow it, until the bank has something open.
    let request = office.ask(Some(ANN), Vec::new()).await;
    assert_eq!(office.run(request).await, Approved);
    office.pass(request, WAIT).await;
    let pay = Uuid::from_u128(ANN.as_u128() + (1 << 80));
    office
        .bench()
        .run(format!(
            "UPDATE payment.refund SET status = 'pending' WHERE payment_id = '{pay}'"
        ))
        .await;
    office.bench().alerts();
    assert_eq!(office.run(request).await, Checked);
    assert_eq!(
        office.bench().alerts(),
        [PrivacyAlert::ApprovalNeeded(request)]
    );
    let plan = office.privacy().plan(request, BY).await.unwrap();
    assert_eq!(plan.concerns[0].code, "pending_refund");
    assert_eq!(code(office.approve(request).await), "privacy.look_again");
    office
        .bench()
        .run("UPDATE payment.refund SET updated_at = updated_at - interval '2 minutes'")
        .await;
    assert_eq!(office.approve(request).await.unwrap(), Approved);
    // The warning and the wait still count, so it can go now.
    assert_eq!(office.acme.warned.lock().unwrap().len(), 1);
    // But something newer stops it again, whoever approved.
    *office.acme.concerns.lock().unwrap() = vec![Concern {
        code: "open_case",
        since: Utc::now(),
    }];
    assert_eq!(office.run(request).await, Checked);
    office.acme.concerns.lock().unwrap()[0].since = Utc::now() - Duration::minutes(2);
    assert_eq!(office.approve(request).await.unwrap(), Approved);
    assert_eq!(office.run(request).await, Running);
    office.finish(request).await;
    office.done().await;
}

/// Whoever approves has seen the plan as it is, and a new rule needs a new look.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_approval_is_for_the_plan_that_was_seen() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.ask(Some(ANN), Vec::new()).await;
    let privacy = office.privacy().clone();
    let version = privacy.request_status(request).await.unwrap().version;
    assert_eq!(
        code(privacy.approve(request, version, Utc::now(), BY).await),
        "privacy.look_again"
    );
    let plan = privacy.plan(request, BY).await.unwrap();
    assert_eq!(
        code(
            privacy
                .approve(request, plan.version + 1, plan.read_at, BY)
                .await
        ),
        "privacy.stale"
    );
    // Twice at once is once.
    let (one, two) = tokio::join!(
        privacy.approve(request, plan.version, plan.read_at, BY),
        privacy.approve(request, plan.version, plan.read_at, BY)
    );
    assert_eq!(
        (one.unwrap().state, two.unwrap().state),
        (Approved, Approved)
    );
    assert_eq!(office.acme.warned.lock().unwrap().len(), 1);
    office.pass(request, WAIT).await;

    // Another build keeps what this one would delete.
    let mut parts = super::office::register();
    parts.change("acme.customers", |class| {
        class.on_delete = crate::OnDelete::Keep { reason: "a test" };
    });
    office.restart_with(parts, 0).await;
    assert_eq!(office.run(request).await, Checked);
    assert_eq!(office.approve(request).await.unwrap(), Approved);
    assert_eq!(office.acme.warned.lock().unwrap().len(), 1);
    assert_eq!(office.run(request).await, Running);
    let kept = "acme.customer WHERE crm_id = 'ann-crm'";
    assert_eq!(office.bench().count(kept).await, 1);
    office.done().await;
}

/// In each case nothing here has changed, and it goes on once it can.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_start_that_fails_in_any_part_changes_nothing() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office.acme.subscribed.lock().unwrap().insert(ANN);
    let request = office.waited(ANN).await;
    let before = everything_of(&office, ANN, "ann").await;
    for call in ["concerns", "prepare", "ready", "before_delete", "stop"] {
        for does in [Does::Fails, Does::Hangs, Does::Panics] {
            office.acme.does(call, does);
            office.privacy().run_deletion(request).await.unwrap_err();
            assert_eq!(office.state(request).await, Approved, "{call} {does:?}");
            assert_eq!(
                everything_of(&office, ANN, "ann").await,
                before,
                "{call} {does:?}"
            );
            assert_eq!(office.bench().count("privacy.step").await, 0);
            office.acme.does(call, Does::Works);
        }
    }
    let alert = stuck(request, "before_delete_refused");
    assert!(office.bench().alerts().contains(&alert));
    let prepared = "privacy.request WHERE prepared_at IS NOT NULL";
    assert_eq!(office.bench().count(prepared).await, 1);
    // It was cancelled, and nobody heard.
    office.acme.subscribed.lock().unwrap().insert(ANN);
    office.acme.does("prepare", Does::LosesAnswers);
    office.privacy().run_deletion(request).await.unwrap_err();
    office.acme.does("prepare", Does::Works);
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// What could still charge them at Stripe stops the start, whatever the product says.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn nobody_is_deleted_while_something_could_charge_them() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office
        .bench()
        .run(format!(
            "INSERT INTO payment.subscription (id, account_id, source, record_kind, record_id,
                 purpose, person_id, status, provider_subscription_id)
             VALUES (gen_random_uuid(), '{BY}', 'expected', 'plan', '1', 'subscription', '{ANN}',
                 'active', 'sub_1')"
        ))
        .await;
    let request = office.waited(ANN).await;
    let refused = office.privacy().run_deletion(request).await;
    assert_eq!(code(refused), "still_charging");
    assert_eq!(office.state(request).await, Approved);
    office
        .bench()
        .run("UPDATE payment.subscription SET status = 'canceled', ended_at = now()")
        .await;
    assert_eq!(office.run(request).await, Running);

    // A checkout that finished during the start is found before payments are cleared.
    office.finish(request).await;
    let forgotten = "payment.subscription WHERE person_id IS NULL";
    assert_eq!(office.bench().count(forgotten).await, 1);
    office.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_address_someone_else_uses_now_stops_the_start() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let old = KnownAs {
        proved_at: Some(Utc::now()),
        how: Some("phone_call".into()),
        ..KnownAs::new(KnownAsKind::Address, "Old@Example.com")
    };
    let request = office.ask(Some(ANN), vec![old.clone()]).await;
    office.approve(request).await.unwrap();
    office.pass(request, WAIT).await;
    office
        .bench()
        .run(format!(
            "UPDATE auth.users SET email = 'old@example.com' WHERE id = '{HOST}';
             INSERT INTO auth.users (id, email, status)
                 VALUES (gen_random_uuid(), 'old@example.com', 'active')"
        ))
        .await;
    office.bench().alerts();
    assert_eq!(office.run(request).await, Approved);
    assert_eq!(office.bench().alerts(), [stuck(request, "address_in_use")]);

    // Staff find that it was a mistake. Then it needs a new look.
    let privacy = office.privacy();
    let version = privacy.request_status(request).await.unwrap().version;
    let half = KnownAs {
        from: Some(time("2025-01-01")),
        ..old.clone()
    };
    let changed = privacy
        .change_known_as(request, version, BY, vec![half])
        .await;
    assert_eq!(code(changed), "privacy.invalid");
    let changed = privacy.change_known_as(request, version, BY, vec![]).await;
    assert_eq!(changed.unwrap().state, Checked);
    office.approve(request).await.unwrap();
    assert_eq!(office.run(request).await, Running);
    office.finish(request).await;
    let theirs = "auth.users WHERE email = 'old@example.com' AND status = 'active'";
    assert_eq!(office.bench().count(theirs).await, 1);
    office.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_export_is_finished_first_and_goes_with_the_start() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    let export = office.desk.ask(RequestKind::Export, ANN).await.unwrap().id;
    assert_eq!(office.run(request).await, Approved);
    office.privacy().build_export(export).await.unwrap();
    assert_eq!(office.bench().exports.names().len(), 1);
    assert_eq!(office.run(request).await, Running);
    office.finish(request).await;
    assert_eq!(office.bench().exports.names(), Vec::<String>::new());
    let named = format!("privacy.request WHERE person_id = '{ANN}'");
    assert_eq!(office.bench().count(&named).await, 0);
    assert_eq!(office.state(export).await, Done);
    office.done().await;
}

/// A new column could hold anything. A start waits, and one that has begun does not finish.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn nothing_starts_or_finishes_while_the_register_differs() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    let (ann, cat) = (office.waited(ANN).await, office.waited(CAT).await);
    assert_eq!(office.run(ann).await, Running);
    office
        .bench()
        .run("ALTER TABLE acme.diary ADD COLUMN doctor TEXT")
        .await;
    assert_eq!(
        code(office.privacy().run_deletion(cat).await),
        "privacy.paused"
    );
    assert_eq!(office.state(cat).await, Approved);
    for _ in 0..3 {
        office.time_passes().await;
        assert_eq!(
            code(office.privacy().remove_files().await),
            "privacy.paused"
        );
        assert_eq!(office.run(ann).await, Running);
    }
    assert_eq!(office.steps(ann).await, []);
    office
        .bench()
        .run("ALTER TABLE acme.diary DROP COLUMN doctor")
        .await;
    office.finish(ann).await;
    office.finish(cat).await;
    office.done().await;
}

/// Three owners of one mailbox, and only the second one asks.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_with_no_account_loses_only_what_is_shown_to_be_theirs() {
    let office = Office::open().await;
    office
        .bench()
        .run(
            "INSERT INTO acme.note (address, words, written_at) VALUES
                 ('desk@example.com', 'first-owner', '2024-06-01Z'),
                 ('Desk@Example.com', 'dee-words', '2025-02-15Z'),
                 ('desk@example.com', 'third-owner', '2025-09-01Z'),
                 ('other@example.com', 'someone-else', '2025-02-15Z')",
        )
        .await;
    let own = KnownAs {
        proved_at: Some(Utc::now()),
        how: Some("letter".into()),
        from: Some(time("2025-01-01")),
        to: Some(time("2025-06-01")),
        ..KnownAs::new(KnownAsKind::Address, "desk@example.com")
    };
    let request = office.ask(None, vec![own]).await;
    let plan = office.privacy().plan(request, BY).await.unwrap();
    let notes = plan
        .classes
        .iter()
        .find(|planned| planned.class == "acme.notes")
        .unwrap();
    assert_eq!((notes.rows, notes.nameless), (1, 2));
    office.approve(request).await.unwrap();
    assert_eq!(*office.acme.warned.lock().unwrap(), [["desk@example.com"]]);

    // Someone else's hold on the class might be about these rows.
    let hold = office.bench().hold("acme.notes", Some(HOST)).await.unwrap();
    assert_eq!((hold.rows, hold.nameless), (0, 4));
    office.pass(request, WAIT).await;
    office.run(request).await;
    let steps = office.steps(request).await;
    assert!(
        steps.contains(&("acme.notes".into(), "held".into(), None)),
        "{steps:?}"
    );
    assert_eq!(office.bench().count("acme.note").await, 4);
    office
        .privacy()
        .end_hold(hold.id, BY, "settled")
        .await
        .unwrap();
    office.finish(request).await;
    let left: Vec<String> = sqlx::query_scalar("SELECT words FROM acme.note ORDER BY written_at")
        .fetch_all(office.bench().pool())
        .await
        .unwrap();
    assert_eq!(left, ["first-owner", "someone-else", "third-owner"]);
    // Its row no longer says who it was.
    let named = "privacy.request WHERE known_as IS NOT NULL";
    assert_eq!(office.bench().count(named).await, 0);
    office.done().await;
}

/// What a colleague read under the new rules does not make the old plan good.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_plan_from_before_the_rules_changed_never_passes() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let mut old = register();
    old.change("acme.customers", |class| {
        class.on_delete = OnDelete::Keep { reason: "a test" };
    });
    office.restart_with(old, 0).await;
    let request = office.ask(Some(ANN), Vec::new()).await;
    let first = office.privacy().plan(request, BY).await.unwrap();
    office.restart_at(0).await;
    let approve = |version, read_at| office.privacy().approve(request, version, read_at, BY);
    let refused = approve(first.version, first.read_at).await;
    assert_eq!(code(refused), "privacy.look_again");
    let colleague = Uuid::from_u128(0xc0);
    let new = office.privacy().plan(request, colleague).await.unwrap();
    let refused = approve(first.version, first.read_at).await;
    assert_eq!(code(refused), "privacy.stale");
    // To read it again under the same rules takes nothing from the colleague.
    office.privacy().plan(request, BY).await.unwrap();
    approve(new.version, new.read_at).await.unwrap();
    office.done().await;
}

/// An account's own address counts unnamed rows in every plan, before and after approval,
/// without treating them as theirs.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_plan_counts_unnamed_rows_under_the_accounts_own_address() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    office
        .bench()
        .run(format!(
            "UPDATE auth.users SET email = 'ann@ex\u{e4}mple.com' WHERE id = '{ANN}';
             UPDATE auth.users SET email = 'cat@ex\u{e4}mple.com' WHERE id = '{CAT}';
             INSERT INTO acme.note (address, words, written_at) VALUES
                 ('ann@ex\u{e4}mple.com', 'ann-plain', '2024-06-01Z'),
                 ('  Ann@xn--exmple-cua.com. ', 'ann-spelled', '2025-02-15Z'),
                 ('cat@ex\u{e4}mple.com', 'cat-before', '2024-06-01Z'),
                 ('Cat@xn--exmple-cua.com', 'cat-during', '2025-02-15Z'),
                 ('  cat@ex\u{e4}mple.com. ', 'cat-after', '2025-09-01Z'),
                 ('other@example.com', 'stranger', '2025-02-15Z');
             INSERT INTO delivery.message (id, dedupe_hash, dedupe_key_id, channel, kind,
                 purpose, inputs, person_id, address, address_hash, address_key_id,
                 expires_at, status, status_at, created_at) VALUES
                 (gen_random_uuid(), 'a1', 'dedupe-1', 'email', 'service', 'p', '{{}}', NULL,
                     'ANN@xn--exmple-cua.com', 'h', 'address-1', now(), 'sent', now(),
                     '2024-06-01Z'),
                 (gen_random_uuid(), 'c1', 'dedupe-1', 'email', 'service', 'p', '{{}}', NULL,
                     'Cat@ex\u{e4}mple.com', 'h', 'address-1', now(), 'sent', now(),
                     '2024-06-01Z');"
        ))
        .await;

    let counts = |plan: &crate::DeletionPlan, class: &str| {
        let found = plan
            .classes
            .iter()
            .find(|planned| planned.class == class)
            .unwrap();
        (found.rows, found.nameless)
    };

    // Ann has nothing in known_as yet.
    let ann_req = office.ask(Some(ANN), Vec::new()).await;
    let before = office.privacy().plan(ann_req, BY).await.unwrap();
    assert_eq!(counts(&before, "acme.notes"), (2, 2));
    assert_eq!(counts(&before, "delivery.messages"), (3, 1));
    assert_eq!(
        before.other_addresses,
        ["ann-attempt@example.com", "ann@example.com"]
    );
    assert!(before.concerns.is_empty());
    // Planning does not save the account's address onto the request.
    let saved: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT known_as FROM privacy.request WHERE id = $1")
            .bind(ann_req)
            .fetch_one(office.bench().pool())
            .await
            .unwrap();
    assert!(saved.is_none());

    office
        .privacy()
        .approve(ann_req, before.version, before.read_at, BY)
        .await
        .unwrap();
    let after = office.privacy().plan(ann_req, BY).await.unwrap();
    assert_eq!(counts(&after, "acme.notes"), counts(&before, "acme.notes"));
    // Approval inserts one warning message belonging to Ann; nameless is unchanged.
    assert_eq!(counts(&after, "delivery.messages"), (4, 1));
    assert_eq!(after.other_addresses, before.other_addresses);
    assert_eq!(after.concerns, before.concerns);

    office.pass(ann_req, WAIT).await;
    office.finish(ann_req).await;

    // Cat also has the address in known_as with dates confirmed for part of the time.
    let confirmed = KnownAs {
        proved_at: Some(Utc::now()),
        how: Some("letter".into()),
        from: Some(time("2025-01-01")),
        to: Some(time("2025-06-01")),
        ..KnownAs::new(KnownAsKind::Address, "cat@xn--exmple-cua.com")
    };
    let cat_req = office.ask(Some(CAT), vec![confirmed]).await;
    let cat_before = office.privacy().plan(cat_req, BY).await.unwrap();
    // Owned note + reply (2) + cat-during (1); cat-before and cat-after each counted once.
    assert_eq!(counts(&cat_before, "acme.notes"), (3, 2));
    assert_eq!(counts(&cat_before, "delivery.messages"), (3, 1));

    office
        .privacy()
        .approve(cat_req, cat_before.version, cat_before.read_at, BY)
        .await
        .unwrap();
    let cat_after = office.privacy().plan(cat_req, BY).await.unwrap();
    assert_eq!(
        counts(&cat_after, "acme.notes"),
        counts(&cat_before, "acme.notes")
    );
    assert_eq!(counts(&cat_after, "delivery.messages"), (4, 1));

    office.pass(cat_req, WAIT).await;
    office.finish(cat_req).await;

    let left_notes: Vec<String> = sqlx::query_scalar("SELECT words FROM acme.note ORDER BY words")
        .fetch_all(office.bench().pool())
        .await
        .unwrap();
    assert_eq!(
        left_notes,
        [
            "ann-plain",
            "ann-spelled",
            "cat-after",
            "cat-before",
            "stranger",
        ]
    );
    let left_messages: Vec<(String, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT encode(dedupe_hash, 'escape'), person_id, address FROM delivery.message
         WHERE address IS NOT NULL ORDER BY 1",
    )
    .fetch_all(office.bench().pool())
    .await
    .unwrap();
    assert_eq!(
        left_messages,
        [
            ("a1".into(), None, "ANN@xn--exmple-cua.com".into()),
            ("c1".into(), None, "Cat@ex\u{e4}mple.com".into()),
        ]
    );
    office.done().await;
}
