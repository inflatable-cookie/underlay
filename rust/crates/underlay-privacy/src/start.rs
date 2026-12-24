//! Starting up, the alerts, and the door that a restored database keeps shut.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use underlay_db::audit::{append_audit_log_to_table, AuditAction, AuditEntry};
use underlay_db::{lock_named, DeleteRefused, LockSide, HOLD_LOCK};
use underlay_storage::blob::BlobAdapter;
use uuid::Uuid;

use crate::check::{Finding, Problem};
use crate::error::{PrivacyError, PrivacyResult};
use crate::parts::EXPORTS;
use crate::register::Register;
use crate::schema::check_schema;
use crate::settings::{PrivacySettings, StartError};

/// How long an answer about the door is used again.
const DOOR_CACHE: Duration = Duration::from_secs(5);
/// The same alert is raised again only after this long, in one process.
const ALERT_AGAIN: Duration = Duration::from_secs(24 * 60 * 60);

/// Says that the app runs, and shuts the door if it has not for 6 hours.
const SEEN: &str = "UPDATE privacy.restore_mark SET seen_at = now(), shut_at = CASE
         WHEN seen_at < now() - interval '6 hours' THEN coalesce(shut_at, now())
         ELSE shut_at END
     RETURNING number, shut_at, now()";

/// Something staff must look at.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PrivacyAlert {
    /// The register does not match the database, so exports, starting a deletion,
    /// scheduled deletion and deleting files are paused.
    RegisterDiffers(Vec<Finding>),
    /// Nothing may be deleted, and web requests get a 503.
    DoorShut(ShutBecause),
    /// Deletes wait until it can be read.
    LogUnread,
    LogEntry {
        name: String,
        problem: LogProblem,
    },
    /// It stands, but a restored backup would forget it.
    HoldNotLogged(Uuid),
    /// Its review date has passed. It stays until someone ends it.
    HoldReviewDue(Uuid),
    /// A dry run, or one that found too many, deletes nothing until someone looks at
    /// its counts and calls [`Privacy::confirm_run`].
    RunNeedsConfirming {
        run: Uuid,
        class: &'static str,
    },
    /// Old rows that did not go, because they have no date, or something else needed or
    /// held them.
    RowsLeft {
        class: &'static str,
        undated: i64,
        blocked: i64,
    },
    /// Its next run tries again.
    RunFailed {
        class: &'static str,
    },
    /// No finished run for 2 days.
    NotRunning {
        class: &'static str,
    },
    /// Nobody can fetch it yet. It is tried again.
    ExportFailed(Uuid),
    /// A request must be answered within 7 days, or is late.
    RequestDue(Uuid),
    /// A JSON column holds a key that the register does not list. An export left it out.
    JsonUnlisted {
        table: &'static str,
        column: &'static str,
    },
    /// It has failed 5 times or more, and is tried again.
    FileNotDeleted {
        store: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShutBecause {
    /// Someone raised the restore number. Run [`Privacy::restore`].
    NumberDiffers,
    /// The app has not run for over 6 hours. Raise the number if a backup was
    /// restored, or else call [`Privacy::not_restored`].
    NotSeen,
    /// The outside log has a hold that this database lacks, so it was restored.
    HoldsMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LogProblem {
    /// Changed, planted, or sealed with a secret that settings no longer have.
    CannotBeOpened,
    /// It does not say what the hold says.
    Differs,
    /// Someone removed it. It is written again.
    Gone,
}

/// Who did something. A person's own ID is never kept in the audit table.
#[derive(Clone, Copy)]
pub(crate) enum By {
    Staff(Uuid),
    Person,
    App,
}

impl From<Uuid> for By {
    fn from(staff: Uuid) -> Self {
        Self::Staff(staff)
    }
}

/// Where alerts go. It must reach a person.
pub trait AlertSink: Send + Sync {
    fn raise(&self, alert: PrivacyAlert);
}

/// Holds, timed deletion, files, requests and exports, for one app. Cheap to clone.
#[derive(Clone)]
pub struct Privacy(Arc<Inner>);

struct Inner {
    pool: PgPool,
    register: Register,
    findings: Vec<Finding>,
    settings: PrivacySettings,
    alerts: Arc<dyn AlertSink>,
    raised: Mutex<Vec<(PrivacyAlert, Instant)>>,
    door: Mutex<Option<(Instant, bool)>>,
    /// By the database's clock.
    started_at: DateTime<Utc>,
}

impl fmt::Debug for Privacy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Privacy").finish_non_exhaustive()
    }
}

