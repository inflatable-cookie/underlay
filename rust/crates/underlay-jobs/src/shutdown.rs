//! Shared graceful-shutdown signal and drain-deadline helpers.
//!
//! A worker records the first shutdown request with [`ShutdownController`].
//! Repeated signals are ignored so the drain deadline stays anchored to the
//! original request and a second signal cannot extend, shorten, or duplicate
//! shutdown work. Consumers read that stable deadline through a
//! [`ShutdownReceiver`].

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

/// Records the first graceful-shutdown request for one or more worker loops.
///
/// Clones share the same signal state. Call [`signal`](Self::signal) from the
/// process signal handler; later calls are no-ops.
#[derive(Debug, Clone)]
pub struct ShutdownController {
    tx: watch::Sender<Option<Instant>>,
}

impl Default for ShutdownController {
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownController {
    /// Create an unsignaled controller.
    pub fn new() -> Self {
        let (tx, _) = watch::channel(None);
        Self { tx }
    }

    /// Request shutdown now, preserving the first request when already signaled.
    ///
    /// Returns `true` only for the call that established the signal.
    pub fn signal(&self) -> bool {
        self.signal_at(Instant::now())
    }

    /// Request shutdown at a specific instant, preserving an earlier request.
    ///
    /// Use this when the signal was received before the worker could start
    /// relaying it. Returns `true` only for the call that established the signal.
    pub fn signal_at(&self, at: Instant) -> bool {
        let mut established = false;
        self.tx.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(at);
            established = true;
            true
        });
        established
    }

    /// Whether a shutdown request has been recorded.
    pub fn is_signaled(&self) -> bool {
        self.tx.borrow().is_some()
    }

    /// Borrow the recorded first-signal instant, if any.
    pub fn signal_time(&self) -> Option<Instant> {
        *self.tx.borrow()
    }

    /// Subscribe to this controller's stable first-signal state.
    pub fn receiver(&self) -> ShutdownReceiver {
        ShutdownReceiver {
            rx: self.tx.subscribe(),
        }
    }
}

/// Observes the stable first shutdown signal recorded by a [`ShutdownController`].
#[derive(Debug, Clone)]
pub struct ShutdownReceiver {
    rx: watch::Receiver<Option<Instant>>,
}

impl ShutdownReceiver {
    /// Whether a shutdown request has been recorded.
    pub fn is_signaled(&self) -> bool {
        self.rx.borrow().is_some()
    }

    /// Return the recorded first-signal instant, if any.
    pub fn signal_time(&self) -> Option<Instant> {
        *self.rx.borrow()
    }

    /// Return the drain deadline for `timeout`, anchored to the first signal.
    pub fn deadline(&self, timeout: Duration) -> Option<Instant> {
        self.signal_time().map(|at| at + timeout)
    }

    /// Wait until the first shutdown signal is recorded and return its instant.
    ///
    /// A dropped controller without a signal keeps this pending forever, so a
    /// closed channel is not mistaken for a shutdown request.
    pub async fn wait(&mut self) -> Instant {
        if let Some(at) = *self.rx.borrow_and_update() {
            return at;
        }
        loop {
            if self.rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
            if let Some(at) = *self.rx.borrow_and_update() {
                return at;
            }
        }
    }

    /// Wait until `timeout` has elapsed after the first shutdown signal.
    pub async fn wait_deadline(&mut self, timeout: Duration) -> Instant {
        let at = self.wait().await;
        let deadline = at + timeout;
        tokio::time::sleep_until(deadline).await;
        deadline
    }
}

/// Reserve part of a drain window for recording an interrupted job and
/// returning to the caller before the global shutdown deadline.
pub(crate) fn drain_deadline(global_deadline: Instant) -> Instant {
    let now = Instant::now();
    let remaining = global_deadline.saturating_duration_since(now);
    let reserve_ms = (remaining.as_millis() / 5).clamp(20, 1000) as u64;
    let reserve = Duration::from_millis(reserve_ms).min(remaining);
    global_deadline
        .checked_sub(reserve)
        .unwrap_or(global_deadline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_signals_keep_the_first_signal_and_deadline() {
        let controller = ShutdownController::new();
        let first = Instant::now();
        let later = first + Duration::from_secs(5);

        assert!(controller.signal_at(first));
        assert!(!controller.signal_at(later));
        assert!(!controller.signal());

        let receiver = controller.receiver();
        assert_eq!(receiver.signal_time(), Some(first));
        assert_eq!(
            receiver.deadline(Duration::from_secs(3)),
            Some(first + Duration::from_secs(3))
        );
    }
}
