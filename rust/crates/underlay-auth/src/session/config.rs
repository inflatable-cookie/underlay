use std::time::Duration;

/// Default window after a rotation where the immediately previous refresh
/// token is accepted as a benign concurrent-refresh replay.
const DEFAULT_REFRESH_REPLAY_WINDOW: Duration = Duration::from_secs(10);
/// Upper bound for the refresh replay window (60 seconds).
const MAX_REFRESH_REPLAY_WINDOW: Duration = Duration::from_secs(60);

/// Tunables for [`SessionService`](super::SessionService).
#[derive(Debug, Clone)]
pub struct SessionServiceConfig {
    /// Maximum total lifetime of a session regardless of activity.
    /// Default: 30 days.
    absolute_session_timeout: Duration,
    /// When true, a client fingerprint (IP/User-Agent) mismatch rejects the
    /// refresh. When false (default), mismatches are logged but allowed,
    /// since they can be legitimate network/browser changes.
    refresh_fingerprint_strict: bool,
    /// How long after a rotation the immediately previous refresh token is
    /// accepted and answered with the current refresh token. Zero disables
    /// previous-token acceptance. Default: 10 seconds; clamped to at most
    /// 60 seconds.
    refresh_replay_window: Duration,
}

impl Default for SessionServiceConfig {
    fn default() -> Self {
        Self {
            absolute_session_timeout: Duration::from_secs(30 * 24 * 60 * 60),
            refresh_fingerprint_strict: false,
            refresh_replay_window: DEFAULT_REFRESH_REPLAY_WINDOW,
        }
    }
}

impl SessionServiceConfig {
    /// Create a new configuration with default values.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn absolute_session_timeout(&self) -> Duration {
        self.absolute_session_timeout
    }

    pub fn refresh_fingerprint_strict(&self) -> bool {
        self.refresh_fingerprint_strict
    }

    pub fn refresh_replay_window(&self) -> Duration {
        self.refresh_replay_window
    }

    pub fn with_absolute_session_timeout(mut self, timeout: Duration) -> Self {
        self.absolute_session_timeout = timeout;
        self
    }

    pub fn with_refresh_fingerprint_strict(mut self, strict: bool) -> Self {
        self.refresh_fingerprint_strict = strict;
        self
    }

    pub fn with_refresh_replay_window(mut self, window: Duration) -> Self {
        self.refresh_replay_window = window.min(MAX_REFRESH_REPLAY_WINDOW);
        self
    }
}
