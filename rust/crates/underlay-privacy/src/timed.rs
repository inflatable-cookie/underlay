//! Deleting records whose time is up, one class at a time. See
//! [contract 063](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/063-privacy-requests-retention-and-audit.md#timed-deletion).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::{AssertSqlSafe, FromRow, PgConnection, Postgres, Transaction};
use underlay_db::{lock_named, LockSide};
use uuid::Uuid;

use crate::catalog::Catalog;
use crate::class::{Class, Limit, Period};
use crate::error::{PrivacyError, PrivacyResult};
use crate::holds::Held;
use crate::rows::{quote, OldRows, Rows};
use crate::start::PrivacyAlert;
use crate::tree::Position;
use crate::Privacy;

/// Rows that a class's own code deletes in one transaction.
const BATCH: i64 = 500;
/// A run may always delete this many, however small the class.
const FEW: i64 = 20;

/// Tables that other code of Underlay's own deletes from: sign-in codes and limits by
/// their hourly jobs, and proof by step 5. Delivery provides its own rules for this schedule.
const NOT_FROM_HERE: [&str; 3] = ["auth.email_code", "auth.rate_limit_counters", "privacy."];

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
struct Run {
    id: Uuid,
    rule: String,
    cutoff: DateTime<Utc>,
    /// The most it may delete.
    planned: i64,
    deleted: i64,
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
            })
        };
        let mut classes: Vec<&Class> = { self.register().classes() }
            .filter(|class| matches!(class.limit, Limit::After(_)))
            .filter(|class| !is_other(class) && !elsewhere.contains(&class.name))
            .filter(|class| {
                !class.name.starts_with("delivery.")
                    || self.settings().own_code.contains_key(class.name)
            })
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
        rows.rule(self.settings().own_code.contains_key(class.name))
    }

    /// Delete what is older than its class allows. Run it once a day.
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
            self.check_log().await?;
            self.check_may_delete(&mut *self.pool().acquire().await?)
                .await?;
            let rows = Rows::new(self.register(), &catalog, class);
            if let Err(error) = self.run_class(class, &rows).await {
                tracing::warn!(class = class.name, %error, "timed deletion of a class failed");
                self.alert(PrivacyAlert::RunFailed { class: class.name });
            }
        }
        Ok(())
    }

    async fn run_class(&self, class: &Class, rows: &Rows<'_>) -> PrivacyResult<()> {
        if self.plan_run(class, rows).await? {
            let mut position = Position::default();
            while self.delete_batch(class, rows, &mut position).await? {}
        }
        Ok(())
    }

    /// A new hold waits for these transactions, so none waits long for a locked row, or
    /// spends seconds on compiling a query for a few rows.
    pub(crate) async fn begin_quick(&self) -> PrivacyResult<Transaction<'static, Postgres>> {
        let mut tx = self.pool().begin().await?;
        sqlx::raw_sql("SET LOCAL lock_timeout = '5s'; SET LOCAL jit = off")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    /// Carry on with an unfinished run or make one. False if it may delete nothing.
    async fn plan_run(&self, class: &Class, rows: &Rows<'_>) -> PrivacyResult<bool> {
        let rule = self.rule(class, rows);
        // Counting can take long, and must not keep a new hold waiting. Each batch asks
        // again.
        let mut asking = self.pool().begin().await?;
        let held = self.held(&mut asking, class).await?;
        asking.commit().await?;
        let mut tx = self.begin_quick().await?;
        // Two workers at once share one run.
        let planning = format!("privacy.run:{}", class.name);
        lock_named(&mut tx, &[&planning], LockSide::Alone).await?;
        let unfinished: Option<Run> = sqlx::query_as(UNFINISHED)
            .bind(class.name)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some(run) = unfinished {
            if run.rule == rule {
                return Ok(true);
            }
            finish(&mut tx, run.id, "failed").await?;
            refresh(&mut tx, rows).await?;
        }

        let confirmed: Option<(Uuid, DateTime<Utc>)> = sqlx::query_as(CONFIRMED)
            .bind(class.name)
            .bind(&rule)
            .fetch_optional(&mut *tx)
            .await?;
        let last_rule: Option<String> = sqlx::query_scalar(LAST_RULE)
            .bind(class.name)
            .fetch_optional(&mut *tx)
            .await?;
        let cutoff = match confirmed {
            Some((_, cutoff)) => cutoff,
            None => cutoff(&mut tx, class).await?,
        };
        let count = match self.settings().own_code.get(class.name) {
            Some(own) => own.count(&mut tx, cutoff, &held).await?,
            None => rows.count_old(&mut tx, cutoff, &held).await?,
        };
        let dry_run = confirmed.is_none() && last_rule.as_deref() != Some(&rule);
        let going = count.deletable();
        let too_many = confirmed.is_none() && going > FEW && going > count.total / 10;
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
        .bind(class.name)
        .bind(&rule)
        .bind(cutoff)
        .bind(dry_run)
        .bind(result)
        .bind(count.total)
        .bind(count.found)
        .bind(count.held)
        .bind(count.blocked)
        .bind(count.undated)
        .bind(confirmed.map(|(run, _)| run))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        if result.is_some() {
            self.alert(PrivacyAlert::RunNeedsConfirming {
                run: id,
                class: class.name,
            });
        }
        Ok(result.is_none())
    }

    /// Delete one batch and count it, in one transaction. False once the run is over.
    pub(crate) async fn delete_batch(
        &self,
        class: &Class,
        rows: &Rows<'_>,
        position: &mut Position,
    ) -> PrivacyResult<bool> {
        let mut tx = self.begin_quick().await?;
        // Read again for every batch, so a hold placed between two is seen.
        let held = self.held(&mut tx, class).await?;
        let run: Option<Run> = sqlx::query_as(UNFINISHED)
            .bind(class.name)
            .fetch_optional(&mut *tx)
            .await?;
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
            None => { rows.delete_old(&mut tx, run.cutoff, &held, at_most, position) }.await?,
        };
        if let Some(deleted) = deleted {
            sqlx::query("UPDATE privacy.schedule_run SET deleted = deleted + $2 WHERE id = $1")
                .bind(run.id)
                .bind(deleted)
                .execute(&mut *tx)
                .await?;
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

    /// Alert about each class with no finished run for 2 days. One that has never finished
    /// counts from its own first try, or from when this first saw it. What other classes
    /// do says nothing about it.
    pub(crate) async fn check_running(&self) -> PrivacyResult<()> {
        let classes: Vec<&'static str> = { self.timed_classes().iter() }
            .map(|class| class.name)
            .collect();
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

async fn refresh(conn: &mut PgConnection, rows: &Rows<'_>) -> Result<(), sqlx::Error> {
    for view in rows.views() {
        let sql = format!("REFRESH MATERIALIZED VIEW {}", quote(view));
        sqlx::query(AssertSqlSafe(sql)).execute(&mut *conn).await?;
    }
    Ok(())
}

async fn finish(conn: &mut PgConnection, run: Uuid, result: &str) -> Result<(), sqlx::Error> {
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
async fn cutoff(conn: &mut PgConnection, class: &Class) -> Result<DateTime<Utc>, sqlx::Error> {
    let (months, days) = match class.limit {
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
