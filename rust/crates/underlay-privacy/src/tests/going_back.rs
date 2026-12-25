//! A backup is restored, and every deletion made since is made again before the door opens.

use std::process::Command;

use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection};
use uuid::Uuid;

use super::bench::{Storage, BY};
use super::deleting::{ANN, CAT};
use super::office::{everything_of, Does, Office, WAIT};
use super::requests::{code, crash_after};
use crate::{DeleteGuard, LogProblem, PrivacyAlert, RequestKind, RequestState, ShutBecause};

use RequestState::{Approved, Checked, Done, Running};

const DAN: Uuid = Uuid::from_u128(0xda4);
const EVE: Uuid = Uuid::from_u128(0xe7e);

/// A copy of the whole database, made and put back by Postgres itself.
pub(super) struct Backup {
    options: PgConnectOptions,
    name: String,
    /// A real dump, or else a copy beside it, which is quicker.
    dump: Option<tempfile::TempDir>,
    copy: &'static str,
}

impl Backup {
    pub(super) async fn take(office: &Office) -> Self {
        Self::take_as(office, "kept").await
    }

    async fn take_as(office: &Office, copy: &'static str) -> Self {
        let backup = Self {
            copy,
            ..Self::of(office, None)
        };
        let (name, copy) = (&backup.name, backup.copy());
        let cut = format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'"
        );
        backup
            .run(&[cut, format!("CREATE DATABASE {copy} TEMPLATE {name}")])
            .await;
        backup
    }

    fn of(office: &Office, dump: Option<tempfile::TempDir>) -> Self {
        Self {
            options: PgConnectOptions::clone(&office.bench().pool().connect_options()),
            name: office.bench().db.database_name().to_owned(),
            dump,
            copy: "kept",
        }
    }

    fn dump(office: &Office) -> Self {
        let backup = Self::of(office, Some(tempfile::tempdir().unwrap()));
        backup.program("pg_dump", &["--format=custom", "--file"], &backup.name);
        backup
    }

    fn copy(&self) -> String {
        format!("{}_{}", self.name, self.copy)
    }

    fn program(&self, name: &str, flags: &[&str], database: &str) {
        let file = self.dump.as_ref().unwrap().path().join("backup");
        let url = self.options.clone().database(database).to_url_lossy();
        // Only sqlx knows what follows the question mark.
        let url = url.as_str().split('?').next().unwrap();
        let mut program = Command::new(name);
        program.args(flags).arg(file).args(["--dbname", url]);
        let done = program
            .output()
            .unwrap_or_else(|error| panic!("this needs {name}: {error}"));
        // An older server does not know every setting of a newer program.
        let said = String::from_utf8_lossy(&done.stderr);
        let fine = said
            .lines()
            .all(|line| !line.contains("error:") || line.contains("transaction_timeout"));
        assert!(done.status.success() || fine, "{said}");
    }

    async fn run(&self, statements: &[String]) {
        let options = self.options.clone().database("postgres");
        let mut server: PgConnection = options.connect().await.unwrap();
        for sql in statements {
            sqlx::raw_sql(AssertSqlSafe(sql.as_str()))
                .execute(&mut server)
                .await
                .unwrap();
        }
        server.close().await.unwrap();
    }

    /// Everything since it was made is gone. It can be put back again.
    pub(super) async fn put_back(&self) {
        let name = &self.name;
        let from = match self.dump {
            Some(_) => "template0".to_owned(),
            None => self.copy(),
        };
        self.run(&[
            format!("DROP DATABASE {name} WITH (FORCE)"),
            format!("CREATE DATABASE {name} TEMPLATE {from}"),
        ])
        .await;
        if self.dump.is_some() {
            self.program("pg_restore", &["--no-owner"], name);
        }
    }

    pub(super) async fn drop(self) {
        if self.dump.is_none() {
            self.run(&[format!("DROP DATABASE {} WITH (FORCE)", self.copy())])
                .await;
        }
    }
}

/// Run it until it opens the door.
pub(super) async fn restore(office: &Office) {
    let mut waiting = Vec::new();
    for _ in 0..3 {
        waiting = office.privacy().restore(BY).await.unwrap().waiting;
        if waiting.is_empty() {
            assert!(office.privacy().is_open().await);
            return;
        }
    }
    panic!("the door stays shut: {waiting:?}");
}

