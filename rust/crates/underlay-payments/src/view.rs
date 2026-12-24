//! What a payment looks like to the product, and what the product supplies.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::{HookError, PaymentError, PaymentResult};
use crate::event::is_plain_id;
use crate::settings::AccountName;
use crate::words::{
    AmountRule, Attention, BillingReason, CollectionMethod, DisputeStage, DisputeStatus,
    ObjectKind, PaymentStatus, RefundStatus, SubscriptionStatus,
};

/// The purpose of a subscription's own payments. The product may not use it.
pub(crate) const SUBSCRIPTION: &str = "subscription";

/// What the product supplies. `conn` is the open transaction: do not commit it
/// or call the network, and do not lock an account in it.
#[async_trait]
pub trait PaymentProduct: Send + Sync + 'static {
    /// Set your own rows from `change.now`. It may be called again with the
    /// same facts. Decide access with [`PaymentView::kept`], not
    /// [`PaymentView::is_settled`] alone: a payment and its refund can arrive
    /// in one call.
    async fn payment_changed(
        &self,
        conn: &mut PgConnection,
        change: &PaymentChange,
    ) -> Result<Told, HookError>;

    /// Set your own rows from `change.now`, as for a payment. `Active` does not
    /// mean paid: decide access with [`SubscriptionView::is_paid_up`], and add
    /// any grace of your own.
    ///
    /// A record can have had several. News of one that is over must not take
    /// away what another gives.
    #[cfg(feature = "subscriptions")]
    async fn subscription_changed(
        &self,
        conn: &mut PgConnection,
        change: &SubscriptionChange,
    ) -> Result<Told, HookError>;

    /// Does this person still exist? Reads only; takes no lock. Say no once
    /// their account is closed, at the latest in the transaction that calls
    /// [`Payments::forget_person`](crate::Payments::forget_person).
    async fn person_active(&self, conn: &mut PgConnection, person: Uuid)
        -> Result<bool, HookError>;
}

/// One call of the product's hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentChange {
    pub now: PaymentView,
    pub why: Why,
}

/// One call of the product's hook about a subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionChange {
    pub now: SubscriptionView,
    pub why: Why,
}

/// Why the hook was called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Why {
    /// Something happened at Stripe.
    Event,
    /// The same, but its event never reached us. Do all that an event would.
    CatchUp,
    /// The database was restored and is still held, so a receipt may have gone
    /// out before. Put access right without sending one.
    Restore,
    /// Staff asked.
    Support,
}

/// What the hook did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    Done,
    /// It could not act. Staff see the payment flagged with this short fixed
    /// word, until the hook next returns [`Told::Done`].
    Flag(&'static str),
}

/// Our ID for a payment. Put it in Stripe's `metadata` under
/// [`PAYMENT_ID_METADATA`](crate::PAYMENT_ID_METADATA).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, sqlx::Type)]
#[sqlx(transparent)]
#[serde(transparent)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PaymentId(pub Uuid);

impl std::fmt::Display for PaymentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Our ID for a subscription. Put it in the `metadata` of the subscription and of
/// its checkout, under
/// [`SUBSCRIPTION_ID_METADATA`](crate::SUBSCRIPTION_ID_METADATA).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, sqlx::Type)]
#[sqlx(transparent)]
#[serde(transparent)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SubscriptionId(pub Uuid);

impl std::fmt::Display for SubscriptionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// The product's own row that a payment is for. Never a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentRecordRef))]
pub struct RecordRef {
    pub(crate) kind: String,
    pub(crate) id: String,
    pub(crate) purpose: String,
}

impl RecordRef {
    /// `kind` is a word such as `order`, and `id` the row's ID.
    ///
    /// # Errors
    ///
    /// A kind takes 1 to 64 lowercase letters, digits, hyphens and underscores.
    /// An ID takes 1 to 200 visible ASCII characters.
    pub fn new(kind: &str, id: &str) -> PaymentResult<Self> {
        if AccountName::new(kind).is_err() {
            return Err(PaymentError::Invalid("a record's kind is not a plain word"));
        }
        if id.is_empty() || id.len() > 200 || !id.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(PaymentError::Invalid("a record's ID is not a plain ID"));
        }
        Ok(Self {
            kind: kind.to_owned(),
            id: id.to_owned(),
            purpose: "main".to_owned(),
        })
    }

    /// Say which of the record's payments this is, such as `deposit`. It is
    /// `main` otherwise.
    ///
    /// # Errors
    ///
    /// Takes the same words as a kind, except `subscription`, which is ours.
    pub fn with_purpose(mut self, purpose: &str) -> PaymentResult<Self> {
        if AccountName::new(purpose).is_err() || purpose == SUBSCRIPTION {
            return Err(PaymentError::Invalid("a payment's purpose cannot be used"));
        }
        purpose.clone_into(&mut self.purpose);
        Ok(self)
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn purpose(&self) -> &str {
        &self.purpose
    }
}

/// An amount in the currency's smallest unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentMoney))]
pub struct Money {
    /// Three small letters, such as `gbp`.
    pub currency: String,
    pub amount: i64,
}

