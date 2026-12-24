//! What an export holds: each row that leads to one person, with the columns the register
//! marks, and a page that says what is there and what is not.
//!
//! Every name in the SQL comes from the register, and is quoted. What someone typed is only
//! ever bound.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter, Seek, Write};

use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::catalog::Catalog;
use crate::class::{About, Export, Kind, LeadsTo, Table};
use crate::error::{PrivacyError, PrivacyResult};
use crate::log::within;
use crate::register::Entry;
use crate::requests::KnownAs;
use crate::rows::{condition, quote, target_of};
use crate::start::PrivacyAlert;
use crate::Privacy;

/// Whose rows to export.
pub(crate) struct Subject {
    pub request: Uuid,
    pub person: Option<Uuid>,
    pub known_as: Vec<KnownAs>,
}

/// A finished ZIP. Its file has no name, so a crash leaves nothing.
pub(crate) struct Built {
    pub file: File,
    pub bytes: i64,
    pub sha256: Vec<u8>,
}

type Zip = ZipWriter<BufWriter<File>>;

/// A stored file by its store and key.
type Stored = (&'static str, String);

fn failed(error: impl std::fmt::Display) -> PrivacyError {
    tracing::warn!(%error, "an export was not written");
    PrivacyError::StorageFailed
}

fn begin_file(zip: &mut Zip, name: &str) -> PrivacyResult<()> {
    let plain = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .large_file(true);
    zip.start_file(name, plain).map_err(failed)
}

/// Work that may take long on a disk.
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> PrivacyResult<T> + Send + 'static,
) -> PrivacyResult<T> {
    tokio::task::spawn_blocking(work).await.map_err(failed)?
}

impl Privacy {
    /// Write one person's data to a private temporary file. All the rows are from one
    /// moment, or it fails.
    pub(crate) async fn write_export(&self, subject: &Subject) -> PrivacyResult<Built> {
        let file = tempfile::tempfile().map_err(failed)?;
        let mut zip = ZipWriter::new(BufWriter::new(file));

        let mut tx = self.pool().begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        self.check_open(&mut tx).await?;
        // A column nobody has classified could be about anyone.
        if !self.register().differs(&mut tx).await?.is_empty() {
            return Err(PrivacyError::Paused);
        }
        let catalog = Catalog::read(&mut tx).await?;
        let at: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *tx)
            .await?;
        let entries = self.register().entries();
        let mut reading = Reading {
            whose: Whose {
                entries: &entries,
                catalog: &catalog,
            },
            person: subject.person.map(|person| person.to_string()),
            known_as: Json(subject.known_as.clone()),
            files: BTreeMap::new(),
            names: BTreeSet::new(),
            unlisted: BTreeSet::new(),
        };
        let mut page = Page::new(subject.request, at);
        for class in self.register().classes() {
            if let Export::LeftOut { why } = class.export {
                page.left_out(class.name, why);
                continue;
            }
            let mut found = Vec::new();
            for entry in entries.iter().filter(|entry| entry.is_class(class.name)) {
                let rows = reading.table(&mut tx, &mut zip, entry).await?;
                found.extend(rows);
            }
            let own = entries.iter().filter(|entry| entry.is_class(class.name));
            page.included(class.name, &found, own);
        }
        tx.rollback().await?;

