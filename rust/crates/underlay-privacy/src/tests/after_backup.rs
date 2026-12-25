//! What came after the backup and after the start: late IDs and files, holds, lost parts,
//! and rows that only a time tells apart.

use uuid::Uuid;

use super::bench::{Storage, BY};
use super::deleting::{ANN, CAT};
use super::exports::proved;
use super::going_back::{restore, Backup};
use super::office::{Does, Office, WAIT};
use super::requests::code;
use crate::{LogProblem, PrivacyAlert, RequestState};

use RequestState::{Done, Held, Running};

/// A customer that a checkout made after the start.
async fn late_customer(office: &Office) {
    office.acme.crm.lock().unwrap().insert("ann-new".into());
    let mut tx = office.bench().pool().begin().await.unwrap();
    let saved = office.privacy();
    let saved = saved.save_outside_id(&mut tx, ANN, "acme.crm", "ann-new");
    assert!(saved.await.unwrap());
    tx.commit().await.unwrap();
}

/// The old copy has all but one step done, and could finish before anyone looks.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_quietly_restored_copy_does_not_finish_without_the_last_id() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    office.settle().await;
    let backup = Backup::take(&office).await;
    late_customer(&office).await;
    office.acme.does("clear_outside", Does::Fails);
    office.run(request).await;
    backup.put_back().await;
    office.acme.does("clear_outside", Does::Works);
    for _ in 0..3 {
        let _ = office.privacy().run_deletion(request).await;
        assert_eq!(office.state(request).await, Running);
    }
    assert!(!office.privacy().is_open_now().await.unwrap());
    office.restart_at(1).await;
    restore(&office).await;
    assert!(office.acme.crm.lock().unwrap().is_empty());
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    backup.drop().await;
    office.done().await;
}

/// It named what nobody can name now, so the door stays shut until someone looks.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_start_with_a_part_missing_before_its_last_one_opens_no_door() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let backup = Backup::take(&office).await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    late_customer(&office).await;
    office.run(request).await;
    let first = format!("privacy-log/start/{request}/1");
    let lost = { office.bench().log.files.lock().unwrap() }.remove(&first);
    backup.put_back().await;
    office.bench().alerts();
    office.restart_at(1).await;
    let refused = office.privacy().restore(super::bench::BY).await;
    assert_eq!(code(refused), "privacy.log_entry_bad");
    let gone = PrivacyAlert::LogEntry {
        name: first.clone(),
        problem: LogProblem::Gone,
    };
    assert!(office.bench().alerts().contains(&gone));
    // Another copy of the log had it.
    office.bench().log.save(&first, &lost.unwrap());
    restore(&office).await;
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    backup.drop().await;
    office.done().await;
}

/// No backup has the row that named it, so only the log can say that the file is hers.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_file_that_came_after_the_start_is_known_after_a_restore() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let backup = Backup::take(&office).await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    office.bench().files.save("ann/late.pdf", b"late");
    let late = "INSERT INTO acme.answer (person_id, file_key) VALUES ('ANN', 'ann/late.pdf')";
    let late = late.replace("ANN", &ANN.to_string());
    office.bench().run(late).await;
    office.time_passes().await;
    for _ in 0..2 {
        office.run(request).await;
    }
    let going = "privacy.file_removal WHERE storage_key = 'ann/late.pdf'";
    assert_eq!(office.bench().count(going).await, 1);
    assert_eq!(office.bench().log.names().len(), 2);
    backup.put_back().await;
    office.restart_at(1).await;
    restore(&office).await;
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    backup.drop().await;
    office.done().await;
}

/// Three owners of one mailbox. Its times come from the log after each restore.
async fn only_their_own_time(person: Option<Uuid>) {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    office
        .bench()
        .run(
            "INSERT INTO acme.note (address, words, written_at) VALUES
                 ('desk@example.com', 'first-owner', '2024-06-01Z'),
                 ('Desk@Example.com', 'dee-words', '2025-02-15Z'),
                 ('desk@example.com', 'third-owner', '2025-09-01Z')",
        )
        .await;
    let backup = Backup::take(&office).await;
    let desk = proved("desk@example.com", Some(("2025-01-01", "2025-06-01")));
    let request = office.ask(person, vec![desk]).await;
    office.approve(request).await.unwrap();
    office.pass(request, WAIT).await;
    assert_eq!(office.turns(request).await, Done);
    for number in 1..=2 {
        backup.put_back().await;
        office.restart_at(number).await;
        restore(&office).await;
        let left: Vec<String> = sqlx::query_scalar(
            "SELECT words FROM acme.note WHERE address ~* 'desk' ORDER BY written_at",
        )
        .fetch_all(office.bench().pool())
        .await
        .unwrap();
        assert_eq!(left, ["first-owner", "third-owner"]);
        assert_eq!(office.turns(request).await, Done);
    }
    backup.drop().await;
    office.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_knows_when_an_address_was_theirs() {
    only_their_own_time(Some(ANN)).await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_knows_when_an_address_was_theirs_with_no_account() {
    only_their_own_time(None).await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_repeats_the_holds_before_the_deletions() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let backup = Backup::take(&office).await;
    for class in ["acme.answers", "auth.methods"] {
        office.bench().hold(class, Some(ANN)).await.unwrap();
    }
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Held);
    backup.put_back().await;
    office.restart_at(1).await;
    restore(&office).await;
    assert_eq!(office.turns(request).await, Held);
    let answers = "acme.answer WHERE words = 'ann-answer'";
    assert_eq!(office.bench().count(answers).await, 1);
    let methods = format!("auth.removed_credential WHERE user_id = '{ANN}'");
    assert_eq!(office.bench().count(&methods).await, 2);
    backup.drop().await;
    office.done().await;
}

/// The copy started the same request again, under another ID of its own.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restored_copy_that_started_the_same_request_is_logged_too() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    let backup = Backup::take(&office).await;
    office.run(request).await;
    let first = format!("privacy-log/start/{request}/1");
    let sealed = { office.bench().log.files.lock().unwrap() }.remove(&first);
    backup.put_back().await;
    office.restart_at(0).await;
    office.bench().log.does(Storage::CannotSave);
    office.privacy().run_deletion(request).await.unwrap_err();
    assert_eq!(office.state(request).await, Running);
    office.bench().log.does(Storage::Works);
    office.bench().log.save(&first, &sealed.unwrap());
    office.restart_at(1).await;
    restore(&office).await;
    // The first part has the other ID, so a second one has this.
    let parts = [1, 2].map(|part| format!("privacy-log/start/{request}/{part}"));
    assert_eq!(office.bench().log.names(), parts);
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    backup.drop().await;
    office.done().await;
}

