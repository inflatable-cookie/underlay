//! What is in an export: all of one person's rows, none of anyone else's, and all of it
//! from one moment.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Seek};

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::bench::{audit_table, Bench, Storage, BY};
use super::two_people::{event, events, EVENTS};
use super::{decided, owned};
use crate::export::Subject;
use crate::{
    Class, Kind, KnownAs, KnownAsKind, LeadsTo, PrivacyAlert, PrivacyError, Register, Table,
};

pub(super) const ANN: Uuid = Uuid::from_u128(0xa1);
pub(super) const BOB: Uuid = Uuid::from_u128(0xb0b);

pub(super) const NOTES: &str = "
    CREATE TABLE acme.note (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID, address TEXT,
        written_at TIMESTAMPTZ NOT NULL DEFAULT now(), words TEXT, remarks TEXT, pin TEXT,
        extra JSONB, file_key TEXT);
    CREATE TABLE acme.reply (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        note_id UUID NOT NULL REFERENCES acme.note (id), words TEXT);";

pub(super) fn notes() -> Class {
    let note = LeadsTo::PersonOrAddress {
        person: "person_id",
        address: "address",
        written_at: "written_at",
    };
    let extra = Kind::Json(vec![
        ("colour", Kind::Personal),
        ("tags", Kind::Json(vec![("name", Kind::OwnText)])),
        ("about", Kind::OthersText),
    ]);
    let note = Table::new("acme.note", note)
        .columns("id written_at", Kind::Plain)
        .columns("person_id", Kind::Person)
        .columns("address", Kind::Personal.exported())
        .columns("words", Kind::OwnText.exported())
        .columns("remarks", Kind::OthersText)
        .columns("pin", Kind::Secret)
        .columns("extra", extra.exported())
        .columns("file_key", Kind::File { store: "files" }.exported());
    let reply = LeadsTo::Row {
        key: "note_id",
        table: "acme.note",
    };
    let reply = Table::new("acme.reply", reply)
        .columns("id note_id", Kind::Plain)
        .columns("words", Kind::OwnText.exported());
    let mut class = decided("acme.notes", note);
    class.tables.push(reply);
    class
}

/// Everything Underlay has on this branch, with Acme's notes and events.
pub(super) async fn bench() -> Bench {
    let mut parts = super::underlay();
    let mut acme = super::parts::product();
    acme.classes.extend([notes(), events(event())]);
    parts.extend([audit_table(), acme]);
    let migrations = super::parts::migrations();
    let own = { migrations.iter() }
        .map(String::as_str)
        .filter(|sql| !sql.contains("privacy.restore_mark"));
    let people = format!(
        "INSERT INTO auth.users (id, email, status) VALUES
             ('{ANN}', 'ann@example.com', 'active'), ('{BOB}', 'bob@example.com', 'active');
         INSERT INTO delivery.hash_key (id, use, method, check_value)
             VALUES ('address-1', 'address', 'm', 'v');
         INSERT INTO delivery.purpose (key, kind, channels) VALUES ('p', 'service', '{{email}}');
         INSERT INTO payment.account (id, name, provider_account_id, mode, api_key_fingerprint,
             checked_at, caught_up_to) VALUES ('{BY}', 'a', 'x', 'test', 'f', now(), now());"
    );
    let sql: Vec<_> = own.chain([NOTES, EVENTS, people.as_str()]).collect();
    Bench::with(Register::new(parts), &sql).await
}

