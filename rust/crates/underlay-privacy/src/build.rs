//! The job that builds one export, and what the watch does for all of them.
//!
//! The row that names a file is saved before the file is sent, so a crash at any point
//! leaves a row that says what to delete.

use serde_json::json;
use sqlx::PgConnection;
use underlay_jobs::postgres::JobRepository;
use underlay_jobs::JobConfig;
use uuid::Uuid;

use crate::error::{PrivacyError, PrivacyResult};
use crate::export::{Built, ReadyExport, Subject};
use crate::files::{drop_file, drop_files};
use crate::holds::{has_accounts, lock_live_account};
use crate::log::within;
use crate::parts::EXPORTS;
use crate::requests::{export_named, name_export, KnownAs, Locked, RequestKind, RequestState};
use crate::start::{By, PrivacyAlert};
use crate::Privacy;

pub(crate) const EXPORT: &str = "privacy.export";
pub(crate) const DELETION: &str = "privacy.deletion";
/// How long a finished file is kept.
const KEPT_DAYS: i32 = 7;
const TRIES: u32 = 5;
/// How many files one run of the watch drops.
const DROPS: i64 = 500;

impl Privacy {
    /// Make the job that carries on with a request whose identity was checked.
    pub(crate) async fn queue_request(
        &self,
        conn: &mut PgConnection,
        kind: RequestKind,
        request: Uuid,
    ) -> PrivacyResult<()> {
        match kind {
            RequestKind::Export => queue(conn, EXPORT, request).await,
            RequestKind::Deletion if self.allows_deletions() => {
                Self::queue_deletion(conn, request).await
            }
            RequestKind::Deletion => Ok(()),
        }
    }

    pub(crate) async fn queue_deletion(
        conn: &mut PgConnection,
        request: Uuid,
    ) -> PrivacyResult<()> {
        queue(conn, DELETION, request).await
    }

    /// Build a request's file and send it to storage. It does nothing if the request is
    /// over. Two at once are safe: the later one's file is kept.
    pub(crate) async fn build_export(&self, request: Uuid) -> PrivacyResult<()> {
        let built = self.try_to_build(request).await;
        if built.is_err() {
            self.alert(PrivacyAlert::ExportFailed(request));
        }
        built
    }

    async fn try_to_build(&self, request: Uuid) -> PrivacyResult<()> {
        let Some(subject) = self.begin_export(request).await? else {
            return Ok(());
        };
        let built = self.write_export(&subject).await?;
        let Some(key) = self.next_key(request).await? else {
            return Ok(());
        };
        let sent = self.send(request, &key, built).await;
        // Whether or not storage has it, nobody may fetch it, unless it was finished and
        // only the answer was lost.
        match sent {
            Ok(true) => Ok(()),
            other => self.discard(&key).await.and(other.map(drop)),
        }
    }

    /// Move the request to `running`. None if it is over, or its account is closed.
    async fn begin_export(&self, request: Uuid) -> PrivacyResult<Option<Subject>> {
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let Some(locked) = self.lock_open(&mut tx, request).await? else {
            tx.commit().await?;
            return Ok(None);
        };
        if locked.state == RequestState::Checked {
            sqlx::query(
                "UPDATE privacy.request SET state = 'running', version = version + 1 WHERE id = $1",
            )
            .bind(request)
            .execute(&mut *tx)
            .await?;
            self.tell(&mut tx, By::App, "export_started", request, json!({}))
                .await?;
        }
        let known_as = sqlx::query_scalar(
            "SELECT coalesce(known_as, '[]') FROM privacy.request WHERE id = $1",
        );
        let sqlx::types::Json(known_as): sqlx::types::Json<Vec<KnownAs>> =
            known_as.bind(request).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(Some(Subject {
            request,
            person: locked.person_id,
            known_as,
        }))
    }

