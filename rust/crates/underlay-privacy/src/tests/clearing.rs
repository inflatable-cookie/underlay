//! After the start: what fails, crashes, is held, comes late or has another name now.

use std::collections::BTreeMap;

use uuid::Uuid;

use super::bench::{Storage, BY};
use super::deleting::{ANN, CAT};
use super::office::{nick, register, Does, Office, HOST};
use super::requests::{code, crash_after};
use crate::{
    still_here, CanHold, DeleteGuard, Kind, LeadsTo, OnDelete, PrivacyAlert, RequestState, Table,
};

use RequestState::{Done, Held, Running};

fn waiting(steps: &[(String, String, Option<String>)]) -> Vec<&str> {
    let waiting = steps.iter().filter(|(_, state, _)| state == "waiting");
    waiting.map(|(class, ..)| class.as_str()).collect()
}

/// One bad class keeps out only what has to follow it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_class_whose_code_fails_is_tried_for_ever_and_the_rest_go() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    office.acme.does("clear", Does::Panics);
    office.acme.does("clear_outside", Does::Hangs);
    for run in 1..=6 {
        assert_eq!(office.run(request).await, Running);
        let does = [Does::Fails, Does::Hangs][run % 2];
        office.acme.does("clear", does);
        office.acme.does("clear_outside", does);
        let alert = |class: &str| {
            office.bench().alerts().iter().any(|alert| {
                matches!(alert, PrivacyAlert::ClassNotCleared { class: of, .. } if of == class)
            })
        };
        assert_eq!(alert("acme.diary"), run >= 5, "{run}");
    }
    let steps = office.steps(request).await;
    // Sign-in goes last, because the diary finds the person by it.
    assert_eq!(
        waiting(&steps),
        [
            "acme.crm",
            "acme.diary",
            "auth.account",
            "auth.challenges",
            "auth.methods",
            "auth.records"
        ]
    );
    let words = "acme.answer WHERE words = 'ann-answer'";
    assert_eq!(office.bench().count(words).await, 0);
    let errors = "privacy.step WHERE last_error = 'acme_failed' OR last_error = 'timed_out'";
    assert_eq!(office.bench().count(errors).await, 2);
    // It was deleted there, and nobody heard. "Already gone" is a success.
    office.acme.does("clear", Does::Works);
    office.acme.does("clear_outside", Does::LosesAnswers);
    office.run(request).await;
    assert!(!office.acme.crm.lock().unwrap().contains("ann-crm"));
    assert_eq!(waiting(&office.steps(request).await), ["acme.crm"]);
    office.acme.does("clear_outside", Does::Works);
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// The deletion is not done while a file is still there.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_file_that_storage_keeps_keeps_the_deletion_open() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    for storage in [Storage::Fails, Storage::Hangs, Storage::LosesAnswers] {
        office.time_passes().await;
        office.bench().files.does(storage);
        let _ = office.privacy().remove_files().await;
        assert_eq!(office.run(request).await, Running);
    }
    office.bench().files.does(Storage::Works);
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// It stops between any two answers from the database, storage or a provider, then runs
/// again. `from` and `step` share the work between several tests.
async fn crash_everywhere(from: usize, step: usize) {
    let office = Office::open().await;
    let mut finished = 0;
    let mut stops = from;
    let mut number = 0;
    while finished < 2 {
        number += 1;
        let (person, who) = (Uuid::from_u128(0xc0de + number), nick(number as usize));
        office.join(person, &who).await;
        let request = office.waited(person).await;
        // Once until everything is cleared, and once more until it is finished.
        let clear = crash_after(stops, office.privacy().run_deletion(request)).await;
        if clear.is_some() {
            let left = stops.saturating_sub(200);
            office.settle().await;
            let count = crash_after(left, office.privacy().run_deletion(request)).await;
            finished += usize::from(count.is_some());
        }
        office.finish(request).await;
        office.assert_gone(person, &who).await;
        let ids = format!("delivery.erasure WHERE person_id = '{person}'");
        assert_eq!(office.bench().count(&ids).await, 1);
        let started = format!(
            "acme.audit_log WHERE resource_id = '{request}' AND action ~ 'started|finished'"
        );
        assert_eq!(office.bench().count(&started).await, 2);
        let proof = format!(
            "privacy.step WHERE request_id = '{request}' AND action = 'deleted'
                 AND counts IN ('{{\"copies\": 1}}', '{{\"acme.customer\": 1}}')"
        );
        assert_eq!(office.bench().count(&proof).await, 2);
        stops += step;
    }
    assert!(stops > 300, "only {stops}");
    office.done().await;
}

