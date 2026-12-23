use std::{collections::HashSet, sync::Arc};

use async_trait::async_trait;
use sqlx::{PgConnection, PgPool};
use tracing::{info, instrument};
use underlay_auth::accounts::{security_changed, SessionEffect};
use underlay_core::{RawUuid, Uuid};

use crate::{Job, JobConfig, JobHandler, JobHandlerError};

const PAGE: i64 = 100;
const REASON: &str = "inactive_account_auto_suspend";

/// The newest sign of use still stored. Sessions and attempts are cleaned up in
/// time, so an account can look quieter than it was.
macro_rules! inactive {
    ($days:literal) => {
        concat!(
            "u.status = 'active' AND GREATEST(
                u.created_at,
                (SELECT max(s.last_used_at) FROM auth.session AS s WHERE s.user_id = u.id),
                (SELECT max(c.last_used_at) FROM auth.credential AS c WHERE c.user_id = u.id),
                (SELECT max(l.attempted_at) FROM auth.login_attempt AS l
                 WHERE l.user_id = u.id AND l.success)
            ) < now() - make_interval(days => ",
            $days,
            ")"
        )
    };
}

/// The product's say over which quiet accounts may be suspended.
#[async_trait]
pub trait InactiveAccountPolicy: Send + Sync + 'static {
    /// Return the accounts, out of `candidates`, that may be suspended.
    ///
    /// Underlay knows no roles, so leave out staff here. It also knows only the
    /// activity still stored: if the product keeps its own last-seen time, check
    /// it. An account support has just reactivated still looks quiet until someone
    /// signs in, so leave those out too. `conn` is the job's open transaction, with the candidates locked. Do
    /// not commit it or lock another account.
    async fn may_suspend(
        &self,
        conn: &mut PgConnection,
        candidates: &[Uuid],
    ) -> Result<Vec<Uuid>, JobHandlerError>;
}

/// Suspend accounts nobody has used for a long time, and end their sessions.
///
/// Defaults: 1095 days (3 years), and at most 500 accounts a run. The reason
/// stored is `inactive_account_auto_suspend`.
///
/// Recommended schedule: daily (`0 40 3 * * *`)
#[derive(Clone)]
pub struct SuspendInactiveAccountsJob {
    pool: PgPool,
    policy: Arc<dyn InactiveAccountPolicy>,
    inactivity_days: i32,
    batch_limit: usize,
}

impl SuspendInactiveAccountsJob {
    pub fn new(pool: PgPool, policy: Arc<dyn InactiveAccountPolicy>) -> Self {
        Self {
            pool,
            policy,
            inactivity_days: 1095,
            batch_limit: 500,
        }
    }

    pub fn with_inactivity_days(mut self, days: i32) -> Self {
        self.inactivity_days = days.max(1);
        self
    }

    pub fn with_batch_limit(mut self, batch_limit: usize) -> Self {
        self.batch_limit = batch_limit.max(1);
        self
    }

    /// Suspend what is allowed out of one page, in one transaction.
    async fn suspend_page(&self, page: &[RawUuid], limit: usize) -> Result<usize, JobHandlerError> {
        // Read Committed, so the second look sees a sign-in that finished while
        // this waited.
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(database)?;

        let locked: Vec<RawUuid> = sqlx::query_scalar(
            "SELECT id FROM auth.users WHERE id = ANY ($1) ORDER BY id FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(page)
        .fetch_all(&mut *tx)
        .await
        .map_err(database)?;
        let candidates: Vec<Uuid> = sqlx::query_scalar::<_, RawUuid>(concat!(
            "SELECT u.id FROM auth.users AS u WHERE u.id = ANY ($1) AND ",
            inactive!("$2"),
            " ORDER BY u.id"
        ))
        .bind(&locked)
        .bind(self.inactivity_days)
        .fetch_all(&mut *tx)
        .await
        .map_err(database)?
        .into_iter()
        .map(Uuid::from)
        .collect();
        if candidates.is_empty() {
            return Ok(0);
        }

        let allowed: HashSet<Uuid> = self
            .policy
            .may_suspend(&mut tx, &candidates)
            .await?
            .into_iter()
            .collect();
        let mut suspended = 0;
        for account in candidates
            .into_iter()
            .filter(|account| allowed.contains(account))
            .take(limit)
        {
            sqlx::query(
                "UPDATE auth.users \
                 SET status = 'suspended', suspension_reason = $2, updated_at = now() \
                 WHERE id = $1",
            )
            .bind(account.into_inner())
            .bind(REASON)
            .execute(&mut *tx)
            .await
            .map_err(database)?;
            security_changed(&mut tx, account, SessionEffect::EndAll { reason: REASON })
                .await
                .map_err(|e| JobHandlerError::new(format!("Could not end sessions: {e:?}")))?;
            suspended += 1;
        }

        tx.commit().await.map_err(database)?;
        Ok(suspended)
    }
}

#[async_trait]
impl JobHandler for SuspendInactiveAccountsJob {
    fn job_type(&self) -> &'static str {
        "suspend_quiet_accounts"
    }

    fn config(&self) -> JobConfig {
        JobConfig::maintenance()
    }

    #[instrument(skip(self, _job), fields(job_type = "suspend_quiet_accounts", inactivity_days = self.inactivity_days, batch_limit = self.batch_limit))]
    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        let mut suspended = 0;
        let mut after = RawUuid::nil();
        // Walk by ID, so accounts the product keeps never hold up the rest.
        while suspended < self.batch_limit {
            let page: Vec<RawUuid> = sqlx::query_scalar(concat!(
                "SELECT u.id FROM auth.users AS u WHERE u.id > $1 AND ",
                inactive!("$2"),
                " ORDER BY u.id LIMIT $3"
            ))
            .bind(after)
            .bind(self.inactivity_days)
            .bind(PAGE)
            .fetch_all(&self.pool)
            .await
            .map_err(database)?;
            let Some(last) = page.last() else { break };
            after = *last;
            suspended += self
                .suspend_page(&page, self.batch_limit - suspended)
                .await?;
        }

        info!(suspended, "Suspended inactive accounts");
        Ok(())
    }
}

fn database(error: sqlx::Error) -> JobHandlerError {
    JobHandlerError::new(format!("Database error: {error}"))
}
