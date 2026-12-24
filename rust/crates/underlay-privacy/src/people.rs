//! Deleting whole people because their time is up, and the empty rows they leave.

use serde_json::json;
use sqlx::{AssertSqlSafe, PgConnection};
use underlay_auth::accounts::remove_shell;
use uuid::Uuid;

use crate::approve::Deletion;
use crate::catalog::Catalog;
use crate::class::{Class, Limit, OnDelete};
use crate::deletion::{DeletionSettings, PeopleRule};
use crate::error::{PrivacyError, PrivacyResult};
use crate::holds::{has_accounts, lock_live_account};
use crate::rows::{quote, OldRows, Rows};
use crate::start::{By, PrivacyAlert};
use crate::timed::{begin_run, cutoff, finish, note_deleted, unfinished, Begun, NewRun};
use crate::whose::Whom;
use crate::Privacy;

/// How many empty accounts one run looks at. Chosen at random, so that those that must
/// stay keep out no other.
const SHELLS: i64 = 200;

impl PeopleRule {
    /// The exact rule, to tell whether a run was for this one.
    fn text(&self) -> String {
        format!("{:?}; {}", self.after, self.due)
    }

    /// Live accounts that are due before `$1`, except those with a deletion under way.
    /// `also` narrows it.
    fn due_before(&self, also: &str) -> String {
        format!(
            "SELECT u.id FROM ({}
) AS due JOIN auth.users u ON u.id = due.person_id
             WHERE u.status <> 'deleted' {also}
             GROUP BY u.id HAVING greatest(max(due.left_at),
                 (SELECT max(greatest(s.created_at, s.last_used_at)) FROM auth.session s
                     WHERE s.user_id = u.id),
                 (SELECT max(r.closed_at) FROM privacy.request r
                     WHERE r.person_id = u.id AND r.kind = 'deletion')) < $1
                 AND bool_and(due.left_at IS NOT NULL)",
            self.due
        )
    }
}

impl Privacy {
    /// Ask to delete each person a rule says is due, then remove empty accounts.
    pub(crate) async fn run_people(&self) -> PrivacyResult<()> {
        let Ok(settings) = self.deletions() else {
            return Ok(());
        };
        if !has_accounts(&mut *self.pool().acquire().await?).await? {
            return Ok(());
        }
        for rule in &settings.people {
            if let Err(error) = self.run_rule(rule).await {
                tracing::warn!(rule = rule.name, %error, "a rule about people failed");
                self.alert(PrivacyAlert::RunFailed { class: rule.name });
            }
        }
        self.remove_shells().await
    }

    async fn run_rule(&self, rule: &PeopleRule) -> PrivacyResult<()> {
        let text = rule.text();
        let mut tx = self.begin_quick().await?;
        self.check_may_delete(&mut tx).await?;
        if let Begun::New {
            confirmed,
            last_rule,
            ..
        } = begin_run(&mut tx, rule.name, &text).await?
        {
            let cutoff = match confirmed {
                Some((_, cutoff)) => cutoff,
                None => cutoff(&mut tx, Limit::After(rule.after)).await?,
            };
            let sql = format!(
                "SELECT (SELECT count(*) FROM auth.users WHERE status <> 'deleted'), count(*)
                 FROM ({}) AS found WHERE NOT EXISTS (SELECT FROM privacy.request r
                     WHERE r.person_id = found.id AND r.kind = 'deletion' AND closed_at IS NULL)",
                rule.due_before("")
            );
            let (total, found): (i64, i64) = sqlx::query_as(AssertSqlSafe(sql))
                .bind(cutoff)
                .fetch_one(&mut *tx)
                .await?;
            let new = NewRun {
                class: rule.name,
                rule: &text,
                cutoff,
                confirmed: confirmed.map(|(run, _)| run),
                is_new_rule: last_rule.as_deref() != Some(&text),
            };
            let count = OldRows {
                total,
                found,
                ..OldRows::default()
            };
            let may_ask = self.save_run(&mut tx, &new, count).await?;
            tx.commit().await?;
            if !may_ask {
                return Ok(());
            }
        } else {
            tx.rollback().await?;
        }
        let run = unfinished(&mut *self.pool().acquire().await?, rule.name).await?;
        let Some(run) = run else { return Ok(()) };
        let sql = format!(
            "SELECT id FROM ({}) AS found ORDER BY id",
            rule.due_before("")
        );
        let due: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(run.cutoff)
            .fetch_all(self.pool())
            .await?;
        for person in due {
            if !self.ask_by_rule(rule, person).await? {
                break;
            }
        }
        finish(&mut *self.pool().acquire().await?, run.id, "done").await?;
        Ok(())
    }