/// What was asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentExpectedAmount))]
pub struct ExpectedAmount {
    pub(crate) currency: String,
    pub(crate) amount: i64,
    pub(crate) rule: AmountRule,
}

impl ExpectedAmount {
    /// # Errors
    ///
    /// Refuses a currency that is not three small letters, and an amount below 0.
    pub fn new(currency: &str, amount: i64, rule: AmountRule) -> PaymentResult<Self> {
        if !is_currency(currency) {
            return Err(PaymentError::Invalid("a currency is three small letters"));
        }
        if amount < 0 {
            return Err(PaymentError::Invalid("an amount cannot be below 0"));
        }
        Ok(Self {
            currency: currency.to_owned(),
            amount,
            rule,
        })
    }

    pub fn currency(&self) -> &str {
        &self.currency
    }

    pub fn amount(&self) -> i64 {
        self.amount
    }

    pub fn rule(&self) -> AmountRule {
        self.rule
    }
}

pub(crate) fn is_currency(word: &str) -> bool {
    word.len() == 3 && word.bytes().all(|byte| byte.is_ascii_lowercase())
}

/// A Stripe object that a payment has or should have.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentStripeObject))]
pub struct StripeObject {
    pub(crate) kind: ObjectKind,
    pub(crate) id: String,
}

impl StripeObject {
    /// # Errors
    ///
    /// Refuses anything that is not shaped like one of Stripe's IDs.
    pub fn new(kind: ObjectKind, id: &str) -> PaymentResult<Self> {
        if !is_plain_id(id) {
            return Err(PaymentError::Invalid("that is not a Stripe ID"));
        }
        Ok(Self {
            kind,
            id: id.to_owned(),
        })
    }

    pub fn kind(&self) -> ObjectKind {
        self.kind
    }

    /// Stripe's ID, such as `cs_…`.
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// Everything known about one payment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PaymentView {
    pub id: PaymentId,
    /// The product's name for the account.
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub account: AccountName,
    /// Empty when unmatched.
    pub record: Option<RecordRef>,
    /// Empty for a guest, or once the person is cleared. For an unmatched one of a
    /// subscription, see the subscription's.
    pub person: Option<Uuid>,
    pub status: PaymentStatus,
    pub expected: Option<ExpectedAmount>,
    /// All money taken so far, in Stripe's currency. Empty until it reports one.
    pub paid: Option<Money>,
    /// The customer's Stripe credit used instead of money. This and the next two
    /// are in the same currency as `paid`.
    pub credit: i64,
    pub discount: i64,
    /// Given back by a credit note in a way that is not a refund.
    pub credited_back: i64,
    pub paid_at: Option<DateTime<Utc>>,
    /// Marked paid in Stripe with no card payment, such as a bank transfer.
    pub paid_outside: bool,
    /// True only while the invoice last read is marked uncollectible in Stripe.
    /// Status stays `open` (or `processing`), because it can still be paid.
    pub uncollectible: bool,
    pub refunds: Vec<RefundView>,
    pub disputes: Vec<DisputeView>,
    /// The Stripe objects it is made of. A change in these alone is not told.
    pub objects: Vec<StripeObject>,
    pub flags: Vec<Attention>,
    /// The subscription it pays for, if any.
    #[cfg(feature = "subscriptions")]
    pub subscription: Option<SubscriptionLink>,
}

/// Which subscription a payment is for. The payment has its record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentSubscriptionLink))]
pub struct SubscriptionLink {
    pub id: SubscriptionId,
    /// The time it pays for, as far as Stripe says.
    pub period_start: Option<DateTime<Utc>>,
    pub period_end: Option<DateTime<Utc>>,
    pub reason: BillingReason,
}

/// Everything known about one subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentSubscriptionView))]
pub struct SubscriptionView {
    pub id: SubscriptionId,
    /// The product's name for the account.
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub account: AccountName,
    /// Stripe's ID, `sub_…`. Empty until Stripe has made it.
    pub provider_id: Option<String>,
    /// Empty when unmatched.
    pub record: Option<RecordRef>,
    /// Empty for someone with no account, or once the person is cleared.
    ///
    /// An unmatched one can have the person of another that the same ask made.
    /// It gives them nothing, and your hook is told no person until it is matched.
    pub person: Option<Uuid>,
    /// `Active` does not mean paid.
    pub status: SubscriptionStatus,
    pub items: Vec<SubscriptionItem>,
    pub collection_method: Option<CollectionMethod>,
    /// The payment for its latest invoice, which may be for a small change. Not
    /// for a change that Stripe has not made because nobody paid for it.
    pub latest_payment: Option<PaymentView>,
    /// Something else for the time it is in now is not paid, or not kept in full.
    pub earlier_unpaid: bool,
    pub cancel_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub flags: Vec<Attention>,
}

