//! What the product says about its accounts.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use underlay_core::secret::HmacSecret;
use underlay_db::audit::AuditTable;
use underlay_db::{DeleteGuard, RestoreNumber};

use crate::error::PaymentSetupError;
use crate::stripe::STRIPE_CALL_TIME;
use crate::view::PaymentProduct;
use crate::words::Mode;

/// Shorter than any secret Stripe gives, so a placeholder is refused.
const MIN_SIGNING_SECRET_BYTES: usize = 32;

/// The product's name for an account, such as `main`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct AccountName(Arc<str>);

impl AccountName {
    /// # Errors
    ///
    /// Takes 1 to 64 lowercase letters, digits, hyphens and underscores.
    pub fn new(name: &str) -> Result<Self, PaymentSetupError> {
        let plain = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_');
        if name.is_empty() || name.len() > 64 || !name.bytes().all(plain) {
            return Err(PaymentSetupError::Settings {
                problem: "an account name must be 1 to 64 lowercase letters, digits, \
                          hyphens or underscores",
            });
        }
        Ok(Self(name.into()))
    }

    /// One that passed [`new`](Self::new) before it was stored.
    pub(crate) fn stored(name: String) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What an account must be. There is no default.
///
/// Use [`Test`](Self::Test) everywhere outside production.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum AccountMustBe {
    #[serde(rename = "must_be_test")]
    Test,
    #[serde(rename = "must_be_live")]
    Live,
}

impl AccountMustBe {
    /// The setting's value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Test => "must_be_test",
            Self::Live => "must_be_live",
        }
    }

    pub(crate) fn allows(self, mode: Mode) -> bool {
        matches!(
            (self, mode),
            (Self::Test, Mode::Test) | (Self::Live, Mode::Live)
        )
    }
}

impl FromStr for AccountMustBe {
    type Err = UnknownMustBe;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        [Self::Test, Self::Live]
            .into_iter()
            .find(|must_be| must_be.as_str() == value)
            .ok_or(UnknownMustBe)
    }
}

/// The setting holds neither value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the payment account setting must be must_be_test or must_be_live")]
pub struct UnknownMustBe;

/// One Stripe account and the credentials for it.
#[derive(Clone)]
pub struct AccountSettings {
    pub(crate) name: AccountName,
    pub(crate) must_be: AccountMustBe,
    pub(crate) api_key: String,
    pub(crate) signing_secrets: Vec<HmacSecret>,
    pub(crate) origin: String,
    pub(crate) call_time: Duration,
}

impl AccountSettings {
    /// Give two signing secrets while one is being replaced. A blank key or
    /// secret counts as missing, and nothing is checked until start-up.
    pub fn new<S: AsRef<str>>(
        name: AccountName,
        must_be: AccountMustBe,
        api_key: impl AsRef<str>,
        signing_secrets: impl IntoIterator<Item = S>,
    ) -> Self {
        Self {
            name,
            must_be,
            api_key: api_key.as_ref().trim().to_owned(),
            signing_secrets: signing_secrets
                .into_iter()
                .map(|secret| secret.as_ref().trim().to_owned())
                .filter(|secret| !secret.is_empty())
                .map(HmacSecret::new)
                .collect(),
            origin: crate::stripe::ORIGIN.to_owned(),
            call_time: STRIPE_CALL_TIME,
        }
    }
}

impl fmt::Debug for AccountSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountSettings")
            .field("name", &self.name)
            .field("must_be", &self.must_be)
            .field("api_key", &"[REDACTED]")
            .field("signing_secrets", &self.signing_secrets)
            .finish_non_exhaustive()
    }
}

/// Shortest period events may be kept. Stripe can resend for 30 days.
pub const MIN_EVENT_HISTORY_DAYS: u32 = 60;
/// Default applied event history (1 year).
pub const DEFAULT_APPLIED_EVENT_DAYS: u32 = 365;
/// Default ignored event history (90 days).
pub const DEFAULT_IGNORED_EVENT_DAYS: u32 = 90;
/// Recommended payment record keeping period (7 years).
pub const RECOMMENDED_PAYMENT_DAYS: u32 = 2557;
/// Keeps `now() - interval` safely inside Postgres's timestamp range.
const MAX_KEEP_DAYS: u32 = 365_000;

