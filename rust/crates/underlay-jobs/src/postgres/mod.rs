//! PostgreSQL adapter for Underlay jobs.
//!
//! This module owns the SQLx-backed repositories, LISTEN/NOTIFY support,
//! outbox processing, scheduled task runtime, maintenance task handlers, and
//! Postgres migration SQL for the core `underlay-jobs` contract.

mod postgres_dead_letters;
mod postgres_rows;
mod postgres_scheduled;
mod repository;
mod runner_ext;
mod scheduler;

pub mod outbox;
pub mod tasks;

#[cfg(test)]
#[path = "tests/integration.rs"]
mod integration;

pub use outbox::{DOMAIN_EVENT_NOTIFY_SQL, DOMAIN_EVENT_RETRIES_SQL};
pub use postgres_dead_letters::PgDeadLetterRepository;
pub use postgres_scheduled::{PgJobNotifier, ScheduledTaskRepository, JOB_NOTIFY_CHANNEL};
pub use repository::{JobRepository, RepoError};
pub use runner_ext::{PostgresJobRunnerExt, PostgresJobRunnerShutdownExt};
pub use scheduler::Scheduler;

/// SQL schema for job tables.
///
/// Copy the SQL into the application's migrations or include it directly.
pub const JOB_TABLES_SQL: &str = include_str!("../../migrations/0001_create_job_tables.sql");

/// SQL for LISTEN/NOTIFY trigger.
///
/// This migration adds efficient job notification support. See the
/// `PgJobNotifier` type for usage details.
pub const JOB_NOTIFY_SQL: &str = include_str!("../../migrations/0002_add_job_notify.sql");

/// SQL for dead-letter persistence.
///
/// This migration adds `platform.job_dead_letter` for failed job inspection and retry.
pub const JOB_DEAD_LETTERS_SQL: &str =
    include_str!("../../migrations/0004_add_job_dead_letters.sql");

/// SQL for durable timed-shutdown outcome resolution tables.
///
/// Adds `platform.job_outcome_resolution` and
/// `platform.domain_event_completion` for bounded settlement fallback.
pub const SHUTDOWN_RESOLUTION_SQL: &str =
    include_str!("../../migrations/0005_add_shutdown_resolution.sql");

/// SQL linking jobs to the scheduled task that created them.
///
/// Required by [`JobRepository`] and [`Scheduler`]. Adds
/// `platform.job.scheduled_task_id` and `platform.scheduled_task.retired_at`.
pub const JOB_SCHEDULED_TASK_SQL: &str =
    include_str!("../../migrations/0006_add_job_scheduled_task.sql");
