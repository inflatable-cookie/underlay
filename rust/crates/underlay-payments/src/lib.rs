//! Payment events from Stripe: checked, stored once, and handed to the product.
//!
//! Applications copy [`PAYMENT_TABLES_SQL`] into their own migrations and call
//! [`Payments::start`] before any worker runs or request is served. It checks
//! the schema, every key and every account, and is the only way to get a
//! [`Payments`].
//!
//! [`Stage`] says how far a product has moved its payments over. In
//! [`Stage::Receive`] its own handler decides what happens to a payment:
//! [`Payments::receive_with`] stores the event, then runs that handler once, in
//! one transaction. From [`Stage::Ready`] on, jobs read each payment from Stripe
//! and record it, and in [`Stage::Switch`] they tell the product through
//! [`PaymentProduct`].
//!
//! An event only says that something changed. What Stripe says now is what is
//! true, so late, repeated and reordered events end the same way.
//!
//! The `subscriptions` feature adds subscriptions, and needs
//! `SUBSCRIPTION_TABLES_SQL` copied too. Catching up on missed events and
//! clean-up are later steps. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md).

mod alerts;
mod ask;
mod error;
mod event;
mod figures;
mod hold;
mod jobs;
mod locks;
mod moving;
mod objects;
mod people;
mod picture;
mod read;
mod receive;
mod rows;
mod schema;
mod settings;
mod signature;
mod staff;
mod start;
mod stripe;
#[cfg(feature = "subscriptions")]
mod subscription_calls;
mod subscriptions;
mod support;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod view;
#[cfg(feature = "axum")]
mod web;
mod words;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use sqlx::{PgConnection, PgPool};
use underlay_db::audit::AuditTable;
use uuid::Uuid;

pub use alerts::{AlertSink, PaymentAlert, PaymentProblem};
pub use ask::{AskKey, Asked, ExpectedPayment, PAYMENT_ID_METADATA};
pub use error::{DatabaseError, HookError, PaymentError, PaymentResult, PaymentSetupError};
pub use event::MAX_EVENT_BYTES;
pub use jobs::sweep_task;
pub use moving::Moving;
pub use people::{ErasureId, ErasureReceipt, Imported, ImportedPayment, PersonPayments};
pub use receive::{EventHandler, EventId, Received, StoredEvent};
#[cfg(feature = "subscriptions")]
pub use schema::SUBSCRIPTION_TABLES_SQL;
pub use schema::{check_schema, SchemaCheckError, PAYMENT_TABLES_SQL};
pub use settings::{
    AccountMustBe, AccountName, AccountSettings, PaymentSettings, Product, Stage, UnknownMustBe,
};
pub use staff::{Actor, EventFilter, EventPage, EventRow, PaymentFilter, PaymentPage};
pub use start::{retire_account, retire_closed_account};
pub use stripe::{STRIPE_API_VERSION, STRIPE_CALL_TIME};
#[cfg(feature = "subscriptions")]
pub use subscription_calls::{
    ExpectedSubscription, ImportedSubscription, SubscriptionFilter, SubscriptionPage,
    SUBSCRIPTION_ID_METADATA,
};
pub use underlay_db::RestoreNumber;
pub use view::SubscriptionId;
pub use view::{
    DisputeView, ExpectedAmount, Money, PaymentChange, PaymentId, PaymentProduct, PaymentView,
    RecordRef, RefundView, StripeObject, Told, Why,
};
#[cfg(feature = "subscriptions")]
pub use view::{SubscriptionChange, SubscriptionItem, SubscriptionLink, SubscriptionView};
#[cfg(feature = "axum")]
pub use web::receive_request;
pub use words::{
    AmountRule, Attention, DisputeStage, DisputeStatus, EventSource, EventStatus, Mode, ObjectKind,
    PaymentSource, PaymentStatus, RefundStatus,
};
#[cfg(feature = "subscriptions")]
pub use words::{BillingReason, CollectionMethod, SubscriptionStatus};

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
    stage: Stage,
    restore_number: RestoreNumber,
    product_kinds: HashSet<String>,
    audit: AuditTable,
    alerts: Arc<dyn AlertSink>,
    /// Act as step 2 did, which knew nothing of subscriptions.
    #[cfg(test)]
    is_previous_build: bool,
}

