//! The checks before a deletion, and its start: the moment it can no longer be undone.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::types::Json;
use sqlx::PgConnection;
use underlay_auth::accounts::close_account;
use underlay_db::{lock_named, LockSide, HOLD_LOCK};
use uuid::Uuid;

use crate::approve::Deletion;
use crate::catalog::Catalog;
use crate::class::OnDelete;
use crate::deletion::{ask_product, call, is_cleared, DeletionSettings, Leaving};
use crate::error::{PrivacyError, PrivacyResult};
use crate::holds::has_accounts;
use crate::requests::{drop_exports, Locked, RequestState};
use crate::rows::Rows;
use crate::start::{By, PrivacyAlert};
use crate::whose::Whom;
use crate::Privacy;

/// What a step needs once our own rows are gone.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Outside {
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub ids: BTreeSet<String>,
    /// Each with its store.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub files: BTreeSet<(String, String)>,
}

impl Outside {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.files.is_empty()
    }

    pub fn add(&mut self, other: Self) {
        self.ids.extend(other.ids);
        self.files.extend(other.files);
    }

    pub fn has(&self, other: &Self) -> bool {
        self.ids.is_superset(&other.ids) && self.files.is_superset(&other.files)
    }
}

/// By the name of the class.
pub(crate) type AllOutside = BTreeMap<String, Outside>;

