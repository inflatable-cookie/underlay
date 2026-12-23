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
use underlay_db::RestoreNumber;

use crate::error::PaymentSetupError;
use crate::event;
use crate::receive::EventHandler;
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

/// How far the product has moved its payments over. Take the three in turn, and
/// stop every process of one before starting the next. To go back from
/// [`Switch`](Self::Switch), go to [`Ready`](Self::Ready), never further.
#[derive(Debug, Clone)]
pub enum Stage {
    /// Only store events. The product's own code does the rest.
    Receive,
    /// Read and record payments too, beside the product's own code, which still
    /// decides. The hook is off.
    Ready(Product),
    /// The hook decides. It stays off until every event the old code finished
    /// has been read: see [`Payments::moving`](crate::Payments::moving).
    Switch(Product),
}

/// What the product supplies from [`Stage::Ready`] on.
#[derive(Clone)]
pub struct Product {
    pub hook: Arc<dyn PaymentProduct>,
    /// The product's own handler. It finishes events in [`Stage::Ready`], and
    /// those of subscriptions until they move too.
    pub old_handler: Arc<dyn EventHandler>,
    /// Does the old handler still look after subscriptions? If not, their
    /// payments are recorded as unmatched.
    ///
    /// With the `subscriptions` feature we read and record them either way.
    /// While this is true the old handler still decides, which is their Ready.
    /// In [`Stage::Switch`], turn it off to switch them over too.
    pub old_subscriptions: bool,
}

impl fmt::Debug for Product {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Product")
            .field("old_subscriptions", &self.old_subscriptions)
            .finish_non_exhaustive()
    }
}

/// Everything [`Payments::start`](crate::Payments::start) checks.
#[derive(Debug, Clone)]
pub struct PaymentSettings {
    pub accounts: Vec<AccountSettings>,
    pub stage: Stage,
    /// Raised at every restore of the database. The same one messages use.
    pub restore_number: RestoreNumber,
    /// Event kinds that only the product's own handler uses, such as
    /// `payout.paid`. A kind in neither this list nor Underlay's is ignored,
    /// and the handler never sees it.
    pub product_kinds: Vec<String>,
    /// Where changed keys and secrets, and what staff do, are written down.
    pub audit: AuditTable,
    /// Act as step 2 did, which knew nothing of subscriptions.
    #[cfg(test)]
    pub(crate) is_previous_build: bool,
}

impl PaymentSettings {
    pub(crate) fn check(&self) -> Result<(), PaymentSetupError> {
        let problem = |problem| Err(PaymentSetupError::Settings { problem });
        for kind in &self.product_kinds {
            if !event::is_plain_kind(kind) {
                return problem("an event kind for the product is not a Stripe event kind");
            }
            if event::is_ours(kind) {
                return problem("an event kind for the product is one Underlay handles");
            }
        }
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