/// One row in every table that shows something, each with a value that names `who`.
pub(super) async fn fill(bench: &Bench, id: Uuid, who: &str) {
    let rows = "
        UPDATE auth.users SET suspension_reason = 'WHO-reason' WHERE id = ID;
        INSERT INTO account.user_profile (user_id, full_name, display_name)
            VALUES (ID, 'WHO-full', 'WHO-display');
        INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata, display_name)
            VALUES (ID, ID, 'password', 'WHO-secret', '{\"a\": \"WHO-metadata\"}', 'WHO-method');
        INSERT INTO auth.removed_credential (credential_id, user_id, type, secret_encrypted,
            metadata, verified, added_at, removed_at, reason, display_name)
            VALUES (gen_random_uuid(), ID, 'password', 'WHO-old', '{}', TRUE, now(), now(),
                'replaced', 'WHO-removed');
        INSERT INTO auth.login_attempt (user_id, success, attempted_at, ip_address)
            VALUES (ID, TRUE, now(), 'IP');
        INSERT INTO auth.security_alert_event (scope_key, alert_type, window_started_at,
            window_ended_at, failed_attempts, distinct_user_count, lockout_count, details)
            VALUES ('ID', 'failed_login_burst', now(), now(), 1, 1, 0, '{\"a\": \"WHO-alert\"}');
        INSERT INTO delivery.message (id, dedupe_hash, dedupe_key_id, channel, kind, purpose,
            inputs, person_id, address, address_hash, address_key_id, expires_at, status, status_at)
            VALUES (ROW, 'WHO', 'address-1', 'email', 'service', 'p', '{\"a\": \"WHO-inputs\"}', ID,
                'WHO@example.com', 'h', 'address-1', now(), 'sent', now());
        INSERT INTO delivery.attempt (id, message_id, number, provider, stream, address,
            address_hash, address_key_id, started_at, lease_until)
            VALUES (ROW, ROW, 1, 'x', 'x', 'WHO-attempt@example.com', 'h', 'address-1', now(), now());
        INSERT INTO delivery.click (id, message_id, link, count, first_at, last_at)
            VALUES (ROW, ROW, 'WHO-link', 1, now(), now());
        INSERT INTO payment.payment (id, account_id, source, status, person_id, purpose)
            VALUES (ROW, 'BY', 'found', 'ended', ID, 'WHO-purpose');
        INSERT INTO payment.refund (id, account_id, payment_id, amount, currency, status,
            requested_at, provider_refund_id)
            VALUES (ROW, 'BY', ROW, 5, 'WHO', 'succeeded', now(), 'WHO-refund');
        INSERT INTO acme.note (id, person_id, address, words, remarks, pin, extra, file_key)
            VALUES (ID, ID, 'WHO-note@example.com', 'WHO-words', 'WHO-remarks', 'WHO-pin',
                '{\"colour\": \"WHO-colour\", \"tags\": [{\"name\": \"WHO-tag\", \"by\": \"WHO-by\"}],
                  \"about\": \"WHO-about\", \"new\": \"WHO-new\"}', 'WHO/photo.JPG');
        INSERT INTO acme.reply (note_id, words) VALUES (ID, 'WHO-reply');";
    // A record that stays has an ID of its own.
    let row = Uuid::from_u128(id.as_u128() + (1 << 80));
    let ip = if id == ANN { "192.0.2.1" } else { "192.0.2.2" };
    bench
        .run(
            rows.replace("ROW", &format!("'{row}'"))
                .replace("'ID'", &format!("'{id}'"))
                .replace("ID,", &format!("'{id}',"))
                .replace("ID)", &format!("'{id}')"))
                .replace("= ID", &format!("= '{id}'"))
                .replace("BY", &BY.to_string())
                .replace("'IP'", &format!("'{ip}'"))
                .replace("WHO", who),
        )
        .await;
    bench.files.save(
        &format!("{who}/photo.JPG"),
        format!("{who}-photo").as_bytes(),
    );
}

pub(super) fn unzip(bytes: Vec<u8>) -> BTreeMap<String, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut files = BTreeMap::new();
    for place in 0..zip.len() {
        let mut file = zip.by_index(place).unwrap();
        let mut text = String::new();
        let name = file.name().unwrap().into_owned();
        file.read_to_string(&mut text).unwrap();
        files.insert(name, text);
    }
    files
}

fn subject(person: Option<Uuid>, known_as: Vec<KnownAs>) -> Subject {
    Subject {
        request: Uuid::from_u128(0x4ef),
        person,
        known_as,
    }
}