enum Verdict {
    Ready,
    Wait,
    Back { why: &'static str, warn_again: bool },
    NotDue,
    Stuck(&'static str),
}

impl Privacy {
    /// Start an approved deletion, if everything allows it.
    pub(crate) async fn try_to_start(&self, request: Uuid) -> PrivacyResult<()> {
        let settings = self.deletions()?;
        // Look first, so that nothing outside is cancelled for one that may not start.
        let mut tx = self.begin_quick().await?;
        let deletion = Deletion::lock(&mut tx, request).await?;
        if !self.review(&mut tx, settings, &deletion).await? {
            tx.commit().await?;
            return Ok(());
        }
        sqlx::query(
            "UPDATE privacy.request SET prepared_at = coalesce(prepared_at, now()) WHERE id = $1",
        )
        .bind(request)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        // A backup may have been restored since the last look, and they may have changed
        // their mind after it was made.
        self.check_log().await?;
        self.check_open(&mut *self.pool().acquire().await?).await?;
        let who = deletion.leaving(false);
        for part in &settings.parts {
            call(part.prepare(&who)).await?;
        }

        // Then all of it again, with everything locked to the end.
        let mut tx = self.begin_quick().await?;
        let deletion = Deletion::lock(&mut tx, request).await?;
        if !self.review(&mut tx, settings, &deletion).await? {
            tx.commit().await?;
            return Ok(());
        }
        // As it is now: staff may have changed what they were known as.
        let erasure = Uuid::new_v4();
        let who = Leaving {
            erasure,
            ..deletion.leaving(false)
        };
        for part in &settings.parts {
            call(part.ready(&mut tx, &who)).await?;
        }
        sqlx::query(
            "UPDATE privacy.request SET state = 'running', erasure_id = $2, started_at = now(),
                 version = version + 1 WHERE id = $1",
        )
        .bind(request)
        .bind(erasure)
        .execute(&mut *tx)
        .await?;
        if let Err(error) = self.stop_everything(&mut tx, settings, &who, None).await {
            if matches!(error, PrivacyError::Part("before_delete_refused")) {
                self.stuck(request, "before_delete_refused");
            }
            return Err(error);
        }
        self.tell(&mut tx, By::App, "deletion_started", request, json!({}))
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// May this deletion start now? If not, move it to where it belongs. The account and the
    /// request are locked. Commit either way.
    async fn review(
        &self,
        conn: &mut PgConnection,
        settings: &DeletionSettings,
        deletion: &Deletion,
    ) -> PrivacyResult<bool> {
        if deletion.state != RequestState::Approved {
            return Ok(false);
        }
        let request = deletion.id;
        match self.judge(conn, settings, deletion).await? {
            Verdict::Ready => return Ok(true),
            Verdict::Wait => {}
            Verdict::Back { why, warn_again } => {
                self.send_back(conn, request, By::App, why, warn_again)
                    .await?;
            }
            Verdict::NotDue => self.close_not_due(conn, request).await?,
            Verdict::Stuck(code) => self.stuck(request, code),
        }
        Ok(false)
    }

    async fn judge(
        &self,
        conn: &mut PgConnection,
        settings: &DeletionSettings,
        deletion: &Deletion,
    ) -> PrivacyResult<Verdict> {
        let back = |why, warn_again| Ok(Verdict::Back { why, warn_again });
        if !self.is_still_due(conn, settings, deletion).await? {
            return Ok(Verdict::NotDue);
        }
        if deletion.person_id.is_some() {
            if deletion.email.is_none() {
                return Ok(Verdict::Stuck("account_closed"));
            }
            if !deletion.is_same_address() {
                return back("new_address", true);
            }
        }
        if deletion.register_hash != Some(self.register().deletion_rules()) {
            return back("new_rules", false);
        }
        // Whatever still stops it a day later, such as a part that fails, needs someone.
        let since = deletion.start_after.max(deletion.approved_at);
        let is_late = |since: DateTime<Utc>| since + Duration::days(1) < deletion.now;
        if deletion.start_after.and(since).is_some_and(is_late) {
            self.stuck(deletion.id, "waiting");
        }
        let concerns = self.concerns(conn, settings, deletion).await?;
        if !Self::covers(deletion, &concerns) {
            self.alert(PrivacyAlert::ApprovalNeeded(deletion.id));
            return back("concern", false);
        }
        let ends = Self::cooling_off_ends(conn, settings, deletion).await?;
        if ends != deletion.start_after {
            sqlx::query("UPDATE privacy.request SET start_after = $2 WHERE id = $1")
                .bind(deletion.id)
                .bind(ends)
                .execute(&mut *conn)
                .await?;
        }
        if ends.is_none_or(|ends| ends > deletion.now) {
            return Ok(Verdict::Wait);
        }
        if is_in_use(conn, deletion).await? {
            return Ok(Verdict::Stuck("address_in_use"));
        }
        let building: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM privacy.request
             WHERE person_id = $1 AND kind = 'export' AND closed_at IS NULL)",
        )
        .bind(deletion.person_id)
        .fetch_one(&mut *conn)
        .await?;
        if building {
            return Ok(Verdict::Wait);
        }
        lock_named(conn, &[HOLD_LOCK], LockSide::Shared).await?;
        self.check_may_delete(conn).await?;
        if !self.register().differs(conn).await?.is_empty() {
            return Err(PrivacyError::Paused);
        }
        Ok(Verdict::Ready)
    }

    pub(crate) fn stuck(&self, request: Uuid, code: &'static str) {
        self.alert(PrivacyAlert::DeletionStuck { request, code });
    }

    pub(crate) async fn close_not_due(
        &self,
        conn: &mut PgConnection,
        request: Uuid,
    ) -> PrivacyResult<()> {
        let locked = Locked::read(conn, request).await?;
        let to = RequestState::Withdrawn;
        self.close(conn, &locked, to, "no_longer_due", By::App)
            .await
    }

    /// The start itself, for a request that is already marked as running. `logged` is what
    /// the outside log says it had, when a restore repeats it.
    pub(crate) async fn stop_everything(
        &self,
        conn: &mut PgConnection,
        settings: &DeletionSettings,
        who: &Leaving,
        logged: Option<&AllOutside>,
    ) -> PrivacyResult<()> {
        if let Some(person) = who.person {
            // A backup may be from before they signed up.
            if has_accounts(conn).await? {
                let closed = close_account(conn, person.into()).await;
                closed.map_err(|error| {
                    tracing::warn!(%error, "an account was not closed");
                    PrivacyError::Part("account_not_closed")
                })?;
            }
        }
        let rules = self.register().deletion_rules();
        for class in self.register().classes() {
            if class.name.starts_with("privacy.") {
                continue;
            }
            let kept = match class.on_delete {
                OnDelete::Keep { reason } => Some(reason),
                _ => None,
            };
            add_step(conn, who.request, class.name, kept, &rules).await?;
        }
        let hook = settings.product.before_delete(conn, who);
        ask_product("before_delete_refused", hook).await?;
        let mut outside = AllOutside::new();
        for part in &settings.parts {
            let classes = part.classes();
            for one in call(part.stop(conn, who)).await? {
                let class = self.register().class(one.class);
                if !classes.contains(&one.class) || class.is_none_or(|c| !c.tables.is_empty()) {
                    return Err(PrivacyError::Part("id_for_a_wrong_class"));
                }
                let step = outside.entry(one.class.to_owned()).or_default();
                step.ids.insert(one.id);
            }
        }
        let catalog = Catalog::read(conn).await?;
        let whom = Whom::new(who.request, who.person, &who.known_as);
        for class in self.register().classes().filter(|class| is_cleared(class)) {
            let rows = Rows::new(self.register(), &catalog, class);
            let files = rows.files_of(conn, &whom).await?;
            if !files.is_empty() {
                let step = outside.entry(class.name.to_owned()).or_default();
                step.files.extend(files);
            }
        }
        let empty = AllOutside::new();
        let logged = self.under_new_names(logged.unwrap_or(&empty));
        save_outside(conn, who.request, &logged).await?;
        save_outside(conn, who.request, &outside).await?;
        // The account is closed, and none is being built.
        let exports: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM privacy.request WHERE person_id = $1 AND kind = 'export' ORDER BY id",
        )
        .bind(who.person)
        .fetch_all(&mut *conn)
        .await?;
        for export in exports {
            drop_exports(conn, Some(export)).await?;
        }
        Ok(())
    }

