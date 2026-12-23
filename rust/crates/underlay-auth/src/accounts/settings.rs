use std::{fmt, time::Duration};

use super::types::DeviceKind;
use crate::session::SessionServiceConfig;

const HOUR: Duration = Duration::from_secs(60 * 60);

/// A setting outside its limits. Stop start-up on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError(pub(super) String);

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "account settings: {}", self.0)
    }
}

impl std::error::Error for SettingsError {}

/// Settings for emailed codes and action proofs. Start from the default and change
/// what differs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CodeSettings {
    /// How long a code works. Default 10 minutes, 15 at most.
    pub code_life: Duration,
    /// Wrong guesses before a code stops working. Default 5, which is the most.
    pub guesses: u32,
    /// Sends per hour for each purpose: to one address on a public flow, and for
    /// one account otherwise. Default 5, 10 at most.
    pub sends_per_hour: u32,
    /// The same on a public flow, from one IP to one address. Default 3. It must
    /// be lower, so that one source cannot use up someone's sends.
    pub sends_per_ip_and_address: u32,
    /// The same two for `contact_confirm`. Defaults 5 and 3.
    pub contact_sends_per_hour: u32,
    pub contact_sends_per_ip_and_address: u32,
    /// Public sends per hour from one IP, to any address. Default 60. Raise it if
    /// many people share one office's IP.
    pub sends_per_ip: u32,
    /// Public guesses per hour from one IP. Default 120.
    pub guesses_per_ip: u32,
    /// Authenticator and recovery codes one account may try in an hour, wherever they
    /// are asked for. Default 10, from 5 to 30.
    pub authenticator_guesses_per_hour: u32,
    /// How long an action proof works. Default 5 minutes, 15 at most.
    pub action_proof_life: Duration,
    /// Values of `suspension_reason` that a password reset may lift. Default none:
    /// a suspended account gets no reset code.
    pub reset_lifts: Vec<String>,
}

impl Default for CodeSettings {
    fn default() -> Self {
        Self {
            code_life: HOUR / 6,
            guesses: 5,
            sends_per_hour: 5,
            sends_per_ip_and_address: 3,
            contact_sends_per_hour: 5,
            contact_sends_per_ip_and_address: 3,
            sends_per_ip: 60,
            guesses_per_ip: 120,
            authenticator_guesses_per_hour: 10,
            action_proof_life: HOUR / 12,
            reset_lifts: Vec::new(),
        }
    }
}

impl CodeSettings {
    fn check(&self) -> Result<(), SettingsError> {
        let fail = |message: &str| Err(SettingsError(message.into()));
        let life = Duration::from_secs(1)..=HOUR / 4;
        if !life.contains(&self.code_life) || !life.contains(&self.action_proof_life) {
            return fail("a code and an action proof must each last 15 minutes at most");
        }
        if !(1..=5).contains(&self.guesses) {
            return fail("a code must allow 1 to 5 guesses");
        }
        for (each, from_one_ip) in [
            (self.sends_per_hour, self.sends_per_ip_and_address),
            (
                self.contact_sends_per_hour,
                self.contact_sends_per_ip_and_address,
            ),
        ] {
            if each > 10 || from_one_ip == 0 || from_one_ip >= each {
                return fail(
                    "an address must allow 10 sends an hour at most, and fewer, but at least 1, \
                     from one IP",
                );
            }
        }
        if self.sends_per_ip == 0 || self.guesses_per_ip == 0 {
            return fail("an IP must be allowed at least 1 send and 1 guess an hour");
        }
        if !(5..=30).contains(&self.authenticator_guesses_per_hour) {
            return fail("an account must be allowed 5 to 30 authenticator guesses an hour");
        }
        Ok(())
    }
}

/// Settings for [`Accounts`](super::Accounts). [`Accounts::new`](super::Accounts::new)
/// checks them.
#[derive(Debug, Clone)]
pub struct AccountSettings {
    session: SessionServiceConfig,
    idle_time: Option<Duration>,
    shared_latest_end: Duration,
    shared_idle_time: Option<Duration>,
    raise_lifetime: Duration,
    codes: CodeSettings,
}

impl Default for AccountSettings {
    fn default() -> Self {
        Self {
            session: SessionServiceConfig::default(),
            idle_time: None,
            shared_latest_end: 24 * HOUR,
            shared_idle_time: None,
            raise_lifetime: 12 * HOUR,
            codes: CodeSettings::default(),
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

    /// Emailed codes and action proofs.
    #[must_use]
    pub fn with_codes(mut self, codes: CodeSettings) -> Self {
        self.codes = codes;
        self
    }

    pub(super) fn codes(&self) -> &CodeSettings {
        &self.codes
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
        self.codes.check()
    }
}