/// Ann is gone, Cat is going, Eve came and went, Dan is held, and none of it is in the
/// backup. A customer and a file of each came later too.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_real_backup_from_before_brings_nobody_back() {
    let mut office = Office::open().await;
    for (person, who) in [(ANN, "ann"), (CAT, "cat"), (DAN, "dan")] {
        office.join(person, who).await;
    }
    let dans = everything_of(&office, DAN, "dan").await;
    let backup = Backup::dump(&office);

    office.join(EVE, "eve").await;
    let mut requests = Vec::new();
    for (person, who) in [(ANN, "ann"), (EVE, "eve"), (CAT, "cat")] {
        let bench = office.bench();
        bench.files.save(&format!("{who}/late.pdf"), b"late");
        bench
            .run(format!(
                "INSERT INTO acme.customer (person_id, crm_id) VALUES ('{person}', '{who}-late');
                 INSERT INTO acme.answer (person_id, file_key) VALUES ('{person}', '{who}/late.pdf')"
            ))
            .await;
        office
            .acme
            .crm
            .lock()
            .unwrap()
            .insert(format!("{who}-late"));
        requests.push((person, who, office.waited(person).await));
    }
    for (person, who, request) in &requests {
        if *person == CAT {
            // The system elsewhere does not answer, and storage keeps the files.
            office.acme.does("clear_outside", Does::Hangs);
            assert_eq!(office.run(*request).await, Running);
        } else {
            office.finish(*request).await;
            office.assert_gone(*person, who).await;
        }
    }
    let hold = office
        .bench()
        .hold("acme.notes", Some(DAN))
        .await
        .unwrap()
        .id;

    // The same backup twice, because the second restore must know all of it too.
    for number in 1..=2 {
        backup.put_back().await;
        // Files are not in a backup of the database, and a provider's copies are not either.
        assert_eq!(office.bench().count("privacy.request").await, 0);
        let anns = "acme.note WHERE words = 'ann-words'";
        assert_eq!(office.bench().count(anns).await, 1);
        office.restart_at(number).await;
        assert!(!office.privacy().is_open().await);
        let mut conn = office.bench().pool().acquire().await.unwrap();
        let refused = office
            .privacy()
            .may_delete(&mut conn, "acme.diary", Some(DAN))
            .await;
        assert!(refused.is_err());
        drop(conn);
        assert_eq!(
            code(office.privacy().run_schedule().await),
            "privacy.restoring"
        );

        // One provider that does not answer keeps nobody else out.
        let does = if number == 1 {
            Does::Hangs
        } else {
            Does::Works
        };
        office.acme.does("clear_outside", does);
        let restored = office.privacy().restore(BY).await.unwrap();
        assert_eq!(restored.holds, [hold]);
        let mut repeated = restored.deletions.clone();
        repeated.sort();
        let mut expected: Vec<_> = requests.iter().map(|(.., request)| *request).collect();
        expected.sort();
        assert_eq!(repeated, expected);
        assert_eq!(restored.waiting, []);
        assert!(office.privacy().is_open().await);
        for who in ["ann", "cat", "eve"] {
            let words = format!("acme.note WHERE words = '{who}-words'");
            assert_eq!(office.bench().count(&words).await, 0);
        }
        office.acme.does("clear_outside", Does::Works);
        for (person, who, request) in &requests {
            office.finish(*request).await;
            let left = format!("{who}-(late|crm)");
            assert!(!office
                .acme
                .crm
                .lock()
                .unwrap()
                .iter()
                .any(|id| id.starts_with(who)));
            assert_eq!(office.find(&left).await, []);
            assert!(!office
                .bench()
                .files
                .names()
                .contains(&format!("{who}/late.pdf")));
            if *person != EVE {
                office.assert_gone(*person, who).await;
            }
        }
        // Nobody else, and the hold is there.
        assert_eq!(
            everything_of(&office, DAN, "dan").await.len(),
            dans.len() + 1
        );
        let held = office.bench().may_delete("acme.notes", Some(DAN)).await;
        assert_eq!(held, Err("privacy.held"));
        // Once more is no harm.
        let again = office.privacy().restore(BY).await.unwrap();
        assert_eq!(again, crate::Restored::default());
    }
    backup.drop().await;
    office.done().await;
}

