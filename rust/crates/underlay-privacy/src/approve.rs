//! What a deletion would do, who allows it, and the warning that goes out first.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::catalog::Catalog;
use crate::class::{Kind, OnDelete};
use crate::deletion::{ask_product, call, Approval, Concern, DeletionSettings, Leaving, Warning};
use crate::error::{PrivacyError, PrivacyResult};
use crate::holds::has_accounts;
use crate::requests::{status, tidy, KnownAs, KnownAsKind, RequestState, RequestStatus};
use crate::rows::Rows;
use crate::start::{By, PrivacyAlert};
use crate::whose::canonical;
use crate::Privacy;

/// How the account's own address is marked in `known_as`.
pub(crate) const OWN: &str = "account";
/// An approval covers a concern only if whoever gave it could have seen it.
const SEEN: Duration = Duration::minutes(1);
/// An address given up this lately is warned too.
const REPLACED: Duration = Duration::days(30);

/// What a deletion would do. It cannot be printed.
pub struct DeletionPlan {
    /// Send both with [`Privacy::approve`].
    pub version: i32,
    pub read_at: DateTime<Utc>,
    pub classes: Vec<PlannedClass>,
    /// Why a person must approve, whatever the setting.
    pub concerns: Vec<Concern>,
    /// Addresses on their rows that nobody has said are theirs. One may be a typing
    /// mistake that belongs to a stranger.
    pub other_addresses: Vec<String>,
    /// Columns where someone else's words may be about them. Nothing finds those.
    pub look_in: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedClass {
    pub class: &'static str,
    pub on_delete: OnDelete,
    pub rows: i64,
    /// Rows with their address that name nobody. They stay, except that a message that
    /// still waits to be sent there is cancelled and cleared.
    pub nameless: i64,
    /// A hold keeps some of it, so all of it waits.
    pub held: bool,
}

/// A deletion whose row, and account, are locked.
#[derive(FromRow)]
pub(crate) struct Deletion {
    pub id: Uuid,
    pub state: RequestState,
    pub version: i32,
    pub person_id: Option<Uuid>,
    known_as: Option<Json<Vec<KnownAs>>>,
    pub rule: Option<String>,
    pub received_at: DateTime<Utc>,
    pub register_hash: Option<Vec<u8>>,
    pub approved_at: Option<DateTime<Utc>>,
    pub approved_by: Option<Uuid>,
    notice_ids: Option<Vec<Uuid>>,
    pub start_after: Option<DateTime<Utc>>,
    pub erasure_id: Option<Uuid>,
    pub logged_at: Option<DateTime<Utc>>,
    pub log_parts: i32,
    pub now: DateTime<Utc>,
    /// Null if there is no such account, or it is closed.
    #[sqlx(skip)]
    pub email: Option<String>,
}

impl Deletion {
    /// Lock the account, then the request.
    pub async fn lock(conn: &mut PgConnection, id: Uuid) -> PrivacyResult<Self> {
        let person: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT person_id FROM privacy.request WHERE id = $1 AND kind = 'deletion'",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let mut email = None;
        if let Some(person) = person.ok_or(PrivacyError::NotFound)? {
            if has_accounts(conn).await? {
                let live: Option<Option<String>> = sqlx::query_scalar(
                    "SELECT CASE WHEN status <> 'deleted' THEN email END FROM auth.users
                     WHERE id = $1 FOR NO KEY UPDATE",
                )
                .bind(person)
                .fetch_optional(&mut *conn)
                .await?;
                email = live.flatten();
            }
        }
        let mut found = Self::lock_request(conn, id).await?;
        found.email = email;
        Ok(found)
    }

    /// Only the request.
    pub async fn lock_request(conn: &mut PgConnection, id: Uuid) -> PrivacyResult<Self> {
        let found = sqlx::query_as(
            "SELECT id, state, version, person_id, known_as, rule, received_at, register_hash,
                 approved_at, approved_by, notice_ids, start_after, erasure_id, logged_at,
                 log_parts, clock_timestamp() AS now
             FROM privacy.request WHERE id = $1 AND kind = 'deletion' FOR UPDATE",
        );
        let found = found.bind(id).fetch_optional(conn).await?;
        found.ok_or(PrivacyError::NotFound)
    }

    pub fn is_started(&self) -> bool {
        matches!(self.state, RequestState::Running | RequestState::Held)
    }