    /// Ask for one person, unless they came back since. False once the run may ask for no
    /// more.
    async fn ask_by_rule(&self, rule: &PeopleRule, person: Uuid) -> PrivacyResult<bool> {
        let mut tx = self.begin_quick().await?;
        if !lock_live_account(&mut tx, person).await? {
            return Ok(true);
        }
        let run = unfinished(&mut tx, rule.name).await?;
        let Some(run) = run.filter(|run| run.deleted < run.planned) else {
            return Ok(false);
        };
        let sql = format!(
            "SELECT EXISTS ({}) AND NOT EXISTS (SELECT FROM privacy.request
                 WHERE person_id = $2 AND kind = 'deletion' AND closed_at IS NULL)",
            rule.due_before("AND u.id = $2")
        );
        let due: bool = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(run.cutoff)
            .bind(person)
            .fetch_one(&mut *tx)
            .await?;
        if !due {
            return Ok(true);
        }
        let request: Uuid = sqlx::query_scalar(
            "INSERT INTO privacy.request (kind, person_id, asked_by, rule, state, received_at,
                 due_at, checked_at, check_method)
             VALUES ('deletion', $1, 'schedule', $2, 'checked', now(),
                 now() + make_interval(days => $3), now(), 'rule') RETURNING id",
        )
        .bind(person)
        .bind(rule.name)
        .bind(self.settings().exports.reply_days())
        .fetch_one(&mut *tx)
        .await?;
        note_deleted(&mut tx, run.id, 1).await?;
        let details = json!({ "kind": "deletion", "rule": rule.name });
        self.tell(&mut tx, By::App, "request_received", request, details)
            .await?;
        Self::queue_deletion(&mut tx, request).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Does the rule that asked still say so, and have they not signed in since? True for a
    /// request that no rule made. The account is locked.
    pub(crate) async fn is_still_due(
        &self,
        conn: &mut PgConnection,
        settings: &DeletionSettings,
        deletion: &Deletion,
    ) -> PrivacyResult<bool> {
        let Some(name) = &deletion.rule else {
            return Ok(true);
        };
        let Some(rule) = settings.rule(name) else {
            return Ok(false);
        };
        // Renewing a session locks only that session, and may be under way.
        sqlx::query("SELECT FROM auth.session WHERE user_id = $1 ORDER BY id FOR UPDATE")
            .bind(deletion.person_id)
            .execute(&mut *conn)
            .await?;
        let cutoff = cutoff(conn, Limit::After(rule.after)).await?;
        let sql = format!(
            "SELECT EXISTS ({}) AND NOT EXISTS (SELECT FROM auth.session
                 WHERE user_id = $2 AND greatest(created_at, last_used_at) >= $3)",
            rule.due_before("AND u.id = $2")
        );
        Ok(sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(cutoff)
            .bind(deletion.person_id)
            .bind(deletion.received_at)
            .fetch_one(conn)
            .await?)
    }

    /// Delete the empty rows of deleted accounts, once no class has a row for them.
    async fn remove_shells(&self) -> PrivacyResult<()> {
        if self.register().class("auth.account").is_none() {
            return Ok(());
        }
        let shells: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM auth.users WHERE status = 'deleted'
                 AND email = 'deleted-' || id || '@deleted.invalid' ORDER BY random() LIMIT $1",
        )
        .bind(SHELLS)
        .fetch_all(self.pool())
        .await?;
        let catalog = Catalog::read(&mut *self.pool().acquire().await?).await?;
        for shell in shells {
            if let Err(error) = self.remove_one_shell(shell, &catalog).await {
                tracing::warn!(%error, "an empty account was not removed");
            }
        }
        Ok(())
    }

    async fn remove_one_shell(&self, person: Uuid, catalog: &Catalog) -> PrivacyResult<()> {
        let mut tx = self.begin_quick().await?;
        sqlx::query("SELECT FROM auth.users WHERE id = $1 FOR UPDATE")
            .bind(person)
            .execute(&mut *tx)
            .await?;
        let whom = Whom::new(Uuid::nil(), Some(person), &[]);
        for class in self.register().classes() {
            let rows = Rows::new(self.register(), catalog, class);
            if class.name == "auth.account" {
                let held = self.held(&mut tx, class).await?;
                if rows.any_held(&mut tx, &whom, &held).await? {
                    return Ok(());
                }
                continue;
            }
            if keeps_part_of(&mut tx, class, person).await? {
                return Ok(());
            }
            let found = rows.count_theirs(&mut tx, &whom).await?;
            // Any other column on the account's row goes with it.
            if found.keys().any(|table| table != "auth.users") {
                return Ok(());
            }
        }
        let removed = remove_shell(&mut tx, person.into()).await;
        removed.map_err(|_| PrivacyError::Part("shell_not_removed"))?;
        tx.commit().await?;
        Ok(())
    }
}

/// Does a kept class still have something on the account's own row?
async fn keeps_part_of(
    conn: &mut PgConnection,
    class: &Class,
    person: Uuid,
) -> Result<bool, sqlx::Error> {
    let is_kept = matches!(class.on_delete, OnDelete::Keep { .. });
    let kept: Vec<String> = { class.tables.iter() }
        .filter(|table| is_kept && table.name == "auth.users")
        .flat_map(|table| &table.columns)
        .map(|column| format!("{} IS NOT NULL", quote(column.name)))
        .collect();
    if kept.is_empty() {
        return Ok(false);
    }
    let sql = format!(
        "SELECT EXISTS (SELECT FROM auth.users WHERE id = $1 AND ({}))",
        kept.join(" OR ")
    );
    let found = sqlx::query_scalar(AssertSqlSafe(sql)).bind(person);
    found.fetch_one(conn).await
}
