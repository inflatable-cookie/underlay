use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgPool;
use tracing::{info, instrument};
use underlay_auth::accounts::settle_ended_sessions;

use crate::{Job, JobConfig, JobHandler, JobHandlerError};

const BATCH: u32 = 1000;

/// Mark sessions that are over as ended, in both `is_active` and `status`.
///
/// Every flow already refuses such a session. This keeps right any code that
/// counts or lists sessions by those columns alone. It deletes nothing:
/// [`PurgeSessionsJob`](super::PurgeSessionsJob) does that later.
///
/// Recommended schedule: every 15 minutes (`0 5/15 * * * *`)
#[derive(Debug, Clone)]
pub struct SettleSessionsJob {
    pool: PgPool,
    latest_end: Duration,
}

impl SettleSessionsJob {
    /// `latest_end` is for sessions that store none. Pass the
    /// `absolute_session_timeout` the app gives its session settings.
    pub fn new(pool: PgPool, latest_end: Duration) -> Self {
        Self { pool, latest_end }
    }
}

#[async_trait]
impl JobHandler for SettleSessionsJob {
    fn job_type(&self) -> &'static str {
        "settle_account_sessions"
    }

    fn config(&self) -> JobConfig {
        JobConfig::maintenance()
    }

    #[instrument(skip(self, _job), fields(job_type = "settle_account_sessions"))]
    async fn handle(&self, _job: Job) -> Result<(), JobHandlerError> {
        let mut settled = 0;
        loop {
            let batch = settle_ended_sessions(&self.pool, self.latest_end, BATCH)
                .await
                .map_err(|e| JobHandlerError::new(e.to_string()))?;
            settled += batch;
            if batch < u64::from(BATCH) {
                break;
            }
        }
        info!(settled, "Marked sessions that are over as ended");
        Ok(())
    }
}