macro_rules! crashes {
    ($($name:ident: $from:literal),*) => {$(
        #[tokio::test]
        #[ignore = "requires Postgres"]
        async fn $name() {
            crash_everywhere($from, 40).await;
        }
    )*};
}
crashes!(
    a_crash_anywhere_1: 1, a_crash_anywhere_2: 6, a_crash_anywhere_3: 11, a_crash_anywhere_4: 16,
    a_crash_anywhere_5: 21, a_crash_anywhere_6: 26, a_crash_anywhere_7: 31, a_crash_anywhere_8: 36
);

/// Each by itself. The others go, and it goes once the hold ends.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_held_class_stays_whole_and_the_rest_go() {
    let holdable = [
        ("auth.records", "auth.login_attempt WHERE user_id = 'ID'", 1),
        (
            "auth.methods",
            "auth.removed_credential WHERE user_id = 'ID'",
            2,
        ),
        (
            "auth.account",
            "auth.users WHERE id = 'ID' AND email LIKE 'z__@example.com'",
            1,
        ),
        (
            "acme.notes",
            "acme.note WHERE person_id = 'ID' AND words IS NOT NULL",
            1,
        ),
        (
            "acme.answers",
            "acme.answer WHERE person_id = 'ID' AND words IS NOT NULL",
            1,
        ),
        (
            "acme.visits",
            "acme.visit WHERE 'ID' IN (host_id, guest_id)",
            2,
        ),
        (
            "acme.diary",
            "acme.diary WHERE person_id = 'ID' AND copy IS NOT NULL",
            1,
        ),
        (
            "acme.crm",
            "privacy.step WHERE outside_ids -> 'ids' <> '[]'",
            1,
        ),
        (
            "delivery.messages",
            "delivery.message WHERE address LIKE 'z__@example.com'",
            2,
        ),
        ("payment.link", "payment.payment WHERE person_id = 'ID'", 1),
    ];
    let office = Office::open().await;
    for (number, (class, rows, count)) in holdable.into_iter().enumerate() {
        let person = Uuid::from_u128(0x401d + number as u128);
        let who = nick(number);
        office.join(person, &who).await;
        let rows = rows.replace("ID", &person.to_string());
        let request = office.waited(person).await;
        // A provider's copy can be held only once we know of one.
        let early = class != "acme.crm";
        let mut hold = None;
        if early {
            hold = Some(office.bench().hold(class, Some(person)).await.unwrap());
        } else {
            office.acme.does("clear_outside", Does::Fails);
        }
        office.run(request).await;
        if !early {
            let placed = office.bench().hold(class, Some(person)).await.unwrap();
            assert!(placed.too_late, "a call may be under way");
            hold = Some(placed);
            office.acme.does("clear_outside", Does::Works);
        }
        for _ in 0..3 {
            office.settle().await;
            office.run(request).await;
        }
        assert_eq!(office.state(request).await, Held, "{class}");
        let steps = office.steps(request).await;
        assert!(
            steps.len() == 1 && steps[0].0 == class && steps[0].1 == "held",
            "{steps:?}"
        );
        assert_eq!(office.bench().count(&rows).await, count, "{class}");
        let live = format!("auth.users WHERE id = '{person}' AND status <> 'deleted'");
        assert_eq!(office.bench().count(&live).await, 0);
        // Nothing kept can sign in.
        let methods = format!("auth.credential WHERE user_id = '{person}'");
        assert_eq!(office.bench().count(&methods).await, 0);
        // Only the account itself keeps the address.
        let again =
            sqlx::query("INSERT INTO auth.users (id, email, status) VALUES ($1, $2, 'active')")
                .bind(Uuid::from_u128(0x1_0000 + number as u128))
                .bind(format!("{who}@example.com"))
                .execute(office.bench().pool())
                .await;
        assert_eq!(again.is_err(), class == "auth.account", "{class}");

        office.bench().run("DELETE FROM platform.job").await;
        let hold = hold.unwrap().id;
        office
            .privacy()
            .end_hold(hold, BY, "settled")
            .await
            .unwrap();
        let job = format!("platform.job WHERE payload ->> 'request' = '{request}'");
        assert_eq!(office.bench().count(&job).await, 1);
        if again.is_ok() {
            let back = format!("DELETE FROM auth.users WHERE email = '{who}@example.com'");
            office.bench().run(back).await;
        }
        office.finish(request).await;
        office.assert_gone(person, &who).await;
        // The ended hold names nobody either.
        let holds = "privacy.hold WHERE person_id IS NOT NULL OR case_ref IS NOT NULL";
        assert_eq!(office.bench().count(holds).await, 0);
    }
    office.done().await;
}

