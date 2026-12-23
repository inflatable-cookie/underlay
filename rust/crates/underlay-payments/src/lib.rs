//! Payment events from Stripe: checked, stored once, and handed to the product.
//!
//! Applications copy [`PAYMENT_TABLES_SQL`] into their own migrations and call
//! [`Payments::start`] before any worker runs or request is served. It checks
//! the schema, every key and every account, and is the only way to get a
//! [`Payments`].
//!
//! This is step 1 of the build. The product's own handler still decides what
//! happens to a payment: [`Payments::receive_with`] stores the event, then runs
//! that handler once, in one transaction. No payment, refund or dispute is read
//! from Stripe yet. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md).

mod alerts;
mod error;
mod event;
mod receive;
mod schema;
mod settings;
mod signature;
mod staff;
mod start;
mod stripe;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
#[cfg(feature = "axum")]
mod web;
mod words;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use sqlx::PgPool;
use uuid::Uuid;

pub use alerts::{AlertSink, PaymentAlert, PaymentProblem};
pub use error::{HookError, PaymentError, PaymentResult, PaymentSetupError};
pub use event::MAX_EVENT_BYTES;
pub use receive::{EventHandler, EventId, Received, StoredEvent};
pub use schema::{check_schema, SchemaCheckError, PAYMENT_TABLES_SQL};
pub use settings::{AccountMustBe, AccountName, AccountSettings, PaymentSettings, UnknownMustBe};
pub use staff::{Actor, EventFilter, EventPage, EventRow};
pub use start::retire_account;
pub use stripe::{STRIPE_API_VERSION, STRIPE_CALL_TIME};
pub use underlay_db::RestoreNumber;
#[cfg(feature = "axum")]
pub use web::receive_request;
pub use words::{
    AmountRule, Attention, DisputeStage, DisputeStatus, EventSource, EventStatus, Mode, ObjectKind,
    PaymentSource, PaymentStatus, RefundStatus,
};

/// Payment accounts that passed their start-up checks.
///
/// To use a changed key or secret, call [`start`](Self::start) again with it
/// and keep this one until that succeeds.
#[derive(Clone)]
pub struct Payments {
    inner: Arc<Inner>,
}

struct Inner {
    pool: PgPool,
    accounts: HashMap<AccountName, LiveAccount>,
    product_kinds: HashSet<String>,
    alerts: Arc<dyn AlertSink>,
}

/// One account in use, with what Stripe said it is.
struct LiveAccount {
    id: Uuid,
    provider_account_id: String,
    mode: Mode,
    secrets: Vec<underlay_core::secret::HmacSecret>,
    stripe: stripe::StripeClient,
    confirmed: bool,
    watch: Mutex<alerts::RefusalWatch>,
}

impl Payments {
    fn account(&self, name: &AccountName) -> PaymentResult<&LiveAccount> {
        self.inner
            .accounts
            .get(name)
            .ok_or(PaymentError::AccountUnknown)
    }

    fn alert(&self, account: &AccountName, problem: PaymentProblem) {
        self.inner.alerts.raise(PaymentAlert {
            account: account.clone(),
            problem,
        });
    }

    /// Did Stripe confirm this account's key at start-up? If not, it did not
    /// answer, and the key is the one it last confirmed. Start again to retry.
    ///
    /// # Errors
    ///
    /// [`PaymentError::AccountUnknown`] if settings do not name the account.
    pub fn is_confirmed(&self, account: &AccountName) -> PaymentResult<bool> {
        self.account(account).map(|account| account.confirmed)
    }
}

impl std::fmt::Debug for Payments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut accounts: Vec<_> = self
            .inner
            .accounts
            .iter()
            .map(|(name, account)| (name.as_str(), account.mode))
            .collect();
        accounts.sort_by_key(|(name, _)| *name);
        f.debug_struct("Payments")
            .field("accounts", &accounts)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
