//! The outside log: one sealed file for each hold, kept away from the database, so
//! that a restored backup cannot forget one.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use aes_gcm::aead::{Aead, Generate, KeyInit, Nonce, Payload};
use aes_gcm::Aes256Gcm;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::types::Json;
use sqlx::PgConnection;
use underlay_db::{lock_named, DeleteRefused, LockSide, HOLD_LOCK};
use underlay_storage::blob::{BlobAdapter, BlobError, BlobResult};
use uuid::Uuid;

use crate::error::{PrivacyError, PrivacyResult};
use crate::settings::StartError;
use crate::start::{LogProblem, PrivacyAlert, ShutBecause};
use crate::Privacy;

/// How long entries outlive the oldest backup.
pub(crate) const EXTRA_DAYS: u32 = 7;
const FOLDER: &str = "privacy-log/hold/";
/// A call that takes longer may still have worked, so it is tried again.
const STORAGE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 20_000 });
const MAX_ENTRY_BYTES: u64 = 64 * 1024;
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
            let sealed = in_time(self.store.get_bytes_bounded(&name, MAX_ENTRY_BYTES)).await;
            let body = match sealed {
                Ok(sealed) => self.open(&name, &sealed),
                // Another process cleared an old one since the list was made.
                Err(BlobError::NotFound(_)) => continue,
                Err(BlobError::TooLarge(..)) => None,
                Err(error) => return Err(error),
            };
            entries.push(LogEntry {
                hold: hold_of(&name),
                name,
                body,
            });
        }
        Ok(entries)
    }
}

pub(crate) struct LogEntry {
    name: String,
    /// None if the name is not one we give.
    hold: Option<Uuid>,
    /// None if no secret opens it.
    body: Option<Value>,
}

fn name_of(hold: Uuid) -> String {
    format!("{FOLDER}{hold}/1")
}

