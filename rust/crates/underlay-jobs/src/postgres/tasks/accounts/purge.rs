use async_trait::async_trait;
use sqlx::PgPool;
use tracing::{info, instrument};

use crate::{Job, JobConfig, JobHandler, JobHandlerError};

const BATCH: i64 = 1000;

/// Run `sql` until it finds less than a full batch. `$1` is the batch size and
/// `$2` the days to keep. Each run is its own transaction.
async fn purge(
    pool: &PgPool,
    sql: &'static str,
    retention_days: i32,
) -> Result<u64, JobHandlerError> {
    let mut deleted = 0;
    loop {
        let batch = sqlx::query(sql)
            .bind(BATCH)
            .bind(retention_days)
            .execute(pool)
            .await
            .map_err(|e| JobHandlerError::new(format!("Database error: {e}")))?
            .rows_affected();
        deleted += batch;
        if batch < BATCH.unsigned_abs() {
            return Ok(deleted);
        }
    }
}

/// Delete sessions from `auth.session` that can no longer be refreshed.
///
/// A session that was ended is kept until its refresh token would have expired,
/// so a late use of that token is still recognised.
///
/// Recommended schedule: every 15 minutes (`0 */15 * * * *`)
#[derive(Debug, Clone)]
pub struct PurgeSessionsJob {
    pool: PgPool,
    retention_days: i32,
}

impl PurgeSessionsJob {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            retention_days: 0,
        }
    }

    /// Keep them this many days after the refresh token expires. Default 0.
    pub fn with_retention_days(mut self, days: i32) -> Self {
        self.retention_days = days.max(0);
        self
    }
}

#[async_trait]
impl JobHandler for PurgeSessionsJob {
    fn job_type(&self) -> &'static str {
        "purge_account_sessions"
    }

    fn config(&self) -> JobConfig {
        JobConfig::maintenance()
    }

    #[instrument(skip(self, _job), fields(job_type = "purge_account_sessions"))]
    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        let deleted = purge(
            &self.pool,
            r#"
            WITH old AS (
                SELECT id FROM auth.session
                WHERE refresh_token_expires_at < now() - make_interval(days => $2)
                LIMIT $1 FOR UPDATE SKIP LOCKED
            )
            DELETE FROM auth.session AS s USING old WHERE s.id = old.id
            "#,
            self.retention_days,
        )
        .await?;
        info!(deleted, "Purged expired sessions");
        Ok(())
    }
}

/// Delete expired rows from `auth.state`.
///
/// Recommended schedule: hourly (`0 0 * * * *`)
#[derive(Debug, Clone)]
pub struct PurgeSignInStatesJob {
    pool: PgPool,
}

impl PurgeSignInStatesJob {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl JobHandler for PurgeSignInStatesJob {
    fn job_type(&self) -> &'static str {
        "purge_account_states"
    }

    fn config(&self) -> JobConfig {
        JobConfig::maintenance()
    }

    #[instrument(skip(self, _job), fields(job_type = "purge_account_states"))]
    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        let deleted = purge(
            &self.pool,
            r#"
            WITH old AS (
                SELECT id FROM auth.state
                WHERE expires_at < now() - make_interval(days => $2)
                LIMIT $1 FOR UPDATE SKIP LOCKED
            )
            DELETE FROM auth.state AS s USING old WHERE s.id = old.id
            "#,
            0,
        )
        .await?;
        info!(deleted, "Purged expired sign-in states");
        Ok(())
    }
}

/// Delete used and expired action proofs from `auth.verification_session`.
///
/// Recommended schedule: hourly (`0 15 * * * *`)
#[derive(Debug, Clone)]
pub struct PurgeActionProofsJob {
    pool: PgPool,
}

impl PurgeActionProofsJob {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl JobHandler for PurgeActionProofsJob {
    fn job_type(&self) -> &'static str {
        "purge_account_action_proofs"
    }

    fn config(&self) -> JobConfig {
        JobConfig::maintenance()
    }

    #[instrument(skip(self, _job), fields(job_type = "purge_account_action_proofs"))]
    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        let deleted = purge(
            &self.pool,
            r#"
            WITH old AS (
                SELECT id FROM auth.verification_session
                WHERE used_at IS NOT NULL
                   OR expires_at < now() - make_interval(days => $2)
                LIMIT $1 FOR UPDATE SKIP LOCKED
            )
            DELETE FROM auth.verification_session AS v USING old WHERE v.id = old.id
            "#,
            0,
        )
        .await?;
        info!(deleted, "Purged used and expired action proofs");
        Ok(())
    }
}