/// A crash between any two steps of the restore, then once more.
async fn crash_in_restore(from: usize) {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    let backup = Backup::take(&office).await;
    let mut requests = Vec::new();
    for (person, who) in [(ANN, "ann"), (CAT, "cat")] {
        let request = office.waited(person).await;
        requests.push((person, who, request));
        office.run(request).await;
    }
    office.finish(requests[0].2).await;
    let (mut stops, mut number, mut finished) = (from, 0, false);
    while !finished {
        number += 1;
        backup.put_back().await;
        office.restart_at(number).await;
        let restored = crash_after(stops, office.privacy().restore(BY)).await;
        finished = restored.is_some();
        let is_open = office.privacy().is_open().await;
        if let Some(restored) = restored {
            // A part that was too slow leaves classes that wait, and then the door is shut.
            let waiting = restored.unwrap().waiting;
            assert_eq!(is_open, waiting.is_empty(), "{stops}: {waiting:?}");
        }
        // Whatever is half done, the door is shut. Only the last wait of all, for the
        // answer to the commit that opens it, finds it open.
        if !is_open {
            // Another process takes over.
            office.restart_at(number).await;
            restore(&office).await;
        }
        for (.., request) in &requests {
            let steps = office.steps(*request).await;
            let waits = steps.iter().any(|(_, state, _)| state == "waiting");
            assert!(!waits, "{stops}: {steps:?}");
        }
        for (person, who, _) in &requests {
            let note = format!("acme.note WHERE words LIKE '{who}-%'");
            assert_eq!(office.bench().count(&note).await, 0, "{stops}");
            let open = format!("auth.users WHERE id = '{person}' AND status = 'active'");
            assert_eq!(office.bench().count(&open).await, 0, "{stops}");
        }
        for (person, who, request) in &requests {
            office.finish(*request).await;
            office.acme.crm.lock().unwrap().clear();
            office.assert_gone(*person, who).await;
            let row = format!("privacy.request WHERE id = '{request}' AND state = 'done'");
            assert_eq!(office.bench().count(&row).await, 1);
        }
        stops += 80;
    }
    assert!(stops > 200, "only {stops}");
    backup.drop().await;
    office.done().await;
}

macro_rules! crashes {
    ($($name:ident: $from:literal),*) => {$(
        #[tokio::test]
        #[ignore = "requires Postgres"]
        async fn $name() {
            crash_in_restore($from).await;
        }
    )*};
}
crashes!(
    a_crash_in_a_restore_1: 3, a_crash_in_a_restore_2: 13, a_crash_in_a_restore_3: 23,
    a_crash_in_a_restore_4: 33, a_crash_in_a_restore_5: 43, a_crash_in_a_restore_6: 53,
    a_crash_in_a_restore_7: 63, a_crash_in_a_restore_8: 73
);

/// The backup is minutes old, and nobody raised the number.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_nobody_announced_is_noticed_by_any_missing_start_or_part() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    let cats = office.waited(CAT).await;
    let before = Backup::take(&office).await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    // The first part is in this one, and the second is not.
    let between = Backup::take_as(&office, "between").await;
    let mut tx = office.bench().pool().begin().await.unwrap();
    office.acme.crm.lock().unwrap().insert("ann-new".into());
    assert!(office
        .privacy()
        .save_outside_id(&mut tx, ANN, "acme.crm", "ann-new")
        .await
        .unwrap());
    tx.commit().await.unwrap();
    office.acme.does("clear_outside", Does::Fails);
    office.run(request).await;
    for done in [false, true] {
        if done {
            office.acme.does("clear_outside", Does::Works);
            office.finish(request).await;
            // Whatever was removed is there again, to see that it goes.
            office.acme.crm.lock().unwrap().insert("ann-new".into());
        }
        for backup in [&before, &between] {
            backup.put_back().await;
            office.bench().alerts();
            office.restart_at(0).await;
            let shut = PrivacyAlert::DoorShut(ShutBecause::HoldsMissing);
            assert!(office.bench().alerts().contains(&shut));
            // Cat may have changed her mind since.
            office.privacy().run_deletion(cats).await.unwrap();
            assert_eq!(office.state(cats).await, Approved);
            assert_eq!(
                code(office.privacy().not_restored(BY).await),
                "privacy.holds_missing"
            );
            assert_eq!(
                code(office.privacy().restore(BY).await),
                "privacy.raise_number"
            );
            office.restart_at(1).await;
            office.acme.does("clear_outside", Does::Works);
            restore(&office).await;
            assert_eq!(office.state(cats).await, Checked);
            assert!(!office.acme.crm.lock().unwrap().contains("ann-new"));
            office.finish(request).await;
            office.assert_gone(ANN, "ann").await;
            office.acme.crm.lock().unwrap().insert("ann-new".into());
        }
        // Back to where it was running.
        between.put_back().await;
        office.restart_at(1).await;
        restore(&office).await;
    }
    before.drop().await;
    between.drop().await;
    office.done().await;
}