fn hold_of(name: &str) -> Option<Uuid> {
    let id = name.strip_prefix(FOLDER)?.strip_suffix("/1")?;
    // Only the one way of writing it.
    let hold = Uuid::parse_str(id).ok()?;
    (name_of(hold) == name).then_some(hold)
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

/// What the log says about this database.
pub(crate) struct Compared {
    /// Opened, and not in the database.
    pub missing: Vec<Value>,
    /// Some entry cannot be opened, or has a name we never give.
    pub has_bad: bool,
    /// Every hold in the log that is not in the database, opened or not.
    pub lacking: Vec<Uuid>,
    /// Names of entries old enough to go.
    expired: Vec<String>,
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
        let log = &self.settings().log;
        let name = name_of(hold);
        let entry = json!({ "written_at": Utc::now(), "row": &body });
        let sealed = log.seal(&name, &entry);
        let write = log
            .store
            .put_bytes_create_only(&name, &sealed, "application/octet-stream");
        match in_time(write).await {
            Ok(_) => {}
            // From a try whose answer we never had, or planted.
            Err(BlobError::DestinationExists(_)) => {
                let read = log.store.get_bytes_bounded(&name, MAX_ENTRY_BYTES);
                let there = in_time(read).await.map_err(|error| unread(&error))?;
                let there = log.open(&name, &there);
                if there.is_none_or(|entry| entry["row"] != body) {
                    self.alert(PrivacyAlert::LogEntry {
                        name,
                        problem: LogProblem::Differs,
                    });
                    return Err(PrivacyError::LogEntryBad);
                }
            }
            Err(error) => return Err(unread(&error)),
        }
        sqlx::query("UPDATE privacy.hold SET logged_at = now() WHERE id = $1")
            .bind(hold)
            .execute(self.pool())
            .await?;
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
        let rows: Vec<Json<&Value>> = { entries.iter() }
            .filter_map(|entry| Some(Json(&entry.body.as_ref()?["row"])))
            .collect();
        let compared: Vec<(Uuid, Option<DateTime<Utc>>, bool)> = sqlx::query_as(COMPARE)
            .bind(rows)
            .fetch_all(&mut *conn)
            .await?;
        let closed: Vec<Uuid> = { entries.iter() }
            .filter(|entry| entry.body.is_none())
            .filter_map(|entry| entry.hold)
            .collect();
        let closed_here = here(&mut conn, &closed).await?;

        let backup = chrono::Duration::days(self.settings().oldest_backup_days.into());
        let keep = backup + chrono::Duration::days(EXTRA_DAYS.into());
        let mut found = Compared {
            missing: Vec::new(),
            has_bad: false,
            lacking: { closed.into_iter() }
                .filter(|hold| !closed_here.contains(hold))
                .collect(),
            expired: Vec::new(),
        };
        for entry in &entries {
            let wrong = |problem| {
                self.alert(PrivacyAlert::LogEntry {
                    name: entry.name.clone(),
                    problem,
                });
            };
            let (Some(hold), Some(body)) = (entry.hold, &entry.body) else {
                wrong(LogProblem::CannotBeOpened);
                found.has_bad = true;
                continue;
            };
            match compared.iter().find(|(id, ..)| *id == hold) {
                Some((_, None, _)) => {
                    found.missing.push(body["row"].clone());
                    found.lacking.push(hold);
                }
                Some((_, _, true)) => wrong(LogProblem::Differs),
                Some((_, Some(here_since), _)) => {
                    let written = body["written_at"].as_str();
                    let written = written.and_then(|at| at.parse::<DateTime<Utc>>().ok());
                    // A backup from just before a restore put it back lacks it too.
                    if written.is_some_and(|at| at.max(*here_since) + keep < began) {
                        found.expired.push(entry.name.clone());
                    }
                }
                None => {
                    wrong(LogProblem::Differs);
                    found.has_bad = true;
                }
            }
        }

        // Logged before the list was made, and recent enough that nothing cleared it. One
        // that `restore` put back counts from then.
        let seen: Vec<Uuid> = entries.iter().filter_map(|entry| entry.hold).collect();
        let lost: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE privacy.hold SET logged_at = NULL
             WHERE ended_at IS NULL AND logged_at < $1
                 AND greatest(logged_at, created_at) > $2 AND id <> ALL ($3)
             RETURNING id",
        )
        .bind(began)
        .bind(began - backup)
        .bind(seen)
        .fetch_all(&mut *conn)
        .await?;
        for hold in lost {
            self.alert(PrivacyAlert::LogEntry {
                name: name_of(hold),
                problem: LogProblem::Gone,
            });
        }
        Ok(found)
    }

    /// Compare the log, shut the door if a hold is missing, note that the log was read
    /// and clear entries no backup needs.
    pub(crate) async fn check_log(&self) -> PrivacyResult<()> {
        let found = self.compare_log().await?;
        let mut tx = self.pool().begin().await?;
        // `restore` takes this lock alone, and may have put them back since.
        lock_named(&mut tx, &[HOLD_LOCK], LockSide::Shared).await?;
        let here = here(&mut tx, &found.lacking).await?;
        let forgotten = found.lacking.iter().any(|hold| !here.contains(hold));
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
        if shut || !self.settings().restore.is_released(number) {
            return Ok(());
        }
        for name in found.expired {
            if let Err(error) = in_time(self.settings().log.store.delete(&name)).await {
                tracing::warn!(%error, "an old entry in the outside log was not deleted");
            }
        }
        Ok(())
    }
}

async fn here(conn: &mut PgConnection, holds: &[Uuid]) -> PrivacyResult<Vec<Uuid>> {
    let found = sqlx::query_scalar("SELECT id FROM privacy.hold WHERE id = ANY ($1)");
    Ok(found.bind(holds).fetch_all(conn).await?)
}

fn unread(error: &BlobError) -> PrivacyError {
    tracing::warn!(%error, "the outside log did not answer");
    DeleteRefused::LogUnread.into()
}
