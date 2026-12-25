//! Deleting records whose time is up, one class at a time. See
//! [contract 063](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md#timed-deletion).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use underlay_db::{lock_named, LockSide};
use uuid::Uuid;

use crate::catalog::Catalog;
use crate::class::{Class, Limit, Period};
use crate::error::{PrivacyError, PrivacyResult};
use crate::files::drop_files;
use crate::holds::Held;
use crate::log::{InLog, EXTRA_DAYS};
use crate::requests::export_named;
use crate::rows::{quote, OldRows, Rows};
use crate::start::PrivacyAlert;
use crate::tree::Position;
use crate::Privacy;

/// Rows that a class's own code deletes in one transaction.
const BATCH: i64 = 500;
/// A run may always delete this many, however small the class.
const FEW: i64 = 20;

/// Tables that other code of Underlay's own deletes from: sign-in codes and limits by
/// their hourly jobs. Delivery provides its own rules for this schedule.
const NOT_FROM_HERE: [&str; 2] = ["auth.email_code", "auth.rate_limit_counters"];

/// Your own code for a class whose old rows must go in an order, or in two places at
/// once. Both calls are in the schedule's transaction. `remove` has the hold lock.
#[async_trait]
pub trait RemoveOld: Send + Sync {
    /// Changes nothing.
    async fn count(
        &self,
        conn: &mut PgConnection,
        cutoff: DateTime<Utc>,
        held: &Held,
    ) -> Result<OldRows, sqlx::Error>;

    /// Delete at most `at_most` rows that are strictly older and not held, and say how
    /// many went. If it can only delete for everyone at once, delete nothing while
    /// anyone is held.
    async fn remove(
        &self,
        conn: &mut PgConnection,
        cutoff: DateTime<Utc>,
        held: &Held,
        at_most: i64,
    ) -> Result<i64, sqlx::Error>;
}

/// A run that deletes nothing until someone confirms it.
#[derive(Debug, Clone, FromRow)]
pub struct WaitingRun {
    pub id: Uuid,
    pub class: String,
    /// The exact period, dates and tables.
    pub rule: String,
    pub cutoff: DateTime<Utc>,
    /// Or else a real run that found too many.
    pub dry_run: bool,
    pub started_at: DateTime<Utc>,
    /// Rows in the class.
    pub total: i64,
    /// Rows older than the cutoff. Those that only go with another are not counted.
    pub found: i64,
    pub held: i64,
    pub blocked: i64,
    pub undated: i64,
}

#[derive(FromRow)]
pub(crate) struct Run {
    pub id: Uuid,
    pub rule: String,
    pub cutoff: DateTime<Utc>,
    /// The most it may delete.
    pub planned: i64,
    pub deleted: i64,
    undated: i64,
    blocked: i64,
}

/// The unfinished real run, with no more than its confirmed run allowed.
const UNFINISHED: &str = "SELECT r.id, r.rule, r.cutoff, r.deleted, r.undated, r.blocked,
        least(r.found - r.held - r.blocked, u.found - u.held - u.blocked) AS planned
    FROM privacy.schedule_run r LEFT JOIN privacy.schedule_run u ON u.id = r.uses_run
    WHERE r.class = $1 AND NOT r.dry_run AND r.finished_at IS NULL FOR UPDATE OF r";

/// Confirmed for this rule, not used, and newer than the last run that finished.
const CONFIRMED: &str = "SELECT id, cutoff FROM privacy.schedule_run r
    WHERE class = $1 AND rule = $2 AND confirmed_at IS NOT NULL
        AND NOT EXISTS (SELECT FROM privacy.schedule_run WHERE uses_run = r.id)
        AND NOT EXISTS (SELECT FROM privacy.schedule_run later
            WHERE later.class = r.class AND NOT later.dry_run AND later.result = 'done'
                AND later.started_at > r.started_at)
    ORDER BY started_at DESC LIMIT 1";

const LAST_RULE: &str = "SELECT rule FROM privacy.schedule_run
    WHERE class = $1 AND NOT dry_run AND result = 'done' ORDER BY started_at DESC LIMIT 1";

/// A run that is about to be saved, for a class or a rule about people.
pub(crate) struct NewRun<'a> {
    pub class: &'static str,
    pub rule: &'a str,
    pub cutoff: DateTime<Utc>,
    pub confirmed: Option<Uuid>,
    pub is_new_rule: bool,
}