/// Between two looks at the log. The job looks again before it starts anyone.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_start_right_after_a_quiet_restore_finds_out() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    let (anns, cats) = (office.waited(ANN).await, office.waited(CAT).await);
    let backup = Backup::take(&office).await;
    office.privacy().withdraw(cats, CAT).await.unwrap();
    office.run(anns).await;
    backup.put_back().await;
    office.privacy().run_deletion(cats).await.unwrap_err();
    assert_eq!(office.state(cats).await, Approved);
    assert!(!office.privacy().is_open_now().await.unwrap());
    backup.drop().await;
    office.done().await;
}

/// It crashed after it wrote a part, and another ID was saved meanwhile.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_part_that_was_written_and_not_confirmed_is_no_restore() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    office.acme.does("clear_outside", Does::Fails);
    assert_eq!(office.run(request).await, Running);
    let crashed = "UPDATE privacy.request SET logged_at = NULL, log_parts = 0";
    office.bench().run(crashed).await;
    office.acme.does("clear_outside", Does::Works);
    let mut tx = office.bench().pool().begin().await.unwrap();
    office.acme.crm.lock().unwrap().insert("ann-new".into());
    office
        .privacy()
        .save_outside_id(&mut tx, ANN, "acme.crm", "ann-new")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    office.bench().alerts();
    office.restart_at(0).await;
    assert!(office.privacy().is_open().await);
    office.privacy().watch().await.unwrap();
    assert_eq!(office.bench().alerts(), []);
    let parts = [1, 2].map(|part| format!("privacy-log/start/{request}/{part}"));
    assert_eq!(office.bench().log.names(), parts);
    office.finish(request).await;
    assert_eq!(office.acme.crm.lock().unwrap().len(), 0);
    office.done().await;
}

/// Requests, approvals and withdrawals since the backup are lost, so all are asked again.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deletion_that_had_not_started_needs_everything_again() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    let export = office.desk.ask(RequestKind::Export, ANN).await.unwrap().id;
    let backup = Backup::take(&office).await;
    office.privacy().withdraw(request, ANN).await.unwrap();
    backup.put_back().await;
    office.restart_at(1).await;
    let restored = office.privacy().restore(BY).await.unwrap();
    assert_eq!(restored, crate::Restored::default());
    assert_eq!(office.state(request).await, Checked);
    assert_eq!(office.state(export).await, RequestState::Withdrawn);
    office.acme.warned.lock().unwrap().clear();
    assert_eq!(office.run(request).await, Checked);
    office.approve(request).await.unwrap();
    assert_eq!(office.acme.warned.lock().unwrap().len(), 1);
    assert_eq!(office.run(request).await, Approved);
    office.pass(request, WAIT).await;
    assert_eq!(office.run(request).await, Running);

    // The same if the log is lost and someone opens the door without it.
    backup.put_back().await;
    office.bench().log.does(Storage::Fails);
    office.restart_at(2).await;
    office
        .privacy()
        .open_without_log(BY, "the log burnt down")
        .await
        .unwrap();
    assert_eq!(office.state(request).await, Checked);
    backup.drop().await;
    office.done().await;
}

/// Before anyone noticed the restore, Ann was asked about again, and that one began.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_second_deletion_of_the_same_person_takes_over_the_first() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let backup = Backup::take(&office).await;
    office
        .bench()
        .run(format!(
            "INSERT INTO acme.customer (person_id, crm_id) VALUES ('{ANN}', 'ann-late')"
        ))
        .await;
    office.acme.crm.lock().unwrap().insert("ann-late".into());
    office.acme.does("clear_outside", Does::Fails);
    let first = office.waited(ANN).await;
    office.run(first).await;
    let entry = format!("privacy-log/start/{first}/1");
    let sealed = office
        .bench()
        .log
        .files
        .lock()
        .unwrap()
        .remove(&entry)
        .unwrap();

    backup.put_back().await;
    office.restart_at(0).await;
    let second = office.waited(ANN).await;
    office.run(second).await;
    office.bench().log.save(&entry, &sealed);
    office.privacy().watch().await.unwrap();
    assert!(!office.privacy().is_open_now().await.unwrap());
    office.acme.does("clear_outside", Does::Works);
    office.restart_at(1).await;
    restore(&office).await;
    assert!(office.acme.crm.lock().unwrap().is_empty());
    office.finish(second).await;
    assert_eq!(office.state(first).await, Done);
    office.assert_gone(ANN, "ann").await;
    office.privacy().watch().await.unwrap();
    assert!(office.privacy().is_open().await);
    backup.drop().await;
    office.done().await;
}