/// How long old events and payments are kept.
///
/// There is no default because the product must choose
/// [`payments_days`](Self::payments_days). [`new`](Self::new) sets the event
/// defaults and leaves removing old payments off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepSettings {
    /// Applied events. At least 60 days.
    pub applied_events_days: u32,
    /// Ignored events. At least 60 days.
    pub ignored_events_days: u32,
    /// Payment records, counted from the latest payment, refund or dispute (or
    /// creation if nothing was paid). Seven years (2557 days) is recommended.
    pub payments_days: u32,
    /// Stays `false` until Q-012 (Stripe's redaction tool) is settled.
    /// While `false`, [`Payments::remove_old_payments`](crate::Payments::remove_old_payments)
    /// refuses to run.
    pub remove_old_payments: bool,
}

impl KeepSettings {
    /// Event defaults (1 year applied, 90 days ignored), the product's payment
    /// period, and removing old payments turned off.
    pub const fn new(payments_days: u32) -> Self {
        Self {
            applied_events_days: DEFAULT_APPLIED_EVENT_DAYS,
            ignored_events_days: DEFAULT_IGNORED_EVENT_DAYS,
            payments_days,
            remove_old_payments: false,
        }
    }

    fn check(self) -> Result<(), PaymentSetupError> {
        let problem = |problem| Err(PaymentSetupError::Settings { problem });
        if self.applied_events_days < MIN_EVENT_HISTORY_DAYS {
            return problem("applied event history must be at least 60 days");
        }
        if self.ignored_events_days < MIN_EVENT_HISTORY_DAYS {
            return problem("ignored event history must be at least 60 days");
        }
        if self.payments_days == 0 {
            return problem("keep payment records period must be at least 1 day");
        }
        if self.applied_events_days > MAX_KEEP_DAYS
            || self.ignored_events_days > MAX_KEEP_DAYS
            || self.payments_days > MAX_KEEP_DAYS
        {
            return problem("a keep period is too long");
        }
        Ok(())
    }
}

/// Everything [`Payments::start`](crate::Payments::start) checks.
#[derive(Clone)]
pub struct PaymentSettings {
    pub accounts: Vec<AccountSettings>,
    pub product: Arc<dyn PaymentProduct>,
    /// Raised at every restore of the database. The same one messages use.
    pub restore_number: RestoreNumber,
    /// Where changed keys and secrets, and what staff do, are written down.
    pub audit: AuditTable,
    /// The app's `underlay_privacy::Privacy`. Clearing a person and every
    /// clean-up ask it first.
    /// `None` works only until `Privacy::start` has run in this database.
    pub delete_guard: Option<Arc<dyn DeleteGuard>>,
    /// How long old events and payments are kept.
    pub keep: KeepSettings,
}

impl fmt::Debug for PaymentSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaymentSettings")
            .field("accounts", &self.accounts)
            .field("restore_number", &self.restore_number)
            .field("audit", &self.audit)
            .field("keep", &self.keep)
            .finish_non_exhaustive()
    }
}

impl PaymentSettings {
    pub(crate) fn check(&self) -> Result<(), PaymentSetupError> {
        self.keep.check()?;
        let problem = |problem| Err(PaymentSetupError::Settings { problem });
        let mut names = HashSet::new();
        let mut secrets: Vec<&HmacSecret> = Vec::new();
        for account in &self.accounts {
            if !names.insert(&account.name) {
                return problem("an account is in settings twice");
            }
            let name = || account.name.clone();
            if account.api_key.is_empty() || account.signing_secrets.is_empty() {
                return Err(PaymentSetupError::SecretMissing { account: name() });
            }
            for secret in &account.signing_secrets {
                if secret.byte_len() < MIN_SIGNING_SECRET_BYTES {
                    return problem("a signing secret is too short to be one of Stripe's");
                }
                // A secret says which account an event is for, so it can only
                // belong to one.
                if secrets.iter().any(|earlier| earlier.is_same_key(secret)) {
                    return Err(PaymentSetupError::SecretShared { account: name() });
                }
                secrets.push(secret);
            }
        }
        Ok(())
    }
}