/// The host is held, not Ann, and the row is about both.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_on_the_other_person_keeps_the_row_whole() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let hold = office
        .bench()
        .hold("acme.visits", Some(HOST))
        .await
        .unwrap();
    let request = office.waited(ANN).await;
    office.run(request).await;
    office.settle().await;
    assert_eq!(office.run(request).await, Held);
    let whole = "acme.visit WHERE host_id IS NOT NULL AND guest_id IS NOT NULL AND remark <> ''";
    assert_eq!(office.bench().count(whole).await, 2);
    office
        .privacy()
        .end_hold(hold.id, BY, "settled")
        .await
        .unwrap();
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    let hosts = format!("acme.visit WHERE '{HOST}' IN (host_id, guest_id)");
    assert_eq!(office.bench().count(&hosts).await, 2);
    office.done().await;
}

/// A hold comes while the class is about to go. One of the two is first.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_during_a_deletion_keeps_all_or_comes_too_late() {
    let office = Office::open().await;
    let (mut kept, mut gone) = (0, 0);
    for number in 0..24 {
        let person = Uuid::from_u128(0x4ace + number);
        office.join(person, &nick(number as usize)).await;
        let request = office.waited(person).await;
        let hold = async {
            tokio::time::sleep(std::time::Duration::from_millis(number as u64 * 45)).await;
            // However slow the machine is, the last one comes too late.
            let there = format!("acme.answer WHERE person_id = '{person}' AND words IS NOT NULL");
            while number == 23 && office.bench().count(&there).await > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            office.bench().hold("acme.answers", Some(person)).await
        };
        let (_, hold) = tokio::join!(office.run(request), hold);
        office.run(request).await;
        let left = format!("acme.answer WHERE person_id = '{person}' AND words IS NOT NULL");
        let left = office.bench().count(&left).await;
        let marks = format!("acme.mark WHERE answer_id = '{person}'");
        assert_eq!(office.bench().count(&marks).await, left, "never half of it");
        assert_eq!(left == 1, hold.is_ok());
        kept += left;
        gone += 1 - left;
    }
    assert!(kept > 0 && gone > 0, "{kept} kept, {gone} gone");
    office.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn late_writers_are_refused_or_found() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    let pool = office.bench().pool().clone();

    // A job has begun to write. The start waits for it, and sees what it wrote.
    let mut job = pool.begin().await.unwrap();
    still_here(&mut job, ANN).await.unwrap();
    let late = "INSERT INTO acme.customer (person_id, crm_id) VALUES ($1, 'ann-late')";
    let privacy = office.privacy().clone();
    let start = tokio::spawn(async move { privacy.run_deletion(request).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!start.is_finished());
    sqlx::query(late)
        .bind(ANN)
        .execute(&mut *job)
        .await
        .unwrap();
    office.acme.crm.lock().unwrap().insert("ann-late".into());
    job.commit().await.unwrap();
    start.await.unwrap().unwrap();
    assert!(!office.acme.crm.lock().unwrap().contains("ann-late"));

    // The next one is refused.
    let mut job = pool.begin().await.unwrap();
    assert_eq!(code(still_here(&mut job, ANN).await), "privacy.person_gone");
    assert_eq!(
        code(still_here(&mut job, Uuid::nil()).await),
        "privacy.person_gone"
    );
    drop(job);

    // One that never asks is found when it is counted, however often.
    for round in 1..=4 {
        sqlx::query(late).bind(ANN).execute(&pool).await.unwrap();
        office.settle().await;
        office.run(request).await;
        let rows = "acme.customer WHERE crm_id = 'ann-late'";
        // Counted now, and cleared by the next run.
        assert_eq!(office.bench().count(rows).await, 1, "{round}");
        office.run(request).await;
        assert_eq!(office.bench().count(rows).await, 0, "{round}");
        let again = PrivacyAlert::ClassNotCleared {
            request,
            class: "acme.customers".into(),
            code: "rows_again",
        };
        assert_eq!(
            office.bench().alerts().contains(&again),
            round == 3,
            "{round}"
        );
    }
    // Even at the last moment, once every step was done.
    for _ in 0..3 {
        office.settle().await;
        office
            .bench()
            .run("UPDATE privacy.file_removal SET removing_at = NULL")
            .await;
        if office.state(request).await == Done {
            break;
        }
        office.run(request).await;
    }
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// A checkout finished during the start. Nothing more goes until the log knows of it too.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_id_that_turns_up_later_is_logged_and_then_removed() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    let pool = office.bench().pool().clone();
    let save = async |person: Uuid, class: &'static str| {
        let mut tx = pool.begin().await.unwrap();
        let saved = office
            .privacy()
            .save_outside_id(&mut tx, person, class, "ann-new")
            .await;
        tx.commit().await.unwrap();
        saved
    };
    let request = office.waited(ANN).await;
    assert!(!save(ANN, "acme.crm").await.unwrap());
    office.run(request).await;
    assert!(!save(CAT, "acme.crm").await.unwrap());
    assert_eq!(code(save(ANN, "acme.notes").await), "privacy.unknown_class");
    assert_eq!(code(save(ANN, "acme.none").await), "privacy.unknown_class");

    office.acme.crm.lock().unwrap().insert("ann-new".into());
    assert!(save(ANN, "acme.crm").await.unwrap());
    office.bench().log.does(Storage::Fails);
    office.privacy().run_deletion(request).await.unwrap_err();
    assert!(office.acme.crm.lock().unwrap().contains("ann-new"));
    office.bench().log.does(Storage::Works);
    office.run(request).await;
    assert!(!office.acme.crm.lock().unwrap().contains("ann-new"));
    let parts = [1, 2].map(|part| format!("privacy-log/start/{request}/{part}"));
    assert_eq!(office.bench().log.names(), parts);
    // The same again needs no third.
    office.finish(request).await;
    assert!(!save(ANN, "acme.crm").await.unwrap());
    assert_eq!(office.bench().log.names(), parts);
    let counts = "privacy.step WHERE counts = '{\"copies\": 2}'";
    assert_eq!(office.bench().count(counts).await, 1);
    office.done().await;
}