pub(crate) enum Begun {
    /// Carry on with the one that a crash left.
    Unfinished,
    New {
        /// The run someone confirmed for this rule, and its cutoff.
        confirmed: Option<(Uuid, DateTime<Utc>)>,
        last_rule: Option<String>,
        /// One with another rule was left unfinished, and is over now.
        left_over: bool,
    },
}

/// Two workers at once share one run.
pub(crate) async fn begin_run(
    conn: &mut PgConnection,
    class: &str,
    rule: &str,
) -> PrivacyResult<Begun> {
    let planning = format!("privacy.run:{class}");
    lock_named(conn, &[&planning], LockSide::Alone).await?;
    let unfinished = unfinished(conn, class).await?;
    let left_over = unfinished.is_some();
    if let Some(run) = unfinished {
        if run.rule == rule {
            return Ok(Begun::Unfinished);
        }
        finish(conn, run.id, "failed").await?;
    }
    let confirmed = sqlx::query_as(CONFIRMED).bind(class).bind(rule);
    let confirmed = confirmed.fetch_optional(&mut *conn).await?;
    let last_rule = sqlx::query_scalar(LAST_RULE).bind(class);
    Ok(Begun::New {
        confirmed,
        last_rule: last_rule.fetch_optional(conn).await?,
        left_over,
    })
}

pub(crate) async fn unfinished(
    conn: &mut PgConnection,
    class: &str,
) -> Result<Option<Run>, sqlx::Error> {
    let run = sqlx::query_as(UNFINISHED).bind(class);
    run.fetch_optional(conn).await
}

pub(crate) async fn note_deleted(
    conn: &mut PgConnection,
    run: Uuid,
    deleted: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE privacy.schedule_run SET deleted = deleted + $2 WHERE id = $1")
        .bind(run)
        .bind(deleted)
        .execute(conn)
        .await?;
    Ok(())
}

impl Privacy {
    /// Classes whose old rows this schedule deletes, each after those it says go first.
    fn timed_classes(&self) -> Vec<&Class> {
        let elsewhere = &self.settings().deleted_elsewhere;
        let is_other = |class: &Class| {
            let mut tables = class.tables.iter().filter(|table| table.owns_rows);
            tables.any(|table| {
                NOT_FROM_HERE
                    .iter()
                    .any(|name| table.name.starts_with(name))
                    || (table.name.starts_with("delivery.")
                        && !self.settings().own_code.contains_key(class.name))
            })
        };
        let mut classes: Vec<&Class> = { self.register().classes() }
            .filter(|class| matches!(class.limit, Limit::After(_)))
            .filter(|class| !is_other(class) && !elsewhere.contains(&class.name))
            .collect();
        // Whatever goes before one class goes before those after it too, so the later
        // one always has more.
        classes.sort_by_cached_key(|class| {
            let all = self.register().classes();
            all.filter(|other| self.register().is_before(other.name, class.name))
                .count()
        });
        classes
    }

    fn rule(&self, class: &Class, rows: &Rows<'_>) -> String {
        let own_code = self.settings().own_code.contains_key(class.name)
            || matches!(class.name, "privacy.requests" | "privacy.holds");
        rows.rule(own_code)
    }

    /// Delete what is older than its class allows, ask to delete each person whose time is
    /// up, and remove the empty rows of accounts that nothing needs. Run it once a day.
    ///
    /// The first run of a new or changed rule only counts, and so does one that finds
    /// more than 20 rows and more than 10% of its class. Each then waits for
    /// [`confirm_run`](Self::confirm_run). A crash loses nothing: the next run carries
    /// on.
    ///
    /// # Errors
    ///
    /// Nothing ran, because the register differs, the door is shut or the outside log
    /// cannot be read. A class that fails raises an alert, and the others go on.
    pub async fn run_schedule(&self) -> PrivacyResult<()> {
        let mut conn = self.pool().acquire().await?;
        let differs = self.register().differs(&mut conn).await?;
        if !differs.is_empty() {
            self.alert(PrivacyAlert::RegisterDiffers(differs));
            return Err(PrivacyError::Paused);
        }
        let catalog = Catalog::read(&mut conn).await?;
        drop(conn);
        for class in self.timed_classes() {
            // A backup may have been restored since the last one.
            let in_log = self.check_log().await?;
            self.check_may_delete(&mut *self.pool().acquire().await?)
                .await?;
            let rows = Rows::new(self.register(), &catalog, class);
            if let Err(error) = self.run_class(class, &rows, &in_log).await {
                tracing::warn!(class = class.name, %error, "timed deletion of a class failed");
                self.alert(PrivacyAlert::RunFailed { class: class.name });
            }
        }
        self.run_people().await
    }