async fn written(bench: &Bench, subject: Subject) -> BTreeMap<String, String> {
    let mut built = bench.privacy.write_export(&subject).await.unwrap();
    let mut bytes = Vec::new();
    built.file.rewind().unwrap();
    built.file.read_to_end(&mut bytes).unwrap();
    assert_eq!(built.bytes, bytes.len() as i64);
    unzip(bytes)
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_of_two_people_gets_all_of_their_own_and_nothing_of_the_others() {
    let bench = bench().await;
    fill(&bench, ANN, "ann").await;
    fill(&bench, BOB, "bob").await;
    for (person, own, other, own_ip, other_ip) in [
        (ANN, "ann", "bob", "192.0.2.1", "192.0.2.2"),
        (BOB, "bob", "ann", "192.0.2.2", "192.0.2.1"),
    ] {
        let files = written(&bench, subject(Some(person), vec![])).await;
        let all: String = files.values().map(String::as_str).collect();
        for shown in [
            "@example.com",
            "-full",
            "-display",
            "-method",
            "-removed",
            "-attempt@example.com",
            "-link",
            "-purpose",
            "-note@example.com",
            "-words",
            "-colour",
            "-tag",
            "-reply",
            "-photo",
        ] {
            assert!(all.contains(&format!("{own}{shown}")), "{own}{shown}");
        }
        assert!(all.contains(own_ip));
        for hidden in [
            "-reason",
            "-secret",
            "-metadata",
            "-old",
            "-alert",
            "-inputs",
            "-refund",
            "-remarks",
            "-pin",
            "-by",
            "-about",
            "-new",
        ] {
            assert!(!all.contains(&format!("{own}{hidden}")), "{own}{hidden}");
        }
        assert!(!all.contains(&format!("{other}-")) && !all.contains(&format!("{other}@")));
        assert!(!all.contains(other_ip) && !all.contains(&person.to_string()));

        // Contract 030's list of what is exported.
        for table in [
            "auth.account/auth.users",
            "auth.methods/auth.credential",
            "auth.methods/auth.removed_credential",
            "auth.records/auth.login_attempt",
            "auth.records/auth.security_alert_event",
        ] {
            assert!(files.contains_key(&format!("data/{table}.json")), "{table}");
        }
        let photo = files.iter().find(|(name, _)| name.starts_with("files/"));
        let (name, words) = photo.unwrap();
        assert_eq!(words, &format!("{own}-photo"));
        assert!(name.ends_with(".jpg"), "{name}");
        assert!(files["data/acme.notes/acme.note.json"].contains(name));
        for (name, text) in files.iter().filter(|(name, _)| name.ends_with(".json")) {
            let rows: Vec<serde_json::Value> = serde_json::from_str(text).unwrap();
            assert_eq!(rows.len(), 1, "{name}");
        }
    }
    // Nobody has listed two of the keys.
    assert_eq!(
        bench.alerts(),
        [PrivacyAlert::JsonUnlisted {
            table: "acme.note",
            column: "extra"
        }]
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_page_lists_every_class_and_what_was_left_out() {
    let bench = bench().await;
    fill(&bench, ANN, "ann").await;
    let page = |files: BTreeMap<String, String>| files["index.html"].clone();
    let full = page(written(&bench, subject(Some(ANN), vec![])).await);
    for class in bench.privacy.register().classes() {
        assert!(
            full.contains(&format!("<th>{}</th>", class.name)),
            "{}",
            class.name
        );
    }
    for words in [
        "Codes and unfinished sign-ins end within minutes.",
        "may be about other people: extra.about, remarks.",
        "Held, but not in this file: person_id, pin.",
        "Part of acme.note.extra",
        "Write to help@acme.example",
        "Our bank has &lt;your&gt; name",
        "00000000-0000-0000-0000-0000000004ef",
    ] {
        assert!(full.contains(words), "{words}\n{full}");
    }
    let empty = page(written(&bench, subject(Some(BOB), vec![])).await);
    let nothing = "<th>acme.notes</th><td>Empty.";
    assert!(empty.contains(nothing) && !full.contains(nothing));
    bench.done().await;
}

/// The other person's ID and details are hidden, whichever of the two is asking.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_about_two_people_shows_each_only_their_own_side() {
    let bench = bench().await;
    bench
        .run(format!(
            "INSERT INTO acme.event (actor_id, about_type, about_id, action, actor_ip, changes)
             VALUES ('{ANN}', 'account', '{BOB}', 'edited', 'ann-ip', 'bob-changes'),
                 ('{BOB}', 'account', '{BOB}', 'renamed', 'bob-ip', 'bob-own'),
                 ('{BOB}', 'course', '{ANN}', 'taught', 'bob-ip-2', 'course-changes'),
                 (NULL, 'account', '{BOB}', 'expired', 'app-ip', 'bob-expiry')"
        ))
        .await;
    let name = "data/acme.events/acme.event.json";
    let anns = written(&bench, subject(Some(ANN), vec![])).await;
    let bobs = written(&bench, subject(Some(BOB), vec![])).await;
    let has = |text: &str, words: &[&str]| words.iter().all(|word| text.contains(word));
    let lacks = |text: &str, words: &[&str]| words.iter().all(|word| !text.contains(word));
    let (ann, bob) = (&anns[name], &bobs[name]);
    assert!(has(ann, &["edited", "ann-ip"]), "{ann}");
    assert!(
        lacks(ann, &["bob", "changes", "taught", "renamed", "expired"]),
        "{ann}"
    );
    let own = [
        "edited",
        "bob-changes",
        "renamed",
        "bob-ip",
        "bob-own",
        "taught",
        "bob-ip-2",
    ];
    assert!(
        has(bob, &own) && has(bob, &["expired", "bob-expiry"]),
        "{bob}"
    );
    assert!(lacks(bob, &["ann-ip", "app-ip", "course-changes"]), "{bob}");
    for text in [ann, bob] {
        assert!(
            lacks(text, &[&ANN.to_string(), &BOB.to_string(), "_id"]),
            "{text}"
        );
    }
    bench.done().await;
}

pub(super) fn time(text: &str) -> DateTime<Utc> {
    format!("{text}T00:00:00Z").parse().unwrap()
}

pub(super) fn proved(value: &str, window: Option<(&str, &str)>) -> KnownAs {
    KnownAs {
        proved_at: Some(time("2026-01-01")),
        how: Some("code_sent".into()),
        from: window.map(|(from, _)| time(from)),
        to: window.map(|(_, to)| time(to)),
        ..KnownAs::new(KnownAsKind::Address, value)
    }
}

/// One mailbox with an earlier owner, this person, then a later one.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_address_finds_only_rows_from_the_time_staff_confirmed() {
    let bench = bench().await;
    bench
        .run(format!(
            "INSERT INTO acme.note (address, written_at, words, person_id) VALUES
                 ('Desk@example.com', '2025-01-31 23:59:59Z', 'earlier', NULL),
                 ('Desk@example.com', '2025-02-01Z', 'first', NULL),
                 ('desk@EXAMPLE.com', '2025-02-27Z', 'last', NULL),
                 ('desk@example.com', '2025-02-15Z', 'of-bob', '{BOB}'),
                 ('desk@example.com', '2025-03-01Z', 'later', NULL),
                 ('other@example.com', '2025-02-15Z', 'elsewhere', NULL);
             INSERT INTO acme.reply (note_id, words)
                 SELECT id, words || '-reply' FROM acme.note;"
        ))
        .await;
    let window = Some(("2025-02-01", "2025-03-01"));
    let mut old_id = proved("DESK@example.com", window);
    old_id.kind = KnownAsKind::OldId;
    for (person, known_as, expected) in [
        (
            None,
            proved("desk@example.com", window),
            vec!["first", "last"],
        ),
        (
            Some(ANN),
            proved("desk@example.com", window),
            vec!["first", "last"],
        ),
        // Proof today says nothing about last year.
        (None, proved("desk@example.com", None), vec![]),
        // An old ID is what it is, to the letter.
        (None, old_id, vec![]),
        (None, proved("%", window), vec![]),
        (None, proved("' OR TRUE --", window), vec![]),
    ] {
        let files = written(&bench, subject(person, vec![known_as])).await;
        let all: String = { files.iter() }
            .filter(|(name, _)| name.starts_with("data/acme.notes"))
            .map(|(_, text)| text.as_str())
            .collect();
        for words in ["earlier", "first", "last", "of-bob", "later", "elsewhere"] {
            for words in [format!("\"{words}\""), format!("\"{words}-reply\"")] {
                let shown = expected.iter().any(|one| words.contains(one));
                assert_eq!(all.contains(&words), shown, "{words} {expected:?}");
            }
        }
    }
    bench.done().await;
}

/// All are `ann@xn--exmple-cua.com`. The fourth has an accent of its own, and the fifth wide
/// letters and a wide full stop. The last ones have what may be
/// pasted with an address: spaces, a mark that nobody sees and a full stop.
pub(super) const SPELLINGS: [&str; 13] = [
    "ann@xn--exmple-cua.com",
    "Ann@exämple.com",
    "Ann@exÄmple.com",
    "ann@EXA\u{308}MPLE.com",
    "ann@ｅxämple。com",
    "ANN@XN--EXMPLE-CUA.COM",
    " Ann@xn--exmple-cua.com ",
    "\tann@exÄmple.com\n",
    "\u{a0}ann@xn--exmple-cua.com",
    "\u{feff}ann @ exÄmple.com",
    "\u{202a}ann@xn--exmple-cua.com\u{202c}",
    "ann@exÄmple.com.",
    "ann@xn--exmple-cua.com.",
];

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_address_finds_every_spelling_of_its_domain() {
    let bench = bench().await;
    let mut rows = Vec::new();
    for (number, address) in SPELLINGS.iter().enumerate() {
        rows.push(format!("('{address}', '2025-02-15Z', 'hers-{number}')"));
    }
    for address in ["cat@exÄmple.com", "ann@exÄmple.org", "ann@exаmple.com"] {
        rows.push(format!("('{address}', '2025-02-15Z', 'others')"));
    }
    rows.push("('ann@exÄmple.com', '2025-03-01Z', 'others')".into());
    let sql = format!(
        "INSERT INTO acme.note (address, written_at, words) VALUES {};
         INSERT INTO acme.reply (note_id, words) SELECT id, words || '-reply' FROM acme.note;",
        rows.join(", ")
    );
    bench.run(sql).await;
    // Postgres refuses to search text in such a column as it is.
    let any_case = "CREATE COLLATION acme.any_case
             (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
         ALTER TABLE acme.note ALTER address TYPE TEXT COLLATE acme.any_case;";
    bench.run(any_case).await;
    let window = Some(("2025-02-01", "2025-03-01"));
    let known = vec![proved("ann@xn--exmple-cua.com", window)];
    let files = written(&bench, subject(None, known)).await;
    let all: String = { files.iter() }
        .filter(|(name, _)| name.starts_with("data/acme.notes"))
        .map(|(_, text)| text.as_str())
        .collect();
    for number in 0..SPELLINGS.len() {
        assert!(all.contains(&format!("\"hers-{number}\"")), "{number}");
        assert!(
            all.contains(&format!("\"hers-{number}-reply\"")),
            "{number}"
        );
    }
    assert!(!all.contains("others"));
    bench.done().await;
}

/// A new column could be about anyone, so nothing is exported until someone decides.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_column_nobody_classified_stops_every_export() {
    let bench = bench().await;
    bench
        .run("ALTER TABLE acme.note ADD COLUMN doctor TEXT")
        .await;
    let refused = bench
        .privacy
        .write_export(&subject(Some(ANN), vec![]))
        .await;
    assert!(matches!(refused, Err(PrivacyError::Paused)));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stored_file_that_is_missing_or_slow_fails_the_whole_export() {
    let bench = bench().await;
    fill(&bench, ANN, "ann").await;
    for storage in [Storage::Fails, Storage::Hangs, Storage::Works] {
        bench.files.does(storage);
        if storage == Storage::Works {
            bench.files.files.lock().unwrap().clear();
        }
        let refused = bench
            .privacy
            .write_export(&subject(Some(ANN), vec![]))
            .await;
        assert!(matches!(refused, Err(PrivacyError::StorageFailed)));
    }
    bench.done().await;
}

/// Someone writes and deletes in many tables while the rows are read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn a_large_export_is_whole_and_from_one_moment() {
    let bench = bench().await;
    bench
        .run(format!(
            "INSERT INTO acme.note (person_id, words)
                 SELECT '{ANN}', repeat('w', 1000) || n FROM generate_series(1, 20000) n;
             INSERT INTO acme.reply (note_id, words) SELECT id, 'r' FROM acme.note"
        ))
        .await;
    let pool = bench.pool().clone();
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let writer = tokio::spawn(async move {
        let mut times = 0;
        while stopped.try_recv().is_err() {
            // Every note has one reply, before and after each of these.
            let sql = format!(
                "WITH gone AS (DELETE FROM acme.reply WHERE note_id IN (
                     SELECT id FROM acme.note ORDER BY id LIMIT 50) RETURNING note_id),
                 new AS (INSERT INTO acme.note (person_id, words) VALUES ('{ANN}', 'n') RETURNING id)
                 SELECT count(*) FROM gone, new"
            );
            let mut tx = pool.begin().await.unwrap();
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&mut *tx)
                .await
                .unwrap();
            let rest = "DELETE FROM acme.note n WHERE NOT EXISTS (
                SELECT FROM acme.reply WHERE note_id = n.id) AND words <> 'n'";
            sqlx::query(rest).execute(&mut *tx).await.unwrap();
            let replies = "INSERT INTO acme.reply (note_id, words) SELECT id, 'r' FROM acme.note n
                WHERE NOT EXISTS (SELECT FROM acme.reply WHERE note_id = n.id)";
            sqlx::query(replies).execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
            times += 1;
        }
        times
    });
    let mut counts = Vec::new();
    for _ in 0..4 {
        let files = written(&bench, subject(Some(ANN), vec![])).await;
        let rows = |table: &str| -> usize {
            let text = &files[&format!("data/acme.notes/acme.{table}.json")];
            serde_json::from_str::<Vec<serde_json::Value>>(text)
                .unwrap()
                .len()
        };
        assert_eq!(rows("note"), rows("reply"));
        counts.push(rows("note"));
    }
    stop.send(()).unwrap();
    assert!(writer.await.unwrap() > 0);
    counts.dedup();
    assert!(counts.len() > 1, "the writer changed nothing: {counts:?}");
    bench.done().await;
}