    /// Lock the account, then the request. None if there is nothing to build, and it is
    /// closed if the account is.
    async fn lock_open(
        &self,
        conn: &mut PgConnection,
        request: Uuid,
    ) -> PrivacyResult<Option<Locked>> {
        let person: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT person_id FROM privacy.request WHERE id = $1 AND kind = 'export'",
        )
        .bind(request)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(person) = person else {
            return Ok(None);
        };
        let live = match person {
            Some(person) => lock_live_account(conn, person).await?,
            None => true,
        };
        let locked = Locked::read(conn, request).await?;
        if !live {
            let to = RequestState::Refused;
            self.close(conn, &locked, to, "account_closed", By::App)
                .await?;
            return Ok(None);
        }
        Ok(locked.is_to_build().then_some(locked))
    }

    async fn next_key(&self, request: Uuid) -> PrivacyResult<Option<String>> {
        let mut tx = self.begin_quick().await?;
        let locked = Locked::read(&mut tx, request).await?;
        if locked.state != RequestState::Running {
            return Ok(None);
        }
        let reader: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT reader_id FROM privacy.export_file WHERE request_id = $1
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(request)
        .fetch_optional(&mut *tx)
        .await?;
        let key = name_export(&mut tx, request, reader.flatten()).await?;
        tx.commit().await?;
        Ok(Some(key))
    }

    /// Upload the file, then finish the request. False if something else took its place
    /// meanwhile, such as a withdrawal.
    async fn send(&self, request: Uuid, key: &str, built: Built) -> PrivacyResult<bool> {
        let sending = { self.exports() }.put_file_create_only(key, built.file, "application/zip");
        if let Err(error) = within(self.settings().transfer_wait(), sending).await {
            tracing::warn!(%request, %error, "an export was not stored");
            return Err(PrivacyError::StorageFailed);
        }

        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let Some(locked) = self.lock_open(&mut tx, request).await? else {
            tx.commit().await?;
            return Ok(false);
        };
        let reader: Option<Option<Uuid>> = sqlx::query_scalar(
            "UPDATE privacy.export_file SET sha256 = $2, bytes = $3, ready_at = now(),
                 expires_at = now() + make_interval(days => $4)
             WHERE storage_key = $1 AND deleted_at IS NULL RETURNING reader_id",
        )
        .bind(key)
        .bind(built.sha256)
        .bind(built.bytes)
        .bind(KEPT_DAYS)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(reader) = reader else {
            return Ok(false);
        };
        sqlx::query(
            "UPDATE privacy.request SET state = 'done', closed_at = now(), close_reason = 'ready',
                 version = version + 1 WHERE id = $1",
        )
        .bind(request)
        .execute(&mut *tx)
        .await?;
        let export = ReadyExport {
            request,
            account: locked.person_id.or(reader).ok_or(PrivacyError::NotFound)?,
            for_staff: locked.person_id.is_none(),
        };
        let told = self.settings().exports.ready.export_ready(&mut tx, export);
        if let Err(error) = told.await {
            tracing::warn!(%request, %error, "nobody could be told of an export");
            return Err(PrivacyError::NotTold);
        }
        self.tell(&mut tx, By::App, "export_ready", request, json!({}))
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn discard(&self, key: &str) -> PrivacyResult<()> {
        let mut tx = self.begin_quick().await?;
        sqlx::query(
            "UPDATE privacy.export_file SET deleted_at = now()
             WHERE storage_key = $1 AND ready_at IS NULL AND deleted_at IS NULL",
        )
        .bind(key)
        .execute(&mut *tx)
        .await?;
        let finished: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM privacy.export_file
             WHERE storage_key = $1 AND deleted_at IS NULL)",
        )
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        if !finished {
            // Also when a restore has forgotten the row.
            drop_file(&mut tx, EXPORTS, key).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Drop files that are over, make a job for each export that has none, and alert about
    /// requests that are due.
    pub(crate) async fn watch_requests(&self) -> PrivacyResult<()> {
        let mut tx = self.begin_quick().await?;
        if self.check_open(&mut tx).await.is_err() {
            return Ok(());
        }
        let has_accounts = has_accounts(&mut tx).await?;
        let closed_account = if has_accounts {
            "OR (r.person_id IS NOT NULL AND NOT EXISTS (
                 SELECT FROM auth.users u WHERE u.id = r.person_id AND u.status <> 'deleted'))"
        } else {
            ""
        };
        let over = format!(
            "UPDATE privacy.export_file SET deleted_at = now() WHERE id IN (
                 SELECT f.id FROM privacy.export_file f JOIN privacy.request r ON r.id = f.request_id
                 WHERE f.deleted_at IS NULL AND (f.expires_at <= now()
                     OR (f.ready_at IS NULL AND r.closed_at IS NOT NULL) {closed_account})
                 LIMIT $1 FOR UPDATE OF f SKIP LOCKED)
             RETURNING storage_key"
        );
        let over: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(over))
            .bind(DROPS)
            .fetch_all(&mut *tx)
            .await?;
        drop_files(&mut tx, over.into_iter().map(export_named).collect(), None).await?;
        tx.commit().await?;

        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM privacy.request
             WHERE closed_at IS NULL AND state <> 'held' AND due_at < now() + interval '7 days'
             ORDER BY due_at",
        )
        .fetch_all(self.pool())
        .await?;
        for request in due {
            self.alert(PrivacyAlert::RequestDue(request));
        }
        let open: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM privacy.request
             WHERE kind = 'export' AND state IN ('checked', 'running') ORDER BY due_at",
        )
        .fetch_all(self.pool())
        .await?;
        // One that is locked keeps no other waiting.
        let mut result = Ok(());
        for request in open {
            result = result.and(self.give_export_a_job(request).await);
        }
        result
    }

    async fn give_export_a_job(&self, request: Uuid) -> PrivacyResult<()> {
        let mut tx = self.begin_quick().await?;
        // Two watches at once would each make one. Locked in the order of the flows.
        let locked = Locked::read(&mut tx, request).await?;
        // It may be over since the list was made.
        if locked.is_to_build() && !has_job(&mut tx, EXPORT, request).await? {
            queue(&mut tx, EXPORT, request).await?;
            tx.commit().await?;
        }
        Ok(())
    }
}

async fn queue(conn: &mut PgConnection, job: &str, request: Uuid) -> PrivacyResult<()> {
    let payload = json!({ "request": request });
    let config = JobConfig::long_running_with_retries(TRIES);
    JobRepository::enqueue_in_tx(conn, job, &payload, &config, None).await?;
    Ok(())
}

/// Does a request have a job, or did it within the hour? The request is locked.
pub(crate) async fn has_job(
    conn: &mut PgConnection,
    job: &str,
    request: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM platform.job
         WHERE job_type = $1 AND payload ->> 'request' = $2::text
             AND (status IN ('pending', 'claimed', 'running')
                 OR created_at > now() - interval '1 hour'))",
    )
    .bind(job)
    .bind(request.to_string())
    .fetch_one(conn)
    .await
}