/// Delete rows from `auth.email_code` an hour after their code stopped working.
/// Until then a late guess is told that the code has expired.
///
/// Recommended schedule: hourly (`0 30 * * * *`)
#[derive(Debug, Clone)]
pub struct PurgeEmailCodesJob {
    pool: PgPool,
}

impl PurgeEmailCodesJob {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl JobHandler for PurgeEmailCodesJob {
    fn job_type(&self) -> &'static str {
        "purge_account_email_codes"
    }

    fn config(&self) -> JobConfig {
        JobConfig::maintenance()
    }

    #[instrument(skip(self, _job), fields(job_type = "purge_account_email_codes"))]
    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        let deleted = purge(
            &self.pool,
            r#"
            WITH old AS (
                SELECT id FROM auth.email_code
                WHERE expires_at < now() - make_interval(days => $2, hours => 1)
                LIMIT $1 FOR UPDATE SKIP LOCKED
            )
            DELETE FROM auth.email_code AS c USING old WHERE c.id = old.id
            "#,
            0,
        )
        .await?;
        info!(deleted, "Purged old emailed codes");
        Ok(())
    }
}

/// Delete counts from `auth.rate_limit_counters` that began over a day ago.
///
/// If the app keeps a limit in that table with a window longer than a day, keep the
/// rows for longer. Otherwise that limit starts again early.
///
/// Recommended schedule: hourly (`0 45 * * * *`)
#[derive(Debug, Clone)]
pub struct PurgeRateLimitCountersJob {
    pool: PgPool,
    retention_days: i32,
}

impl PurgeRateLimitCountersJob {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            retention_days: 1,
        }
    }

    pub fn with_retention_days(mut self, days: i32) -> Self {
        self.retention_days = days.max(1);
        self
    }
}

#[async_trait]
impl JobHandler for PurgeRateLimitCountersJob {
    fn job_type(&self) -> &'static str {
        "purge_account_rate_limit_counters"
    }

    fn config(&self) -> JobConfig {
        JobConfig::maintenance()
    }

    #[instrument(skip(self, _job), fields(job_type = "purge_account_rate_limit_counters", retention_days = self.retention_days))]
    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        let deleted = purge(
            &self.pool,
            r#"
            WITH old AS (
                SELECT key FROM auth.rate_limit_counters
                WHERE window_started_at < now() - make_interval(days => $2)
                LIMIT $1 FOR UPDATE SKIP LOCKED
            )
            DELETE FROM auth.rate_limit_counters AS r USING old WHERE r.key = old.key
            "#,
            self.retention_days,
        )
        .await?;
        info!(deleted, "Purged old rate limit counts");
        Ok(())
    }
}

/// Delete old rows from `auth.login_attempt`. Default retention: 30 days.
///
/// Recommended schedule: daily at 3 AM (`0 0 3 * * *`)
#[derive(Debug, Clone)]
pub struct PurgeLoginAttemptsJob {
    pool: PgPool,
    retention_days: i32,
}

impl PurgeLoginAttemptsJob {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            retention_days: 30,
        }
    }

    pub fn with_retention_days(mut self, days: i32) -> Self {
        self.retention_days = days.max(1);
        self
    }
}

#[async_trait]
impl JobHandler for PurgeLoginAttemptsJob {
    fn job_type(&self) -> &'static str {
        "purge_account_login_attempts"
    }

    fn config(&self) -> JobConfig {
        JobConfig::maintenance()
    }

    #[instrument(skip(self, _job), fields(job_type = "purge_account_login_attempts", retention_days = self.retention_days))]
    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        let deleted = purge(
            &self.pool,
            r#"
            WITH old AS (
                SELECT id FROM auth.login_attempt
                WHERE attempted_at < now() - make_interval(days => $2)
                LIMIT $1 FOR UPDATE SKIP LOCKED
            )
            DELETE FROM auth.login_attempt AS l USING old WHERE l.id = old.id
            "#,
            self.retention_days,
        )
        .await?;
        info!(deleted, "Purged old login attempts");
        Ok(())
    }
}