/// The same rows are found whatever type holds the ID.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_id_kept_as_text_is_found_in_any_case() {
    let bench = Bench::with(
        super::bench::acme(vec![decided(
            "acme.cards",
            owned("acme.card").columns("words", Kind::OwnText.exported()),
        )]),
        &["CREATE TABLE acme.card (id UUID, person_id TEXT, words TEXT)"],
    )
    .await;
    let upper = ANN.to_string().to_uppercase();
    bench
        .run(format!(
            "INSERT INTO acme.card (person_id, words) VALUES
                 ('{upper}', 'ann'), ('{BOB}', 'bob'), ('', 'nobody'), (NULL, 'null')"
        ))
        .await;
    let files = written(&bench, subject(Some(ANN), vec![])).await;
    let text = &files["data/acme.cards/acme.card.json"];
    assert_eq!(text, "[\n{\"words\":\"ann\"}\n]\n");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_we_hold_nothing_about_gets_an_empty_export() {
    let bench = bench().await;
    let files = written(&bench, subject(Some(Uuid::from_u128(9)), vec![])).await;
    assert_eq!(files.keys().collect::<Vec<_>>(), ["index.html"]);
    bench.done().await;
}

/// Someone with no account is only in the list of a request. They get what we noted about it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_with_no_account_gets_their_earlier_requests() {
    let bench = bench().await;
    let mine = "[{\"kind\": \"old_id\", \"value\": \"7\"},
                 {\"kind\": \"address\", \"value\": \"Desk@example.com\"}]";
    for (id, known_as, received, person) in [
        (1, mine, "2025-02-15", "NULL".to_owned()),
        (2, mine, "2025-01-15", "NULL".to_owned()),
        (3, mine, "2025-02-15", format!("'{BOB}'")),
        (
            4,
            "[{\"kind\": \"old_id\", \"value\": \"desk@example.com\"}]",
            "2025-02-15",
            "NULL".into(),
        ),
        (
            5,
            "[{\"kind\": \"address\", \"value\": \"other@example.com\"}]",
            "2025-02-15",
            "NULL".into(),
        ),
    ] {
        let id = Uuid::from_u128(id);
        bench
            .run(format!(
                "INSERT INTO privacy.request (id, kind, person_id, known_as, asked_by, state,
                     received_at, due_at, checked_at, check_method)
                 VALUES ('{id}', 'deletion', {person}, '{known_as}', 'staff', 'checked',
                     '{received}Z', now(), now(), 'phone_call');
                 INSERT INTO privacy.step (request_id, class, state, action, register_hash,
                         cleared_at, counts)
                     VALUES ('{id}', 'acme.notes', 'cleared', 'deleted', '\\x00', now(), '{{\"rows-{id}\": 1}}')"
            ))
            .await;
    }
    let known = proved("desk@example.com", Some(("2025-02-01", "2025-03-01")));
    let files = written(&bench, subject(None, vec![known])).await;
    let all: String = files.values().map(String::as_str).collect();
    for id in 1..=5 {
        let id = Uuid::from_u128(id);
        let shown = id == Uuid::from_u128(1);
        for words in [format!("\"{id}\""), format!("\"rows-{id}\"")] {
            assert_eq!(all.contains(&words), shown, "{words}");
        }
    }
    bench.done().await;
}