        for (table, column) in &reading.unlisted {
            self.alert(PrivacyAlert::JsonUnlisted { table, column });
        }
        page.unlisted(&reading.unlisted);
        // Each was named by a row a moment ago, so it stays for the settling time.
        for ((store, key), name) in std::mem::take(&mut reading.files) {
            zip = self.add_file(zip, store, &key, name).await?;
        }
        let page = page.finish(&self.settings().exports);
        on_disk(move || {
            begin_file(&mut zip, "index.html")?;
            zip.write_all(page.as_bytes()).map_err(failed)?;
            let written = zip.finish().map_err(failed)?;
            let mut file = written.into_inner().map_err(failed)?;
            file.rewind().map_err(failed)?;
            let mut hash = Hashed(Sha256::new());
            let bytes = io::copy(&mut file, &mut hash).map_err(failed)?;
            Ok(Built {
                file,
                bytes: i64::try_from(bytes).map_err(failed)?,
                sha256: hash.0.finalize().to_vec(),
            })
        })
        .await
    }

    async fn add_file(
        &self,
        mut zip: Zip,
        store: &'static str,
        key: &str,
        name: String,
    ) -> PrivacyResult<Zip> {
        let adapter = self
            .settings()
            .stores
            .get(store)
            .ok_or(PrivacyError::StorageFailed)?;
        let mut file = tempfile::tempfile().map_err(failed)?;
        let to = file.try_clone().map_err(failed)?;
        // The key may hold a person's words, so the error is not logged with it.
        within(
            self.settings().transfer_wait(),
            adapter.get_to_file(key, to),
        )
        .await
        .map_err(|_| failed(format_args!("a stored file in {store} was not read")))?;
        on_disk(move || {
            file.rewind().map_err(failed)?;
            begin_file(&mut zip, &name)?;
            io::copy(&mut file, &mut zip).map_err(failed)?;
            Ok(zip)
        })
        .await
    }
}

struct Hashed(Sha256);

impl Write for Hashed {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The rows of one table that are in the export.
struct Found {
    file: String,
    rows: u64,
}

struct Reading<'a> {
    whose: Whose<'a>,
    person: Option<String>,
    known_as: Json<Vec<KnownAs>>,
    /// The files the rows name, and what each is called in the export.
    files: BTreeMap<Stored, String>,
    names: BTreeSet<String>,
    /// JSON columns with a key that the register does not list.
    unlisted: BTreeSet<(&'static str, &'static str)>,
}

impl Reading<'_> {
    /// Write a table's rows as a JSON list. None if there are none.
    async fn table(
        &mut self,
        conn: &mut PgConnection,
        zip: &mut Zip,
        entry: &Entry<'_>,
    ) -> PrivacyResult<Option<Found>> {
        let Some(sql) = self.whose.rows(entry) else {
            return Ok(None);
        };
        let person = self.person.clone();
        let known_as = Json(self.known_as.0.clone());
        let mut rows = sqlx::query_scalar::<_, Json<Map<String, Value>>>(AssertSqlSafe(sql))
            .bind(person)
            .bind(known_as)
            .fetch(conn);
        let mut found: Option<Found> = None;
        while let Some(Json(mut row)) = rows.try_next().await? {
            for (_, column) in &entry.columns {
                if let Some(value) = row.remove(column.name) {
                    let value = self.value(entry.table.name, column.name, &column.kind, value);
                    row.insert(column.name.to_owned(), value);
                }
            }
            let found = match &mut found {
                Some(found) => {
                    zip.write_all(b",\n").map_err(failed)?;
                    found
                }
                None => {
                    let file = self.file_name(entry);
                    begin_file(zip, &file)?;
                    zip.write_all(b"[\n").map_err(failed)?;
                    found.insert(Found { file, rows: 0 })
                }
            };
            serde_json::to_writer(&mut *zip, &row).map_err(failed)?;
            found.rows += 1;
        }
        if found.is_some() {
            zip.write_all(b"\n]\n").map_err(failed)?;
        }
        Ok(found)
    }

    /// One class may list a table twice.
    fn file_name(&mut self, entry: &Entry<'_>) -> String {
        let class = entry.class.map_or("", |class| class.name);
        let base = format!("data/{class}/{}", entry.table.name);
        let names = std::iter::once(format!("{base}.json"))
            .chain((2..).map(|number| format!("{base}-{number}.json")));
        let name = { names }.find(|name| !self.names.contains(name));
        let name = name.expect("there is always another number");
        self.names.insert(name.clone());
        name
    }

    fn value(
        &mut self,
        table: &'static str,
        column: &'static str,
        kind: &Kind,
        value: Value,
    ) -> Value {
        match (kind, value) {
            (Kind::File { store }, Value::String(key)) => {
                let number = self.files.len() + 1;
                let ending = file_ending(&key);
                let name = self.files.entry((store, key));
                let name = name.or_insert_with(|| format!("files/{number}{ending}"));
                Value::String(name.clone())
            }
            (Kind::Json(_), value) => {
                let mut unlisted = false;
                let value = listed(kind, value, &mut unlisted);
                if unlisted {
                    self.unlisted.insert((table, column));
                }
                value.unwrap_or(Value::Null)
            }
            (_, value) => value,
        }
    }
}