    pub fn known_as(&self) -> &[KnownAs] {
        self.known_as.as_ref().map_or(&[], |known| &known.0)
    }

    pub fn leaving(&self, restoring: bool) -> Leaving {
        Leaving {
            request: self.id,
            person: self.person_id,
            known_as: self.known_as().to_vec(),
            restoring,
            erasure: self.erasure_id.unwrap_or_default(),
        }
    }

    /// The account's address when the warning went out.
    fn warned_address(&self) -> Option<&str> {
        let own = self.known_as().iter().find(|one| is_own(one));
        own.map(|one| one.value.as_str())
    }

    /// Is the account live, with the address the warning went to?
    pub fn is_same_address(&self) -> bool {
        match (self.warned_address(), &self.email) {
            (Some(warned), Some(email)) => warned.eq_ignore_ascii_case(email),
            _ => false,
        }
    }

    pub fn proved_addresses(&self) -> Vec<String> {
        { self.known_as().iter() }
            .filter(|one| one.kind == KnownAsKind::Address && one.is_proved())
            .map(|one| one.value.clone())
            .collect()
    }

    /// What a plan counts: `known_as`, plus the account's present address with no dates so
    /// unnamed rows under it are counted without treating them as theirs.
    fn known_for_plan(&self) -> Vec<KnownAs> {
        let mut known_as = self.known_as().to_vec();
        if let Some(email) = &self.email {
            known_as.retain(|one| !is_own(one));
            known_as.push(KnownAs::new(KnownAsKind::Address, email));
        }
        known_as
    }
}

pub(crate) fn is_own(one: &KnownAs) -> bool {
    one.kind == KnownAsKind::Address && one.how.as_deref() == Some(OWN)
}

/// What became of the warnings.
pub(crate) enum Warned {
    /// None were sent, or one is still on its way.
    NotYet,
    /// The provider had accepted all of them by then.
    At(DateTime<Utc>),
    /// One did not get there, or there was nobody to send it to.
    Not { since: DateTime<Utc> },
}

impl Privacy {
    /// What deleting them would do to each class. Whoever approves needs to have seen it.
    /// It is audited.
    ///
    /// # Errors
    ///
    /// There is no such deletion waiting, or [`allow_deletions`](Self::allow_deletions) was
    /// not called.
    pub async fn plan(&self, request: Uuid, by: Uuid) -> PrivacyResult<DeletionPlan> {
        let settings = self.deletions()?;
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        if !self.register().differs(&mut tx).await?.is_empty() {
            return Err(PrivacyError::Paused);
        }
        let deletion = Deletion::lock(&mut tx, request).await?;
        if !matches!(
            deletion.state,
            RequestState::Checked | RequestState::Approved
        ) {
            return Err(PrivacyError::NotFound);
        }
        let catalog = Catalog::read(&mut tx).await?;
        let known_as = deletion.known_for_plan();
        let mut classes = Vec::new();
        for class in self.register().classes() {
            if class.name.starts_with("privacy.") {
                continue;
            }
            let rows = Rows::new(self.register(), &catalog, class);
            let whose = (request, deletion.person_id);
            let whom = rows.whom(&mut tx, whose, &known_as).await?;
            let held = self.held(&mut tx, class).await?;
            let outside = class.tables.is_empty() && held.keeps(deletion.person_id);
            classes.push(PlannedClass {
                class: class.name,
                on_delete: class.on_delete,
                rows: rows.count_theirs(&mut tx, &whom).await?.values().sum(),
                nameless: rows.count_nameless(&mut tx, &whom).await?,
                held: outside || rows.any_held(&mut tx, &whom, &held).await?,
            });
        }
        let concerns = self.concerns(&mut tx, settings, &deletion).await?;
        let mut other_addresses = BTreeSet::new();
        if let Some(person) = deletion.person_id {
            for part in &settings.parts {
                other_addresses.extend(call(part.addresses(&mut tx, person)).await?);
            }
        }
        let own = deletion.email.iter().cloned();
        let known = own.chain(deletion.proved_addresses());
        let known: Vec<String> = known.map(|own| canonical(&own)).collect();
        other_addresses.retain(|one| !known.contains(&canonical(one)));
        let look_in = { self.register().entries().iter() }
            .flat_map(|entry| {
                let texts = entry
                    .columns
                    .iter()
                    .filter(|(_, c)| c.kind == Kind::OthersText);
                texts.map(|(_, column)| format!("{}.{}", entry.table.name, column.name))
            })
            .collect::<BTreeSet<_>>();
        let mut version = deletion.version;
        if deletion.state == RequestState::Checked {
            // A plan that someone else read under other rules must not pass for this one.
            version = sqlx::query_scalar(
                "UPDATE privacy.request SET register_hash = $2, version = version
                     + CASE WHEN register_hash <> $2 THEN 1 ELSE 0 END
                 WHERE id = $1 RETURNING version",
            )
            .bind(request)
            .bind(self.register().deletion_rules())
            .fetch_one(&mut *tx)
            .await?;
        }
        self.tell(&mut tx, by.into(), "plan_opened", request, json!({}))
            .await?;
        tx.commit().await?;
        Ok(DeletionPlan {
            version,
            read_at: deletion.now,
            classes,
            concerns,
            other_addresses: other_addresses.into_iter().collect(),
            look_in: look_in.into_iter().collect(),
        })
    }

