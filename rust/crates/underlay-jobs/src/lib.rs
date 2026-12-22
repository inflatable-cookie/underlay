//! Background job queue system.
//!
//! This crate provides a flexible job queue system that can be used with any storage backend.
//!
//! # Features
//!
//! - Job types, handler trait, store trait, registry, runner, scheduler config,
//!   dead-letter contracts, and job event hooks.
//! - The `events` feature provides the domain event types, writer trait, and
//!   schema.
//! - The `postgres` feature adds PostgreSQL repositories, outbox processing,
//!   scheduled task runtime, and maintenance task helpers.
//!
//! # Quick Start
//!
//! ```ignore
//! use underlay_jobs::{JobRunner, JobRegistry, JobHandler, Job, JobHandlerError};
//!
//! struct MyJob;
//!
//! #[async_trait]
//! impl JobHandler for MyJob {
//!     fn job_type(&self) -> &'static str { "my_job" }
//!
//!     async fn handle(&self, job: Job) -> Result<(), JobHandlerError> {
//!         // Process the job...
//!         Ok(())
//!     }
//! }
//!
//! // Register handlers
//! let mut registry = JobRegistry::new();
//! registry.register(MyJob);
//!
//! // Create runner with your store implementation
//! let runner = JobRunner::new(store, registry);
//! runner.run_forever().await?;
//! ```
//!
//! # PostgreSQL Adapter
//!
//! Enable `postgres` for the concrete PostgreSQL-backed implementation:
//!
//! ```ignore
//! use underlay_jobs::postgres::{JobRepository, ScheduledTaskRepository};
//!
//! let job_repo = JobRepository::new(pool.clone());
//! let task_repo = ScheduledTaskRepository::new(pool);
//!
//! // Create a job
//! job_repo.create("my_job", json!({"key": "value"}), &JobConfig::default()).await?;
//! ```
//!
//! # Database Schema
//!
//! The `postgres` module exposes SQL migration constants. Copy the SQL into
//! the application's migrations or include it directly.

mod dead_letters;
#[cfg(feature = "events")]
pub mod events;
mod job_events;
#[cfg(feature = "postgres")]
pub mod postgres;
mod registry;
mod runner;
mod scheduler;
mod shutdown;
mod store;
pub mod types;

pub use crate::scheduler::{SchedulerConfig, DEFAULT_SCHEDULER_TICK_INTERVAL_SECS};

// Re-exports from types
pub use crate::dead_letters::DeadLetterStore;
pub use crate::job_events::{JobEvent, JobEventHub, JobEventSink};
pub use crate::types::{
    BackoffJitter, BackoffStrategy, DeadLetter, DeadLetterFilters, DeadLetterId, Job, JobConfig,
    JobErrorRecord, JobFailureOutcome, JobFilters, JobHandler, JobHandlerError, JobId, JobProgress,
    JobResult, JobStatus, ScheduledTask, ScheduledTaskDefinition, DEFAULT_BACKOFF_BASE_SECS,
    DEFAULT_BACKOFF_MAX_SECS, DEFAULT_LONG_RUNNING_TIMEOUT_SECS,
};

// Core exports
pub use crate::registry::JobRegistry;
pub use crate::runner::{JobRunner, JobRunnerConfig, JobRunnerShutdownError};
pub use crate::shutdown::{ShutdownController, ShutdownReceiver, ShutdownTiming};
pub use crate::store::{
    JobCompletionOutcome, JobFailureRecordOutcome, JobInterruptionOutcome, JobOutcomeResolution,
    JobStore,
};