/// Only the end of the name, so that a program knows how to open it.
fn file_ending(key: &str) -> String {
    let name = key.rsplit('/').next().unwrap_or_default();
    let ending = name.rsplit_once('.').map(|(_, ending)| ending);
    let is_short = |ending: &&str| {
        (1..=5).contains(&ending.len()) && ending.chars().all(|c| c.is_ascii_alphanumeric())
    };
    ending
        .filter(is_short)
        .map(|ending| format!(".{}", ending.to_ascii_lowercase()))
        .unwrap_or_default()
}

/// Is a value of this kind ever shown?
fn is_shown(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::Plain | Kind::Personal | Kind::OwnText | Kind::Json(_)
    )
}

/// Keep only what the register lists. Anything else might be about someone else.
fn listed(kind: &Kind, value: Value, unlisted: &mut bool) -> Option<Value> {
    match (kind, value) {
        (_, Value::Null) => Some(Value::Null),
        (_, Value::Array(items)) => {
            let kept = items
                .into_iter()
                .filter_map(|item| listed(kind, item, unlisted));
            Some(Value::Array(kept.collect()))
        }
        (Kind::Json(keys), Value::Object(object)) => {
            let mut kept = Map::new();
            for (name, value) in object {
                match keys.iter().find(|(key, _)| *key == name) {
                    Some((_, kind)) if is_shown(kind) => {
                        if let Some(value) = listed(kind, value, unlisted) {
                            kept.insert(name, value);
                        }
                    }
                    Some(_) => {}
                    None => *unlisted = true,
                }
            }
            Some(Value::Object(kept))
        }
        // A list of keys that holds a bare value, or a value that has keys of its own.
        (Kind::Json(_), _) | (_, Value::Object(_)) => {
            *unlisted = true;
            None
        }
        (_, value) => Some(value),
    }
}

/// The SQL that finds one person's rows. `$1` is their ID and `$2` what they are known as.
struct Whose<'a> {
    entries: &'a [Entry<'a>],
    catalog: &'a Catalog,
}

