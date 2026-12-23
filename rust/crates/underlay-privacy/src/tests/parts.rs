//! Underlay's own register, against every migration in this repository.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{database, decided, findings, underlay};
use crate::{Kind, LeadsTo, OnDelete, Register, Table, Tables};

/// Where migrations live. Those with one number run in this order.
const FOLDERS: [&str; 9] = [
    "underlay-auth/migrations",
    "underlay-auth/migrations/ratelimit",
    "underlay-db/migrations",
    "underlay-jobs/sql",
    "underlay-jobs/migrations",
    "underlay-http/migrations",
    "underlay-delivery/migrations",
    "underlay-payments/migrations",
    "underlay-privacy/migrations",
];

fn sql_files(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sql_files(&path, found);
        } else if path.extension().is_some_and(|end| end == "sql") {
            found.push(path);
        }
    }
}

/// Every migration in every crate, in the order they would run.
pub(super) fn migrations() -> Vec<String> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for krate in std::fs::read_dir(crates).unwrap() {
        for folder in ["migrations", "sql"] {
            let folder = krate.as_ref().unwrap().path().join(folder);
            if folder.is_dir() {
                sql_files(&folder, &mut files);
            }
        }
    }
    files.sort_by_key(|file| {
        let folder = file.parent().unwrap().strip_prefix(crates).unwrap();
        let place = FOLDERS.iter().position(|known| Path::new(known) == folder);
        let place = place.unwrap_or_else(|| panic!("add {} to FOLDERS", folder.display()));
        let name = file.file_name().unwrap().to_str().unwrap().to_owned();
        let number: u32 = name
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap()
            .parse()
            .unwrap();
        (number, place, name)
    });
    files
        .iter()
        .map(|file| std::fs::read_to_string(file).unwrap())
        .collect()
}

/// `auth.users.role` is in the first migration, but belongs to the product.
pub(super) fn product() -> Tables {
    let role = Table::new("auth.users", LeadsTo::Person("id"))
        .columns("role", Kind::Personal.blanked())
        .columns_only();
    let mut class = decided("acme.role", role);
    class.on_delete = OnDelete::Blank;
    Tables {
        part: "acme",
        classes: vec![class],
        ..Tables::default()
    }
}

/// If this fails, a migration added a table or column that `parts.rs` does not
/// have. Add it there, with what a deletion must do about it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_register_matches_every_migration() {
    let migrations = migrations();
    let files: Vec<_> = migrations.iter().map(String::as_str).collect();
    let db = database(&files).await;
    let mut parts = underlay();
    parts.push(product());
    let register = Register::new(parts);
    let mut conn = db.pool().acquire().await.unwrap();
    let found = register.check(&mut conn).await.unwrap();
    let lines: Vec<_> = found.iter().map(ToString::to_string).collect();
    assert!(found.is_empty(), "\n{}", lines.join("\n"));

    // And it would notice one more.
    super::run(
        db.pool(),
        "ALTER TABLE delivery.message ADD COLUMN phone TEXT;
         ALTER TABLE payment.account ADD COLUMN owner_email TEXT;
         CREATE TABLE platform.captured (id UUID)",
    )
    .await;
    let found = findings(&mut conn, &register).await;
    let at: Vec<_> = found.iter().map(|(at, _)| at.as_str()).collect();
    assert_eq!(
        at,
        [
            "delivery.message.phone",
            "payment.account.owner_email",
            "platform.captured"
        ]
    );
    drop(conn);
    db.cleanup().await.unwrap();
}

#[test]
fn every_class_has_the_name_contract_063_gives() {
    let register = Register::new(underlay());
    let names: BTreeSet<_> = register.classes().map(|class| class.name).collect();
    // Stored in holds and steps, so a change here needs `renamed`.
    assert_eq!(
        names.into_iter().collect::<Vec<_>>(),
        [
            "account.profile",
            "auth.account",
            "auth.challenges",
            "auth.limits",
            "auth.methods",
            "auth.records",
            "delivery.consent",
            "delivery.erasures",
            "delivery.in_app",
            "delivery.messages",
            "delivery.stops",
            "delivery.throttles",
            "delivery.tokens",
            "payment.link",
            "platform.errors",
            "platform.events",
            "platform.jobs",
            "privacy.files",
            "privacy.holds",
            "privacy.requests",
            "privacy.runs",
        ]
    );
}