#[cfg(feature = "subscriptions")]
impl SubscriptionView {
    /// Is everything for the time it is in now paid, and still kept? Never for
    /// one that is paused, or in a state we do not know. It says nothing of
    /// whether the subscription is over.
    ///
    /// Stripe leaves a renewal's invoice open for about an hour before it takes
    /// the money, and this is false until it has. For one paid by invoice, that
    /// is until the customer pays.
    pub fn is_paid_up(&self) -> bool {
        use SubscriptionStatus::{Active, Paused, Trialing, Unknown};
        let is_latest_paid = match &self.latest_payment {
            Some(latest) => latest.is_kept_in_full(),
            // Stripe bills some plans only after the first period.
            None => matches!(self.status, Active | Trialing),
        };
        !matches!(self.status, Paused | Unknown) && !self.earlier_unpaid && is_latest_paid
    }
}

/// One thing a subscription is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentSubscriptionItem))]
pub struct SubscriptionItem {
    /// Stripe's ID, `price_…`, or one the seller chose.
    pub price: String,
    /// Empty for one charged by use.
    pub quantity: Option<i64>,
    pub period_start: DateTime<Utc>,
    pub period_end: DateTime<Utc>,
}

/// One refund.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentRefundView))]
pub struct RefundView {
    /// Stripe's ID, `re_…`.
    pub id: String,
    pub amount: Money,
    pub status: RefundStatus,
    pub requested_at: DateTime<Utc>,
}

/// One dispute, or a bank's question before one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentDisputeView))]
pub struct DisputeView {
    /// Stripe's ID, `dp_…`.
    pub id: String,
    pub amount: Money,
    pub stage: DisputeStage,
    pub status: DisputeStatus,
    /// Stripe's own word.
    pub provider_status: String,
    pub reason: Option<String>,
    pub respond_by: Option<DateTime<Utc>>,
    pub opened_at: DateTime<Utc>,
}

impl RefundView {
    fn counts(&self) -> bool {
        matches!(self.status, RefundStatus::Pending | RefundStatus::Succeeded)
    }
}

impl DisputeView {
    fn holds(&self) -> bool {
        self.stage == DisputeStage::Dispute
            && matches!(self.status, DisputeStatus::Open | DisputeStatus::Lost)
    }
}

impl SubscriptionView {
    /// What the hook is told: nobody, for one with no record.
    pub(crate) fn for_hook(mut self) -> Self {
        self.person = self.person.filter(|_| self.record.is_some());
        self.latest_payment = self.latest_payment.map(PaymentView::for_hook);
        self
    }
}

impl PaymentView {
    /// What the hook is told: nobody, for one with no record.
    pub(crate) fn for_hook(mut self) -> Self {
        self.person = self.person.filter(|_| self.record.is_some());
        self
    }

    /// Was it paid as asked, before any refund or dispute?
    pub fn is_settled(&self) -> bool {
        self.status == PaymentStatus::Paid
            && self.record.is_some()
            && !self.flags.contains(&Attention::GoesBackwards)
            && match (self.owed(), self.taken()) {
                (Some(owed), Some(taken)) => {
                    owed.currency == taken.currency && taken.amount >= owed.amount
                }
                _ => false,
            }
    }

    /// What should be paid. For [`AmountRule::UpTo`], less Stripe's discount.
    pub fn owed(&self) -> Option<Money> {
        let expected = self.expected.as_ref()?;
        let same_currency = self
            .paid
            .as_ref()
            .is_some_and(|paid| paid.currency == expected.currency);
        let discount = match expected.rule {
            AmountRule::UpTo if same_currency => self.discount,
            _ => 0,
        };
        Some(Money {
            currency: expected.currency.clone(),
            amount: expected.amount.saturating_sub(discount).max(0),
        })
    }

    /// What is left after refunds and disputes, never below 0. Give full access
    /// while [`is_settled`](Self::is_settled) is true and this is at least
    /// [`owed`](Self::owed).
    pub fn kept(&self) -> Option<Money> {
        let mut kept = self.taken()?;
        kept.amount = kept.amount.saturating_sub(self.credited_back);
        for lost in self.given_back() {
            // One in another currency cannot be compared, so it counts against
            // the whole payment.
            kept.amount = if lost.currency == kept.currency {
                kept.amount.saturating_sub(lost.amount)
            } else {
                0
            };
        }
        kept.amount = kept.amount.max(0);
        Some(kept)
    }

    /// Paid, with nothing given back, whether or not we know its record.
    pub(crate) fn is_kept_in_full(&self) -> bool {
        self.status == PaymentStatus::Paid
            && !self.flags.contains(&Attention::GoesBackwards)
            && match (self.owed(), self.kept()) {
                (Some(owed), Some(kept)) => {
                    owed.currency == kept.currency && kept.amount >= owed.amount
                }
                _ => false,
            }
    }

    /// Money and credit, before anything was given back.
    pub(crate) fn taken(&self) -> Option<Money> {
        let paid = self.paid.as_ref()?;
        Some(Money {
            currency: paid.currency.clone(),
            amount: paid.amount.saturating_add(self.credit),
        })
    }

    /// Refunds and disputes that count.
    pub(crate) fn given_back(&self) -> impl Iterator<Item = &Money> {
        let refunds = self.refunds.iter().filter(|refund| refund.counts());
        let disputes = self.disputes.iter().filter(|dispute| dispute.holds());
        refunds
            .map(|refund| &refund.amount)
            .chain(disputes.map(|dispute| &dispute.amount))
    }
}
