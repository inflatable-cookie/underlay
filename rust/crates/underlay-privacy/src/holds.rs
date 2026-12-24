//! Holds, and what each one covers.

use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::json;
use sqlx::{FromRow, PgConnection};
use underlay_db::{lock_named, DeleteGuard, DeleteRefused, LockSide, HOLD_LOCK};
use uuid::Uuid;

use crate::catalog::Catalog;
use crate::class::{CanHold, Class, Limit, OnDelete, Table};
use crate::error::{PrivacyError, PrivacyResult};
use crate::register::Register;
use crate::rows::Rows;
use crate::Privacy;

/// What to hold. It cannot be printed.
pub struct NewHold {
    pub class: String,
    /// Everyone if `None`.
    pub person: Option<Uuid>,
    /// A code, such as `legal_claim`.
    pub reason: String,
    /// The product's own case number.
    pub case_ref: Option<String>,
    /// Alerts when it passes. The hold stays.
    pub review_on: NaiveDate,
    /// Place it although no row is there yet: for everyone, or for someone whose
    /// account is live.
    pub future_rows: bool,
    pub by: Uuid,
}

/// What a new hold covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedHold {
    pub id: Uuid,
    /// Rows of the class now: this person's, or all of them.
    pub rows: i64,
    /// Rows that name nobody. They are kept too while a hold on a person is live,
    /// because one might be theirs.
    pub nameless: i64,
    /// Every class it keeps rows of.
    pub covers: Vec<&'static str>,
    /// It may be too late for some of it: this person's deletion has cleared the class
    /// already, or has begun to ask a provider to.
    pub too_late: bool,
}

/// A live hold, for staff. It cannot be printed.
#[derive(FromRow)]
pub struct LiveHold {
    pub id: Uuid,
    pub class: String,
    pub tables: Vec<String>,
    /// Everyone if `None`.
    pub person_id: Option<Uuid>,
    pub reason: String,
    pub case_ref: Option<String>,
    pub review_on: NaiveDate,
    pub placed_by: Uuid,
    pub placed_at: DateTime<Utc>,
    /// `None` until the outside log has it.
    pub logged_at: Option<DateTime<Utc>>,
}

/// Whose rows of one class are kept.
#[derive(Clone, PartialEq, Eq)]
pub enum Held {
    Everyone,
    /// These people's, and every row that names nobody. Nothing is held if empty.
    People(Vec<Uuid>),
}

impl Held {
    pub(crate) fn keeps(&self, person: Option<Uuid>) -> bool {
        match (self, person) {
            (Self::Everyone, _) => true,
            (Self::People(people), Some(person)) => people.contains(&person),
            (Self::People(people), None) => !people.is_empty(),
        }
    }
}

const LIVE: &str = "SELECT id, class, tables, person_id, reason, case_ref, review_on, placed_by,
        placed_at, logged_at
    FROM privacy.hold WHERE ended_at IS NULL ORDER BY placed_at, id";

async fn live(conn: &mut PgConnection) -> Result<Vec<LiveHold>, sqlx::Error> {
    sqlx::query_as(LIVE).fetch_all(conn).await
}

impl Register {
    /// Does a hold on the class called `held`, with these tables, keep rows of `class`?
    pub(crate) fn covers(&self, held: &str, tables: &[String], class: &Class) -> bool {
        // A newer build may have placed it, so it could be about anything.
        !self.knows(held) || { self.kept_with(class).iter() }
            .any(|one| self.is_under(held, tables, one))
    }

    /// Is it the class itself, or has one of the held tables moved to it?
    fn is_under(&self, held: &str, tables: &[String], class: &Class) -> bool {
        let has = |class: &Class, name: &str| class.tables.iter().any(|one| one.name == name);
        let stayed = |name: &str| {
            { self.classes() }
                .any(|other| self.names_of(other.name).contains(held) && has(other, name))
        };
        self.names_of(class.name).contains(held) || { tables.iter() }
            .any(|name| has(class, name) && !stayed(name))
    }

    /// The class, and every other whose held rows keep some of its own: those rows point at
    /// these, lead to a person through them, or are that class's columns on them.
    pub(crate) fn kept_with<'a>(&'a self, class: &'a Class) -> Vec<&'a Class> {
        let mut all = vec![class];
        let mut seen = BTreeSet::from([class.name]);
        let mut at = 0;
        while let Some(class) = all.get(at).copied() {
            at += 1;
            let led = self.led_through(class.name);
            // If its rows stay, nothing that points at them is touched.
            let rows_go = !matches!(class.limit, Limit::None { .. })
                || class.on_delete == OnDelete::Delete
                || class.tables.iter().any(|table| table.deletes_rows);
            let is_on_ours = |column: &Table| {
                let mut ours = class.tables.iter();
                !column.owns_rows && ours.any(|row| row.owns_rows && row.name == column.name)
            };
            let goes_with = |other: &Class| {
                other.tables.iter().any(is_on_ours)
                    || class.after.contains(&other.name)
                    || matches!(other.limit, Limit::WithRow(name) if name == class.name)
            };
            // Those that lead through these would lead to nobody any more, though kept.
            let more = { self.classes() }
                .filter(|other| led.contains(other.name) || (rows_go && goes_with(other)));
            all.extend(more.filter(|other| seen.insert(other.name)));
        }
        all
    }