const DOC_EXAMPLE: &str = r#"["Dear all, ", {"text": "please", "styles": ["strong"]}, {"type": "list", "items": ["one", {"body": ["two", {"type": "list", "items": ["three"]}]}]}]"#;

async fn doc_bench(on_delete: crate::OnDelete, exported: bool) -> Bench {
    let sql = "CREATE TABLE acme.doc (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        person_id UUID,
        doc JSONB,
        extra JSONB,
        hidden_doc JSONB);";
    let mark = |kind: Kind| {
        let col = if exported {
            kind.exported()
        } else {
            kind.into()
        };
        match on_delete {
            crate::OnDelete::Blank => col.blanked(),
            _ => col,
        }
    };
    let person = match on_delete {
        crate::OnDelete::Blank => Kind::Person.stays(),
        _ => Kind::Person.into(),
    };
    let extra = Kind::Json(vec![
        ("body", Kind::OwnDocument),
        ("about", Kind::OthersText),
        ("label", Kind::Plain),
        ("items", Kind::Json(vec![("name", Kind::OwnText)])),
    ]);
    let table = Table::new("acme.doc", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", person)
        .columns("doc", mark(Kind::OwnDocument))
        .columns("extra", mark(extra))
        .columns("hidden_doc", mark(Kind::OwnDocument));
    let mut class = decided("acme.docs", table);
    class.on_delete = on_delete;
    if !exported {
        class.export = crate::Export::LeftOut { why: "a test" };
    }
    let mut table_hidden = class.tables[0].clone();
    table_hidden.columns[4].exported = false;
    class.tables[0] = table_hidden;
    let bench = Bench::with(super::bench::acme(vec![class]), &[sql]).await;
    assert!(
        bench.privacy.paused_by().is_empty(),
        "{:?}",
        bench.privacy.paused_by()
    );
    bench
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn own_document_exports_whole_as_column_and_inside_json() {
    let bench = doc_bench(crate::OnDelete::Delete, true).await;
    let rich = serde_json::json!([
        "Dear all, ",
        {"text": "please", "styles": ["strong"], "count": 42, "ratio": 3.5, "flag": true, "note": null},
        {"type": "list", "items": ["one", {"body": ["two", {"type": "list", "items": ["three", null, 0]}]}]}
    ]);
    let example: serde_json::Value = serde_json::from_str(DOC_EXAMPLE).unwrap();
    let rich_sql = serde_json::to_string(&rich).unwrap().replace('\'', "''");
    let example_sql = DOC_EXAMPLE.replace('\'', "''");

    // 1. Clean rows: no unlisted keys, so no alert and nothing listed as unlisted.
    bench
        .run(format!(
            "INSERT INTO acme.doc (person_id, doc, extra, hidden_doc) VALUES
                 ('{ANN}', '{example_sql}'::jsonb,
                  jsonb_build_object('body', '{rich_sql}'::jsonb, 'about', 'staff note', 'label', 'greeting'),
                  '{{\"secret\": \"kept hidden\"}}'::jsonb)"
        ))
        .await;
    let files = written(&bench, subject(Some(ANN), vec![])).await;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&files["data/acme.docs/acme.doc.json"]).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["doc"], example);
    assert_eq!(rows[0]["extra"]["body"], rich);
    assert_eq!(rows[0]["extra"]["label"], "greeting");
    assert!(rows[0]["extra"].get("about").is_none());
    assert!(rows[0].get("hidden_doc").is_none());
    let alerts = bench.alerts();
    assert!(alerts.is_empty(), "{alerts:?}");
    let page = &files["index.html"];
    assert!(
        page.contains("may be about other people: extra.about."),
        "{page}"
    );
    assert!(
        page.contains("Held, but not in this file: hidden_doc, person_id."),
        "{page}"
    );
    assert!(!page.contains("Part of acme.doc.extra"), "{page}");
    assert!(!page.contains("Part of acme.doc.doc"), "{page}");
    assert!(!page.contains("staff note"), "{page}");
    assert!(!page.contains("kept hidden"), "{page}");

    // 2. Null and empty documents, as a column and inside Json.
    bench.run("DELETE FROM acme.doc").await;
    for (doc_sql, expected) in [
        ("NULL", serde_json::Value::Null),
        ("'null'::jsonb", serde_json::Value::Null),
        ("'[]'::jsonb", serde_json::json!([])),
        ("'{}'::jsonb", serde_json::json!({})),
    ] {
        bench.run("DELETE FROM acme.doc").await;
        bench
            .run(format!(
                "INSERT INTO acme.doc (person_id, doc, extra)
                 VALUES ('{ANN}', {doc_sql}, jsonb_build_object('body', {doc_sql}))"
            ))
            .await;
        let files = written(&bench, subject(Some(ANN), vec![])).await;
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&files["data/acme.docs/acme.doc.json"]).unwrap();
        assert_eq!(rows[0]["doc"], expected, "{doc_sql}");
        assert_eq!(rows[0]["extra"]["body"], expected, "{doc_sql}");
        let alerts = bench.alerts();
        assert!(alerts.is_empty(), "{alerts:?}");
    }

    // 3. Unlisted key and mixed list under Json beside OwnDocument still filter and alert.
    bench.run("DELETE FROM acme.doc").await;
    bench
        .run(format!(
            "INSERT INTO acme.doc (person_id, doc, extra) VALUES
                 ('{ANN}', '{rich_sql}'::jsonb,
                  jsonb_build_object(
                      'body', '{example_sql}'::jsonb,
                      'about', 'other person',
                      'unexpected', 'drop me',
                      'items', jsonb_build_array('bare text', jsonb_build_object('name', 'kept'))))"
        ))
        .await;
    let files = written(&bench, subject(Some(ANN), vec![])).await;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&files["data/acme.docs/acme.doc.json"]).unwrap();
    assert_eq!(rows[0]["doc"], rich);
    assert_eq!(rows[0]["extra"]["body"], example);
    assert_eq!(
        rows[0]["extra"]["items"],
        serde_json::json!([{"name": "kept"}])
    );
    assert!(rows[0]["extra"].get("about").is_none());
    assert!(rows[0]["extra"].get("unexpected").is_none());
    let page = &files["index.html"];
    assert!(page.contains("Part of acme.doc.extra"), "{page}");
    assert!(
        page.contains("may be about other people: extra.about."),
        "{page}"
    );
    assert!(
        !page.contains("drop me") && !page.contains("bare text"),
        "{page}"
    );
    assert!(!page.contains("other person"), "{page}");
    assert_eq!(
        bench.alerts(),
        [PrivacyAlert::JsonUnlisted {
            table: "acme.doc",
            column: "extra"
        }]
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn own_document_is_blanked_on_delete_and_dropped_beside_plain_keys() {
    let bench = doc_bench(crate::OnDelete::Blank, true).await;
    bench
        .run(format!(
            "INSERT INTO acme.doc (person_id, doc, extra, hidden_doc) VALUES
                 ('{ANN}', '{DOC_EXAMPLE}'::jsonb,
                  jsonb_build_object('body', '{DOC_EXAMPLE}'::jsonb, 'label', 'kept', 'about', 'other'),
                  '[\"private\"]'::jsonb)"
        ))
        .await;
    let mut tx = bench.pool().begin().await.unwrap();
    let catalog = crate::catalog::Catalog::read(&mut tx).await.unwrap();
    let class = bench.privacy.register().class("acme.docs").unwrap();
    let rows = crate::rows::Rows::new(bench.privacy.register(), &catalog, class);
    let whom = crate::whose::Whom::person(ANN);
    rows.clear(&mut tx, &whom, true).await.unwrap();
    tx.commit().await.unwrap();

    let (doc, extra, hidden): (
        Option<serde_json::Value>,
        serde_json::Value,
        Option<serde_json::Value>,
    ) = sqlx::query_as("SELECT doc, extra, hidden_doc FROM acme.doc")
        .fetch_one(bench.pool())
        .await
        .unwrap();
    assert_eq!(doc, None);
    assert_eq!(extra, serde_json::json!({"label": "kept"}));
    assert_eq!(hidden, None);
    bench.done().await;
}

fn nested_arrays(depth: usize) -> String {
    format!("{}\"x\"{}", "[".repeat(depth), "]".repeat(depth))
}

async fn deep_doc_bench() -> Bench {
    let sql = "CREATE TABLE acme.doc (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        person_id UUID,
        doc JSONB,
        extra JSONB);";
    let extra = Kind::Json(vec![("body", Kind::OwnDocument)]);
    let table = Table::new("acme.doc", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person)
        .columns("doc", Kind::OwnDocument.exported())
        .columns("extra", extra.exported());
    let mut parts = super::underlay();
    let mut acme = super::parts::product();
    acme.classes.push(decided("acme.docs", table));
    parts.extend([audit_table(), acme]);
    let migrations = super::parts::migrations();
    let own = { migrations.iter() }
        .map(String::as_str)
        .filter(|sql| !sql.contains("privacy.restore_mark"));
    let people = format!(
        "INSERT INTO auth.users (id, email, status) VALUES ('{ANN}', 'ann@example.com', 'active');"
    );
    let all: Vec<_> = own.chain([sql, people.as_str()]).collect();
    let bench = Bench::with(Register::new(parts), &all).await;
    assert!(
        bench.privacy.paused_by().is_empty(),
        "{:?}",
        bench.privacy.paused_by()
    );
    bench
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deep_own_document_fails_export_with_error_and_alert() {
    let bench = deep_doc_bench().await;
    // serde_json allows 127 entered containers (remaining_depth starts at 128 and rejects 0).
    // The exported row object takes 1 level; a key inside Kind::Json takes 1 more.
    for (column, max_ok) in [("doc", 126_usize), ("extra", 125_usize)] {
        let ok_doc = nested_arrays(max_ok);
        let ok_value: serde_json::Value = serde_json::from_str(&ok_doc).unwrap();
        bench.run("DELETE FROM acme.doc").await;
        let insert_ok = if column == "doc" {
            format!("INSERT INTO acme.doc (person_id, doc) VALUES ('{ANN}', '{ok_doc}'::jsonb)")
        } else {
            format!(
                "INSERT INTO acme.doc (person_id, extra) VALUES ('{ANN}', jsonb_build_object('body', '{ok_doc}'::jsonb))"
            )
        };
        bench.run(insert_ok).await;
        let files = written(&bench, subject(Some(ANN), vec![])).await;
        // The file wraps rows in an array, so parse the single row line to verify at the
        // reader's exact limit (127 containers including the row object).
        let file_text = &files["data/acme.docs/acme.doc.json"];
        let row_line = file_text
            .strip_prefix("[\n")
            .and_then(|rest| rest.strip_suffix("\n]\n"))
            .expect("single-row export file");
        let row: serde_json::Value = serde_json::from_str(row_line).unwrap();
        if column == "doc" {
            assert_eq!(row["doc"], ok_value);
        } else {
            assert_eq!(row["extra"]["body"], ok_value);
        }
        let alerts = bench.alerts();
        assert!(alerts.is_empty(), "{alerts:?}");

        // One level deeper, and well beyond, both fail cleanly with an alert and no stored file.
        for too_deep in [max_ok + 1, 200] {
            let deep = nested_arrays(too_deep);
            bench.run("DELETE FROM acme.doc").await;
            let insert_deep = if column == "doc" {
                format!("INSERT INTO acme.doc (person_id, doc) VALUES ('{ANN}', '{deep}'::jsonb)")
            } else {
                format!(
                    "INSERT INTO acme.doc (person_id, extra) VALUES ('{ANN}', jsonb_build_object('body', '{deep}'::jsonb))"
                )
            };
            bench.run(insert_deep).await;
            let request = Uuid::new_v4();
            bench
                .run(format!(
                    "UPDATE privacy.request SET state = 'withdrawn', closed_at = now(), close_reason = 'test'
                     WHERE closed_at IS NULL;
                     INSERT INTO privacy.request (id, kind, person_id, asked_by, state, received_at,
                         due_at, checked_at, check_method)
                     VALUES ('{request}', 'export', '{ANN}', 'person', 'checked', now(), now(), now(), 'test')"
                ))
                .await;
            let result = bench.privacy.build_export(request).await;
            assert!(result.is_err(), "{column} depth {too_deep} should fail");
            let state: String =
                sqlx::query_scalar("SELECT state FROM privacy.request WHERE id = $1")
                    .bind(request)
                    .fetch_one(bench.pool())
                    .await
                    .unwrap();
            assert_eq!(state, "running", "{column} depth {too_deep}");
            let alerts = bench.alerts();
            assert!(
                alerts.contains(&PrivacyAlert::ExportFailed(request)),
                "{column} depth {too_deep}: {alerts:?}"
            );
            let ready: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM privacy.export_file WHERE request_id = $1 AND ready_at IS NOT NULL",
            )
            .bind(request)
            .fetch_one(bench.pool())
            .await
            .unwrap();
            assert_eq!(ready, 0, "{column} depth {too_deep}");
            assert!(
                bench.exports.files.lock().unwrap().is_empty(),
                "{column} depth {too_deep}"
            );
        }
    }
    bench.done().await;
}
