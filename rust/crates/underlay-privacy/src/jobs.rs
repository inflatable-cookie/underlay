//! The jobs. A product registers all with its workers, and two with its scheduler.

use async_trait::async_trait;
use serde_json::json;
use sqlx::FromRow;
use underlay_jobs::{
    Job, JobConfig, JobHandler, JobHandlerError, JobRegistry, ScheduledTaskDefinition,
};
use uuid::Uuid;

use crate::build::EXPORT;
use crate::error::PrivacyResult;
use crate::start::PrivacyAlert;
use crate::Privacy;

const WATCH: &str = "privacy.watch";
const SCHEDULE: &str = "privacy.schedule";

struct Watch(Privacy);

#[async_trait]
impl JobHandler for Watch {
    fn job_type(&self) -> &'static str {
        WATCH
    }

    async fn handle(&self, _: Job) -> Result<(), JobHandlerError> {
        answer(self.0.watch().await)
    }
}

struct Schedule(Privacy);

#[async_trait]
impl JobHandler for Schedule {
    fn job_type(&self) -> &'static str {
        SCHEDULE
    }

    async fn handle(&self, _: Job) -> Result<(), JobHandlerError> {
        answer(self.0.run_schedule().await)
    }
}

struct BuildExport(Privacy);

#[async_trait]
impl JobHandler for BuildExport {
    fn job_type(&self) -> &'static str {
        EXPORT
    }

    async fn handle(&self, job: Job) -> Result<(), JobHandlerError> {
        let request = job.payload["request"].as_str().map(Uuid::parse_str);
        let Some(Ok(request)) = request else {
            return Err(JobHandlerError::permanent("the job names no request"));
        };
        answer(self.0.build_export(request).await)
    }
}

fn answer(result: PrivacyResult<()>) -> Result<(), JobHandlerError> {
    result.map_err(|error| JobHandlerError::new(error.to_string()))
}

#[derive(FromRow)]
struct Watched {
    id: Uuid,
    unlogged: bool,
    late: bool,
    review_due: bool,
}

impl Privacy {
    pub fn register_jobs(&self, registry: &mut JobRegistry) {
        registry.register(Watch(self.clone()));
        registry.register(Schedule(self.clone()));
        registry.register(BuildExport(self.clone()));
    }

    /// Every 10 minutes. If it stops for 2 hours, deletes stop too. It must go on while
    /// the door is shut.
    pub fn watch_task() -> ScheduledTaskDefinition {
        task(WATCH, "0 */10 * * * *")
    }

    /// Every day at 3:30.
    pub fn schedule_task() -> ScheduledTaskDefinition {
        task(SCHEDULE, "0 30 3 * * *")
    }

    /// Log holds that are not logged yet, check the outside log, delete files no row
    /// names, look after requests, and alert about what is late.
    ///
    /// # Errors
    ///
    /// The first thing that failed. The rest was still tried.
    pub async fn watch(&self) -> PrivacyResult<()> {
        let holds = self.watch_holds().await;
        let log = self.check_log().await;
        let requests = self.watch_requests().await;
        let files = self.remove_files().await;
        let running = self.check_running().await;
        holds.and(log).and(requests).and(files).and(running)
    }

    async fn watch_holds(&self) -> PrivacyResult<()> {
        self.note_seen().await?;
        let holds: Vec<Watched> = sqlx::query_as(
            "SELECT id, logged_at IS NULL AS unlogged,
                 logged_at IS NULL AND placed_at < now() - interval '10 minutes' AS late,
                 review_on < current_date AS review_due
             FROM privacy.hold WHERE ended_at IS NULL
                 AND (logged_at IS NULL OR review_on < current_date)",
        )
        .fetch_all(self.pool())
        .await?;
        let mut result = Ok(());
        for hold in holds {
            if hold.review_due {
                self.alert(PrivacyAlert::HoldReviewDue(hold.id));
            }
            let logged = if hold.unlogged {
                self.log_hold(hold.id).await
            } else {
                Ok(())
            };
            if logged.is_err() && hold.late {
                self.alert(PrivacyAlert::HoldNotLogged(hold.id));
            }
            result = result.and(logged);
        }
        result
    }
}

fn task(name: &'static str, schedule: &'static str) -> ScheduledTaskDefinition {
    ScheduledTaskDefinition {
        name,
        job_type: name,
        schedule,
        payload: json!({}),
        config: JobConfig::default(),
    }
}
