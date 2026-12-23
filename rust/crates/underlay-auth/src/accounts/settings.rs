use std::{fmt, time::Duration};

use super::types::DeviceKind;
use crate::session::SessionServiceConfig;

const HOUR: Duration = Duration::from_secs(60 * 60);

/// A setting outside its limits. Stop start-up on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError(String);

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "account settings: {}", self.0)
    }
}

impl std::error::Error for SettingsError {}

/// Settings for [`Accounts`](super::Accounts). [`Accounts::new`](super::Accounts::new)
/// checks them.
#[derive(Debug, Clone)]
pub struct AccountSettings {
    session: SessionServiceConfig,
    idle_time: Option<Duration>,
    shared_latest_end: Duration,
    shared_idle_time: Option<Duration>,
    raise_lifetime: Duration,
}

impl Default for AccountSettings {
    fn default() -> Self {
        Self {
            session: SessionServiceConfig::default(),
            idle_time: None,
            shared_latest_end: 24 * HOUR,
            shared_idle_time: None,
            raise_lifetime: 12 * HOUR,
        }
    }
}

impl AccountSettings {
    pub fn new() -> Self {
        Self::default()
    }

    /// Latest end, replay window and strict fingerprint, as for the older session
    /// service. Pass the values the app already uses. Default latest end: 30 days.
    #[must_use]
    pub fn with_session(mut self, session: SessionServiceConfig) -> Self {
        self.session = session;
        self
    }

    /// How long a personal device may go without a refresh. Default: no limit.
    #[must_use]
    pub fn with_idle_time(mut self, idle_time: Option<Duration>) -> Self {
        self.idle_time = idle_time;
        self
    }

    /// Latest end and idle time on a shared device. Defaults: 24 hours, which is
    /// the most it can be, and no idle limit.
    #[must_use]
    pub fn with_shared_device(mut self, latest_end: Duration, idle_time: Option<Duration>) -> Self {
        self.shared_latest_end = latest_end;
        self.shared_idle_time = idle_time;
        self
    }

    /// How long proving a second factor opens areas. Default: 12 hours.
    #[must_use]
    pub fn with_raise_lifetime(mut self, raise_lifetime: Duration) -> Self {
        self.raise_lifetime = raise_lifetime;
        self
    }

    pub(super) fn session(&self) -> &SessionServiceConfig {
        &self.session
    }

    /// The latest end of a session that stores none.
    pub(super) fn default_latest_end(&self) -> Duration {
        self.session.absolute_session_timeout()
    }

    pub(super) fn latest_end(&self, device: DeviceKind) -> Duration {
        match device {
            DeviceKind::Personal => self.default_latest_end(),
            DeviceKind::Shared => self.shared_latest_end.min(self.default_latest_end()),
        }
    }

    pub(super) fn idle_time(&self, device: DeviceKind) -> Option<Duration> {
        match device {
            DeviceKind::Personal => self.idle_time,
            DeviceKind::Shared => self.shared_idle_time,
        }
    }

    pub(super) fn raise_lifetime(&self) -> chrono::Duration {
        chrono::Duration::from_std(self.raise_lifetime).unwrap_or_default()
    }

    pub(super) fn check(
        &self,
        access_token_lifetime: chrono::Duration,
    ) -> Result<(), SettingsError> {
        let fail = |message: String| Err(SettingsError(message));
        let access = access_token_lifetime.to_std().unwrap_or_default();

        // Ten years keeps every time these are added to in range.
        let latest_end = self.default_latest_end();
        if latest_end.as_secs() == 0 || latest_end > 24 * 366 * 10 * HOUR {
            return fail("a session's latest end must be between 1 second and 10 years".into());
        }
        if self.shared_latest_end.as_secs() == 0 || self.shared_latest_end > 24 * HOUR {
            return fail("a shared device's latest end must be 24 hours at most".into());
        }
        for (device, idle_time) in [
            ("personal", self.idle_time),
            ("shared", self.shared_idle_time),
        ] {
            // An idle time past the latest end never matters, and must fit its column.
            if idle_time.is_some_and(|idle| idle < 2 * access || idle > 24 * 366 * 10 * HOUR) {
                return fail(format!(
                    "idle time on a {device} device must be at least twice the access-token \
                     life of {} minutes, and 10 years at most",
                    access.as_secs() / 60
                ));
            }
        }
        if self.raise_lifetime < HOUR / 4 || self.raise_lifetime > 24 * HOUR {
            return fail("a raise must last between 15 minutes and 24 hours".into());
        }
        Ok(())
    }
}