/// In the backup they still pay, until contract 062 has caught up.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_door_waits_for_a_subscription_that_looks_live_again() {
    let mut office = Office::open().await;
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
    let backup = Backup::take(&office).await;
    let over = "UPDATE payment.subscription SET status = 'canceled', ended_at = now()";
    office.bench().run(over).await;
    let request = office.waited(ANN).await;
    office.finish(request).await;
    backup.put_back().await;
    office.restart_at(1).await;
    let restored = office.privacy().restore(BY).await.unwrap();
    // Their account goes last, so it waits too.
    let waiting: Vec<_> = { restored.waiting.iter() }
        .filter(|(_, class)| !class.starts_with("auth."))
        .collect();
    assert_eq!(waiting, [&(request, "payment.link".to_owned())]);
    let charging = PrivacyAlert::ClassNotCleared {
        request,
        class: "payment.link".into(),
        code: "still_charging",
    };
    assert!(office.bench().alerts().contains(&charging));
    assert!(!office.privacy().is_open().await);
    // Everything else about her went already, and nobody can do more meanwhile.
    assert_eq!(office.bench().count("acme.note").await, 0);
    assert_eq!(office.run(request).await, Running);
    office.bench().run(over).await;
    restore(&office).await;
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    backup.drop().await;
    office.done().await;
}

/// Whoever can write to the log's storage can shut the door, but never delete anyone.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_planted_changed_or_lost_start_deletes_nobody() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    let cats = everything_of(&office, CAT, "cat").await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    let real = format!("privacy-log/start/{request}/1");
    let sealed = office.bench().log.files.lock().unwrap()[&real].clone();
    let planted = Uuid::from_u128(5);
    let fake = format!("privacy-log/start/{planted}/1");
    let entry = |name: &str, problem| PrivacyAlert::LogEntry {
        name: name.to_owned(),
        problem,
    };
    // Made up, or a real one under another name.
    for (number, bytes) in [(1, b"planted".to_vec()), (2, sealed.clone())] {
        office.bench().log.save(&fake, &bytes);
        office.privacy().watch().await.unwrap();
        assert!(!office.privacy().is_open_now().await.unwrap());
        office.restart_at(number).await;
        assert_eq!(
            code(office.privacy().restore(BY).await),
            "privacy.log_entry_bad"
        );
        let bad = entry(&fake, LogProblem::CannotBeOpened);
        assert!(office.bench().alerts().contains(&bad));
        office.bench().log.files.lock().unwrap().remove(&fake);
        restore(&office).await;
    }
    // Lost, and written again. A later part is not taken for the first.
    office.bench().log.files.lock().unwrap().clear();
    office.privacy().watch().await.unwrap();
    assert!(office
        .bench()
        .alerts()
        .contains(&entry(&real, LogProblem::Gone)));
    assert_eq!(office.bench().log.names(), std::slice::from_ref(&real));
    office.privacy().watch().await.unwrap();
    assert!(office.privacy().is_open().await);
    assert_eq!(everything_of(&office, CAT, "cat").await, cats);
    office.finish(request).await;

    // Old enough, it goes.
    let log = &office.privacy().settings().log;
    let sealed = office.bench().log.files.lock().unwrap()[&real].clone();
    let mut body = log.open(&real, &sealed).unwrap();
    let old = |days| chrono::Utc::now() - chrono::Duration::days(days);
    for (days, left) in [(36, 1), (38, 0)] {
        body["written_at"] = serde_json::to_value(old(days)).unwrap();
        office.bench().log.save(&real, &log.seal(&real, &body));
        office
            .bench()
            .run(format!(
                "UPDATE privacy.request SET logged_at = now() - interval '{days} days'"
            ))
            .await;
        office.privacy().watch().await.unwrap();
        assert_eq!(office.bench().log.names().len(), left, "{days}");
    }
    office.privacy().watch().await.unwrap();
    assert!(office.privacy().is_open().await);
    assert_eq!(office.bench().alerts(), []);
    office.done().await;
}
