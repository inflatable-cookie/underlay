//! Shared graceful-shutdown signal and drain-timing helpers.
//!
//! A worker records the first shutdown request with [`ShutdownController`].
//! Repeated signals are ignored so the drain deadline stays anchored to the
//! original request and a second signal cannot extend, shorten, or duplicate
//! shutdown work. Consumers read that stable deadline through a
//! [`ShutdownReceiver`].

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

/// Timing for a timed graceful shutdown.
///
/// `drain_timeout` is the full window granted to in-flight work after the first
/// signal. After that window expires, unfinished work is cancelled and
/// `settlement_timeout` bounds the follow-up disposition write or transaction
/// rollback. Keeping the settlement window explicit means in-flight work gets
/// the promised drain limit without letting a stalled database hold shutdown
/// indefinitely.
#[derive(Debug, Clone, Copy)]
pub struct ShutdownTiming {
    drain_timeout: Duration,
    settlement_timeout: Duration,
}

impl ShutdownTiming {
    /// Default bounded window for recording an interruption or outcome after
    /// the drain deadline.
    pub const DEFAULT_SETTLEMENT_TIMEOUT: Duration = Duration::from_secs(1);

    /// Create timing with `drain_timeout` and the default settlement window.
    pub fn new(drain_timeout: Duration) -> Self {
        Self {
            drain_timeout,
            settlement_timeout: Self::DEFAULT_SETTLEMENT_TIMEOUT,
        }
    }

    /// Set the bounded window for interruption/outcome settlement after drain.
    #[must_use]
    pub fn with_settlement_timeout(mut self, settlement_timeout: Duration) -> Self {
        self.settlement_timeout = settlement_timeout;
        self
    }

    /// Full window granted to in-flight work after the first shutdown signal.
    pub fn drain_timeout(&self) -> Duration {
        self.drain_timeout
    }

    /// Bounded window for settlement after the drain deadline expires.
    pub fn settlement_timeout(&self) -> Duration {
        self.settlement_timeout
    }

    /// Timestamp when in-flight work must stop.
    pub fn drain_deadline(&self, signal_at: Instant) -> Instant {
        signal_at + self.drain_timeout
    }

    /// Timestamp when post-drain disposition/rollback must resolve.
    pub fn settlement_deadline(&self, signal_at: Instant) -> Instant {
        signal_at + self.drain_timeout + self.settlement_timeout
    }

    /// Primary settlement cutoff that leaves the final third of the settlement
    /// window for durable fallback resolution when the normal write stalls.
    pub fn primary_settlement_deadline(&self, signal_at: Instant) -> Instant {
        self.settlement_deadline(signal_at) - self.settlement_timeout / 3
    }
}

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

    /// Return the drain deadline for `timing`, anchored to the first signal.
    pub fn drain_deadline(&self, timing: ShutdownTiming) -> Option<Instant> {
        self.signal_time().map(|at| timing.drain_deadline(at))
    }

    /// Return the settlement deadline for `timing`, anchored to the first signal.
    pub fn settlement_deadline(&self, timing: ShutdownTiming) -> Option<Instant> {
        self.signal_time().map(|at| timing.settlement_deadline(at))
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

    /// Wait until the drain deadline after the first shutdown signal and return
    /// the original signal instant.
    pub async fn wait_drain_deadline(&mut self, timing: ShutdownTiming) -> Instant {
        let at = self.wait().await;
        tokio::time::sleep_until(timing.drain_deadline(at)).await;
        at
    }

    /// Wait until the settlement deadline after the first shutdown signal and
    /// return the original signal instant.
    pub async fn wait_settlement_deadline(&mut self, timing: ShutdownTiming) -> Instant {
        let at = self.wait().await;
        tokio::time::sleep_until(timing.settlement_deadline(at)).await;
        at
    }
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
        let timing = ShutdownTiming::new(Duration::from_secs(3))
            .with_settlement_timeout(Duration::from_secs(2));
        assert_eq!(receiver.signal_time(), Some(first));
        assert_eq!(
            receiver.drain_deadline(timing),
            Some(first + Duration::from_secs(3))
        );
        assert_eq!(
            receiver.settlement_deadline(timing),
            Some(first + Duration::from_secs(5))
        );
    }
}