impl Whose<'_> {
    /// Each row as one JSON object. None if the entry exports nothing.
    fn rows(&self, entry: &Entry<'_>) -> Option<String> {
        let table = entry.table;
        let columns = |about: Option<About>| -> Vec<String> {
            { entry.columns.iter().map(|(_, column)| column) }
                .filter(|column| column.exported && column.about == about)
                .map(|column| format!("t.{}", quote(column.name)))
                .collect()
        };
        let object = |columns: Vec<String>| match columns.is_empty() {
            true => "'{}'::jsonb".to_owned(),
            false => format!(
                "(SELECT to_jsonb(it) FROM (SELECT {}) AS it)",
                columns.join(", ")
            ),
        };
        let [both, first, second] = [None, Some(About::First), Some(About::Second)].map(columns);
        if both.is_empty() && first.is_empty() && second.is_empty() {
            return None;
        }
        let theirs = self.first(table, "t", &mut vec![table.name]);
        let (row, theirs) = match table.also {
            None => (object(both), theirs),
            Some(also) => {
                let is_second = self.is_person(table, also.person, "t");
                let is_second = format!("(({}) AND {is_second})", also.when);
                // What is about the other person is never read out of the database.
                let row = format!(
                    "{} || CASE WHEN {theirs} THEN {} ELSE '{{}}' END
                         || CASE WHEN {is_second} THEN {} ELSE '{{}}' END",
                    object(both),
                    object(first),
                    object(second),
                );
                (row, format!("({theirs} OR {is_second})"))
            }
        };
        // Some tables need only one of the two values, and Postgres must know both types.
        Some(format!(
            "WITH given AS (SELECT $1::text, $2::jsonb)
             SELECT {row} FROM {} t WHERE ({}) AND {theirs}",
            quote(table.name),
            condition(table),
        ))
    }

    /// Does this row lead to them by the table's first way?
    fn first<'t>(&self, table: &'t Table, alias: &str, path: &mut Vec<&'t str>) -> String
    where
        Self: 't,
    {
        match table.leads_to {
            LeadsTo::Person(column) => self.is_person(table, column, alias),
            LeadsTo::PersonOrAddress {
                person,
                address,
                written_at,
            } => {
                let own = self.is_person(table, person, alias);
                let [person, address, written_at] =
                    [person, address, written_at].map(|name| format!("{alias}.{}", quote(name)));
                // An address counts only where the row names nobody, and only in the time
                // that staff confirmed.
                format!(
                    r#"({own} OR ({person} IS NULL AND EXISTS (
                        SELECT FROM jsonb_to_recordset($2::jsonb)
                            AS known (kind text, value text, "from" timestamptz, "to" timestamptz)
                        WHERE {written_at} >= known."from" AND {written_at} < known."to"
                            AND CASE known.kind
                                WHEN 'address' THEN lower({address}::text COLLATE "C")
                                    = lower(known.value COLLATE "C")
                                ELSE {address}::text = known.value END)))"#
                )
            }
            LeadsTo::Row { key, table: next } if !path.contains(&next) => {
                let up = format!("p{}", path.len());
                path.push(next);
                let owners = { self.entries.iter() }
                    .filter(|entry| entry.table.owns_rows && entry.table.name == next)
                    .map(|entry| {
                        let theirs = self.first(entry.table, &up, path);
                        format!("(({}) AND {theirs})", condition(entry.table))
                    });
                let owners = owners.collect::<Vec<_>>().join(" OR ");
                path.pop();
                if owners.is_empty() {
                    return "FALSE".to_owned();
                }
                let target = target_of(&self.catalog.foreign_keys, table.name, key, next);
                format!(
                    "{alias}.{} IN (SELECT {up}.{} FROM {} {up} WHERE {owners})",
                    quote(key),
                    quote(target),
                    quote(next),
                )
            }
            _ => "FALSE".to_owned(),
        }
    }

    fn is_person(&self, table: &Table, column: &str, alias: &str) -> String {
        let is_uuid = self.catalog.type_of(table.name, column) == Some("uuid");
        let column = format!("{alias}.{}", quote(column));
        // So that an index can find them.
        if is_uuid {
            format!("coalesce({column} = $1::text::uuid, FALSE)")
        } else {
            format!("coalesce(lower({column}::text) = $1::text, FALSE)")
        }
    }
}

/// What the product says on the page of an export.
pub struct ExportSettings {
    /// Days to reply to a request, 30 at most. Staff are alerted 7 days before.
    pub reply_within_days: u8,
    /// How to ask staff for what is not in the file, and how to complain.
    pub how_to_ask: String,
    /// Who else holds a copy, such as a payment provider, and what of.
    pub copies_elsewhere: String,
    pub ready: std::sync::Arc<dyn TellReady>,
}

impl ExportSettings {
    pub(crate) fn reply_days(&self) -> i32 {
        self.reply_within_days.into()
    }
}

/// An export that can be fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadyExport {
    pub request: Uuid,
    /// The account that may fetch it.
    pub account: Uuid,
    /// It is a colleague's, who reads it for someone with no account.
    pub for_staff: bool,
}