    async fn run_class(&self, class: &Class, rows: &Rows<'_>, in_log: &InLog) -> PrivacyResult<()> {
        if self.plan_run(class, rows, in_log).await? {
            let mut position = Position::default();
            while self
                .delete_batch(class, rows, in_log, &mut position)
                .await?
            {}
        }
        Ok(())
    }

    /// Carry on with an unfinished run or make one. False if it may delete nothing.
    async fn plan_run(
        &self,
        class: &Class,
        rows: &Rows<'_>,
        in_log: &InLog,
    ) -> PrivacyResult<bool> {
        let rule = self.rule(class, rows);
        // Counting can take long, and must not keep a new hold waiting. Each batch asks
        // again.
        let mut asking = self.pool().begin().await?;
        let held = self.held(&mut asking, class).await?;
        asking.commit().await?;
        let mut tx = self.begin_quick().await?;
        let (confirmed, last_rule) = match begin_run(&mut tx, class.name, &rule).await? {
            Begun::Unfinished => return Ok(true),
            Begun::New {
                confirmed,
                last_rule,
                left_over,
            } => {
                if left_over {
                    refresh(&mut tx, rows).await?;
                }
                (confirmed, last_rule)
            }
        };
        let cutoff = match confirmed {
            Some((_, cutoff)) => cutoff,
            None => cutoff(&mut tx, class.limit).await?,
        };
        let count = match self.settings().own_code.get(class.name) {
            Some(own) => own.count(&mut tx, cutoff, &held).await?,
            None => match class.name {
                "privacy.requests" => {
                    let keep = self.log_keep_days();
                    count_proof_requests(&mut tx, cutoff, keep, &in_log.starts, &held).await?
                }
                "privacy.holds" => {
                    let keep = self.log_keep_days();
                    count_proof_holds(&mut tx, cutoff, keep, &in_log.holds, &held).await?
                }
                _ => rows.count_old(&mut tx, cutoff, &held).await?,
            },
        };
        let new = NewRun {
            class: class.name,
            rule: &rule,
            cutoff,
            confirmed: confirmed.map(|(run, _)| run),
            is_new_rule: last_rule.as_deref() != Some(&rule),
        };
        let may_delete = self.save_run(&mut tx, &new, count).await?;
        tx.commit().await?;
        Ok(may_delete)
    }