    fn held(&self, class: &Class, holds: &[LiveHold]) -> Held {
        let mut people = Vec::new();
        for hold in holds {
            if self.covers(&hold.class, &hold.tables, class) {
                match hold.person_id {
                    Some(person) => people.push(person),
                    None => return Held::Everyone,
                }
            }
        }
        Held::People(people)
    }
}

#[async_trait]
impl DeleteGuard for Privacy {
    async fn may_delete(
        &self,
        conn: &mut PgConnection,
        class: &str,
        person: Option<Uuid>,
    ) -> Result<(), DeleteRefused> {
        let known = self.register().class(class);
        let known = known.ok_or(DeleteRefused::UnknownClass)?;
        if self.held(conn, known).await?.keeps(person) {
            return Err(DeleteRefused::Held);
        }
        Ok(())
    }
}

impl Privacy {
    /// Take the hold lock beside other deletes, then read who is held. A hold saved
    /// after this waits until the delete is over.
    pub(crate) async fn held(
        &self,
        conn: &mut PgConnection,
        class: &Class,
    ) -> Result<Held, DeleteRefused> {
        lock_named(conn, &[HOLD_LOCK], LockSide::Shared).await?;
        self.check_may_delete(conn).await?;
        Ok(self.register().held(class, &live(conn).await?))
    }

    /// Stop every delete of a class, for everyone or one person. It returns once the
    /// outside log has it too.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::HoldNotLogged`] means the hold stands, and
    /// [`watch`](Self::watch) keeps trying to log it. After any other error there is no
    /// hold.
    pub async fn place_hold(&self, new: NewHold) -> PrivacyResult<PlacedHold> {
        if new.reason.trim().is_empty() {
            return Err(PrivacyError::ReasonMissing);
        }
        let class = self.register().class(&new.class);
        let class = class.ok_or(DeleteRefused::UnknownClass)?;
        if class.hold != CanHold::Yes {
            return Err(PrivacyError::CannotHold);
        }
        let mut tx = self.pool().begin().await?;
        let catalog = Catalog::read(&mut tx).await?;
        let rows = Rows::new(self.register(), &catalog, class);
        // From here no delete runs, so what is counted is what is kept.
        lock_named(&mut tx, &[HOLD_LOCK], LockSide::Alone).await?;
        self.check_open(&mut tx).await?;
        let (all, theirs, nameless) = rows.whose(&mut tx, new.person).await?;
        let mut covered = if new.person.is_some() { theirs } else { all };
        let names: Vec<_> = self.register().names_of(class.name).into_iter().collect();
        let (copies, too_late): (i64, bool) = sqlx::query_as(
            "SELECT coalesce(sum(jsonb_array_length(coalesce(s.outside_ids -> 'ids', '[]'))), 0)
                     ::bigint,
                 coalesce(bool_or(s.cleared_at IS NOT NULL OR s.calling_at IS NOT NULL), FALSE)
             FROM privacy.step s JOIN privacy.request r ON r.id = s.request_id
             WHERE s.class = ANY ($1) AND r.closed_at IS NULL
                 AND ($2::uuid IS NULL OR r.person_id = $2)",
        )
        .bind(&names)
        .bind(new.person)
        .fetch_one(&mut *tx)
        .await?;
        covered += copies;
        let for_later = new.future_rows
            && match new.person {
                Some(person) => has_live_account(&mut tx, person).await?,
                None => true,
            };
        // Rows that name nobody might be theirs, so they are kept, and count.
        let maybe_theirs = new.person.is_some() && nameless > 0;
        if covered == 0 && !maybe_theirs && !for_later {
            return Err(PrivacyError::CoversNothing);
        }

        let tables: BTreeSet<_> = class.tables.iter().map(|table| table.name).collect();
        let tables: Vec<_> = tables.into_iter().map(str::to_owned).collect();
        let scope = if new.person.is_some() {
            "person"
        } else {
            "class"
        };
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO privacy.hold (class, tables, scope, person_id, reason, case_ref,
                 review_on, placed_by, placed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now()) RETURNING id",
        )
        .bind(class.name)
        .bind(&tables)
        .bind(scope)
        .bind(new.person)
        .bind(&new.reason)
        .bind(&new.case_ref)
        .bind(new.review_on)
        .bind(new.by)
        .fetch_one(&mut *tx)
        .await?;
        let details = json!({ "class": class.name, "scope": scope, "reason": new.reason });
        let about = ("privacy.hold", id);
        self.audit(&mut tx, new.by, "hold_placed", about, details)
            .await?;
        tx.commit().await?;

