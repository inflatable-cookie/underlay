use std::future::{self, Future};
use std::pin::pin;
use std::time::Duration;

use async_trait::async_trait;
use tracing::{debug, error, info};

use crate::postgres::{PgJobNotifier, RepoError};
use crate::runner::ClaimedShutdownOutcome;
use crate::{JobRunner, JobRunnerShutdownError, JobStore, ShutdownReceiver};

const MAX_COALESCED_NOTIFICATIONS: usize = 64;
const COALESCE_SOCKET_TIMEOUT: Duration = Duration::from_millis(2);

/// PostgreSQL LISTEN/NOTIFY runner support for `JobRunner`.
#[async_trait]
pub trait PostgresJobRunnerExt {
    /// Run the job processing loop using PostgreSQL LISTEN/NOTIFY.
    async fn run_with_notifier(&self, notifier: &mut PgJobNotifier) -> Result<(), RepoError>;
}

/// Graceful-shutdown LISTEN/NOTIFY runner support for runners that can stop
/// between job claims and settle an in-flight job before returning.
#[async_trait]
pub trait PostgresJobRunnerShutdownExt {
    /// Run the job processing loop using PostgreSQL LISTEN/NOTIFY until the
    /// supplied shutdown future resolves.
    ///
    /// A shutdown wakes an idle runner immediately. If a job is already in
    /// progress, the runner settles that job before shutting down.
    async fn run_with_notifier_until_shutdown<F>(
        &self,
        notifier: &mut PgJobNotifier,
        shutdown: F,
    ) -> Result<(), RepoError>
    where
        F: Future<Output = ()> + Send;

    /// Run the LISTEN/NOTIFY loop with a bounded graceful drain.
    ///
    /// The first signal stops new claims immediately and anchors a single
    /// deadline at `signal_time + shutdown_timeout`. An in-flight job may
    /// finish normally before the drain deadline; otherwise its claim is
    /// restored for retry through the job store's durable interruption
    /// disposition. Repeated signals are ignored.
    async fn run_with_notifier_until_shutdown_with_timeout(
        &self,
        notifier: &mut PgJobNotifier,
        shutdown: &ShutdownReceiver,
        shutdown_timeout: Duration,
    ) -> Result<(), JobRunnerShutdownError<RepoError>>;
}

#[async_trait]
impl<S> PostgresJobRunnerExt for JobRunner<S>
where
    S: JobStore<Error = RepoError> + Sync,
{
    async fn run_with_notifier(&self, notifier: &mut PgJobNotifier) -> Result<(), RepoError> {
        self.run_with_notifier_until_shutdown(notifier, future::pending())
            .await
    }
}

