//! What someone does while a deletion looks, calls a provider or waits for an approval.

use chrono::{Duration, Utc};
use uuid::Uuid;

use super::bench::{Storage, BY};
use super::deleting::{ANN, CAT};
use super::exports::{proved, SPELLINGS};
use super::office::{nick, Does, Mail, Office, WAIT};
use super::requests::code;
use crate::{
    Approval, Concern, KnownAs, KnownAsKind, PeopleRule, Period, PrivacyAlert, RequestKind,
    RequestState,
};

use RequestState::{Approved, Checked, Running, Withdrawn};

/// Providers cancel what they have before anything is locked. Until all is locked, any of
/// these can still happen.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn whatever_changes_while_providers_are_asked_still_counts() {
    let withdraws = "UPDATE privacy.request SET state = 'withdrawn', closed_at = now(),
         close_reason = 'by_person' WHERE person_id = 'ID'";
    let changes = [
        (withdraws, Withdrawn),
        (
            "UPDATE auth.users SET email = 'thief@example.com' WHERE id = 'ID'",
            Checked,
        ),
        (
            "UPDATE auth.users SET status = 'deleted' WHERE id = 'ID'",
            Approved,
        ),
        (
            "UPDATE payment.refund SET status = 'pending', created_at = now()
                 WHERE payment_id IN (SELECT id FROM payment.payment WHERE person_id = 'ID')",
            Checked,
        ),
        (
            "UPDATE delivery.message SET status = 'bounced', status_at = now()
                 WHERE person_id = 'ID' AND template_key = 'w'",
            Checked,
        ),
        (
            "INSERT INTO privacy.request (kind, person_id, asked_by, received_at, due_at)
                 VALUES ('export', 'ID', 'staff', now(), now() + interval '30 days')",
            Approved,
        ),
    ];
    let office = Office::open().await;
    for (number, (sql, state)) in changes.into_iter().enumerate() {
        let person = Uuid::from_u128(0x3e4 + number as u128);
        let who = nick(number);
        office.join(person, &who).await;
        let request = office.waited(person).await;
        office.acme.calls();
        let (pool, sql) = (
            office.bench().pool().clone(),
            sql.replace("ID", &person.to_string()),
        );
        let change = async move { super::run(&pool, &sql).await };
        office.acme.meanwhile("prepare", change);
        assert_eq!(office.run(request).await, state, "{number}");
        let calls = office.acme.calls();
        assert!(calls.contains(&"prepare") && !calls.contains(&"stop"));
        let words = format!("acme.note WHERE words = '{who}-words'");
        assert_eq!(office.bench().count(&words).await, 1, "{number}");
        let steps = format!("privacy.step WHERE request_id = '{request}'");
        assert_eq!(office.bench().count(&steps).await, 0, "{number}");
    }
    office.done().await;
}

/// Staff see that an address was never hers, and a colleague approves again.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_address_that_is_dropped_while_providers_are_asked_is_not_hers() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let note = "INSERT INTO acme.note (address, words, written_at)
        VALUES ('desk@example.com', 'desk-words', '2025-02-15Z')";
    office.bench().run(note).await;
    let desk = proved("desk@example.com", Some(("2025-01-01", "2025-06-01")));
    let request = office.ask(Some(ANN), vec![desk]).await;
    office.approve(request).await.unwrap();
    office.pass(request, WAIT).await;
    let privacy = office.privacy().clone();
    office.acme.meanwhile("prepare", async move {
        let version = privacy.request_status(request).await.unwrap().version;
        let changed = privacy.change_known_as(request, version, BY, vec![]);
        changed.await.unwrap();
        let plan = privacy.plan(request, BY).await.unwrap();
        let approved = privacy.approve(request, plan.version, plan.read_at, BY);
        assert_eq!(approved.await.unwrap().state, Approved);
    });
    assert_eq!(office.run(request).await, Running);
    office.finish(request).await;
    assert_eq!(office.find("desk-words").await, [("acme.note".into(), 1)]);
    let told = "acme.left_us WHERE address = 'desk@example.com'";
    assert_eq!(office.bench().count(told).await, 0);
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// Nothing more goes until the log has it, even in the middle of a run.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_id_saved_during_a_run_stops_it_until_the_log_has_it() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    let (privacy, pool) = (office.privacy().clone(), office.bench().pool().clone());
    office.acme.crm.lock().unwrap().insert("ann-new".into());
    office.acme.meanwhile("clear_outside", async move {
        let mut tx = pool.begin().await.unwrap();
        let saved = privacy.save_outside_id(&mut tx, ANN, "acme.crm", "ann-new");
        assert!(saved.await.unwrap());
        tx.commit().await.unwrap();
    });
    assert_eq!(office.run(request).await, Running);
    assert!(office.acme.crm.lock().unwrap().contains("ann-new"));
    // What comes after it in the same run.
    let messages = "privacy.step WHERE class = 'delivery.messages' AND state = 'waiting'";
    assert_eq!(office.bench().count(messages).await, 1);
    office.bench().log.does(Storage::CannotSave);
    office.privacy().run_deletion(request).await.unwrap_err();
    assert_eq!(office.bench().count(messages).await, 1);
    office.bench().log.does(Storage::Works);
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// The warning must be a real message, or nobody would learn that it did not arrive.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_warning_that_is_no_message_approves_nothing() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.ask(Some(ANN), Vec::new()).await;
    *office.acme.mail.lock().unwrap() = Mail::MadeUp;
    assert_eq!(code(office.approve(request).await), "privacy.not_told");
    assert_eq!(office.state(request).await, Checked);
    // One that comes twice is one, and it can still come back.
    *office.acme.mail.lock().unwrap() = Mail::Twice;
    assert_eq!(office.approve(request).await.unwrap(), Approved);
    let once = "privacy.request WHERE cardinality(notice_ids) = 1";
    assert_eq!(office.bench().count(once).await, 1);
    let bounced = "UPDATE delivery.message SET status = 'bounced' WHERE template_key = 'w'";
    office.bench().run(bounced).await;
    office.pass(request, WAIT).await;
    assert_eq!(office.run(request).await, Checked);
    office.done().await;
}

