//! After a backup: putting back what the outside log remembers, before the door opens.

use serde_json::{json, Value};
use sqlx::types::Json;
use sqlx::{PgConnection, Postgres, Transaction};
use underlay_db::{lock_named, DeleteRefused, LockSide, HOLD_LOCK};
use uuid::Uuid;

use crate::approve::{is_own, Deletion};
use crate::begin::save_outside;
use crate::carry::unlog;
use crate::error::{PrivacyError, PrivacyResult};
use crate::holds::lock_live_account;
use crate::log::{has_all, LoggedStart};
use crate::requests::{KnownAs, RequestState};
use crate::start::By;
use crate::Privacy;

/// What one run of [`Privacy::restore`] put back. The audit has what earlier ones did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Restored {
    /// One that had ended since the backup is live again until someone ends it.
    pub holds: Vec<Uuid>,
    /// Deletions that were started again.
    pub deletions: Vec<Uuid>,
    /// Requests and their classes that could not be cleared yet. The door stays shut until
    /// there are none: run it again.
    pub waiting: Vec<(Uuid, String)>,
}

impl Privacy {
    /// Put back every hold the outside log has and this database lacks, repeat every
    /// deletion it lacks, then open the door. Raise the restore number in settings first.
    /// Safe to repeat.
    ///
    /// It closes each export whose identity was checked, as `restored`, and drops every
    /// export file, because either may have been withdrawn since. People ask again. A
    /// deletion that was approved but not started needs a new approval, warning and wait.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::RaiseNumber`] if settings still have the number of the last
    /// restore. Nothing changes if the register differs, or the log cannot be read
    /// whole.
    pub async fn restore(&self, by: Uuid) -> PrivacyResult<Restored> {
        let mut conn = self.pool().acquire().await?;
        let number: i32 = sqlx::query_scalar("SELECT number FROM privacy.restore_mark")
            .fetch_one(&mut *conn)
            .await?;
        if self.settings().restore.is_released(number) {
            return match self.check_open(&mut conn).await {
                Ok(()) => Ok(Restored::default()),
                Err(_) => Err(PrivacyError::RaiseNumber),
            };
        }
        if !self.register().differs(&mut conn).await?.is_empty() {
            return Err(PrivacyError::Paused);
        }
        let started: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM privacy.request
             WHERE kind = 'deletion' AND state IN ('running', 'held'))",
        )
        .fetch_one(&mut *conn)
        .await?;
        drop(conn);
        let found = self.compare_log().await?;
        if found.has_bad {
            return Err(PrivacyError::LogEntryBad);
        }
        if started || !found.starts.is_empty() {
            self.deletions()?;
        }

        // Only what this does passes the door.
        let inside = self.restoring();
        let mut tx = inside.begin_quick().await?;
        let sent_back = inside.forget_approvals(&mut tx).await?;
        let exports = inside.forget_exports(&mut tx).await?;
        let holds: Vec<Uuid> = sqlx::query_scalar(
            "INSERT INTO privacy.hold (id, class, tables, scope, person_id, reason, case_ref,
                 review_on, placed_by, placed_at, logged_at)
             SELECT l.id, l.class, l.tables, l.scope, l.person_id, l.reason, l.case_ref,
                 l.review_on, l.placed_by, l.placed_at, l.placed_at
             FROM unnest($1::jsonb[]) AS body
             CROSS JOIN jsonb_populate_record(NULL::privacy.hold, body) AS l
             ON CONFLICT (id) DO NOTHING RETURNING id",
        )
        .bind(found.missing)
        .fetch_all(&mut *tx)
        .await?;
        // Now, because a crash later would lose it.
        let details = json!({
            "holds": &holds, "exports_closed": exports, "deletions_sent_back": sent_back,
        });
        let about = ("privacy.restore_mark", Uuid::nil());
        self.audit(&mut tx, by, "restore_began", about, details)
            .await?;
        tx.commit().await?;

        let mut deletions = Vec::new();
        for start in found.starts {
            let request = start.request;
            if inside.repeat_start(start).await? {
                deletions.push(request);
            }
        }
        let started: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM privacy.request
             WHERE kind = 'deletion' AND state IN ('running', 'held') ORDER BY started_at, id",
        )
        .fetch_all(self.pool())
        .await?;
        let mut waiting = Vec::new();
        for request in started {
            for class in inside.carry_on(request).await? {
                if !inside.waits_for_provider(request, &class).await? {
                    waiting.push((request, class));
                }
            }
        }
        let restored = Restored {
            holds,
            deletions,
            waiting,
        };
        if !restored.waiting.is_empty() {
            return Ok(restored);
        }
        if self.compare_log().await?.is_ahead() {
            return Err(PrivacyError::HoldsMissing);
        }

        let mut tx = self.pool().begin().await?;
        lock_named(&mut tx, &[HOLD_LOCK], LockSide::Alone).await?;
        self.open_door(&mut tx, by, "restored", json!({})).await?;
        tx.commit().await?;
        self.remember_door(None);
        Ok(restored)
    }

    /// A provider that was asked and has not answered keeps nobody out.
    async fn waits_for_provider(&self, request: Uuid, class: &str) -> PrivacyResult<bool> {
        let is_outside = { self.register().class(class) }.is_some_and(|c| c.tables.is_empty());
        let asked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM privacy.step
             WHERE request_id = $1 AND class = $2 AND calling_at IS NOT NULL)",
        )
        .bind(request)
        .bind(class)
        .fetch_one(self.pool())
        .await?;
        Ok(is_outside && asked)
    }

    /// Someone may have changed their mind since the backup, so each deletion that has not
    /// started needs a new warning and approval.
    async fn forget_approvals(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> PrivacyResult<Vec<Uuid>> {
        let waiting: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM privacy.request WHERE kind = 'deletion'
                 AND (state = 'approved' OR (state = 'checked' AND notice_ids IS NOT NULL))
             ORDER BY id FOR UPDATE",
        )
        .fetch_all(&mut **tx)
        .await?;
        for request in &waiting {
            self.send_back(tx, *request, By::App, "restored", true)
                .await?;
        }
        Ok(waiting)
    }

    /// Run a logged start again, with its first ID and times, unless the database has it.
    /// Then it only gets the parts it lacks. True if it ran.
    async fn repeat_start(&self, start: LoggedStart) -> PrivacyResult<bool> {
        let settings = self.deletions()?;
        let request = start.request;
        let person = start.row["person_id"].as_str();
        let person: Option<Uuid> = person.and_then(|person| person.parse().ok());
        let mut tx = self.begin_quick().await?;
        if let Some(person) = person {
            lock_live_account(&mut tx, person).await?;
        }
        sqlx::query(
            "SELECT FROM privacy.request WHERE id = $1 OR (person_id = $2 AND closed_at IS NULL)
             ORDER BY id FOR UPDATE",
        )
        .bind(request)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        let has: Option<(bool, RequestState, i32)> = sqlx::query_as(
            "SELECT started_at IS NOT NULL, state, log_parts FROM privacy.request WHERE id = $1",
        )
        .bind(request)
        .fetch_optional(&mut *tx)
        .await?;
        let outside = self.under_new_names(&start.outside);
        if let Some((true, state, parts)) = has {
            if parts < start.parts {
                if state == RequestState::Done {
                    // It finished in the moment before the restore was noticed.
                    self.stuck(request, "ids_after_done");
                } else {
                    save_outside(&mut tx, request, &outside).await?;
                }
                Self::note_parts(&mut tx, &start, state == RequestState::Done).await?;
                tx.commit().await?;
            }
            return Ok(false);
        }

        // Someone may have begun another before they noticed the restore. It does all that
        // this one did, and needs what this one knew.
        let rival: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM privacy.request WHERE person_id = $1 AND kind = 'deletion'
                 AND state IN ('running', 'held')",
        )
        .bind(person)
        .fetch_optional(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE privacy.request SET state = 'withdrawn', closed_at = now(),
                 close_reason = 'replaced', version = version + 1
             WHERE person_id = $1 AND id <> $2 AND closed_at IS NULL AND started_at IS NULL",
        )
        .bind(person)
        .bind(request)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM privacy.request WHERE id = $1")
            .bind(request)
            .execute(&mut *tx)
            .await?;
        let mut known_as: Vec<KnownAs> =
            serde_json::from_value(start.row["known_as"].clone()).unwrap_or_default();
        if let Some(rival) = rival {
            save_outside(&mut tx, rival, &outside).await?;
            unlog(&mut tx, rival).await?;
            // An address that only this one knew needs an erasure of its own, as if they
            // had no account.
            let theirs = Deletion::lock_request(&mut tx, rival).await?;
            known_as
                .retain(|one| one.is_proved() && !theirs.known_as().contains(one) && !is_own(one));
        }
        let replaced = rival.is_some() && known_as.is_empty();
        self.insert_start(&mut tx, &start, rival.map(|_| known_as))
            .await?;
        if replaced {
            tx.commit().await?;
            return Ok(false);
        }
        let deletion = Deletion::lock_request(&mut tx, request).await?;
        let who = deletion.leaving(true);
        self.stop_everything(&mut tx, settings, &who, Some(&start.outside))
            .await?;
        Self::note_parts(&mut tx, &start, false).await?;
        self.tell(&mut tx, By::App, "deletion_repeated", request, json!({}))
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// The request as the log has it, running again. If another took over their account, it
    /// runs only for what is `left` to it, or is closed if nothing is.
    async fn insert_start(
        &self,
        conn: &mut PgConnection,
        start: &LoggedStart,
        left: Option<Vec<KnownAs>>,
    ) -> PrivacyResult<()> {
        let mut row = start.row.clone();
        let change = |row: &mut Value, to: Value| {
            if let (Some(row), Value::Object(to)) = (row.as_object_mut(), to) {
                row.extend(to);
            }
        };
        change(
            &mut row,
            json!({ "state": "running", "log_parts": 0, "logged_at": null }),
        );
        if let Some(left) = left.as_ref().filter(|left| !left.is_empty()) {
            change(&mut row, json!({ "person_id": null, "known_as": left }));
        } else if left.is_some() {
            let now = chrono::Utc::now();
            change(
                &mut row,
                json!({
                    "state": "done", "closed_at": now, "close_reason": "replaced",
                    "log_parts": start.parts, "logged_at": now, "person_id": null,
                    "known_as": null, "subject_cleared_at": now,
                }),
            );
        }
        sqlx::query(
            "INSERT INTO privacy.request
             SELECT (jsonb_populate_record(NULL::privacy.request, $1)).*",
        )
        .bind(Json(row))
        .execute(conn)
        .await?;
        Ok(())
    }

    /// The database now has every logged part. It is logged whole unless a step needs more
    /// than they say, or its ID is another one.
    async fn note_parts(
        conn: &mut PgConnection,
        start: &LoggedStart,
        done: bool,
    ) -> PrivacyResult<()> {
        let has_all = done || has_all(conn, start.request, &start.outside).await?;
        sqlx::query(
            "UPDATE privacy.request SET log_parts = $2, logged_at = CASE
                 WHEN $3 AND ($4 OR erasure_id = $5::uuid) THEN coalesce(logged_at, now()) END
             WHERE id = $1",
        )
        .bind(start.request)
        .bind(start.parts)
        .bind(has_all)
        .bind(done)
        .bind(start.row["erasure_id"].as_str())
        .execute(conn)
        .await?;
        Ok(())
    }

    /// The app was only switched off, and no backup was restored. Opens the door.
    ///
    /// # Errors
    ///
    /// Refused while the number in settings differs, the log cannot be read, or it has
    /// a hold or deletion this database lacks. A planted entry must be removed first.
    pub async fn not_restored(&self, by: Uuid) -> PrivacyResult<()> {
        if self.compare_log().await?.is_ahead() {
            return Err(PrivacyError::HoldsMissing);
        }
        let mut tx = self.pool().begin().await?;
        let number: i32 = sqlx::query_scalar("SELECT number FROM privacy.restore_mark FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
        if !self.settings().restore.is_released(number) {
            return Err(DeleteRefused::Restoring.into());
        }
        self.open_door(&mut tx, by, "not_restored", json!({}))
            .await?;
        tx.commit().await?;
        self.remember_door(None);
        Ok(())
    }

    /// Open the door although the outside log cannot be read, because it is lost. Any
    /// hold placed or deletion made since the backup is forgotten. Nothing is deleted until
    /// a log can be read again. Exports and approvals go as in [`restore`](Self::restore).
    ///
    /// # Errors
    ///
    /// `reason` is empty, or the database did not answer.
    pub async fn open_without_log(&self, by: Uuid, reason: &str) -> PrivacyResult<()> {
        if reason.trim().is_empty() {
            return Err(PrivacyError::ReasonMissing);
        }
        let mut tx = self.pool().begin().await?;
        let sent_back = self.forget_approvals(&mut tx).await?;
        let exports = self.forget_exports(&mut tx).await?;
        let details = json!({
            "reason": reason, "exports_closed": exports, "deletions_sent_back": sent_back,
        });
        self.open_door(&mut tx, by, "opened_without_log", details)
            .await?;
        sqlx::query("UPDATE privacy.restore_mark SET log_read_at = NULL")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.remember_door(None);
        Ok(())
    }

    async fn open_door(
        &self,
        conn: &mut PgConnection,
        by: Uuid,
        action: &str,
        mut details: Value,
    ) -> PrivacyResult<()> {
        let number = self.settings().restore.get();
        sqlx::query(
            "UPDATE privacy.restore_mark SET ready_at = CASE WHEN number = $1 THEN ready_at
                 ELSE now() END, number = $1, shut_at = NULL, seen_at = now(), log_read_at = now()",
        )
        .bind(number)
        .execute(&mut *conn)
        .await?;
        details["restore_number"] = number.into();
        let about = ("privacy.restore_mark", Uuid::nil());
        self.audit(conn, by, action, about, details).await
    }
}