#[async_trait]
impl<S> PostgresJobRunnerShutdownExt for JobRunner<S>
where
    S: JobStore<Error = RepoError> + Sync,
{
    async fn run_with_notifier_until_shutdown<F>(
        &self,
        notifier: &mut PgJobNotifier,
        shutdown: F,
    ) -> Result<(), RepoError>
    where
        F: Future<Output = ()> + Send,
    {
        let poll_interval = self.config().poll_interval();
        let batch_size = self.config().batch_size();
        let mut shutdown = pin!(shutdown);

        info!(
            fallback_interval_secs = poll_interval.as_secs(),
            batch_size, "Starting job runner with LISTEN/NOTIFY"
        );

        loop {
            let mut processed_in_batch = 0usize;
            let mut hit_batch_limit = false;

            loop {
                tokio::select! {
                    biased;
                    () = &mut shutdown => return Ok(()),
                    () = future::ready(()) => {}
                }

                let did_work = self.run_once().await?;
                if !did_work {
                    break;
                }

                processed_in_batch += 1;
                if batch_size > 0 && processed_in_batch >= batch_size {
                    hit_batch_limit = true;
                    break;
                }
            }

            // When a bounded batch filled completely, more jobs may still be pending.
            // Coalesce any already-buffered notifications, yield once so shutdown and
            // other tasks get a turn, then continue draining immediately instead of
            // sleeping for `poll_interval`.
            if hit_batch_limit {
                notifier.drain();
                tokio::task::yield_now().await;
                continue;
            }

            // Never drain/coalesce after the final empty `run_once()` check: a job
            // inserted after that query may already have queued its NOTIFY on the
            // socket, so go straight into the shutdown-aware wait and coalesce only
            // *after* waking (before the next `run_once()`).
            debug!(
                timeout_secs = poll_interval.as_secs(),
                "Waiting for job notification"
            );

            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                wait_result = notifier.wait(poll_interval) => {
                    match wait_result {
                        Ok(Some(job_type)) => {
                            debug!(job_type = %job_type, "Woke up from notification");
                            // Coalesce additional burst notifications already queued on the socket
                            // before rechecking the queue, while staying responsive to shutdown.
                            tokio::select! {
                                biased;
                                () = &mut shutdown => return Ok(()),
                                _ = notifier.coalesce_pending(MAX_COALESCED_NOTIFICATIONS, COALESCE_SOCKET_TIMEOUT) => {}
                            }
                        }
                        Ok(None) => {
                            debug!("Woke up from fallback timeout");
                        }
                        Err(error) => {
                            error!(error = %error, "Notifier error, will retry");
                            tokio::select! {
                                biased;
                                () = &mut shutdown => return Ok(()),
                                () = tokio::time::sleep(Duration::from_secs(1)) => {}
                            }
                        }
                    }
                }
            }
        }
    }

    async fn run_with_notifier_until_shutdown_with_timeout(
        &self,
        notifier: &mut PgJobNotifier,
        shutdown: &ShutdownReceiver,
        shutdown_timeout: Duration,
    ) -> Result<(), JobRunnerShutdownError<RepoError>> {
        let poll_interval = self.config().poll_interval();
        let batch_size = self.config().batch_size();
        let mut shutdown_rx = shutdown.clone();

        info!(
            fallback_interval_secs = poll_interval.as_secs(),
            timeout_secs = shutdown_timeout.as_secs(),
            batch_size,
            "Starting job runner with LISTEN/NOTIFY and timed graceful shutdown"
        );

        while !shutdown.is_signaled() {
            let mut processed_in_batch = 0usize;
            let mut hit_batch_limit = false;

            loop {
                if shutdown.is_signaled() {
                    return Ok(());
                }

                let mut fetch_wait = shutdown.clone();
                let fetch = self.fetch_next_claimable();
                tokio::pin!(fetch);
                let fetched = tokio::select! {
                    biased;
                    result = &mut fetch => result.map_err(JobRunnerShutdownError::Store)?,
                    _ = fetch_wait.wait_deadline(shutdown_timeout) => return Ok(()),
                };

                let Some(job) = fetched else {
                    break;
                };

                if let Some(signal_at) = shutdown.signal_time() {
                    let global_deadline = signal_at + shutdown_timeout;
                    self.interrupt_claimed_job_at_deadline(
                        &job,
                        "worker shutdown observed after claim: handler was not started; preserved for retry",
                        global_deadline,
                    )
                    .await?;
                    return Ok(());
                }

                match self
                    .process_claimed_job_until_shutdown(&job, shutdown, shutdown_timeout)
                    .await?
                {
                    ClaimedShutdownOutcome::Interrupted => return Ok(()),
                    ClaimedShutdownOutcome::Completed => {
                        processed_in_batch += 1;
                        if batch_size > 0 && processed_in_batch >= batch_size {
                            hit_batch_limit = true;
                            break;
                        }
                    }
                }
            }

            if shutdown.is_signaled() {
                return Ok(());
            }

            if hit_batch_limit {
                notifier.drain();
                tokio::task::yield_now().await;
                continue;
            }

            debug!(
                timeout_secs = poll_interval.as_secs(),
                "Waiting for job notification under timed shutdown"
            );

            tokio::select! {
                biased;
                _ = shutdown_rx.wait() => return Ok(()),
                wait_result = notifier.wait(poll_interval) => {
                    match wait_result {
                        Ok(Some(job_type)) => {
                            debug!(job_type = %job_type, "Woke up from notification");
                            tokio::select! {
                                biased;
                                _ = shutdown_rx.wait() => return Ok(()),
                                _ = notifier.coalesce_pending(MAX_COALESCED_NOTIFICATIONS, COALESCE_SOCKET_TIMEOUT) => {}
                            }
                        }
                        Ok(None) => {
                            debug!("Woke up from fallback timeout");
                        }
                        Err(error) => {
                            error!(error = %error, "Notifier error, will retry");
                            let mut retry_wait = shutdown.clone();
                            tokio::select! {
                                biased;
                                _ = retry_wait.wait() => return Ok(()),
                                () = tokio::time::sleep(Duration::from_secs(1)) => {}
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::PostgresJobRunnerExt;

    #[test]
    fn postgres_job_runner_ext_remains_object_safe() {
        fn _assert_object_safe(_: &dyn PostgresJobRunnerExt) {}
    }
}