/// Compared as written, any of these would miss the account that uses it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_address_is_saved_as_an_account_would_have_it() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let old = |address: &str| proved(address, Some(("2025-01-01", "2025-06-01")));
    let request = office.ask(Some(ANN), vec![old(" Old@Example.com\n")]).await;
    let saved = "privacy.request WHERE known_as @> '[{\"value\": \"Old@Example.com\"}]'";
    assert_eq!(office.bench().count(saved).await, 1);
    let privacy = office.privacy();
    let version = privacy.request_status(request).await.unwrap().version;
    for wrong in [
        "",
        "old",
        "@example.com",
        "old@",
        "o ld@example.com",
        "old@exämple.com",
        "a@b@c",
    ] {
        let changed = privacy.change_known_as(request, version, BY, vec![old(wrong)]);
        assert_eq!(code(changed.await), "privacy.invalid", "{wrong}");
    }
    // Only Underlay says which one is the account's.
    let own = KnownAs {
        proved_at: Some(Utc::now()),
        how: Some("account".into()),
        ..KnownAs::new(KnownAsKind::Address, "old@example.com")
    };
    let new = crate::NewRequest {
        kind: RequestKind::Deletion,
        person: None,
        known_as: vec![own],
        received_at: Utc::now() - Duration::minutes(1),
        by: BY,
    };
    assert_eq!(code(privacy.ask_for(new).await), "privacy.invalid");
    office.approve(request).await.unwrap();
    office.pass(request, WAIT).await;
    let taken = "INSERT INTO auth.users (id, email, status)
        VALUES (gen_random_uuid(), 'old@example.com', 'active')";
    office.bench().run(taken).await;
    assert_eq!(office.run(request).await, Approved);
    let stuck = PrivacyAlert::DeletionStuck {
        request,
        code: "address_in_use",
    };
    assert!(office.bench().alerts().contains(&stuck));
    office.done().await;
}

/// The page with the plan was open for a while.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_approval_does_not_cover_what_came_after_the_plan_was_read() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.ask(Some(ANN), Vec::new()).await;
    let privacy = office.privacy();
    let plan = privacy.plan(request, BY).await.unwrap();
    assert!(plan.concerns.is_empty());
    let read_at = plan.read_at - Duration::hours(1);
    let since = plan.read_at - Duration::minutes(10);
    let code_of = "open_case";
    *office.acme.concerns.lock().unwrap() = vec![Concern {
        code: code_of,
        since,
    }];
    let old = privacy.approve(request, plan.version, read_at, BY).await;
    assert_eq!(code(old), "privacy.look_again");
    // Nobody can say that they read it later than now.
    office.acme.concerns.lock().unwrap()[0].since = Utc::now();
    let ahead = Utc::now() + Duration::hours(1);
    let ahead = privacy.approve(request, plan.version, ahead, BY).await;
    assert_eq!(code(ahead), "privacy.look_again");
    office.acme.concerns.lock().unwrap()[0].since = since;
    assert_eq!(office.approve(request).await.unwrap(), Approved);
    office.done().await;
}

