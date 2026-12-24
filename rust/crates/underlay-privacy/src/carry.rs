//! After the start: clearing one class at a time, removing copies elsewhere, counting again,
//! and finishing. Every step can be repeated, and none depends on this process living on.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, Postgres, Transaction};
use underlay_db::{lock_named, DeleteRefused, LockSide, HOLD_LOCK};
use uuid::Uuid;

use crate::approve::Deletion;
use crate::begin::{add_step, save_outside, AllOutside, Outside};
use crate::catalog::Catalog;
use crate::class::{Class, OnDelete};
use crate::deletion::{call, is_cleared, DeletionSettings, PartError, STILL_CHARGING, TIMED_OUT};
use crate::error::{PrivacyError, PrivacyResult};
use crate::files::drop_files;
use crate::requests::{KnownAs, RequestState};
use crate::rows::Rows;
use crate::start::{By, PrivacyAlert};
use crate::timed::refresh;
use crate::whose::Whom;
use crate::Privacy;

/// How often a class fails, or has rows again, before it alerts.
const TRIES: i32 = 5;
const LEFTOVERS: i32 = 3;
const ROWS_AGAIN: &str = "rows_again";
/// What a class with no tables counts.
const COPIES: &str = "copies";

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub(crate) enum StepState {
    Waiting,
    Held,
    Cleared,
    Done,
}

#[derive(FromRow)]
struct Step {
    state: StepState,
    outside_ids: Option<Json<Outside>>,
    counts: Option<Json<BTreeMap<String, i64>>>,
    /// Long enough after it was cleared to count again.
    settled: bool,
}

/// One class's step, with the request locked and nothing in the way of clearing it.
struct Turn {
    tx: Transaction<'static, Postgres>,
    deletion: Deletion,
    step: Step,
}

impl Privacy {
    /// Do all that can be done now for a deletion that has started. A class that fails or
    /// waits keeps out no other. Returns the classes that are neither cleared nor held.
    pub(crate) async fn carry_on(&self, request: Uuid) -> PrivacyResult<Vec<String>> {
        let settings = self.deletions()?;
        self.log_start(request).await?;
        self.renew_steps(request).await?;
        let catalog = Catalog::read(&mut *self.pool().acquire().await?).await?;
        let classes = self.clearing_order();
        let waits = |states: &BTreeMap<String, StepState>, class: &Class| {
            matches!(
                states.get(class.name),
                Some(StepState::Waiting | StepState::Held)
            )
        };

        let states = self.states(request).await?;
        if { classes.iter() }.any(|class| rank(class) == 0 && waits(&states, class)) {
            // A checkout may have finished during the start.
            self.prepare_again(settings, request).await?;
        }
        let mut tried = BTreeSet::new();
        loop {
            // Read again, because one that was just cleared may let another go.
            let states = self.states(request).await?;
            let next = { classes.iter() }.find(|class| {
                !tried.contains(class.name)
                    && waits(&states, class)
                    && self.is_its_turn(class, &states)
            });
            let Some(class) = next else { break };
            tried.insert(class.name);
            self.clear_step(settings, request, class, &catalog).await?;
        }
        for class in &classes {
            self.count_again(request, class, &catalog).await?;
        }
        let is_last = { self.states(request).await?.values() }.all(|s| *s == StepState::Done);
        if is_last && !self.is_restoring() {
            // Once it is done it takes no more IDs, so look whether an older backup was
            // restored, which would not know the last ones.
            self.check_log().await?;
            self.check_open(&mut *self.pool().acquire().await?).await?;
        }
        self.settle_request(request, &catalog, is_last).await?;
        let states = self.states(request).await?;
        let left = { states.into_iter() }.filter(|(_, state)| *state == StepState::Waiting);
        Ok(left.map(|(class, _)| class).collect())
    }

    async fn prepare_again(&self, settings: &DeletionSettings, request: Uuid) -> PrivacyResult<()> {
        let mut tx = self.begin_quick().await?;
        let who = Deletion::lock_request(&mut tx, request)
            .await?
            .leaving(self.is_restoring());
        tx.rollback().await?;
        for part in &settings.parts {
            if let Err(error) = call(part.prepare(&who)).await {
                // Clearing payments refuses if one could still charge.
                tracing::warn!(%request, %error, "a part did not get ready again");
            }
        }
        Ok(())
    }