/// A new build splits a class and renames another in the middle of it all.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_class_with_a_new_name_is_still_cleared_and_still_held() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let hold = office.bench().hold("acme.notes", Some(ANN)).await.unwrap();
    let request = office.waited(ANN).await;
    office.acme.does("clear_outside", Does::Fails);
    office.run(request).await;
    assert_eq!(office.run(request).await, Running);

    let mut next = register();
    next.change("acme.notes", |class| class.name = "acme.letters");
    // This class is new, and nobody planned it.
    office
        .bench()
        .run("CREATE TABLE acme.badge (id UUID, person_id UUID)")
        .await;
    let badge = Table::new("acme.badge", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person);
    let badges = super::decided("acme.badges", badge);
    next.add(badges);
    let sql = format!("INSERT INTO acme.badge VALUES (gen_random_uuid(), '{ANN}')");
    office.bench().run(sql).await;
    let next = next.renamed("acme.letters", "acme.notes");
    office.restart_with(next, 0).await;

    office.acme.does("clear_outside", Does::Works);
    for _ in 0..4 {
        office.run(request).await;
        office.settle().await;
    }
    assert_eq!(office.state(request).await, Held);
    let steps = office.steps(request).await;
    assert_eq!(steps, [("acme.letters".into(), "held".into(), None)]);
    assert_eq!(office.bench().count("acme.note").await, 1);
    office
        .privacy()
        .end_hold(hold.id, BY, "settled")
        .await
        .unwrap();
    office.finish(request).await;
    // Even the class that came later.
    assert_eq!(office.bench().count("acme.badge").await, 0);
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// Everything at once, for six people, with holds, late writers and people who withdraw.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn many_jobs_at_once_end_with_each_person_gone_or_untouched() {
    let office = Office::open().await;
    let mut requests = BTreeMap::new();
    for number in 0..6_u128 {
        let person = Uuid::from_u128(0xfade + number);
        office.join(person, &nick(number as usize)).await;
        requests.insert(person, office.waited(person).await);
    }
    let mut work = tokio::task::JoinSet::new();
    for (number, (person, request)) in requests.clone().into_iter().enumerate() {
        for _ in 0..3 {
            let privacy = office.privacy().clone();
            work.spawn(async move {
                for _ in 0..3 {
                    if let Err(error) = privacy.run_deletion(request).await {
                        assert_eq!(error.code(), "privacy.busy", "{error}");
                    }
                }
            });
        }
        let privacy = office.privacy().clone();
        work.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250 * number as u64)).await;
            let _ = privacy.withdraw(request, person).await;
        });
        let (privacy, pool) = (office.privacy().clone(), office.bench().pool().clone());
        work.spawn(async move {
            for _ in 0..5 {
                let mut tx = pool.begin().await.unwrap();
                if still_here(&mut tx, person).await.is_ok() {
                    sqlx::query("UPDATE acme.diary SET words = words WHERE person_id = $1")
                        .bind(person)
                        .execute(&mut *tx)
                        .await
                        .unwrap();
                }
                tx.commit().await.unwrap();
                let mut tx = pool.begin().await.unwrap();
                let _ = privacy
                    .may_delete(&mut tx, "acme.notes", Some(person))
                    .await;
                drop(tx);
                privacy.watch().await.ok();
            }
        });
    }
    while let Some(done) = work.join_next().await {
        done.unwrap();
    }
    let mut gone = 0;
    for (number, (person, request)) in requests.into_iter().enumerate() {
        let who = nick(number);
        if office.state(request).await == RequestState::Withdrawn {
            let whole = format!("acme.answer WHERE person_id = '{person}'");
            assert_eq!(office.bench().count(&whole).await, 1);
            let live = format!("auth.users WHERE id = '{person}' AND status = 'active'");
            assert_eq!(office.bench().count(&live).await, 1);
        } else {
            office.finish(request).await;
            office.assert_gone(person, &who).await;
            gone += 1;
        }
    }
    assert!(gone > 0);
    office.done().await;
}