/// To ask, they sign in, which would end the one that a rule made.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn their_own_request_replaces_the_one_that_a_rule_made() {
    let leavers = PeopleRule {
        name: "acme.leavers",
        due: "SELECT person_id, left_at FROM acme.member",
        after: Period::Days(30),
    };
    let office = Office::with(Approval::OnePerson, vec![leavers]).await;
    office.join(ANN, "ann").await;
    let ago = "now() - interval '40 days'";
    office
        .bench()
        .run(format!(
            "UPDATE acme.member SET left_at = {ago};
             UPDATE auth.session SET created_at = {ago}, last_used_at = {ago}"
        ))
        .await;
    office.privacy().run_schedule().await.unwrap();
    let run = office.privacy().runs_to_confirm().await.unwrap();
    let run = run.iter().find(|run| run.class == "acme.leavers").unwrap();
    office.privacy().confirm_run(run.id, BY).await.unwrap();
    office.privacy().run_schedule().await.unwrap();
    let scheduled = "privacy.request WHERE asked_by = 'schedule' AND closed_at IS NULL";
    assert_eq!(office.bench().count(scheduled).await, 1);
    let asked = office.desk.ask(RequestKind::Deletion, ANN).await.unwrap();
    assert_eq!(asked.state, Checked);
    let replaced = "privacy.request WHERE asked_by = 'schedule' AND close_reason = 'replaced'";
    assert_eq!(office.bench().count(replaced).await, 1);
    // A second of their own is still the same one.
    let again = office.desk.ask(RequestKind::Deletion, ANN).await;
    assert_eq!(code(again), "privacy.already_asked");
    office.approve(asked.id).await.unwrap();
    office.pass(asked.id, WAIT).await;
    office.finish(asked.id).await;
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// Each was there when the plan was read, and did not concern her yet.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_dispute_nobody_saw_in_the_plan_needs_a_new_look() {
    let pay = Uuid::from_u128(0xfa11);
    let old = "now() - interval '20 days'";
    let changes = [
        // Reopened, as the bank's next message says it.
        "UPDATE payment.dispute SET status = 'open', updated_at = now()",
        // The bank undid a refund that had gone through.
        "UPDATE payment.refund SET status = 'pending', updated_at = now()",
    ];
    for change in changes {
        let office = Office::open().await;
        office.join(ANN, "ann").await;
        office
            .bench()
            .run(format!(
                "INSERT INTO payment.payment (id, account_id, source, status, person_id, purpose)
                     VALUES ('{pay}', '{BY}', 'found', 'ended', '{ANN}', 'main');
                 INSERT INTO payment.dispute (id, account_id, payment_id, provider_dispute_id,
                     amount, currency, stage, status, provider_status, opened_at, created_at,
                     updated_at)
                     VALUES (gen_random_uuid(), '{BY}', '{pay}', 'dp_1', 5, 'gbp', 'dispute',
                         'closed', 'x', {old}, {old}, {old})"
            ))
            .await;
        let request = office.waited(ANN).await;
        office.bench().run(change).await;
        assert_eq!(office.run(request).await, Checked, "{change}");
        office.done().await;
    }
}

/// The account has the domain as it is read, and staff wrote it as mail servers do.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_account_that_spells_the_domain_another_way_still_uses_the_address() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let own = format!("UPDATE auth.users SET email = 'ann@ex\u{e4}mple.com' WHERE id = '{ANN}'");
    office.bench().run(own).await;
    let sent = "UPDATE delivery.attempt SET address = 'OLD@ex\u{e4}mple.com'";
    office.bench().run(sent).await;
    let window = Some(("2025-01-01", "2025-06-01"));
    let old = proved("Old@xn--exmple-cua.com", window);
    let request = office.ask(Some(ANN), vec![old]).await;
    // The one she proved is not shown as someone else's.
    let plan = office.privacy().plan(request, BY).await.unwrap();
    assert_eq!(plan.other_addresses, ["ann@example.com"]);
    office.approve(request).await.unwrap();
    office.pass(request, WAIT).await;
    office
        .bench()
        .run(
            "INSERT INTO auth.users (id, email, status) VALUES
                 (gen_random_uuid(), 'else@ex\u{e4}mple.com', 'active'),
                 (gen_random_uuid(), 'ann@xn--exmple-cua.com', 'active'),
                 (gen_random_uuid(), 'old@EX\u{c4}MPLE.com', 'active'),
                 (gen_random_uuid(), ' Old@xn--exmple-cua.com', 'active')",
        )
        .await;
    for other in [
        "ann@xn--exmple-cua.com",
        "old@EX\u{c4}MPLE.com",
        " Old@xn--exmple-cua.com",
    ] {
        assert_eq!(office.run(request).await, Approved, "{other}");
        let gone = format!("UPDATE auth.users SET status = 'deleted' WHERE email = '{other}'");
        office.bench().run(gone).await;
    }
    assert_eq!(office.run(request).await, Running);
    office.done().await;
}

