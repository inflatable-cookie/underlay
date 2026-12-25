//! The outside log: one sealed file for each hold, and one or more for each deletion that
//! started, kept away from the database, so that a restored backup cannot forget one.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use aes_gcm::aead::{Aead, Generate, KeyInit, Nonce, Payload};
use aes_gcm::Aes256Gcm;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use underlay_db::{lock_named, DeleteRefused, LockSide, HOLD_LOCK};
use underlay_storage::blob::{BlobAdapter, BlobError, BlobResult};
use uuid::Uuid;

use crate::approve::Deletion;
use crate::begin::{save_outside, AllOutside, Outside};
use crate::error::{PrivacyError, PrivacyResult};
use crate::settings::StartError;
use crate::start::{LogProblem, PrivacyAlert, ShutBecause};
use crate::Privacy;

/// How long entries outlive the oldest backup.
pub(crate) const EXTRA_DAYS: u32 = 7;
const FOLDER: &str = "privacy-log/";
/// A call that takes longer may still have worked, so it is tried again.
const STORAGE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 20_000 });
const MAX_HOLD_BYTES: u64 = 64 * 1024;
/// It names every file and copy that a deletion must remove.
const MAX_START_BYTES: u64 = 32 * 1024 * 1024;
/// How many parts one try writes or reads back.
const PARTS_AT_ONCE: i32 = 20;
const NONCE_BYTES: usize = 12;
const MIN_SECRET_BYTES: usize = 32;

/// Private storage for the log, under different access from the database and its
/// backups, and its secret.
pub struct OutsideLog {
    store: Arc<dyn BlobAdapter>,
    ciphers: Vec<Aes256Gcm>,
}

impl OutsideLog {
    /// The first secret seals. Keep an older one after it while an entry made with it
    /// exists. The store needs create-only writes, bounded reads and listing.
    ///
    /// # Errors
    ///
    /// A secret has under 32 bytes, or there is none.
    pub fn new(store: Arc<dyn BlobAdapter>, secrets: &[&[u8]]) -> Result<Self, StartError> {
        if secrets.is_empty() || secrets.iter().any(|one| one.len() < MIN_SECRET_BYTES) {
            return Err(StartError::Settings(
                "the outside log needs a secret of at least 32 random bytes",
            ));
        }
        let cipher = |secret: &&[u8]| {
            let mut key = Sha256::new();
            key.update(b"underlay-privacy outside log 1\0");
            key.update(secret);
            Aes256Gcm::new(&key.finalize())
        };
        Ok(Self {
            store,
            ciphers: secrets.iter().map(cipher).collect(),
        })
    }

    /// The name is sealed in, so one entry cannot stand in for another.
    pub(crate) fn seal(&self, name: &str, body: &Value) -> Vec<u8> {
        let nonce = Nonce::<Aes256Gcm>::generate_from_rng(&mut rand::rng());
        let body = body.to_string();
        let payload = Payload {
            msg: body.as_bytes(),
            aad: name.as_bytes(),
        };
        let sealed = self.ciphers[0]
            .encrypt(&nonce, payload)
            .expect("an entry is far below the cipher's limit");
        [nonce.as_slice(), &sealed].concat()
    }

    pub(crate) fn open(&self, name: &str, sealed: &[u8]) -> Option<Value> {
        let (nonce, sealed) = sealed.split_at_checked(NONCE_BYTES)?;
        let nonce = <[u8; NONCE_BYTES]>::try_from(nonce).ok()?.into();
        let body = self.ciphers.iter().find_map(|cipher| {
            let payload = Payload {
                msg: sealed,
                aad: name.as_bytes(),
            };
            cipher.decrypt(&nonce, payload).ok()
        })?;
        serde_json::from_slice(&body).ok()
    }

    /// Every file in the log, opened if it can be. An error means nothing is known.
    async fn read(&self) -> BlobResult<Vec<LogEntry>> {
        let mut entries = Vec::new();
        for name in in_time(self.store.list_keys(FOLDER)).await? {
            let of = Logged::from_name(&name);
            let sealed = in_time(self.store.get_bytes_bounded(&name, most(of))).await;
            let body = match sealed {
                Ok(sealed) => self.open(&name, &sealed),
                // Another process cleared an old one since the list was made.
                Err(BlobError::NotFound(_)) => continue,
                Err(BlobError::TooLarge(..)) => None,
                Err(error) => return Err(error),
            };
            entries.push(LogEntry { of, name, body });
        }
        Ok(entries)
    }