impl Privacy {
    /// Compare the register with the database and the outside log with the holds.
    /// Call it before the app serves a request or runs a job.
    ///
    /// It alerts, and pauses what must wait, but still starts when the register
    /// differs, the log cannot be read or the database may have been restored. See
    /// [`paused_by`](Self::paused_by) and [`is_open`](Self::is_open).
    ///
    /// # Errors
    ///
    /// The `privacy` migrations have not run, a setting is wrong, or the database
    /// could not be read.
    pub async fn start(
        pool: PgPool,
        register: Register,
        settings: PrivacySettings,
        alerts: Arc<dyn AlertSink>,
    ) -> Result<Self, StartError> {
        let mut conn = pool.acquire().await?;
        check_schema(&mut conn).await?;
        settings.check(&register)?;
        let findings = register.differs(&mut conn).await?;
        let (number, shut, started_at): (i32, Option<DateTime<Utc>>, DateTime<Utc>) =
            sqlx::query_as(SEEN).fetch_one(&mut *conn).await?;
        drop(conn);
        let privacy = Self(Arc::new(Inner {
            pool,
            register,
            findings,
            settings,
            alerts,
            raised: Mutex::default(),
            door: Mutex::default(),
            started_at,
        }));
        if !privacy.0.findings.is_empty() {
            privacy.alert(PrivacyAlert::RegisterDiffers(privacy.0.findings.clone()));
        }
        if !privacy.settings().restore.is_released(number) {
            privacy.alert(PrivacyAlert::DoorShut(ShutBecause::NumberDiffers));
        } else if shut.is_some() {
            privacy.alert(PrivacyAlert::DoorShut(ShutBecause::NotSeen));
        }
        if let Err(error) = privacy.check_log().await {
            tracing::warn!(%error, "the outside log was not checked, so deletes wait");
        }
        Ok(privacy)
    }

    pub fn register(&self) -> &Register {
        &self.0.register
    }

    /// Why exports, starting a deletion and scheduled deletion must wait. Empty
    /// means they may run.
    pub fn paused_by(&self) -> &[Finding] {
        &self.0.findings
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.0.pool
    }

    pub(crate) fn settings(&self) -> &PrivacySettings {
        &self.0.settings
    }

    pub(crate) fn exports(&self) -> &dyn BlobAdapter {
        self.settings().stores[EXPORTS].as_ref()
    }

    pub(crate) fn alert(&self, alert: PrivacyAlert) {
        let mut raised = self.0.raised.lock().expect("no code panics with it held");
        raised.retain(|(_, at)| at.elapsed() < ALERT_AGAIN);
        if raised.iter().all(|(before, _)| *before != alert) {
            raised.push((alert.clone(), Instant::now()));
            drop(raised);
            self.0.alerts.raise(alert);
        }
    }

    /// A backup may also be restored under a running app.
    pub(crate) async fn note_seen(&self) -> PrivacyResult<()> {
        let (_, shut, now): (i32, Option<DateTime<Utc>>, DateTime<Utc>) =
            sqlx::query_as(SEEN).fetch_one(self.pool()).await?;
        if shut == Some(now) {
            self.alert(PrivacyAlert::DoorShut(ShutBecause::NotSeen));
        }
        Ok(())
    }

    pub(crate) async fn audit(
        &self,
        conn: &mut PgConnection,
        by: impl Into<By>,
        action: &str,
        about: (&str, Uuid),
        mut details: Value,
    ) -> PrivacyResult<()> {
        let staff = match by.into() {
            By::Staff(staff) => Some(staff),
            By::Person => {
                details["by"] = "person".into();
                None
            }
            By::App => {
                details["by"] = "app".into();
                None
            }
        };
        let action = AuditAction::Custom(format!("privacy.{action}"));
        let entry = AuditEntry::new(staff, action, about.0, about.1).with_details(details);
        append_audit_log_to_table(conn, &self.settings().audit, entry).await?;
        Ok(())
    }

    /// May the app serve requests and run jobs? Not on a database that was restored,
    /// or may have been, until [`restore`](Self::restore) or
    /// [`not_restored`](Self::not_restored). Answers from memory for 5 seconds, and
    /// says no if the database does not answer.
    ///
    /// Unsubscribes, provider events and these commands go on whatever it says.
    pub async fn is_open(&self) -> bool {
        let cached = *self.0.door.lock().expect("no code panics with it held");
        if let Some((_, open)) = cached.filter(|(at, _)| at.elapsed() < DOOR_CACHE) {
            return open;
        }
        let open = match self.pool().acquire().await {
            Ok(mut conn) => self.check_open(&mut conn).await.is_ok(),
            Err(_) => false,
        };
        self.remember_door(Some(open));
        open
    }

    fn remember_door(&self, open: Option<bool>) {
        let known = open.map(|open| (Instant::now(), open));
        *self.0.door.lock().expect("no code panics with it held") = known;
    }

    pub(crate) async fn check_open(&self, conn: &mut PgConnection) -> Result<(), DeleteRefused> {
        let (number, shut): (i32, bool) =
            sqlx::query_as("SELECT number, shut_at IS NOT NULL FROM privacy.restore_mark")
                .fetch_one(conn)
                .await?;
        if shut || !self.settings().restore.is_released(number) {
            return Err(DeleteRefused::Restoring);
        }
        Ok(())
    }