    /// Save a run with what it found. False if it must delete nothing, because its rule is
    /// new or it found too many.
    pub(crate) async fn save_run(
        &self,
        conn: &mut PgConnection,
        new: &NewRun<'_>,
        count: OldRows,
    ) -> PrivacyResult<bool> {
        let dry_run = new.confirmed.is_none() && new.is_new_rule;
        let going = count.deletable();
        let too_many = new.confirmed.is_none() && going > FEW && going > count.total / 10;
        let result = match (dry_run, too_many) {
            (true, _) => Some("done"),
            (false, true) => Some("too_many"),
            (false, false) => None,
        };
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO privacy.schedule_run (class, rule, cutoff, dry_run, started_at,
                 finished_at, result, total, found, held, blocked, undated, uses_run)
             VALUES ($1, $2, $3, $4, clock_timestamp(),
                 CASE WHEN $5::text IS NOT NULL THEN clock_timestamp() END,
                 $5, $6, $7, $8, $9, $10, $11) RETURNING id",
        )
        .bind(new.class)
        .bind(new.rule)
        .bind(new.cutoff)
        .bind(dry_run)
        .bind(result)
        .bind(count.total)
        .bind(count.found)
        .bind(count.held)
        .bind(count.blocked)
        .bind(count.undated)
        .bind(new.confirmed)
        .fetch_one(conn)
        .await?;
        if result.is_some() {
            self.alert(PrivacyAlert::RunNeedsConfirming {
                run: id,
                class: new.class,
            });
        }
        Ok(result.is_none())
    }

    /// Delete one batch and count it, in one transaction. False once the run is over.
    pub(crate) async fn delete_batch(
        &self,
        class: &Class,
        rows: &Rows<'_>,
        in_log: &InLog,
        position: &mut Position,
    ) -> PrivacyResult<bool> {
        let mut tx = self.begin_quick().await?;
        // Read again for every batch, so a hold placed between two is seen.
        let held = self.held(&mut tx, class).await?;
        let run = unfinished(&mut tx, class.name).await?;
        // Another worker finished it.
        let Some(run) = run else { return Ok(false) };
        // Or a newer build, with another rule, began its own.
        if run.rule != self.rule(class, rows) {
            return Ok(false);
        }
        let at_most = run.planned - run.deleted;
        let deleted = match self.settings().own_code.get(class.name) {
            _ if at_most <= 0 => None,
            Some(own) => {
                let at_most = BATCH.min(at_most);
                let deleted = own.remove(&mut tx, run.cutoff, &held, at_most).await?;
                (deleted > 0).then_some(deleted)
            }
            None => match class.name {
                "privacy.requests" => {
                    let keep = self.log_keep_days();
                    let deleted = remove_proof_requests(
                        &mut tx,
                        run.cutoff,
                        keep,
                        &in_log.starts,
                        &held,
                        BATCH.min(at_most),
                    )
                    .await?;
                    (deleted > 0).then_some(deleted)
                }
                "privacy.holds" => {
                    let keep = self.log_keep_days();
                    let deleted = remove_proof_holds(
                        &mut tx,
                        run.cutoff,
                        keep,
                        &in_log.holds,
                        &held,
                        BATCH.min(at_most),
                    )
                    .await?;
                    (deleted > 0).then_some(deleted)
                }
                _ => { rows.delete_old(&mut tx, run.cutoff, &held, at_most, position) }.await?,
            },
        };
        if let Some(deleted) = deleted {
            note_deleted(&mut tx, run.id, deleted).await?;
            tx.commit().await?;
            return Ok(true);
        }
        if run.deleted > 0 {
            refresh(&mut tx, rows).await?;
        }
        finish(&mut tx, run.id, "done").await?;
        tx.commit().await?;
        // And those it could not delete after all, such as two that need each other but
        // were far apart.
        let blocked = run.blocked + (run.planned - run.deleted).max(0);
        if run.undated > 0 || blocked > 0 {
            self.alert(PrivacyAlert::RowsLeft {
                class: class.name,
                undated: run.undated,
                blocked,
            });
        }
        Ok(false)
    }

    /// Let the next schedule delete what this run found: at its cutoff, at most as many
    /// rows, once. Confirming it again changes nothing.
    ///
    /// # Errors
    ///
    /// There is no such run, or it is not one that waits.
    pub async fn confirm_run(&self, run: Uuid, by: Uuid) -> PrivacyResult<()> {
        let mut tx = self.pool().begin().await?;
        let found: Option<(String, bool, bool)> = sqlx::query_as(
            "SELECT class, confirmed_at IS NOT NULL,
                 coalesce(result = CASE WHEN dry_run THEN 'done' ELSE 'too_many' END, FALSE)
             FROM privacy.schedule_run WHERE id = $1 FOR UPDATE",
        )
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?;
        let (class, confirmed, waits) = found.ok_or(PrivacyError::NotFound)?;
        if !waits {
            return Err(PrivacyError::NotConfirmable);
        }
        if confirmed {
            return Ok(());
        }
        sqlx::query(
            "UPDATE privacy.schedule_run SET confirmed_by = $2, confirmed_at = now() WHERE id = $1",
        )
        .bind(run)
        .bind(by)
        .execute(&mut *tx)
        .await?;
        let about = ("privacy.schedule_run", run);
        self.audit(
            &mut tx,
            by,
            "run_confirmed",
            about,
            json!({ "class": class }),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The newest run of each class, where it waits for someone to confirm it.
    ///
    /// # Errors
    ///
    /// The database did not answer.
    pub async fn runs_to_confirm(&self) -> PrivacyResult<Vec<WaitingRun>> {
        let runs = sqlx::query_as(
            "SELECT * FROM (
                 SELECT DISTINCT ON (class) id, class, rule, cutoff, dry_run, started_at, total,
                     found, held, blocked, undated, result, confirmed_at
                 FROM privacy.schedule_run ORDER BY class, started_at DESC) AS newest
             WHERE confirmed_at IS NULL AND (dry_run OR result = 'too_many') ORDER BY class",
        );
        Ok(runs.fetch_all(self.pool()).await?)
    }

    fn log_keep_days(&self) -> i32 {
        i32::try_from(
            self.settings()
                .oldest_backup_days
                .saturating_add(EXTRA_DAYS),
        )
        .unwrap_or(i32::MAX)
    }

    /// Alert about each class with no finished run for 2 days. One that has never finished
    /// counts from its own first try, or from when this first saw it. What other classes
    /// do says nothing about it.
    pub(crate) async fn check_running(&self) -> PrivacyResult<()> {
        let mut classes: Vec<&'static str> = { self.timed_classes().iter() }
            .map(|class| class.name)
            .collect();
        if let Ok(settings) = self.deletions() {
            classes.extend(settings.people.iter().map(|rule| rule.name));
        }
        sqlx::query(
            "UPDATE privacy.restore_mark SET timed_since = timed_since || (
                 SELECT jsonb_object_agg(name, now()) FROM unnest($1::text[]) AS name
                 WHERE NOT timed_since ? name)
             WHERE NOT timed_since ?& $1",
        )
        .bind(&classes)
        .execute(self.pool())
        .await?;
        let late: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM privacy.restore_mark, unnest($1::text[]) AS name
             WHERE coalesce(
                 (SELECT max(finished_at) FROM privacy.schedule_run
                     WHERE class = name AND NOT dry_run AND result = 'done'),
                 (SELECT min(started_at) FROM privacy.schedule_run WHERE class = name),
                 (timed_since ->> name)::timestamptz
             ) < now() - interval '2 days'",
        )
        .bind(&classes)
        .fetch_all(self.pool())
        .await?;
        for class in classes {
            if late.iter().any(|name| name == class) {
                self.alert(PrivacyAlert::NotRunning { class });
            }
        }
        Ok(())
    }
}