    async fn states(&self, request: Uuid) -> PrivacyResult<BTreeMap<String, StepState>> {
        let states: Vec<(String, StepState)> =
            sqlx::query_as("SELECT class, state FROM privacy.step WHERE request_id = $1")
                .bind(request)
                .fetch_all(self.pool())
                .await?;
        Ok(states.into_iter().collect())
    }

    /// Payments, then the product's and libraries' classes, messages and sign-in. Within
    /// each, as registered, but after those that must go first.
    fn clearing_order(&self) -> Vec<&Class> {
        let register = self.register();
        let mut classes: Vec<&Class> = register.classes().filter(|c| is_cleared(c)).collect();
        classes.sort_by_cached_key(|class| {
            let before = register.classes();
            let before = before.filter(|other| register.is_before(other.name, class.name));
            (rank(class), before.count())
        });
        classes
    }

    /// A class that must follow one that has not gone waits for it. One that is held keeps
    /// what depends on it by itself. Sign-in waits for all others, which find the person by it.
    fn is_its_turn(&self, class: &Class, states: &BTreeMap<String, StepState>) -> bool {
        let is_out_of_the_way = |name: &str| !matches!(states.get(name), Some(StepState::Waiting));
        let mut first = { class.after.iter() }.chain(self.register().led_through(class.name));
        if !first.all(|name| is_out_of_the_way(name)) {
            return false;
        }
        if !class.name.starts_with("auth.") {
            return true;
        }
        let mut others = self.register().classes().filter(|other| {
            !other.name.starts_with("auth.")
                && !other.tables.is_empty()
                && !self.register().is_before(class.name, other.name)
        });
        others.all(|other| is_out_of_the_way(other.name))
    }

    /// Lock the request, and its account for a sign-in class. None if this step has nothing
    /// to do, or the log does not have everything yet.
    async fn take_turn(&self, request: Uuid, class: &Class) -> PrivacyResult<Option<Turn>> {
        let mut tx = self.begin_quick().await?;
        let deletion = if class.name.starts_with("auth.") {
            Deletion::lock(&mut tx, request).await?
        } else {
            Deletion::lock_request(&mut tx, request).await?
        };
        if !deletion.is_started() || deletion.logged_at.is_none() {
            return Ok(None);
        }
        let step: Option<Step> = sqlx::query_as(
            "SELECT state, outside_ids, counts,
                 coalesce(cleared_at < now() - make_interval(secs => $3), FALSE) AS settled
             FROM privacy.step WHERE request_id = $1 AND class = $2 FOR UPDATE",
        )
        .bind(request)
        .bind(class.name)
        .bind(self.settings().settling.as_secs_f64())
        .fetch_optional(&mut *tx)
        .await?;
        Ok(step.map(|step| Turn { tx, deletion, step }))
    }

    /// Clear one class, or write down why not.
    async fn clear_step(
        &self,
        settings: &DeletionSettings,
        request: Uuid,
        class: &Class,
        catalog: &Catalog,
    ) -> PrivacyResult<()> {
        let cleared = if class.tables.is_empty() {
            self.clear_copies(settings, request, class).await
        } else {
            self.clear_with_files(settings, request, class, catalog)
                .await
        };
        let code = match cleared {
            Ok(()) => return Ok(()),
            Err(PrivacyError::Refused(DeleteRefused::Held)) => {
                sqlx::query(
                    "UPDATE privacy.step SET state = 'held'
                     WHERE request_id = $1 AND class = $2 AND state = 'waiting'",
                )
                .bind(request)
                .bind(class.name)
                .execute(self.pool())
                .await?;
                return Ok(());
            }
            // Nothing may be deleted at all now.
            Err(PrivacyError::Refused(
                error @ (DeleteRefused::Restoring | DeleteRefused::LogUnread),
            )) => return Err(error.into()),
            Err(PrivacyError::Part(code)) => code,
            Err(error) => {
                tracing::warn!(%request, class = class.name, %error, "a class was not cleared");
                error.code()
            }
        };
        let attempts: Option<i32> = sqlx::query_scalar(
            "UPDATE privacy.step SET last_error = $3, state = 'waiting',
                 attempts = CASE WHEN last_error = $4 THEN 1 ELSE attempts + 1 END
             WHERE request_id = $1 AND class = $2 AND state IN ('waiting', 'held')
             RETURNING attempts",
        )
        .bind(request)
        .bind(class.name)
        .bind(code)
        .bind(ROWS_AGAIN)
        .fetch_optional(self.pool())
        .await?;
        if code == STILL_CHARGING || attempts.is_some_and(|attempts| attempts >= TRIES) {
            self.alert_class(request, class.name, code);
        }
        Ok(())
    }