    /// Write one, or read what is there under its name: from a try whose answer we never
    /// had, or planted. `None` if it was not there.
    async fn write(&self, of: Logged, row: &Value) -> PrivacyResult<Option<Value>> {
        let name = of.name();
        let sealed = self.seal(&name, &json!({ "written_at": Utc::now(), "row": row }));
        let write =
            { &self.store }.put_bytes_create_only(&name, &sealed, "application/octet-stream");
        match in_time(write).await {
            Ok(_) => Ok(None),
            Err(BlobError::DestinationExists(_)) => {
                let read = self.store.get_bytes_bounded(&name, most(Some(of)));
                let there = in_time(read).await.map_err(|error| unread(&error))?;
                let there = self.open(&name, &there);
                Ok(Some(
                    there.map_or(Value::Null, |mut entry| entry["row"].take()),
                ))
            }
            Err(error) => Err(unread(&error)),
        }
    }
}

struct LogEntry {
    name: String,
    /// None if the name is not one we give.
    of: Option<Logged>,
    /// None if no secret opens it.
    body: Option<Value>,
}

impl LogEntry {
    fn written_at(&self) -> Option<DateTime<Utc>> {
        self.body.as_ref()?["written_at"].as_str()?.parse().ok()
    }
}

/// What a file in the log is about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Logged {
    Hold(Uuid),
    /// One part of a deletion. They are numbered from 1.
    Start(Uuid, i32),
}

impl Logged {
    fn name(self) -> String {
        match self {
            Self::Hold(hold) => format!("{FOLDER}hold/{hold}/1"),
            Self::Start(request, part) => format!("{FOLDER}start/{request}/{part}"),
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        let mut words = name.strip_prefix(FOLDER)?.splitn(3, '/');
        let (kind, id, part) = (words.next()?, words.next()?, words.next()?);
        let (id, part) = (Uuid::parse_str(id).ok()?, part.parse().ok()?);
        let of = match kind {
            "hold" => Self::Hold(id),
            "start" if part > 0 => Self::Start(id, part),
            _ => return None,
        };
        // Only the one way of writing it.
        (of.name() == name).then_some(of)
    }
}

fn most(of: Option<Logged>) -> u64 {
    match of {
        Some(Logged::Start(..)) => MAX_START_BYTES,
        _ => MAX_HOLD_BYTES,
    }
}

pub(crate) async fn in_time<T>(call: impl Future<Output = BlobResult<T>>) -> BlobResult<T> {
    within(STORAGE_WAIT, call).await
}

pub(crate) async fn within<T>(
    wait: Duration,
    call: impl Future<Output = BlobResult<T>>,
) -> BlobResult<T> {
    let timed_out = || BlobError::TransportError("storage did not answer in time".to_owned());
    tokio::time::timeout(wait, call)
        .await
        .unwrap_or_else(|_| Err(timed_out()))
}

/// Everything about a hold that never changes while it is live. The time does not
/// depend on the session's time zone, so two entries can be compared.
const HOLD_BODY: &str = r#"SELECT jsonb_build_object('id', id, 'class', class, 'tables', tables,
        'scope', scope, 'person_id', person_id, 'reason', reason, 'case_ref', case_ref,
        'review_on', review_on, 'placed_by', placed_by, 'placed_at',
        to_char(placed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"'))
    FROM privacy.hold WHERE id = $1 AND ended_at IS NULL AND logged_at IS NULL"#;

/// Is each logged hold here, and the same?
const COMPARE: &str = "SELECT l.id, h.created_at,
        h.id IS NOT NULL AND ((l.class, l.tables, l.scope, l.reason, l.review_on, l.placed_by,
                l.placed_at)
            IS DISTINCT FROM (h.class, h.tables, h.scope, h.reason, h.review_on, h.placed_by,
                h.placed_at)
            OR (h.person_cleared_at IS NULL AND l.person_id IS DISTINCT FROM h.person_id)
        ) AS differs
    FROM unnest($1::jsonb[]) AS body
    CROSS JOIN jsonb_populate_record(NULL::privacy.hold, body) AS l
    LEFT JOIN privacy.hold h ON h.id = l.id
    WHERE l.id IS NOT NULL";

/// All of a deletion's row, and what each step still needs.
const START_BODY: &str = "SELECT jsonb_build_object('request', to_jsonb(r), 'outside', (
        SELECT coalesce(jsonb_object_agg(class, outside_ids) FILTER (
            WHERE outside_ids IS NOT NULL), '{}')
        FROM privacy.step WHERE request_id = r.id))
    FROM privacy.request r WHERE id = $1 AND started_at IS NOT NULL";