        let covers = self.register().classes().filter(|other| {
            other.hold == CanHold::Yes && self.register().covers(class.name, &tables, other)
        });
        let placed = PlacedHold {
            id,
            rows: covered,
            nameless,
            covers: covers.map(|other| other.name).collect(),
            too_late,
        };
        // Whatever went wrong, the hold is saved, and the caller must hear that.
        match self.log_hold(id).await {
            Ok(()) => Ok(placed),
            Err(error) => {
                tracing::warn!(hold_id = %id, %error, "a hold is not in the outside log yet");
                Err(PrivacyError::HoldNotLogged(placed))
            }
        }
    }

    /// End a hold, and wake the deletions that wait. Ending one that has ended changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// There is no such hold, or `reason` is empty.
    pub async fn end_hold(&self, hold: Uuid, by: Uuid, reason: &str) -> PrivacyResult<()> {
        if reason.trim().is_empty() {
            return Err(PrivacyError::ReasonMissing);
        }
        let mut tx = self.pool().begin().await?;
        lock_named(&mut tx, &[HOLD_LOCK], LockSide::Alone).await?;
        let ended: Option<bool> =
            sqlx::query_scalar("SELECT ended_at IS NOT NULL FROM privacy.hold WHERE id = $1")
                .bind(hold)
                .fetch_optional(&mut *tx)
                .await?;
        if ended.ok_or(PrivacyError::NotFound)? {
            return Ok(());
        }
        // A case number leads to someone. A person's goes when the person does.
        sqlx::query(
            "UPDATE privacy.hold SET ended_by = $2, ended_at = now(), end_reason = $3,
                 case_ref = CASE WHEN scope = 'person' THEN case_ref END
             WHERE id = $1",
        )
        .bind(hold)
        .bind(by)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        let about = ("privacy.hold", hold);
        self.audit(
            &mut tx,
            by,
            "hold_ended",
            about,
            json!({ "reason": reason }),
        )
        .await?;
        let waiting: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM privacy.request r WHERE state IN ('running', 'held')
                 AND EXISTS (SELECT FROM privacy.step WHERE request_id = r.id AND state = 'held')",
        )
        .fetch_all(&mut *tx)
        .await?;
        for request in waiting {
            Self::queue_deletion(&mut tx, request).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Every live hold, oldest first.
    ///
    /// # Errors
    ///
    /// The database did not answer.
    pub async fn live_holds(&self) -> PrivacyResult<Vec<LiveHold>> {
        Ok(live(&mut *self.pool().acquire().await?).await?)
    }
}

pub(crate) async fn has_accounts(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT to_regclass('auth.users') IS NOT NULL")
        .fetch_one(conn)
        .await
}

/// Lock an account, and say if it is still open. Nothing else may be locked yet.
pub(crate) async fn lock_live_account(
    conn: &mut PgConnection,
    person: Uuid,
) -> Result<bool, sqlx::Error> {
    if !has_accounts(conn).await? {
        return Ok(false);
    }
    let live = sqlx::query_scalar(
        "SELECT status <> 'deleted' FROM auth.users WHERE id = $1 FOR NO KEY UPDATE",
    );
    let live: Option<bool> = live.bind(person).fetch_optional(conn).await?;
    Ok(live == Some(true))
}

/// Is this person still here? Call it first in any transaction that writes about someone
/// outside their own live session, such as a job or a webhook. They cannot be deleted
/// until it ends.
///
/// If you will change the account itself, call `lock_accounts` instead: two that share this
/// lock could each wait for the other.
///
/// # Errors
///
/// [`PrivacyError::PersonGone`] if the account is closed or gone. Write nothing.
pub async fn still_here(conn: &mut PgConnection, person: Uuid) -> PrivacyResult<()> {
    let live: Option<bool> =
        sqlx::query_scalar("SELECT status <> 'deleted' FROM auth.users WHERE id = $1 FOR SHARE")
            .bind(person)
            .fetch_optional(conn)
            .await?;
    match live {
        Some(true) => Ok(()),
        _ => Err(PrivacyError::PersonGone),
    }
}

async fn has_live_account(conn: &mut PgConnection, person: Uuid) -> Result<bool, sqlx::Error> {
    if !has_accounts(conn).await? {
        return Ok(false);
    }
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM auth.users WHERE id = $1 AND status <> 'deleted')",
    )
    .bind(person)
    .fetch_one(conn)
    .await
}
