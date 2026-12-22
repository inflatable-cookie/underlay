//! PostgreSQL-backed job store implementation.

mod create;
mod failure;
mod job_store;
mod maintenance;
mod query;
mod status;

use sqlx::PgPool;
use thiserror::Error;

use crate::{JobEventHub, JobEventSink};
use underlay_core::Uuid;

pub(super) fn to_raw(id: Uuid) -> uuid::Uuid {
    id.0
}

/// Repository errors.
#[derive(Debug, Error)]
pub enum RepoError {
    #[error("Job not found: {0}")]
    NotFound(Uuid),
    #[error("Conflict: {0}")]
    Conflict(String),
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, RepoError>;

/// Repository for job operations.
pub struct JobRepository {
    pool: PgPool,
    events: JobEventHub,
    #[cfg(test)]
    shutdown_release_response_delay: std::sync::Mutex<Option<std::time::Duration>>,
    #[cfg(test)]
    shutdown_pre_release_commit_delay: std::sync::Mutex<Option<std::time::Duration>>,
    #[cfg(test)]
    shutdown_marker_commit_delay: std::sync::Mutex<Option<std::time::Duration>>,
    #[cfg(test)]
    heartbeat_call_delay: std::sync::Mutex<Option<std::time::Duration>>,
}

impl JobRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            events: JobEventHub::new(),
            #[cfg(test)]
            shutdown_release_response_delay: std::sync::Mutex::new(None),
            #[cfg(test)]
            shutdown_pre_release_commit_delay: std::sync::Mutex::new(None),
            #[cfg(test)]
            shutdown_marker_commit_delay: std::sync::Mutex::new(None),
            #[cfg(test)]
            heartbeat_call_delay: std::sync::Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_shutdown_release_response_delay(&self, delay: Option<std::time::Duration>) {
        *self.shutdown_release_response_delay.lock().unwrap() = delay;
    }

    #[cfg(test)]
    pub(crate) fn set_shutdown_pre_release_commit_delay(&self, delay: Option<std::time::Duration>) {
        *self.shutdown_pre_release_commit_delay.lock().unwrap() = delay;
    }

    #[cfg(test)]
    pub(crate) fn set_shutdown_marker_commit_delay(&self, delay: Option<std::time::Duration>) {
        *self.shutdown_marker_commit_delay.lock().unwrap() = delay;
    }

    #[cfg(test)]
    pub(crate) fn set_heartbeat_call_delay(&self, delay: Option<std::time::Duration>) {
        *self.heartbeat_call_delay.lock().unwrap() = delay;
    }

    pub fn with_event_sink(mut self, sink: std::sync::Arc<dyn JobEventSink>) -> Self {
        self.events = self.events.with_sink(sink);
        self
    }
}
