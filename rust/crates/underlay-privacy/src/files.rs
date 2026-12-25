//! Deleting a stored file once no row names it, and never before. See
//! [contract 063](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md#files-privacyexport_file-and-privacyfile_removal).

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, PgConnection};
use underlay_db::{lock_named, LockSide};
use uuid::Uuid;

use crate::class::Kind;
use crate::error::{PrivacyError, PrivacyResult};
use crate::log::in_time;
use crate::rows::quote;
use crate::start::PrivacyAlert;
use crate::Privacy;

/// How many files one run of the job tries.
const FILES: i64 = 200;
const TRIES: i32 = 5;
const LONGEST: Duration = Duration::from_secs(120);

/// Files share this many locks, so that a big delete cannot use up the database's.
const LOCKS: u16 = 256;

fn lock_name(store: &str, key: &str) -> String {
    let hash = Sha256::digest(format!("{store}:{key}"));
    let number = u16::from_be_bytes([hash[0], hash[1]]) % LOCKS;
    format!("privacy.file:{number}")
}

/// Call it in the transaction that saves a row naming a file, before the row. `store`
/// is the one in the column's [`Kind::File`].
///
/// - **A copy** then checks that its source row still names the file.
/// - **An upload** commits its row before it sends the file. Never use a key again.
///
/// # Errors
///
/// [`PrivacyError::FileGoing`] if the file is being deleted.
pub async fn name_file(conn: &mut PgConnection, store: &str, key: &str) -> PrivacyResult<()> {
    lock_named(conn, &[&lock_name(store, key)], LockSide::Shared).await?;
    let going: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM privacy.file_removal
         WHERE store = $1 AND storage_key = $2 AND removing_at IS NOT NULL)",
    )
    .bind(store)
    .bind(key)
    .fetch_one(conn)
    .await?;
    if going {
        return Err(PrivacyError::FileGoing);
    }
    Ok(())
}

/// Call it in the transaction that deletes a row naming a file, or changes the name.
/// A job deletes the file later, if no other row names it.
///
/// # Errors
///
/// The database refused, or the call is outside a transaction.
pub async fn drop_file(conn: &mut PgConnection, store: &str, key: &str) -> PrivacyResult<()> {
    drop_files(conn, vec![(store.to_owned(), key.to_owned())], None).await
}

/// [`drop_file`] for many. The settling time starts again, unless storage may already
/// have been called. A deletion given as `request` waits until they are gone.
pub(crate) async fn drop_files(
    conn: &mut PgConnection,
    files: Vec<(String, String)>,
    request: Option<Uuid>,
) -> PrivacyResult<()> {
    if files.is_empty() {
        return Ok(());
    }
    let names: BTreeSet<_> = { files.iter() }
        .map(|(store, key)| lock_name(store, key))
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    lock_named(conn, &names, LockSide::Shared).await?;
    let (stores, keys): (Vec<_>, Vec<_>) = files.into_iter().unzip();
    sqlx::query(
        "INSERT INTO privacy.file_removal (store, storage_key, request_id, created_at)
         SELECT store, key, $3, clock_timestamp()
         FROM (SELECT DISTINCT * FROM unnest($1::text[], $2::text[]) AS all_gone (store, key)
             ) AS gone ORDER BY store, key
         ON CONFLICT (store, storage_key) DO UPDATE SET
             request_id = coalesce(excluded.request_id, file_removal.request_id),
             created_at = CASE WHEN file_removal.removing_at IS NULL THEN excluded.created_at
                 ELSE file_removal.created_at END",
    )
    .bind(stores)
    .bind(keys)
    .bind(request)
    .execute(conn)
    .await?;
    Ok(())
}