/// A deletion as all of its parts tell it.
#[derive(Clone)]
pub(crate) struct LoggedStart {
    pub request: Uuid,
    /// The number of the last part.
    pub parts: i32,
    /// Its row, from the last part.
    pub row: Value,
    /// Everything any part names.
    pub outside: AllOutside,
}

/// IDs of holds and deletions that still have an entry in the outside log.
#[derive(Default)]
pub(crate) struct InLog {
    pub holds: Vec<Uuid>,
    pub starts: Vec<Uuid>,
}

/// What the log says about this database.
pub(crate) struct Compared {
    /// Holds that can be opened, and are not in the database.
    pub missing: Vec<Value>,
    /// Every deletion in the log that can be opened.
    pub starts: Vec<LoggedStart>,
    /// Some entry cannot be opened, or has a name we never give.
    pub has_bad: bool,
    /// Every hold, and part of a deletion, in the log that is not in the database, opened
    /// or not.
    lacking: Vec<Logged>,
    /// Parts of an unfinished deletion that someone removed.
    lost: Vec<(Uuid, i32)>,
    /// Names of entries old enough to go.
    expired: Vec<String>,
    /// Every entry seen in the log, with its file name.
    seen: Vec<(String, Logged)>,
}

impl Compared {
    /// Does the log know of something that this database does not?
    pub fn is_ahead(&self) -> bool {
        !self.lacking.is_empty()
    }
}

/// A deletion that started, as the database has it.
#[derive(FromRow)]
struct Started {
    id: Uuid,
    erasure_id: Uuid,
    logged_at: Option<DateTime<Utc>>,
    log_parts: i32,
    is_done: bool,
}

const STARTED: &str = "SELECT id, erasure_id, logged_at, log_parts, state = 'done' AS is_done
    FROM privacy.request WHERE started_at IS NOT NULL";

impl Started {
    /// Is this part one the database has, or the next, whose writing it never heard of?
    fn has(&self, part: i32, erasure: Option<Uuid>) -> bool {
        part <= self.log_parts
            || (part == self.log_parts + 1
                && self.logged_at.is_none()
                && erasure.is_none_or(|erasure| erasure == self.erasure_id))
    }
}

fn erasure_in(body: &Value) -> Option<Uuid> {
    body["request"]["erasure_id"].as_str()?.parse().ok()
}

fn outside_in(body: &Value) -> Option<AllOutside> {
    serde_json::from_value(body["outside"].clone()).ok()
}