/// One account in use, with what Stripe said it is.
struct LiveAccount {
    id: Uuid,
    provider_account_id: String,
    mode: Mode,
    secrets: Vec<underlay_core::secret::HmacSecret>,
    stripe: stripe::StripeClient,
    confirmed: AtomicBool,
    watch: Mutex<alerts::RefusalWatch>,
}

impl Payments {
    fn account(&self, name: &AccountName) -> PaymentResult<&LiveAccount> {
        self.inner
            .accounts
            .get(name)
            .ok_or(PaymentError::AccountUnknown)
    }

    fn account_by_id(&self, id: Uuid) -> PaymentResult<(&AccountName, &LiveAccount)> {
        let mut accounts = self.inner.accounts.iter();
        accounts
            .find(|(_, account)| account.id == id)
            .ok_or(PaymentError::AccountUnknown)
    }

    /// What the product supplied, once it has moved its payments over.
    fn product(&self) -> PaymentResult<&Product> {
        match &self.inner.stage {
            Stage::Receive => Err(PaymentError::NotReady),
            Stage::Ready(product) | Stage::Switch(product) => Ok(product),
        }
    }

    fn switched(&self) -> Option<&Product> {
        match &self.inner.stage {
            Stage::Switch(product) => Some(product),
            Stage::Receive | Stage::Ready(_) => None,
        }
    }

    fn has_old_subscriptions(&self) -> bool {
        self.product()
            .is_ok_and(|product| product.old_subscriptions)
    }

    /// Do we read and record subscriptions? Without the feature, never.
    fn takes_subscriptions(&self) -> bool {
        #[cfg(test)]
        if self.inner.is_previous_build {
            return false;
        }
        rows::HAS_SUBSCRIPTIONS && self.product().is_ok()
    }

    /// Does the old handler still decide what happens to a subscription, while
    /// the hook decides the rest?
    fn hands_over_subscriptions(&self) -> bool {
        self.takes_subscriptions() && self.has_old_subscriptions() && self.switched().is_some()
    }

    /// The events that a job of ours reads, as SQL.
    fn owned(&self) -> &'static str {
        if self.takes_subscriptions() {
            "object_id IS NOT NULL"
        } else {
            "object_id IS NOT NULL AND kind NOT LIKE 'customer.subscription.%'"
        }
    }

    /// The events that old code finished and that we have not read, as SQL.
    fn unread(&self) -> &'static str {
        if self.takes_subscriptions() {
            read::UNREAD_BY_ALL
        } else {
            read::UNREAD
        }
    }

    /// Write down who did something, and why.
    async fn audit(
        &self,
        conn: &mut PgConnection,
        (resource, id): (&str, Uuid),
        by: Actor,
        action: &str,
        details: serde_json::Value,
    ) -> PaymentResult<()> {
        let entry = start::audit_entry(resource, id, by.staff(), action, details);
        underlay_db::audit::append_audit_log_to_table(conn, &self.inner.audit, entry).await?;
        Ok(())
    }

    fn alert(&self, account: &AccountName, problem: PaymentProblem) {
        self.inner.alerts.raise(PaymentAlert {
            account: account.clone(),
            problem,
        });
    }

    /// Did Stripe confirm this account's key since start-up? If not, it did not
    /// answer, and the key is the one it last confirmed. Nothing is read or
    /// applied until it does; every job asks again.
    ///
    /// # Errors
    ///
    /// [`PaymentError::AccountUnknown`] if settings do not name the account.
    pub fn is_confirmed(&self, account: &AccountName) -> PaymentResult<bool> {
        self.account(account)
            .map(|account| account.confirmed.load(Ordering::Acquire))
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