/// Nobody could be warned, so the app itself approves nothing, and staff must look.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_the_app_tried_to_approve_alone_is_no_plan() {
    let office = Office::with(Approval::Nobody, Vec::new()).await;
    office.join(ANN, "ann").await;
    *office.acme.mail.lock().unwrap() = Mail::Nobody;
    let request = office.ask(Some(ANN), Vec::new()).await;
    assert_eq!(office.run(request).await, Checked);
    let privacy = office.privacy();
    let version = privacy.request_status(request).await.unwrap().version;
    let blind = privacy.approve(request, version, Utc::now(), BY).await;
    assert_eq!(code(blind), "privacy.look_again");
    assert_eq!(office.approve(request).await.unwrap(), Approved);
    office.done().await;
}

/// It was approved again long after the wait was over, so nothing is late.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_late_second_approval_is_not_called_stuck() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    let privacy = office.privacy();
    let version = privacy.request_status(request).await.unwrap().version;
    let changed = privacy.change_known_as(request, version, BY, Vec::new());
    changed.await.unwrap();
    let long_ago = "UPDATE privacy.request SET start_after = now() - interval '9 days'";
    office.bench().run(long_ago).await;
    office.approve(request).await.unwrap();
    office.bench().alerts();
    assert_eq!(office.run(request).await, Running);
    assert_eq!(office.bench().alerts(), []);
    office.done().await;
}

/// Something holds a lock on one request for a while.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_locked_request_keeps_the_watch_from_no_other() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    let anns = office.waited(ANN).await;
    let cats = office.waited(CAT).await;
    let first = format!(
        "DELETE FROM platform.job;
         UPDATE privacy.request SET due_at = due_at - interval '1 day' WHERE id = '{anns}'"
    );
    office.bench().run(first).await;
    let mut lock = office.bench().pool().begin().await.unwrap();
    sqlx::query("SELECT FROM privacy.request WHERE id = $1 FOR UPDATE")
        .bind(anns)
        .execute(&mut *lock)
        .await
        .unwrap();
    // It says so, and does the rest.
    assert!(office.privacy().watch().await.is_err());
    let job = format!("platform.job WHERE payload ->> 'request' = '{cats}'");
    assert_eq!(office.bench().count(&job).await, 1);
    lock.rollback().await.unwrap();
    office.done().await;
}

/// Her rows have the domain in its own letters, however they are written. Requests have only
/// the `xn--` form.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_that_spells_the_domain_in_its_own_letters_is_found() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let write = async |address: &str, words: &str| {
        let note = format!(
            "INSERT INTO acme.note (id, written_at, address, words)
             VALUES (gen_random_uuid(), '2026-06-01', '{address}', '{words}')"
        );
        office.bench().run(note).await;
    };
    for address in SPELLINGS {
        write(address, "ann-spelled").await;
    }
    // Another name, another domain, and one that only looks alike.
    for address in ["cat@exÄmple.com", "ann@exÄmple.org", "ann@exаmple.com"] {
        write(address, "other-spelled").await;
    }
    let window = Some(("2026-01-01", "2026-10-01"));
    let hers = vec![proved("ann@xn--exmple-cua.com", window)];
    let request = office.ask(Some(ANN), hers).await;
    office.approve(request).await.unwrap();
    office.pass(request, WAIT).await;
    office.acme.does("clear_outside", Does::Fails);
    office.run(request).await;
    // An old one that is imported after its class was cleared.
    write("ANN@EXÄMPLE.COM", "ann-spelled").await;
    office.acme.does("clear_outside", Does::Works);
    office.finish(request).await;
    for (words, left) in [("ann-spelled", 0), ("other-spelled", 3)] {
        let rows = format!("acme.note WHERE words = '{words}'");
        assert_eq!(office.bench().count(&rows).await, left, "{words}");
    }
    office.done().await;
}