/// Tells someone that their export is ready.
#[async_trait::async_trait]
pub trait TellReady: Send + Sync {
    /// Queue a message in this transaction, which finishes the export and has their account
    /// locked. Put no link in it: the file needs a new proof.
    ///
    /// # Errors
    ///
    /// The export is then dropped and built again.
    async fn export_ready(
        &self,
        conn: &mut PgConnection,
        export: ReadyExport,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
}

/// `index.html`.
struct Page {
    request: Uuid,
    at: DateTime<Utc>,
    classes: String,
    unlisted: String,
}

impl Page {
    fn new(request: Uuid, at: DateTime<Utc>) -> Self {
        Self {
            request,
            at,
            classes: String::new(),
            unlisted: String::new(),
        }
    }

    fn row(&mut self, class: &str, what: &str) {
        let class = escaped(class);
        let _ = writeln!(self.classes, "<tr><th>{class}</th><td>{what}</td></tr>");
    }

    fn left_out(&mut self, class: &str, why: &str) {
        self.row(class, &format!("Left out. {}", escaped(why)));
    }

    fn included<'a>(
        &mut self,
        class: &str,
        found: &[Found],
        entries: impl Iterator<Item = &'a Entry<'a>>,
    ) {
        let mut what = String::new();
        for found in found {
            let file = escaped(&found.file);
            let _ = write!(
                what,
                "Included: <a href=\"{file}\">{file}</a>, records: {}.<br>",
                found.rows
            );
        }
        if found.is_empty() {
            what.push_str("Empty. We found nothing here that is yours.<br>");
        }
        let mut others = BTreeSet::new();
        let mut withheld = BTreeSet::new();
        for (_, column) in entries.flat_map(|entry| &entry.columns) {
            let mut note = |name: String, kind: &Kind| match kind {
                Kind::OthersText => others.insert(name),
                Kind::Plain | Kind::Json(_) => false,
                _ => withheld.insert(name),
            };
            match &column.kind {
                Kind::Json(keys) if column.exported => {
                    for (key, kind) in keys.iter().filter(|(_, kind)| !is_shown(kind)) {
                        note(format!("{}.{key}", column.name), kind);
                    }
                }
                Kind::Json(_) => {
                    withheld.insert(column.name.to_owned());
                }
                kind if !column.exported => {
                    note(column.name.to_owned(), kind);
                }
                _ => {}
            }
        }
        for (names, why) in [
            (others, "Not shown, because it may be about other people"),
            (withheld, "Held, but not in this file"),
        ] {
            if !names.is_empty() {
                let names: Vec<_> = names.iter().map(|name| escaped(name)).collect();
                let _ = write!(what, "{why}: {}.<br>", names.join(", "));
            }
        }
        self.row(class, &what);
    }

    fn unlisted(&mut self, columns: &BTreeSet<(&str, &str)>) {
        for (table, column) in columns {
            let _ = writeln!(
                self.unlisted,
                "<li>Part of {}.{}, because nobody has yet checked what it holds.</li>",
                escaped(table),
                escaped(column)
            );
        }
    }

    fn finish(self, says: &ExportSettings) -> String {
        format!(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Your data</title>
<style>body{{font:1rem/1.5 sans-serif;max-width:60rem;margin:2rem auto;padding:0 1rem}}
th,td{{text-align:left;vertical-align:top;padding:.5rem;border-bottom:1px solid #ccc}}</style></head><body>
<h1>Your data</h1>
<p>Reference {}. Everything here is as it was at {}.</p>
<table>\n{}</table>
<h2>Left out</h2>
<ul>
<li>Text that may be about other people.</li>
<li>Records that hold only an email address or an old ID, unless we could show they are yours.
Someone else may have had it before or after you.</li>
<li>Copies held elsewhere: {}</li>
{}</ul>
<h2>To ask for the rest</h2>
<p>{}</p>
</body></html>\n",
            self.request,
            self.at.format("%Y-%m-%d %H:%M UTC"),
            self.classes,
            escaped(&says.copies_elsewhere),
            self.unlisted,
            escaped(&says.how_to_ask),
        )
    }
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