/// A product changed its mind about a class that a hold cannot stop, and one it keeps now.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_class_that_is_kept_from_now_on_does_not_keep_the_deletion_open() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    let hold = office
        .bench()
        .hold("acme.customers", Some(ANN))
        .await
        .unwrap();
    office.run(request).await;
    let mut next = register();
    next.change("acme.customers", |class| {
        class.on_delete = OnDelete::Keep {
            reason: "the law changed",
        };
        class.hold = CanHold::Yes;
    });
    office.restart_with(next, 0).await;
    office
        .privacy()
        .end_hold(hold.id, BY, "settled")
        .await
        .unwrap();
    office.finish(request).await;
    let kept = "privacy.step WHERE class = 'acme.customers' AND action = 'kept'";
    assert_eq!(office.bench().count(kept).await, 1);
    assert_eq!(office.bench().count("acme.customer").await, 1);
    office.done().await;
}

/// Rows of contract 061 that come after their kind was cleared, by code that did not ask.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn late_records_of_messages_are_cleared_too() {
    let late = [
        (
            "message",
            "(id, dedupe_hash, dedupe_key_id, channel, kind, purpose, inputs, person_id, address,
                 address_hash, address_key_id, expires_at, status, status_at)
             VALUES (gen_random_uuid(), 'x', 'dedupe-1', 'email', 'service', 'p',
                 '{\"a\": \"ann-late\"}', 'ANN', 'ann-late@example.com', 'h', 'address-1', now(),
                 'sent', now())",
        ),
        (
            "suppression",
            "(id, address, address_hash, address_key_id, scope, reason, source, person_id,
                 stopped_at)
             VALUES (gen_random_uuid(), 'ann-late@example.com', 'z', 'address-1', 'all',
                 'unsubscribed', 'import', 'ANN', now())",
        ),
        (
            // It names nobody, and only the message says that it is hers.
            "suppression",
            "(id, address, address_hash, address_key_id, scope, reason, source, message_id,
                 stopped_at)
             SELECT gen_random_uuid(), 'ann-late@example.com', 'y', 'address-1', 'all',
                 'hard_bounce', 'provider_event', id, now()
             FROM delivery.message WHERE dedupe_hash = 'x'",
        ),
        (
            "unsubscribe_token",
            "(id, token_hash, person_id, address, address_hash, address_key_id, purpose, expires_at)
             VALUES (gen_random_uuid(), 'z', 'ANN', 'ann-late@example.com', 'z', 'address-1', 'p',
                 now() + interval '1 day')",
        ),
        (
            "throttle_claim",
            "(id, person_id, throttle_key, state, reserved_at)
             VALUES (gen_random_uuid(), 'ANN', 'ann-late', 'released', now())",
        ),
        (
            "consent_record",
            "(id, person_id, purpose, decision, decided_at, place, action, evidence, imported)
             VALUES (gen_random_uuid(), 'ANN', 'p', 'granted', now(), 'x', 'imported',
                 'ann-late', true)",
        ),
    ];
    // The second time, the erasure has forgotten whose it was.
    for forgotten in [false, true] {
        let office = Office::open().await;
        office.join(ANN, "ann").await;
        let request = office.waited(ANN).await;
        office.acme.does("clear_outside", Does::Fails);
        office.run(request).await;
        if forgotten {
            let compact = "UPDATE delivery.erasure SET person_id = NULL";
            office.bench().run(compact).await;
        }
        // A stop comes twice, which the erasure has only once.
        for rows in [&late[1..2], &late[..]] {
            for (table, row) in rows {
                let row = row.replace("ANN", &ANN.to_string());
                let sql = format!("INSERT INTO delivery.{table} {row}");
                office.bench().run(sql).await;
            }
            assert_eq!(office.turns(request).await, Running);
        }
        office.acme.does("clear_outside", Does::Works);
        // What came last is counted once nothing else is left.
        office.finish(request).await;
        assert_eq!(office.find("ann-late").await, []);
        let named = office.find(&ANN.to_string()).await;
        let named: Vec<_> = named.iter().map(|(table, _)| table.as_str()).collect();
        let known = ["acme.left_us", "auth.users", "delivery.erasure"];
        assert_eq!(named, known[..3 - usize::from(forgotten)]);
        office.done().await;
    }
}

/// The row of a file comes between the look at the files and the clearing of the rows.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_file_that_comes_during_the_clearing_is_logged_first() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office.bench().files.save("ann/late.pdf", b"x");
    let request = office.waited(ANN).await;
    // The job has read which files there are, and waits for this row before it clears any.
    let mut writer = office.bench().pool().begin().await.unwrap();
    sqlx::query("SELECT FROM acme.answer WHERE person_id = $1 FOR UPDATE")
        .bind(ANN)
        .execute(&mut *writer)
        .await
        .unwrap();
    let writes = async {
        while office.bench().count("pg_locks WHERE NOT granted").await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        sqlx::query("INSERT INTO acme.mark (answer_id, file_key) VALUES ($1, 'ann/late.pdf')")
            .bind(ANN)
            .execute(&mut *writer)
            .await
            .unwrap();
        writer.commit().await.unwrap();
    };
    tokio::join!(office.run(request), writes);
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    let parts = [1, 2].map(|part| format!("privacy-log/start/{request}/{part}"));
    assert_eq!(office.bench().log.names(), parts);
    office.done().await;
}