impl Privacy {
    /// Write a hold to the log, or find that it is there. Does nothing for one that is
    /// logged or has ended.
    pub(crate) async fn log_hold(&self, hold: Uuid) -> PrivacyResult<()> {
        let body: Option<Json<Value>> = sqlx::query_scalar(HOLD_BODY)
            .bind(hold)
            .fetch_optional(self.pool())
            .await?;
        let Some(Json(body)) = body else {
            return Ok(());
        };
        let of = Logged::Hold(hold);
        let there = self.settings().log.write(of, &body).await?;
        if there.is_some_and(|there| there != body) {
            self.alert_entry(of.name(), LogProblem::Differs);
            return Err(PrivacyError::LogEntryBad);
        }
        sqlx::query("UPDATE privacy.hold SET logged_at = now() WHERE id = $1")
            .bind(hold)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Write a started deletion to the log, with every ID its steps have. Nothing is cleared
    /// before that. A part that is there already, from a crash or another job, is read back.
    pub(crate) async fn log_start(&self, request: Uuid) -> PrivacyResult<()> {
        for _ in 0..PARTS_AT_ONCE {
            let mut conn = self.pool().acquire().await?;
            let state: Option<Started> =
                sqlx::query_as(AssertSqlSafe(format!("{STARTED} AND id = $1")))
                    .bind(request)
                    .fetch_optional(&mut *conn)
                    .await?;
            let Some(state) = state.filter(|state| state.logged_at.is_none()) else {
                return Ok(());
            };
            let Json(body): Json<Value> = sqlx::query_scalar(START_BODY)
                .bind(request)
                .fetch_one(&mut *conn)
                .await?;
            drop(conn);
            let part = state.log_parts + 1;
            let of = Logged::Start(request, part);
            let there = self.settings().log.write(of, &body).await?;
            let body = there.unwrap_or(body);
            let logged = outside_in(&body).filter(|_| erasure_in(&body) == Some(state.erasure_id));
            let Some(logged) = logged else {
                // Another start of the same request was logged, which this database forgot.
                self.alert_entry(of.name(), LogProblem::Differs);
                self.shut_door().await?;
                return Err(PrivacyError::LogEntryBad);
            };
            self.confirm_part(request, part, &logged).await?;
        }
        Err(PrivacyError::Part("not_logged"))
    }

    async fn confirm_part(
        &self,
        request: Uuid,
        part: i32,
        logged: &AllOutside,
    ) -> PrivacyResult<()> {
        let mut tx = self.begin_quick().await?;
        let deletion = Deletion::lock_request(&mut tx, request).await?;
        if deletion.log_parts + 1 != part || !deletion.is_started() {
            return Ok(());
        }
        save_outside(&mut tx, request, logged).await?;
        let has_all = has_all(&mut tx, request, logged).await?;
        sqlx::query(
            "UPDATE privacy.request SET log_parts = $2, logged_at = CASE WHEN $3 THEN now() END
             WHERE id = $1",
        )
        .bind(request)
        .bind(part)
        .bind(has_all)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    fn alert_entry(&self, name: String, problem: LogProblem) {
        self.alert(PrivacyAlert::LogEntry { name, problem });
    }

    async fn shut_door(&self) -> PrivacyResult<()> {
        sqlx::query("UPDATE privacy.restore_mark SET shut_at = coalesce(shut_at, now())")
            .execute(self.pool())
            .await?;
        self.alert(PrivacyAlert::DoorShut(ShutBecause::HoldsMissing));
        Ok(())
    }

    /// Read the whole log and compare it with the database. Alerts about each entry
    /// that is wrong, and has a lost one written again.
    pub(crate) async fn compare_log(&self) -> PrivacyResult<Compared> {
        let began: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(self.pool())
            .await?;
        let entries = self.settings().log.read().await.map_err(|error| {
            self.alert(PrivacyAlert::LogUnread);
            unread(&error)
        })?;
        let mut conn = self.pool().acquire().await?;
        let backup = chrono::Duration::days(self.settings().oldest_backup_days.into());
        let mut found = Compared {
            missing: Vec::new(),
            starts: Vec::new(),
            has_bad: false,
            lacking: Vec::new(),
            lost: Vec::new(),
            expired: Vec::new(),
            seen: entries
                .iter()
                .filter_map(|entry| Some((entry.name.clone(), entry.of?)))
                .collect(),
        };
        for entry in &entries {
            if entry.of.is_none() || entry.body.is_none() {
                self.alert_entry(entry.name.clone(), LogProblem::CannotBeOpened);
                found.has_bad = true;
            }
        }
        self.compare_holds(&mut conn, &entries, began, backup, &mut found)
            .await?;
        self.compare_starts(&mut conn, &entries, began, backup, &mut found)
            .await?;
        Ok(found)
    }

    async fn compare_holds(
        &self,
        conn: &mut PgConnection,
        entries: &[LogEntry],
        began: DateTime<Utc>,
        backup: chrono::Duration,
        found: &mut Compared,
    ) -> PrivacyResult<()> {
        let holds = entries.iter().filter_map(|entry| match entry.of {
            Some(Logged::Hold(hold)) => Some((hold, entry)),
            _ => None,
        });
        let holds: Vec<_> = holds.collect();
        let rows: Vec<Json<&Value>> = { holds.iter() }
            .filter_map(|(_, entry)| Some(Json(&entry.body.as_ref()?["row"])))
            .collect();
        let compared: Vec<(Uuid, Option<DateTime<Utc>>, bool)> = sqlx::query_as(COMPARE)
            .bind(rows)
            .fetch_all(&mut *conn)
            .await?;
        for (hold, entry) in &holds {
            let of = Logged::Hold(*hold);
            let Some(body) = &entry.body else {
                found.lacking.push(of);
                continue;
            };
            match compared.iter().find(|(id, ..)| id == hold) {
                Some((_, None, _)) => {
                    found.missing.push(body["row"].clone());
                    found.lacking.push(of);
                }
                Some((_, _, true)) => self.alert_entry(entry.name.clone(), LogProblem::Differs),
                Some((_, Some(here_since), _)) => {
                    // A backup from just before a restore put it back lacks it too.
                    let written = entry.written_at();
                    if written.is_some_and(|at| at.max(*here_since) + keep(backup) < began) {
                        found.expired.push(entry.name.clone());
                    }
                }
                None => {
                    self.alert_entry(entry.name.clone(), LogProblem::Differs);
                    found.has_bad = true;
                }
            }
        }
        // Only those that cannot be opened may be here after all.
        let lacking = std::mem::take(&mut found.lacking);
        found.lacking = still_lacking(conn, &lacking).await?;

        // Logged before the list was made, and recent enough that nothing cleared it. One
        // that `restore` put back counts from then.
        let seen: Vec<Uuid> = holds.iter().map(|(hold, _)| *hold).collect();
        let lost: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE privacy.hold SET logged_at = NULL
             WHERE ended_at IS NULL AND logged_at < $1
                 AND greatest(logged_at, created_at) > $2 AND id <> ALL ($3)
             RETURNING id",
        )
        .bind(began)
        .bind(began - backup)
        .bind(seen)
        .fetch_all(conn)
        .await?;
        for hold in lost {
            self.alert_entry(Logged::Hold(hold).name(), LogProblem::Gone);
        }
        Ok(())
    }

    async fn compare_starts(
        &self,
        conn: &mut PgConnection,
        entries: &[LogEntry],
        began: DateTime<Utc>,
        backup: chrono::Duration,
        found: &mut Compared,
    ) -> PrivacyResult<()> {
        let mut logged: BTreeMap<Uuid, BTreeMap<i32, &LogEntry>> = BTreeMap::new();
        for entry in entries {
            if let Some(Logged::Start(request, part)) = entry.of {
                logged.entry(request).or_default().insert(part, entry);
            }
        }
        let here: Vec<Started> = sqlx::query_as(STARTED).fetch_all(conn).await?;
        for (request, parts) in &logged {
            let row = here.iter().find(|row| row.id == *request);
            let mut whole: Option<LoggedStart> = None;
            for (part, entry) in parts {
                let body = entry.body.as_ref().map(|body| &body["row"]);
                let erasure = body.and_then(erasure_in);
                if !row.is_some_and(|row| row.has(*part, erasure)) {
                    found.lacking.push(Logged::Start(*request, *part));
                }
                let Some(body) = body else { continue };
                let Some(outside) = outside_in(body).filter(|_| erasure.is_some()) else {
                    self.alert_entry(entry.name.clone(), LogProblem::Differs);
                    found.has_bad = true;
                    continue;
                };
                let whole = whole.get_or_insert_with(|| LoggedStart {
                    request: *request,
                    parts: 0,
                    row: Value::Null,
                    outside: AllOutside::new(),
                });
                whole.row = body["request"].clone();
                whole.parts = *part;
                for (class, one) in outside {
                    whole.outside.entry(class).or_default().add(one);
                }
            }
            found.starts.extend(whole);
            // Without one that the database never had, nobody knows what it named.
            let known = row.map_or(0, |row| row.log_parts);
            let last = parts.keys().next_back().copied().unwrap_or(0);
            for part in (known + 1..last).filter(|part| !parts.contains_key(part)) {
                self.alert_entry(Logged::Start(*request, part).name(), LogProblem::Gone);
                found.has_bad = true;
            }
            let newest = parts.values().filter_map(|entry| entry.written_at()).max();
            let logged_at = row.and_then(|row| row.logged_at);
            if newest
                .zip(logged_at)
                .is_some_and(|(a, b)| a.max(b) + keep(backup) < began)
            {
                found
                    .expired
                    .extend(parts.values().map(|entry| entry.name.clone()));
            }
        }
        // Logged before the list was made, and recent enough that nothing cleared it.
        let recent = here
            .iter()
            .filter(|row| { row.logged_at }.is_some_and(|at| at < began && at > began - backup));
        for row in recent {
            for part in 1..=row.log_parts {
                if !{ logged.get(&row.id) }.is_some_and(|parts| parts.contains_key(&part)) {
                    self.alert_entry(Logged::Start(row.id, part).name(), LogProblem::Gone);
                    if !row.is_done {
                        found.lost.push((row.id, part));
                    }
                }
            }
        }
        Ok(())
    }

    /// Compare the log, shut the door if a hold or a deletion is missing, note that the log
    /// was read and clear entries no backup needs. Returns the holds and deletions that
    /// still have an entry in the log.
    pub(crate) async fn check_log(&self) -> PrivacyResult<InLog> {
        let found = self.compare_log().await?;
        let mut tx = self.pool().begin().await?;
        // `restore` takes this lock alone, and may have put them back since.
        lock_named(&mut tx, &[HOLD_LOCK], LockSide::Shared).await?;
        let forgotten = !still_lacking(&mut tx, &found.lacking).await?.is_empty();
        let (number, shut): (i32, bool) = sqlx::query_as(
            "UPDATE privacy.restore_mark SET log_read_at = now(),
                 shut_at = CASE WHEN $1 THEN coalesce(shut_at, now()) ELSE shut_at END
             RETURNING number, shut_at IS NOT NULL",
        )
        .bind(forgotten)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        if forgotten {
            self.alert(PrivacyAlert::DoorShut(ShutBecause::HoldsMissing));
        }
        let mut removed = BTreeSet::new();
        if !shut && self.settings().restore.is_released(number) {
            for (request, part) in found.lost {
                // All it needs today, under the lost part's own number.
                let body: Option<Json<Value>> = sqlx::query_scalar(START_BODY)
                    .bind(request)
                    .fetch_optional(self.pool())
                    .await?;
                if let Some(Json(body)) = body {
                    let of = Logged::Start(request, part);
                    self.settings().log.write(of, &body).await?;
                }
            }
            for name in found.expired {
                match in_time(self.settings().log.store.delete(&name)).await {
                    Ok(()) => {
                        removed.insert(name);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "an old entry in the outside log was not deleted");
                    }
                }
            }
        }
        let mut holds = BTreeSet::new();
        let mut starts = BTreeSet::new();
        for (name, of) in found.seen {
            if !removed.contains(&name) {
                match of {
                    Logged::Hold(id) => {
                        holds.insert(id);
                    }
                    Logged::Start(id, _) => {
                        starts.insert(id);
                    }
                }
            }
        }
        Ok(InLog {
            holds: holds.into_iter().collect(),
            starts: starts.into_iter().collect(),
        })
    }
}