    /// What was saved for a class that has another name now, under each class that lists it.
    pub(crate) fn under_new_names(&self, outside: &AllOutside) -> AllOutside {
        let mut renamed = AllOutside::new();
        for (name, one) in outside {
            let now = self.register().classes().filter(|class| is_cleared(class));
            for class in now.filter(|class| {
                class.name == name || {
                    self.register().class(name).is_none()
                        && self.register().names_of(class.name).contains(name.as_str())
                }
            }) {
                let step = renamed.entry(class.name.to_owned()).or_default();
                step.add(one.clone());
            }
        }
        renamed
    }
}

/// A step that waits, or is over at once if the class is kept.
pub(crate) async fn add_step(
    conn: &mut PgConnection,
    request: Uuid,
    class: &str,
    kept: Option<&str>,
    rules: &[u8],
) -> Result<bool, sqlx::Error> {
    let added = sqlx::query(
        "INSERT INTO privacy.step (request_id, class, state, action, kept_reason, counts,
             register_hash, cleared_at, done_at)
         SELECT $1, $2, CASE WHEN kept THEN 'done' ELSE 'waiting' END,
             CASE WHEN kept THEN 'kept' END, $3, CASE WHEN kept THEN '{}'::jsonb END,
             CASE WHEN kept THEN $4 END, CASE WHEN kept THEN now() END,
             CASE WHEN kept THEN now() END
         FROM (SELECT $3::text IS NOT NULL AS kept) AS it
         ON CONFLICT DO NOTHING",
    )
    .bind(request)
    .bind(class)
    .bind(kept)
    .bind(rules)
    .execute(conn)
    .await?;
    Ok(added.rows_affected() > 0)
}

/// Add these to what each step has. A step that was cleared has work again. The request is
/// locked.
pub(crate) async fn save_outside(
    conn: &mut PgConnection,
    request: Uuid,
    outside: &AllOutside,
) -> Result<(), sqlx::Error> {
    for (class, new) in outside.iter().filter(|(_, new)| !new.is_empty()) {
        let before: Option<Option<Json<Outside>>> = sqlx::query_scalar(
            "SELECT outside_ids FROM privacy.step WHERE request_id = $1 AND class = $2 FOR UPDATE",
        )
        .bind(request)
        .bind(class)
        .fetch_optional(&mut *conn)
        .await?;
        let mut all = before.flatten().map(|all| all.0).unwrap_or_default();
        if all.has(new) {
            continue;
        }
        all.add(new.clone());
        sqlx::query(
            "INSERT INTO privacy.step (request_id, class, outside_ids) VALUES ($1, $2, $3)
             ON CONFLICT (request_id, class) DO UPDATE SET outside_ids = excluded.outside_ids,
                 done_at = NULL, state = CASE step.state WHEN 'held' THEN 'held' ELSE 'waiting' END",
        )
        .bind(request)
        .bind(class)
        .bind(Json(all))
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

async fn is_in_use(conn: &mut PgConnection, deletion: &Deletion) -> PrivacyResult<bool> {
    if !has_accounts(conn).await? {
        return Ok(false);
    }
    // Accounts may spell the same domain in letters that are not ASCII, or in its `xn--` form.
    let spelled = |email: &str| {
        let encoded = email.rsplit_once('@').and_then(|(name, domain)| {
            let domain = idna::domain_to_ascii(domain).ok()?;
            Some(format!("{}@{domain}", name.to_ascii_lowercase()))
        });
        encoded.unwrap_or_else(|| email.to_ascii_lowercase())
    };
    let proved = deletion.proved_addresses();
    let addresses: Vec<String> = proved.iter().map(|address| spelled(address)).collect();
    let is_encoded = addresses.iter().any(|address| address.contains("xn--"));
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT email FROM auth.users WHERE lower(email COLLATE \"C\") = ANY ($1)
             AND status <> 'deleted' AND id IS DISTINCT FROM $2
         UNION ALL
         SELECT email FROM auth.users WHERE $3 AND email ~ '@.*[^ -~]'
             AND status <> 'deleted' AND id IS DISTINCT FROM $2",
    )
    .bind(&addresses)
    .bind(deletion.person_id)
    .bind(is_encoded)
    .fetch_all(conn)
    .await?;
    Ok(found
        .iter()
        .any(|email| addresses.contains(&spelled(email))))
}