pub(crate) async fn refresh(conn: &mut PgConnection, rows: &Rows<'_>) -> Result<(), sqlx::Error> {
    for view in rows.views() {
        let sql = format!("REFRESH MATERIALIZED VIEW {}", quote(view));
        sqlx::query(AssertSqlSafe(sql)).execute(&mut *conn).await?;
    }
    Ok(())
}

pub(crate) async fn finish(
    conn: &mut PgConnection,
    run: Uuid,
    result: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE privacy.schedule_run SET finished_at = clock_timestamp(), result = $2 WHERE id = $1",
    )
    .bind(run)
    .bind(result)
    .execute(conn)
    .await?;
    Ok(())
}

/// The database's time, less the period in calendar units.
pub(crate) async fn cutoff(
    conn: &mut PgConnection,
    limit: Limit,
) -> Result<DateTime<Utc>, sqlx::Error> {
    let (months, days) = match limit {
        Limit::After(Period::Months(months)) => (months, 0),
        Limit::After(Period::Days(days)) => (0, days),
        _ => unreachable!("only a class with a period is timed"),
    };
    sqlx::query_scalar(
        "SELECT (now() AT TIME ZONE 'UTC' - make_interval(months => $1, days => $2))
             AT TIME ZONE 'UTC'",
    )
    .bind(i32::try_from(months).unwrap_or(i32::MAX))
    .bind(i32::try_from(days).unwrap_or(i32::MAX))
    .fetch_one(conn)
    .await
}

fn any_held(held: &Held) -> bool {
    !matches!(held, Held::People(people) if people.is_empty())
}

/// Old closed requests, excluding any with a pending file removal or whose outside-log
/// entry may still be needed by a restore.
const REQUEST_BLOCKED: &str = "EXISTS (
        SELECT FROM privacy.file_removal fr WHERE fr.request_id = r.id
    )
    OR (r.started_at IS NOT NULL AND (
        r.logged_at IS NULL
        OR greatest(r.logged_at, r.created_at) >= now() - make_interval(days => $2)
    ))
    OR r.id = ANY ($3)";

async fn count_proof_requests(
    conn: &mut PgConnection,
    cutoff: DateTime<Utc>,
    log_keep_days: i32,
    in_log: &[Uuid],
    held: &Held,
) -> Result<OldRows, sqlx::Error> {
    let sql = format!(
        "SELECT count(*),
             count(*) FILTER (WHERE r.closed_at IS NOT NULL AND r.closed_at < $1),
             count(*) FILTER (WHERE r.closed_at IS NOT NULL AND r.closed_at < $1
                 AND ({REQUEST_BLOCKED}))
         FROM privacy.request r"
    );
    let (total, found, blocked): (i64, i64, i64) = sqlx::query_as(AssertSqlSafe(sql))
        .bind(cutoff)
        .bind(log_keep_days)
        .bind(in_log)
        .fetch_one(conn)
        .await?;
    if any_held(held) {
        return Ok(OldRows {
            total,
            found,
            held: found,
            blocked: 0,
            undated: 0,
        });
    }
    Ok(OldRows {
        total,
        found,
        held: 0,
        blocked,
        undated: 0,
    })
}