impl Privacy {
    /// Delete the files that no row names any more.
    pub(crate) async fn remove_files(&self) -> PrivacyResult<()> {
        let mut conn = self.pool().acquire().await?;
        let settling = self.settings().settling.as_secs_f64();
        // The most tried last, so that one that always fails keeps out no other.
        let waiting: Vec<(String, String)> = sqlx::query_as(
            "SELECT store, storage_key FROM privacy.file_removal
             WHERE created_at < now() - make_interval(secs => $1)
             ORDER BY attempts, created_at LIMIT $2",
        )
        .bind(settling)
        .bind(FILES)
        .fetch_all(&mut *conn)
        .await?;
        if waiting.is_empty() {
            return Ok(());
        }
        self.check_open(&mut conn).await?;
        // A column this build does not know could name one.
        if !self.register().differs(&mut conn).await?.is_empty() {
            return Err(PrivacyError::Paused);
        }
        drop(conn);
        let began = Instant::now();
        for (store, key) in waiting {
            // The rest go next time, or storage that hangs would hold up the watch.
            if began.elapsed() > LONGEST {
                break;
            }
            if let Err(error) = self.remove_file(&store, &key).await {
                tracing::warn!(%store, %error, "a file was not deleted");
            }
        }
        Ok(())
    }

    async fn remove_file(&self, store: &str, key: &str) -> PrivacyResult<()> {
        let mut tx = self.pool().begin().await?;
        // One job at a time waits for a file's lock. Two could each stand between the
        // two files of someone who names both.
        lock_named(&mut tx, &["privacy.files"], LockSide::Alone).await?;
        lock_named(&mut tx, &[&lock_name(store, key)], LockSide::Alone).await?;
        let still_waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM privacy.file_removal
             WHERE store = $1 AND storage_key = $2
                 AND created_at < now() - make_interval(secs => $3))",
        )
        .bind(store)
        .bind(key)
        .bind(self.settings().settling.as_secs_f64())
        .fetch_one(&mut *tx)
        .await?;
        if !still_waits {
            return Ok(());
        }
        if self.is_named(&mut tx, store, key).await? {
            forget(&mut tx, store, key).await?;
            tx.commit().await?;
            return Ok(());
        }
        let attempts: i32 = sqlx::query_scalar(
            "UPDATE privacy.file_removal
             SET removing_at = coalesce(removing_at, now()), attempts = attempts + 1
             WHERE store = $1 AND storage_key = $2 RETURNING attempts",
        )
        .bind(store)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;

        // No lock is held here. Nothing can name the file any more, so a crash or a
        // lost answer only means deleting it again.
        let failed = match self.settings().stores.get(store) {
            Some(adapter) => in_time(adapter.delete(key))
                .await
                .err()
                .map(|_| "storage_failed"),
            None => Some("no_such_store"),
        };
        let mut conn = self.pool().acquire().await?;
        let Some(code) = failed else {
            return Ok(forget(&mut conn, store, key).await?);
        };
        if attempts >= TRIES {
            self.alert(PrivacyAlert::FileNotDeleted {
                store: store.to_owned(),
            });
        }
        sqlx::query(
            "UPDATE privacy.file_removal SET last_error = $3 WHERE store = $1 AND storage_key = $2",
        )
        .bind(store)
        .bind(key)
        .bind(code)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    async fn is_named(
        &self,
        conn: &mut PgConnection,
        store: &str,
        key: &str,
    ) -> Result<bool, sqlx::Error> {
        for entry in self.register().entries() {
            for (_, column) in &entry.columns {
                if !matches!(column.kind, Kind::File { store: name } if name == store) {
                    continue;
                }
                let table = quote(entry.table.name);
                let column = quote(column.name);
                // This crate's own row stays when its file goes, to say that it went.
                let live = match entry.table.name {
                    "privacy.export_file" => "deleted_at IS NULL",
                    _ => "TRUE",
                };
                let sql = format!(
                    "SELECT EXISTS (SELECT FROM {table} WHERE {column}::text = $1 AND {live})"
                );
                let named: bool = sqlx::query_scalar(AssertSqlSafe(sql))
                    .bind(key)
                    .fetch_one(&mut *conn)
                    .await?;
                if named {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

async fn forget(conn: &mut PgConnection, store: &str, key: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM privacy.file_removal WHERE store = $1 AND storage_key = $2")
        .bind(store)
        .bind(key)
        .execute(conn)
        .await?;
    Ok(())
}