    /// Allow a deletion, and send the warning unless it went before. Nothing is deleted
    /// until the cooling-off is over. Repeating it changes nothing.
    ///
    /// If there is nobody to warn, the request stays `checked`. Approve it again to go
    /// ahead without.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::LookAgain`] if nobody has seen the [`plan`](Self::plan), or a rule
    /// changed since, or a [`Concern`] is not a minute older than the plan, which was read at
    /// `read_at`. [`PrivacyError::Stale`], or [`PrivacyError::PersonGone`].
    pub async fn approve(
        &self,
        request: Uuid,
        version: i32,
        read_at: DateTime<Utc>,
        by: Uuid,
    ) -> PrivacyResult<RequestStatus> {
        let settings = self.deletions()?;
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let deletion = Deletion::lock(&mut tx, request).await?;
        if deletion.state == RequestState::Received {
            return Err(PrivacyError::Invalid("nobody has checked who asked"));
        }
        if deletion.state == RequestState::Checked {
            if deletion.version != version {
                return Err(PrivacyError::Stale);
            }
            let concerns = self.concerns(&mut tx, settings, &deletion).await?;
            let is_new = |concern: &Concern| concern.since > read_at.min(deletion.now) - SEEN;
            if deletion.register_hash != Some(self.register().deletion_rules())
                || concerns.iter().any(is_new)
            {
                return Err(PrivacyError::LookAgain);
            }
            self.approve_locked(&mut tx, settings, &deletion, Some(by))
                .await?;
        }
        let status = status(&mut tx, request).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Approve a checked deletion if the product needs nobody to and nothing is of concern.
    /// Otherwise say that it waits for someone.
    pub(crate) async fn approve_alone(&self, request: Uuid) -> PrivacyResult<()> {
        let settings = self.deletions()?;
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let deletion = Deletion::lock(&mut tx, request).await?;
        if deletion.state != RequestState::Checked {
            return Ok(());
        }
        if !self.is_still_due(&mut tx, settings, &deletion).await? {
            self.close_not_due(&mut tx, request).await?;
            tx.commit().await?;
            return Ok(());
        }
        let alone = settings.approval == Approval::Nobody
            && self
                .concerns(&mut tx, settings, &deletion)
                .await?
                .is_empty();
        if !alone {
            self.alert(PrivacyAlert::ApprovalNeeded(request));
            return Ok(());
        }
        self.approve_locked(&mut tx, settings, &deletion, None)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn approve_locked(
        &self,
        conn: &mut PgConnection,
        settings: &DeletionSettings,
        deletion: &Deletion,
        by: Option<Uuid>,
    ) -> PrivacyResult<()> {
        let mut known_as = deletion.known_as().to_vec();
        let mut to = deletion.proved_addresses();
        // A new address starts the warning and the wait again.
        let mut notices = deletion.notice_ids.clone();
        if let Some(person) = deletion.person_id {
            let email = deletion.email.as_ref().ok_or(PrivacyError::PersonGone)?;
            if !deletion.is_same_address() {
                notices = None;
            }
            known_as.retain(|one| !is_own(one));
            known_as.push(KnownAs {
                proved_at: Some(deletion.now),
                how: Some(OWN.to_owned()),
                ..KnownAs::new(KnownAsKind::Address, email)
            });
            if notices.is_none() {
                let since = deletion.now - REPLACED;
                let given_up = settings.product.replaced_addresses(conn, person, since);
                to = ask_product("no_addresses", given_up).await?;
                to.insert(0, email.clone());
            }
        }
        let is_first = notices.is_none();
        let notices = match notices {
            Some(sent) => sent,
            None => {
                let mut seen = BTreeSet::new();
                to.retain(|address| seen.insert(address.to_lowercase()));
                let warning = Warning {
                    request: deletion.id,
                    version: deletion.version,
                    person: deletion.person_id,
                    to,
                    cooling_off_days: settings.cooling_off_days,
                };
                let sent = ask_product("not_warned", settings.product.warn(conn, warning));
                let mut sent = sent.await.map_err(|_| PrivacyError::NotTold)?;
                sent.sort_unstable();
                sent.dedup();
                // Or nobody would ever learn that one did not get there.
                if count_messages(conn, &sent).await? != sent.len() {
                    return Err(PrivacyError::NotTold);
                }
                sent
            }
        };
        // Someone must know that, and say so once they have seen the plan.
        let approved = !(is_first && notices.is_empty());
        sqlx::query(
            "UPDATE privacy.request SET known_as = $2, notice_ids = $3, register_hash = $4,
                 start_after = CASE WHEN $5 THEN NULL ELSE start_after END,
                 state = CASE WHEN $6 THEN 'approved' ELSE state END,
                 approved_at = CASE WHEN $6 THEN now() END, approved_by = CASE WHEN $6 THEN $7 END,
                 version = version + 1 WHERE id = $1",
        )
        .bind(deletion.id)
        .bind((!known_as.is_empty()).then_some(Json(known_as)))
        .bind(&notices)
        .bind((approved || by.is_some()).then(|| self.register().deletion_rules()))
        .bind(is_first)
        .bind(approved)
        .bind(by)
        .execute(&mut *conn)
        .await?;
        if !approved {
            self.alert(PrivacyAlert::ApprovalNeeded(deletion.id));
        }
        let action = if approved {
            "deletion_approved"
        } else {
            "nobody_warned"
        };
        let details = json!({ "warnings": notices.len() });
        let by = by.map_or(By::App, By::Staff);
        self.tell(conn, by, action, deletion.id, details).await
    }

    /// Change which addresses and old IDs count as theirs, before a deletion starts. It
    /// must then be approved again.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::Stale`], [`PrivacyError::Started`], or something is missing.
    pub async fn change_known_as(
        &self,
        request: Uuid,
        version: i32,
        by: Uuid,
        known_as: Vec<KnownAs>,
    ) -> PrivacyResult<RequestStatus> {
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let deletion = Deletion::lock(&mut tx, request).await?;
        if deletion.version != version {
            return Err(PrivacyError::Stale);
        }
        if !matches!(
            deletion.state,
            RequestState::Checked | RequestState::Approved
        ) {
            return Err(PrivacyError::Started);
        }
        let known_as = { known_as.into_iter() }
            .filter(|one| !is_own(one))
            .collect();
        let mut new = tidy(known_as, deletion.now)?;
        new.extend(
            deletion
                .known_as()
                .iter()
                .filter(|one| is_own(one))
                .cloned(),
        );
        if deletion.person_id.is_none() && !new.iter().any(KnownAs::is_proved) {
            return Err(PrivacyError::Invalid("no address or old ID is proved"));
        }
        sqlx::query("UPDATE privacy.request SET known_as = $2 WHERE id = $1")
            .bind(request)
            .bind((!new.is_empty()).then_some(Json(new)))
            .execute(&mut *tx)
            .await?;
        // With no account, these are who was warned.
        let warn_again = deletion.person_id.is_none();
        self.send_back(&mut tx, request, by.into(), "known_as", warn_again)
            .await?;
        let status = status(&mut tx, request).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Back to `checked`, for a new plan and approval.
    pub(crate) async fn send_back(
        &self,
        conn: &mut PgConnection,
        request: Uuid,
        by: By,
        why: &str,
        warn_again: bool,
    ) -> PrivacyResult<()> {
        sqlx::query(
            "UPDATE privacy.request SET state = 'checked', approved_at = NULL, approved_by = NULL,
                 register_hash = NULL, version = version + 1,
                 notice_ids = CASE WHEN $2 THEN NULL ELSE notice_ids END,
                 start_after = CASE WHEN $2 THEN NULL ELSE start_after END
             WHERE id = $1",
        )
        .bind(request)
        .bind(warn_again)
        .execute(&mut *conn)
        .await?;
        self.tell(conn, by, "approval_ended", request, json!({ "why": why }))
            .await
    }

    /// Everything that a person must look at.
    pub(crate) async fn concerns(
        &self,
        conn: &mut PgConnection,
        settings: &DeletionSettings,
        deletion: &Deletion,
    ) -> PrivacyResult<Vec<Concern>> {
        let who = deletion.leaving(false);
        let mut concerns = Vec::new();
        for part in &settings.parts {
            concerns.extend(call(part.concerns(conn, &who)).await?);
        }
        if let Warned::Not { since } = warned(conn, deletion).await? {
            let code = "not_warned";
            concerns.push(Concern { code, since });
        }
        Ok(concerns)
    }

    /// Did an approval see all of these? Nobody's covers none.
    pub(crate) fn covers(deletion: &Deletion, concerns: &[Concern]) -> bool {
        let seen = deletion.approved_by.and(deletion.approved_at);
        let seen = seen.map(|at| at - SEEN);
        { concerns.iter() }.all(|concern| seen.is_some_and(|seen| concern.since <= seen))
    }

    /// When the cooling-off ends. None while a warning is on its way.
    pub(crate) async fn cooling_off_ends(
        conn: &mut PgConnection,
        settings: &DeletionSettings,
        deletion: &Deletion,
    ) -> PrivacyResult<Option<DateTime<Utc>>> {
        let (wait, saved) = (settings.cooling_off(), deletion.start_after);
        Ok(match warned(conn, deletion).await? {
            Warned::NotYet => None,
            Warned::At(at) => Some(saved.unwrap_or(at + wait)),
            // From the approval that saw it, and not again from each later one.
            Warned::Not { since } => saved
                .filter(|saved| *saved - wait >= since)
                .or(deletion.approved_at.map(|at| at + wait)),
        })
    }
}

async fn count_messages(conn: &mut PgConnection, ids: &[Uuid]) -> PrivacyResult<usize> {
    if ids.is_empty() || !has_messages(conn).await? {
        return Ok(0);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM delivery.message WHERE id = ANY ($1)")
            .bind(ids)
            .fetch_one(conn)
            .await?;
    Ok(usize::try_from(count).unwrap_or(0))
}

async fn has_messages(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT to_regclass('delivery.message') IS NOT NULL")
        .fetch_one(conn)
        .await
}

async fn warned(conn: &mut PgConnection, deletion: &Deletion) -> PrivacyResult<Warned> {
    // Whoever approved it had been told already.
    let nobody = Warned::Not {
        since: DateTime::UNIX_EPOCH,
    };
    let Some(notices) = &deletion.notice_ids else {
        return Ok(Warned::NotYet);
    };
    if notices.is_empty() || !has_messages(conn).await? {
        return Ok(nobody);
    }
    let (found, waiting, accepted, failed): (
        i64,
        i64,
        Option<DateTime<Utc>>,
        Option<DateTime<Utc>>,
    ) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE status IN ('queued', 'sending')),
             max(coalesce((SELECT min(a.finished_at) FROM delivery.attempt a
                     WHERE a.message_id = m.id AND a.outcome = 'accepted'), status_at))
                 FILTER (WHERE status IN ('sent', 'delivered', 'complained')),
             max(status_at) FILTER (WHERE status NOT IN
                 ('queued', 'sending', 'sent', 'delivered', 'complained'))
         FROM delivery.message m WHERE id = ANY ($1)",
    )
    .bind(notices)
    .fetch_one(conn)
    .await?;
    let all_there = usize::try_from(found).is_ok_and(|found| found == notices.len());
    Ok(match (failed, accepted) {
        (Some(since), _) => Warned::Not { since },
        _ if waiting > 0 => Warned::NotYet,
        (None, Some(at)) if all_there => Warned::At(at),
        // The rows were cleaned up since, and the time is saved.
        _ => deletion.start_after.map_or(nobody, Warned::At),
    })
}