async fn remove_proof_requests(
    conn: &mut PgConnection,
    cutoff: DateTime<Utc>,
    log_keep_days: i32,
    in_log: &[Uuid],
    held: &Held,
    at_most: i64,
) -> PrivacyResult<i64> {
    if any_held(held) || at_most <= 0 {
        return Ok(0);
    }
    let select_sql = format!(
        "SELECT r.id FROM privacy.request r
         WHERE r.closed_at IS NOT NULL AND r.closed_at < $1 AND NOT ({REQUEST_BLOCKED})
         ORDER BY r.closed_at DESC, r.id DESC LIMIT $4 FOR UPDATE OF r SKIP LOCKED"
    );
    let ids: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(select_sql))
        .bind(cutoff)
        .bind(log_keep_days)
        .bind(in_log)
        .bind(at_most)
        .fetch_all(&mut *conn)
        .await?;
    if ids.is_empty() {
        return Ok(0);
    }
    let live_files: Vec<String> = sqlx::query_scalar(
        "SELECT storage_key FROM privacy.export_file
         WHERE request_id = ANY ($1) AND deleted_at IS NULL",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    drop_files(
        conn,
        live_files.into_iter().map(export_named).collect(),
        None,
    )
    .await?;
    let deleted = sqlx::query("DELETE FROM privacy.request WHERE id = ANY ($1)")
        .bind(&ids)
        .execute(conn)
        .await?
        .rows_affected();
    Ok(i64::try_from(deleted).unwrap_or(i64::MAX))
}

/// Old ended holds, excluding any whose outside-log entry may still be needed by a restore.
const HOLD_BLOCKED: &str = "(h.logged_at IS NOT NULL
        AND greatest(h.logged_at, h.created_at) >= now() - make_interval(days => $2))
    OR h.id = ANY ($3)";

async fn count_proof_holds(
    conn: &mut PgConnection,
    cutoff: DateTime<Utc>,
    log_keep_days: i32,
    in_log: &[Uuid],
    held: &Held,
) -> Result<OldRows, sqlx::Error> {
    let sql = format!(
        "SELECT count(*),
             count(*) FILTER (WHERE h.ended_at IS NOT NULL AND h.ended_at < $1),
             count(*) FILTER (WHERE h.ended_at IS NOT NULL AND h.ended_at < $1
                 AND ({HOLD_BLOCKED}))
         FROM privacy.hold h"
    );
    let (total, found, blocked): (i64, i64, i64) = sqlx::query_as(AssertSqlSafe(sql))
        .bind(cutoff)
        .bind(log_keep_days)
        .bind(in_log)
        .fetch_one(conn)
        .await?;
    if any_held(held) {
        return Ok(OldRows {
            total,
            found,
            held: found,
            blocked: 0,
            undated: 0,
        });
    }
    Ok(OldRows {
        total,
        found,
        held: 0,
        blocked,
        undated: 0,
    })
}

async fn remove_proof_holds(
    conn: &mut PgConnection,
    cutoff: DateTime<Utc>,
    log_keep_days: i32,
    in_log: &[Uuid],
    held: &Held,
    at_most: i64,
) -> PrivacyResult<i64> {
    if any_held(held) || at_most <= 0 {
        return Ok(0);
    }
    let sql = format!(
        "DELETE FROM privacy.hold WHERE id IN (
             SELECT h.id FROM privacy.hold h
             WHERE h.ended_at IS NOT NULL AND h.ended_at < $1 AND NOT ({HOLD_BLOCKED})
             ORDER BY h.ended_at DESC, h.id DESC LIMIT $4 FOR UPDATE SKIP LOCKED
         )"
    );
    let deleted = sqlx::query(AssertSqlSafe(sql))
        .bind(cutoff)
        .bind(log_keep_days)
        .bind(in_log)
        .bind(at_most)
        .execute(conn)
        .await?
        .rows_affected();
    Ok(i64::try_from(deleted).unwrap_or(i64::MAX))
}