    fn alert_class(&self, request: Uuid, class: &str, code: &'static str) {
        self.alert(PrivacyAlert::ClassNotCleared {
            request,
            class: class.to_owned(),
            code,
        });
    }

    /// A file that came after the start goes into the log before its row goes, or a restore
    /// would not know of it.
    async fn clear_with_files(
        &self,
        settings: &DeletionSettings,
        request: Uuid,
        class: &Class,
        catalog: &Catalog,
    ) -> PrivacyResult<()> {
        for _ in 0..LEFTOVERS {
            if self.clear_rows(settings, request, class, catalog).await? {
                return Ok(());
            }
            self.log_start(request).await?;
        }
        Err(PrivacyError::Part("files_again"))
    }

    /// False if it only found files that the log must have first.
    async fn clear_rows(
        &self,
        settings: &DeletionSettings,
        request: Uuid,
        class: &Class,
        catalog: &Catalog,
    ) -> PrivacyResult<bool> {
        let Some(turn) = self.take_turn(request, class).await? else {
            return Ok(true);
        };
        let Turn {
            mut tx,
            deletion,
            step,
        } = turn;
        if !matches!(step.state, StepState::Waiting | StepState::Held) {
            return Ok(true);
        }
        let held = self.held(&mut tx, class).await?;
        let rows = Rows::new(self.register(), catalog, class);
        let of = whom(&mut tx, &rows, class, &deletion).await?;
        if rows.any_held(&mut tx, &of, &held).await? {
            return Err(DeleteRefused::Held.into());
        }
        let mut waits = false;
        for other in self.register().kept_with(class) {
            if other.name == class.name || !is_cleared(other) {
                continue;
            }
            // Someone else's hold may keep one that needs a row of this class.
            let theirs = Rows::new(self.register(), catalog, other);
            let of = whom(&mut tx, &theirs, other, &deletion).await?;
            let held = self.held(&mut tx, other).await?;
            if theirs.any_held(&mut tx, &of, &held).await? {
                return Err(DeleteRefused::Held.into());
            }
            // Rows that came late, which nobody could find once this class is cleared.
            let is_led = self.register().led_through(class.name).contains(other.name);
            if is_led && theirs.count_left(&mut tx, &of).await? > 0 {
                rows_again(&mut tx, request, other.name).await?;
                waits = true;
            }
        }
        if waits {
            tx.commit().await?;
            return Ok(true);
        }
        let mut files = step.outside_ids.map(|all| all.0.files).unwrap_or_default();
        let now: BTreeSet<_> = { rows.files_of(&mut tx, &of).await?.into_iter() }.collect();
        if !now.is_subset(&files) {
            let outside = Outside {
                files: now,
                ..Outside::default()
            };
            let outside = AllOutside::from([(class.name.to_owned(), outside)]);
            save_outside(&mut tx, request, &outside).await?;
            unlog(&mut tx, request).await?;
            tx.commit().await?;
            return Ok(false);
        }
        let counts = match settings.part_of(class.name) {
            Some(part) => {
                let who = deletion.leaving(self.is_restoring());
                call(part.clear(&mut tx, class.name, &who)).await?
            }
            None => {
                let gone = rows.clear(&mut tx, &of, step.counts.is_none()).await?;
                if { gone.files.iter() }.any(|file| !files.contains(file)) {
                    // Its row came since we looked. Undo this, and log the file first.
                    return Ok(false);
                }
                files.extend(gone.files);
                gone.rows
            }
        };
        drop_files(&mut tx, files.into_iter().collect(), Some(request)).await?;
        if !counts.is_empty() {
            refresh(&mut tx, &rows).await?;
        }
        self.save_cleared(&mut tx, request, class, step.counts, counts)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// The proof, in the transaction that cleared it.
    async fn save_cleared(
        &self,
        conn: &mut PgConnection,
        request: Uuid,
        class: &Class,
        before: Option<Json<BTreeMap<String, i64>>>,
        counts: BTreeMap<String, i64>,
    ) -> PrivacyResult<()> {
        let mut all = before.map(|before| before.0).unwrap_or_default();
        for (table, rows) in counts.into_iter().filter(|(_, rows)| *rows > 0) {
            *all.entry(table).or_default() += rows;
        }
        let action = match class.on_delete {
            _ if all.is_empty() => "nothing",
            OnDelete::Blank => "blanked",
            _ => "deleted",
        };
        sqlx::query(
            "UPDATE privacy.step SET state = 'cleared', action = $3, counts = $4,
                 register_hash = $5, cleared_at = clock_timestamp(), outside_ids = NULL,
                 calling_at = NULL,
                 attempts = CASE WHEN last_error = $6 THEN attempts ELSE 0 END,
                 last_error = CASE WHEN last_error = $6 THEN last_error END
             WHERE request_id = $1 AND class = $2",
        )
        .bind(request)
        .bind(class.name)
        .bind(action)
        .bind(Json(all))
        .bind(self.register().deletion_rules())
        .bind(ROWS_AGAIN)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Delete each copy that a provider has. Nothing is locked during a call, so the ID goes
    /// only once the provider has answered. One that it refuses keeps out no other.
    async fn clear_copies(
        &self,
        settings: &DeletionSettings,
        request: Uuid,
        class: &Class,
    ) -> PrivacyResult<()> {
        let mut called: Option<String> = None;
        let mut tried = BTreeSet::new();
        let mut refused = None;
        loop {
            let Some(turn) = self.take_turn(request, class).await? else {
                return Ok(());
            };
            let Turn {
                mut tx,
                deletion,
                step,
            } = turn;
            if !matches!(step.state, StepState::Waiting | StepState::Held) {
                return Ok(());
            }
            let mut outside = step.outside_ids.map(|all| all.0).unwrap_or_default();
            let mut counts = step.counts.map(|counts| counts.0).unwrap_or_default();
            // The proof of each goes with its ID.
            if called.take().is_some_and(|id| outside.ids.remove(&id)) {
                *counts.entry(COPIES.to_owned()).or_default() += 1;
                sqlx::query(
                    "UPDATE privacy.step SET outside_ids = $3, calling_at = NULL,
                         action = 'deleted', counts = $4,
                         register_hash = $5,
                         cleared_at = clock_timestamp()
                     WHERE request_id = $1 AND class = $2",
                )
                .bind(request)
                .bind(class.name)
                .bind((!outside.is_empty()).then_some(Json(&outside)))
                .bind(Json(&counts))
                .bind(self.register().deletion_rules())
                .execute(&mut *tx)
                .await?;
            }
            let next = { outside.ids.iter() }.find(|id| !tried.contains(*id));
            let Some(id) = next.cloned() else {
                if let Some(error) = refused {
                    tx.commit().await?;
                    return Err(error);
                }
                self.save_cleared(&mut tx, request, class, Some(Json(counts)), BTreeMap::new())
                    .await?;
                tx.commit().await?;
                return Ok(());
            };
            let held = self.held(&mut tx, class).await?;
            if held.keeps(deletion.person_id) {
                // What was removed before stays removed.
                tx.commit().await?;
                return Err(DeleteRefused::Held.into());
            }
            sqlx::query(
                "UPDATE privacy.step SET calling_at = clock_timestamp()
                 WHERE request_id = $1 AND class = $2",
            )
            .bind(request)
            .bind(class.name)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            let part = settings.part_of(class.name);
            let part = part.ok_or(PrivacyError::Part("no_part"))?;
            tried.insert(id.clone());
            match call(part.clear_outside(class.name, &id)).await {
                Ok(()) => called = Some(id),
                // The next would take as long.
                Err(error @ PartError::Failed(TIMED_OUT)) => return Err(error.into()),
                Err(error) => refused = refused.or(Some(error.into())),
            }
        }
    }

    /// Once late writers are over, look whether a cleared class has rows again.
    async fn count_again(
        &self,
        request: Uuid,
        class: &Class,
        catalog: &Catalog,
    ) -> PrivacyResult<()> {
        let Some(turn) = self.take_turn(request, class).await? else {
            return Ok(());
        };
        let Turn {
            mut tx,
            deletion,
            step,
        } = turn;
        if step.state != StepState::Cleared || !step.settled {
            return Ok(());
        }
        let rows = Rows::new(self.register(), catalog, class);
        let whom = whom(&mut tx, &rows, class, &deletion).await?;
        if rows.count_left(&mut tx, &whom).await? == 0 {
            sqlx::query(
                "UPDATE privacy.step SET state = 'done', done_at = now(), outside_ids = NULL,
                     calling_at = NULL, attempts = 0, last_error = NULL
                 WHERE request_id = $1 AND class = $2",
            )
            .bind(request)
            .bind(class.name)
            .execute(&mut *tx)
            .await?;
        } else if rows_again(&mut tx, request, class.name).await? >= LEFTOVERS {
            // Something still writes about them.
            self.alert_class(request, class.name, ROWS_AGAIN);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Say where the request is now, and finish it if nothing is left and the log was read
    /// since.
    async fn settle_request(
        &self,
        request: Uuid,
        catalog: &Catalog,
        may_finish: bool,
    ) -> PrivacyResult<()> {
        let mut tx = self.begin_quick().await?;
        let person: Option<Uuid> =
            sqlx::query_scalar("SELECT person_id FROM privacy.request WHERE id = $1")
                .bind(request)
                .fetch_one(&mut *tx)
                .await?;
        // Their other requests lose the person with this one.
        sqlx::query(
            "SELECT FROM privacy.request WHERE id = $1 OR person_id = $2 ORDER BY id FOR UPDATE",
        )
        .bind(request)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        let deletion = Deletion::lock_request(&mut tx, request).await?;
        if !deletion.is_started() {
            return Ok(());
        }
        let steps: Vec<(String, StepState)> =
            sqlx::query_as("SELECT class, state FROM privacy.step WHERE request_id = $1")
                .bind(request)
                .fetch_all(&mut *tx)
                .await?;
        let open: Vec<_> = { steps.iter() }
            .filter(|(_, state)| *state != StepState::Done)
            .collect();
        if may_finish
            && open.is_empty()
            && deletion.logged_at.is_some()
            && self.finish(&mut tx, &deletion, catalog).await?
        {
            tx.commit().await?;
            return Ok(());
        }
        let held = !open.is_empty() && open.iter().all(|(_, state)| *state == StepState::Held);
        let now = if held {
            RequestState::Held
        } else {
            RequestState::Running
        };
        if now != deletion.state {
            sqlx::query(
                "UPDATE privacy.request SET state = $2, version = version + 1 WHERE id = $1",
            )
            .bind(request)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            let action = if held {
                "deletion_held"
            } else {
                "deletion_resumed"
            };
            self.tell(&mut tx, By::App, action, request, json!({}))
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Count every class of today's register once more, then forget whose request it was.
    /// False if there is more to do.
    async fn finish(
        &self,
        conn: &mut PgConnection,
        deletion: &Deletion,
        catalog: &Catalog,
    ) -> PrivacyResult<bool> {
        let request = deletion.id;
        let files: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM privacy.file_removal WHERE request_id = $1)",
        )
        .bind(request)
        .fetch_one(&mut *conn)
        .await?;
        if files || !self.register().differs(conn).await?.is_empty() {
            return Ok(false);
        }
        let mut more = false;
        let rules = self.register().deletion_rules();
        for class in self.register().classes().filter(|class| is_cleared(class)) {
            if add_step(conn, request, class.name, None, &rules).await? {
                more = true;
                continue;
            }
            let rows = Rows::new(self.register(), catalog, class);
            let whom = whom(conn, &rows, class, deletion).await?;
            if rows.count_left(conn, &whom).await? > 0 {
                rows_again(conn, request, class.name).await?;
                more = true;
            }
        }
        if more {
            return Ok(false);
        }
        lock_named(conn, &[HOLD_LOCK], LockSide::Shared).await?;
        sqlx::query(
            "UPDATE privacy.request SET state = 'done', closed_at = now(),
                 close_reason = 'deleted', version = version + 1 WHERE id = $1",
        )
        .bind(request)
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "UPDATE privacy.request SET person_id = NULL, known_as = NULL,
                 subject_cleared_at = now()
             WHERE (id = $1 OR person_id = $2) AND closed_at IS NOT NULL",
        )
        .bind(request)
        .bind(deletion.person_id)
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "UPDATE privacy.hold SET person_id = NULL, case_ref = NULL, person_cleared_at = now()
             WHERE person_id = $1 AND ended_at IS NOT NULL",
        )
        .bind(deletion.person_id)
        .execute(&mut *conn)
        .await?;
        self.tell(conn, By::App, "deletion_finished", request, json!({}))
            .await?;
        Ok(true)
    }

    /// Bring the steps up to today's register. A new class gets one. Work under an old name of
    /// a class goes to each class that lists it, and the proof of what was done under that
    /// name stays. A class that is kept from now on has no work.
    async fn renew_steps(&self, request: Uuid) -> PrivacyResult<()> {
        let is_old =
            |name: &str| self.register().class(name).is_none() && self.register().knows(name);
        let states = self.states(request).await?;
        let kept = |name: &str| match self.register().class(name)?.on_delete {
            OnDelete::Keep { reason } => Some(reason),
            _ => None,
        };
        let is_changed = |(name, state): (&String, &StepState)| {
            *state != StepState::Done && (is_old(name) || kept(name).is_some())
        };
        let is_new = |class: &Class| is_cleared(class) && !states.contains_key(class.name);
        let is_cleared_now = |class: &&Class| is_cleared(class);
        let cleared: Vec<_> = { self.register().classes().filter(is_cleared_now) }
            .map(|class| class.name)
            .collect();
        let were_kept: Vec<String> = sqlx::query_scalar(
            "SELECT class FROM privacy.step
             WHERE request_id = $1 AND action = 'kept' AND class = ANY ($2)",
        )
        .bind(request)
        .bind(&cleared)
        .fetch_all(self.pool())
        .await?;
        let is_same = were_kept.is_empty() && !states.iter().any(is_changed);
        if is_same && !self.register().classes().any(is_new) {
            return Ok(());
        }
        let mut tx = self.begin_quick().await?;
        if !Deletion::lock_request(&mut tx, request).await?.is_started() {
            return Ok(());
        }
        let rules = self.register().deletion_rules();
        for class in &cleared {
            add_step(&mut tx, request, class, None, &rules).await?;
        }
        sqlx::query(
            "UPDATE privacy.step AS s SET state = 'waiting', kept_reason = NULL, done_at = NULL,
                 action = CASE WHEN went THEN 'deleted' END,
                 counts = CASE WHEN went THEN counts END,
                 register_hash = CASE WHEN went THEN register_hash END,
                 cleared_at = CASE WHEN went THEN cleared_at END
             FROM (SELECT class AS name, counts <> '{}' AS went FROM privacy.step
                 WHERE request_id = $1) AS before
             WHERE request_id = $1 AND class = name AND action = 'kept' AND class = ANY ($2)",
        )
        .bind(request)
        .bind(&were_kept)
        .execute(&mut *tx)
        .await?;
        // What only `stop` knew, or what led through a row that is blank now, is not found.
        for class in &were_kept {
            self.alert_class(request, class, "was_kept");
        }
        let old: Vec<(String, Option<Json<Outside>>)> = sqlx::query_as(
            "SELECT class, outside_ids FROM privacy.step WHERE request_id = $1 AND state <> 'done'",
        )
        .bind(request)
        .fetch_all(&mut *tx)
        .await?;
        for (name, outside) in old {
            if let Some(reason) = kept(&name) {
                sqlx::query(
                    "UPDATE privacy.step SET state = 'done', action = 'kept', kept_reason = $3,
                         counts = coalesce(counts, '{}'), register_hash = $4, done_at = now(),
                         cleared_at = coalesce(cleared_at, now()), outside_ids = NULL,
                         calling_at = NULL, last_error = NULL
                     WHERE request_id = $1 AND class = $2",
                )
                .bind(request)
                .bind(&name)
                .bind(reason)
                .bind(&rules)
                .execute(&mut *tx)
                .await?;
            }
            if !is_old(&name) {
                continue;
            }
            let outside = outside.map(|all| all.0).unwrap_or_default();
            let outside = AllOutside::from([(name.clone(), outside)]);
            save_outside(&mut tx, request, &self.under_new_names(&outside)).await?;
            // Only one that was cleared has anything to prove.
            for sql in [
                "DELETE FROM privacy.step
                 WHERE request_id = $1 AND class = $2 AND cleared_at IS NULL",
                "UPDATE privacy.step SET state = 'done', done_at = now(), outside_ids = NULL,
                     calling_at = NULL, last_error = NULL
                 WHERE request_id = $1 AND class = $2",
            ] {
                let settle = sqlx::query(sql).bind(request).bind(&name);
                settle.execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// An ID at a provider that turned up after the start, such as from a checkout that
    /// finished meanwhile. Call it in the transaction that learns of it, before you lock
    /// any row of a part. `class` is the one whose part deletes it.
    ///
    /// `false` means no deletion of this person is under way, so nothing was saved.
    ///
    /// # Errors
    ///
    /// The register has no such class, or the database refused.
    pub async fn save_outside_id(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
        class: &str,
        id: &str,
    ) -> PrivacyResult<bool> {
        let known = self.register().class(class);
        if known.is_none_or(|class| !class.tables.is_empty() || !is_cleared(class)) {
            return Err(DeleteRefused::UnknownClass.into());
        }
        let request: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM privacy.request WHERE person_id = $1 AND kind = 'deletion'
                 AND state IN ('running', 'held') FOR UPDATE",
        )
        .bind(person)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(request) = request else {
            return Ok(false);
        };
        let outside = Outside {
            ids: BTreeSet::from([id.to_owned()]),
            ..Outside::default()
        };
        let outside = AllOutside::from([(class.to_owned(), outside)]);
        save_outside(conn, request, &outside).await?;
        unlog(conn, request).await?;
        Self::queue_deletion(conn, request).await?;
        Ok(true)
    }

    /// Forget people in what is over: a request of someone with no account 30 days after it
    /// closed, and a hold that ended after its person was deleted.
    pub(crate) async fn forget_late(&self) -> PrivacyResult<()> {
        sqlx::query(
            "UPDATE privacy.request SET known_as = NULL, subject_cleared_at = now()
             WHERE person_id IS NULL AND known_as IS NOT NULL
                 AND closed_at < now() - interval '30 days'",
        )
        .execute(self.pool())
        .await?;
        if !crate::holds::has_accounts(&mut *self.pool().acquire().await?).await? {
            return Ok(());
        }
        sqlx::query(
            "UPDATE privacy.hold h SET person_id = NULL, case_ref = NULL, person_cleared_at = now()
             WHERE person_id IS NOT NULL AND ended_at IS NOT NULL
                 AND NOT EXISTS (SELECT FROM auth.users u WHERE u.id = h.person_id
                     AND u.email <> 'deleted-' || u.id || '@deleted.invalid')
                 AND NOT EXISTS (SELECT FROM privacy.request r
                     WHERE r.person_id = h.person_id AND r.closed_at IS NULL)",
        )
        .execute(self.pool())
        .await?;
        Ok(())
    }
}

/// Nothing more is cleared until the log has what is new too.
pub(crate) async fn unlog(conn: &mut PgConnection, request: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE privacy.request SET logged_at = NULL WHERE id = $1")
        .bind(request)
        .execute(conn)
        .await?;
    Ok(())
}

fn rank(class: &Class) -> u8 {
    match class.name.split('.').next() {
        Some("payment") => 0,
        Some("delivery") => 2,
        Some("auth") => 3,
        _ => 1,
    }
}

/// Messages were marked at the start, and are never found by an address again.
async fn whom(
    conn: &mut PgConnection,
    rows: &Rows<'_>,
    class: &Class,
    deletion: &Deletion,
) -> Result<Whom, sqlx::Error> {
    let known_as: &[KnownAs] = if class.name.starts_with("delivery.") {
        &[]
    } else {
        deletion.known_as()
    };
    let whose = (deletion.id, deletion.person_id);
    rows.whom(conn, whose, known_as).await
}

async fn rows_again(
    conn: &mut PgConnection,
    request: Uuid,
    class: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE privacy.step SET state = 'waiting', done_at = NULL, last_error = $3,
             attempts = CASE WHEN last_error = $3 THEN attempts + 1 ELSE 1 END
         WHERE request_id = $1 AND class = $2 RETURNING attempts",
    )
    .bind(request)
    .bind(class)
    .bind(ROWS_AGAIN)
    .fetch_one(conn)
    .await
}
