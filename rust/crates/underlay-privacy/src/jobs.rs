//! The jobs. A product registers all with its workers, and two with its scheduler.

use async_trait::async_trait;
use serde_json::json;
use sqlx::FromRow;
use underlay_db::DeleteRefused;
use underlay_jobs::{
    Job, JobConfig, JobHandler, JobHandlerError, JobRegistry, ScheduledTaskDefinition,
};
use uuid::Uuid;

use crate::build::{has_job, DELETION, EXPORT};
use crate::error::PrivacyResult;
use crate::requests::{Locked, RequestState};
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
        answer(self.0.build_export(request_of(&job)?).await)
    }
}

struct DeletePerson(Privacy);

#[async_trait]
impl JobHandler for DeletePerson {
    fn job_type(&self) -> &'static str {
        DELETION
    }

    async fn handle(&self, job: Job) -> Result<(), JobHandlerError> {
        answer(self.0.run_deletion(request_of(&job)?).await)
    }
}

fn request_of(job: &Job) -> Result<Uuid, JobHandlerError> {
    let request = job.payload["request"].as_str().map(Uuid::parse_str);
    match request {
        Some(Ok(request)) => Ok(request),
        _ => Err(JobHandlerError::permanent("the job names no request")),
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
        registry.register(DeletePerson(self.clone()));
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
        let log = self.check_log().await.map(|_| ());
        let requests = self.watch_requests().await;
        let deletions = self.watch_deletions().await;
        let files = self.remove_files().await;
        let running = self.check_running().await;
        holds
            .and(log)
            .and(requests)
            .and(deletions)
            .and(files)
            .and(running)
    }

    /// Move a deletion on as far as it goes now. Safe to repeat, and to run twice at once.
    pub(crate) async fn run_deletion(&self, request: Uuid) -> PrivacyResult<()> {
        if !self.allows_deletions() || !self.is_open_now().await? {
            return Ok(());
        }
        let state = self.request_status(request).await?.state;
        if state == RequestState::Checked {
            self.approve_alone(request).await?;
        }
        if matches!(state, RequestState::Checked | RequestState::Approved) {
            self.try_to_start(request).await?;
        }
        let state = self.request_status(request).await?.state;
        if matches!(state, RequestState::Running | RequestState::Held) {
            self.carry_on(request).await?;
        }
        Ok(())
    }

    pub(crate) async fn is_open_now(&self) -> PrivacyResult<bool> {
        let mut conn = self.pool().acquire().await?;
        match self.check_open(&mut conn).await {
            Ok(()) => Ok(true),
            Err(DeleteRefused::Restoring) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Log what is not logged yet, and make a job for each deletion that has work and no job.
    async fn watch_deletions(&self) -> PrivacyResult<()> {
        if !self.allows_deletions() || !self.is_open_now().await? {
            return Ok(());
        }
        let open: Vec<(Uuid, bool, bool)> = sqlx::query_as(
            "SELECT id, started_at IS NOT NULL AND logged_at IS NULL,
                 coalesce(started_at < now() - interval '10 minutes', FALSE)
             FROM privacy.request WHERE kind = 'deletion' AND closed_at IS NULL
                 AND state <> 'received' ORDER BY due_at, id",
        )
        .fetch_all(self.pool())
        .await?;
        let mut result = Ok(());
        for (request, unlogged, late) in open {
            if unlogged {
                let logged = self.log_start(request).await;
                if logged.is_err() && late {
                    self.alert(PrivacyAlert::StartNotLogged(request));
                }
                result = result.and(logged);
            }
            result = result.and(self.give_deletion_a_job(request).await);
        }
        result.and(self.forget_late().await)
    }

    async fn give_deletion_a_job(&self, request: Uuid) -> PrivacyResult<()> {
        let mut tx = self.begin_quick().await?;
        // Two watches at once would each make one.
        let locked = Locked::read(&mut tx, request).await?;
        if !locked.is_over() && !has_job(&mut tx, DELETION, request).await? {
            Self::queue_deletion(&mut tx, request).await?;
            tx.commit().await?;
        }
        Ok(())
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