/// Staff knew an old address the first time, and not when they were asked again.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_only_the_first_of_two_deletions_knew_goes_too() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let note = "INSERT INTO acme.note (address, words, written_at)
        VALUES ('desk@example.com', 'desk-words', '2025-02-15Z')";
    office.bench().run(note).await;
    let backup = Backup::take(&office).await;
    let desk = proved("desk@example.com", Some(("2025-01-01", "2025-06-01")));
    let first = office.ask(Some(ANN), vec![desk]).await;
    office.approve(first).await.unwrap();
    office.pass(first, WAIT).await;
    office.finish(first).await;
    let entry = format!("privacy-log/start/{first}/1");
    let sealed = { office.bench().log.files.lock().unwrap() }.remove(&entry);

    backup.put_back().await;
    office.restart_at(0).await;
    let second = office.waited(ANN).await;
    office.run(second).await;
    office.bench().log.save(&entry, &sealed.unwrap());
    office.restart_at(1).await;
    restore(&office).await;
    office.finish(second).await;
    office.finish(first).await;
    assert_eq!(office.find("desk-words").await, []);
    let told = "acme.left_us WHERE address = 'desk@example.com'";
    assert_eq!(office.bench().count(told).await, 1);
    office.assert_gone(ANN, "ann").await;
    backup.drop().await;
    office.done().await;
}

/// The door was opened without the log, so she was deleted again. Then the log is found.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_first_start_that_is_found_after_the_second_one_ended_shuts_nobody_out() {
    for shell_gone in [false, true] {
        let mut office = Office::open().await;
        office.join(ANN, "ann").await;
        office.join(CAT, "cat").await;
        let backup = Backup::take(&office).await;
        // Only the first deletion knew this one, and the provider did not remove it.
        office.acme.crm.lock().unwrap().insert("ann-late".into());
        let late =
            format!("INSERT INTO acme.customer (person_id, crm_id) VALUES ('{ANN}', 'ann-late')");
        office.bench().run(late).await;
        office.acme.does("clear_outside", Does::Fails);
        let first = office.waited(ANN).await;
        office.run(first).await;
        office.acme.does("clear_outside", Does::Works);
        let cats = office.waited(CAT).await;
        office.finish(cats).await;
        let old = std::mem::take(&mut *office.bench().log.files.lock().unwrap());
        assert_eq!(old.len(), 2);

        backup.put_back().await;
        office.bench().log.does(Storage::Fails);
        office.restart_at(1).await;
        let opened = office.privacy().open_without_log(BY, "it burnt down").await;
        opened.unwrap();
        office.bench().log.does(Storage::Works);
        office.privacy().watch().await.unwrap();
        let second = office.waited(ANN).await;
        office.finish(second).await;
        if shell_gone {
            let clean = "DELETE FROM acme.left_us; UPDATE delivery.erasure SET person_id = NULL";
            office.bench().run(clean).await;
            office.privacy().run_schedule().await.unwrap();
            let shell = format!("auth.users WHERE id = '{ANN}'");
            assert_eq!(office.bench().count(&shell).await, 0);
        }

        // Only the first erasure or none knows of a row that came after both.
        let late = format!(
            "INSERT INTO delivery.throttle_claim (id, person_id, throttle_key, state, reserved_at)
             VALUES (gen_random_uuid(), '{ANN}', 'ann-late', 'released', now())"
        );
        office.bench().run(late).await;
        for (name, body) in &old {
            office.bench().log.save(name, body);
        }
        office.privacy().watch().await.unwrap();
        assert!(!office.privacy().is_open_now().await.unwrap());
        office.restart_at(2).await;
        restore(&office).await;
        assert!(office.privacy().is_open_now().await.unwrap());
        assert!(office.acme.crm.lock().unwrap().is_empty());
        office.finish(first).await;
        office.finish(cats).await;
        assert_eq!(office.find("ann-late").await, []);
        office.assert_gone(CAT, "cat").await;
        if shell_gone {
            let words = "acme.note WHERE words = 'ann-words'";
            assert_eq!(office.bench().count(words).await, 0);
        } else {
            office.assert_gone(ANN, "ann").await;
        }
        backup.drop().await;
        office.done().await;
    }
}