/// How long an entry is kept.
fn keep(backup: chrono::Duration) -> chrono::Duration {
    backup + chrono::Duration::days(EXTRA_DAYS.into())
}

/// Does `logged` have everything that the steps of this request still need?
pub(crate) async fn has_all(
    conn: &mut PgConnection,
    request: Uuid,
    logged: &AllOutside,
) -> PrivacyResult<bool> {
    let ours: Vec<(String, Json<Outside>)> = sqlx::query_as(
        "SELECT class, outside_ids FROM privacy.step
         WHERE request_id = $1 AND outside_ids IS NOT NULL",
    )
    .bind(request)
    .fetch_all(conn)
    .await?;
    let has =
        |class: &String, ours: &Outside| logged.get(class).is_some_and(|logged| logged.has(ours));
    Ok(ours.iter().all(|(class, ours)| has(class, ours)))
}

/// Those of these that the database does not have now either.
async fn still_lacking(conn: &mut PgConnection, lacking: &[Logged]) -> PrivacyResult<Vec<Logged>> {
    if lacking.is_empty() {
        return Ok(Vec::new());
    }
    let holds: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM privacy.hold")
        .fetch_all(&mut *conn)
        .await?;
    let starts: Vec<Started> = sqlx::query_as(STARTED).fetch_all(conn).await?;
    let is_here = |of: &Logged| match of {
        Logged::Hold(hold) => holds.contains(hold),
        Logged::Start(request, part) => {
            { starts.iter() }.any(|row| row.id == *request && *part <= row.log_parts)
        }
    };
    Ok(lacking.iter().filter(|of| !is_here(of)).copied().collect())
}

fn unread(error: &BlobError) -> PrivacyError {
    tracing::warn!(%error, "the outside log did not answer");
    DeleteRefused::LogUnread.into()
}