    /// The door is open, and the log was read since this process started and in the
    /// last 2 hours. So no hold is forgotten.
    pub(crate) async fn check_may_delete(
        &self,
        conn: &mut PgConnection,
    ) -> Result<(), DeleteRefused> {
        self.check_open(conn).await?;
        let read: bool = sqlx::query_scalar(
            "SELECT coalesce(log_read_at >= $1 AND log_read_at > now() - interval '2 hours', FALSE)
             FROM privacy.restore_mark",
        )
        .bind(self.0.started_at)
        .fetch_one(conn)
        .await?;
        if read {
            Ok(())
        } else {
            Err(DeleteRefused::LogUnread)
        }
    }

    /// Put back every hold the outside log has and this database lacks, then open the
    /// door. Raise the restore number in settings first. Safe to repeat.
    ///
    /// It closes each export whose identity was checked, as `restored`, and drops every
    /// export file, because either may have been withdrawn since. People ask again.
    ///
    /// Returns the holds it put back. One that had ended since the backup is live
    /// again until someone ends it.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::RaiseNumber`] if settings still have the number of the last
    /// restore. Nothing changes if the register differs, or the log cannot be read
    /// whole.
    pub async fn restore(&self, by: Uuid) -> PrivacyResult<Vec<Uuid>> {
        let mut conn = self.pool().acquire().await?;
        let number: i32 = sqlx::query_scalar("SELECT number FROM privacy.restore_mark")
            .fetch_one(&mut *conn)
            .await?;
        if self.settings().restore.is_released(number) {
            return match self.check_open(&mut conn).await {
                Ok(()) => Ok(Vec::new()),
                Err(_) => Err(PrivacyError::RaiseNumber),
            };
        }
        if !self.register().differs(&mut conn).await?.is_empty() {
            return Err(PrivacyError::Paused);
        }
        drop(conn);
        let found = self.compare_log().await?;
        if found.has_bad {
            return Err(PrivacyError::LogEntryBad);
        }
        let mut tx = self.pool().begin().await?;
        let exports = self.forget_exports(&mut tx).await?;
        lock_named(&mut tx, &[HOLD_LOCK], LockSide::Alone).await?;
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
        let details = json!({ "holds": &holds, "exports_closed": exports });
        self.open_door(&mut tx, by, "restored", details).await?;
        tx.commit().await?;
        self.remember_door(None);
        Ok(holds)
    }

    /// The app was only switched off, and no backup was restored. Opens the door.
    ///
    /// # Errors
    ///
    /// Refused while the number in settings differs, the log cannot be read, or it has
    /// a hold this database lacks. A planted entry must be removed first.
    pub async fn not_restored(&self, by: Uuid) -> PrivacyResult<()> {
        let found = self.compare_log().await?;
        if !found.lacking.is_empty() {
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
    /// hold placed since the backup is forgotten. Nothing is deleted until a log can be
    /// read again. Exports go as in [`restore`](Self::restore).
    ///
    /// # Errors
    ///
    /// `reason` is empty, or the database did not answer.
    pub async fn open_without_log(&self, by: Uuid, reason: &str) -> PrivacyResult<()> {
        if reason.trim().is_empty() {
            return Err(PrivacyError::ReasonMissing);
        }
        let mut tx = self.pool().begin().await?;
        let exports = self.forget_exports(&mut tx).await?;
        let details = json!({ "reason": reason, "exports_closed": exports });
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

impl Register {
    /// Everything that stops this register being true of this database, with the live
    /// holds and unfinished steps for a class this build does not know.
    pub(crate) async fn differs(
        &self,
        conn: &mut PgConnection,
    ) -> Result<Vec<Finding>, sqlx::Error> {
        let mut findings = self.check(conn).await?;
        // The name they give is left out, because it is what a row holds.
        let used: Vec<(String, String)> = sqlx::query_as(
            "SELECT DISTINCT 'privacy.hold.class', class FROM privacy.hold WHERE ended_at IS NULL
             UNION ALL
             SELECT DISTINCT 'privacy.step.class', class FROM privacy.step WHERE state <> 'done'
             ORDER BY 1",
        )
        .fetch_all(conn)
        .await?;
        let unknown = { used.into_iter() }
            .filter(|(_, class)| !self.knows(class))
            .map(|(at, _)| Finding {
                at,
                problem: Problem::UnknownClass,
            });
        findings.extend(unknown);
        findings.dedup();
        Ok(findings)
    }

    /// Is it a class here, or an old name of one?
    pub(crate) fn knows(&self, name: &str) -> bool {
        self.classes()
            .any(|class| self.names_of(class.name).contains(name))
    }
}
