//! The few fields read from each Stripe object. There is none for a card, a
//! name, an address or free text, so none can be stored.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::event::is_plain_id;
use crate::stripe::Listed;
use crate::view::{is_currency, DisputeView, Money, RefundView, SubscriptionItem};
use crate::words::{BillingReason, DisputeStage, DisputeStatus, PaymentStatus, RefundStatus};

/// A Stripe ID. Anything else makes the whole reply unreadable.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Id(pub String);

impl TryFrom<String> for Id {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        is_plain_id(&id).then_some(Self(id)).ok_or("not an ID")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Currency(pub String);

impl TryFrom<String> for Currency {
    type Error = &'static str;

    fn try_from(word: String) -> Result<Self, Self::Error> {
        is_currency(&word)
            .then_some(Self(word))
            .ok_or("not a currency")
    }
}

/// An amount that can never be below 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "i64")]
pub(crate) struct Amount(pub i64);

impl TryFrom<i64> for Amount {
    type Error = &'static str;

    fn try_from(amount: i64) -> Result<Self, Self::Error> {
        (amount >= 0).then_some(Self(amount)).ok_or("below 0")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "i64")]
pub(crate) struct Time(pub DateTime<Utc>);

impl TryFrom<i64> for Time {
    type Error = &'static str;

    fn try_from(seconds: i64) -> Result<Self, Self::Error> {
        DateTime::from_timestamp(seconds, 0)
            .map(Self)
            .ok_or("not a time")
    }
}

/// Our ID, if the object carries one. Everything else in `metadata` is dropped.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct Metadata {
    #[serde(default)]
    underlay_payment_id: Option<String>,
    #[serde(default)]
    underlay_subscription_id: Option<String>,
}

impl Metadata {
    pub(crate) fn payment(&self) -> Option<Uuid> {
        self.underlay_payment_id.as_deref()?.parse().ok()
    }

    pub(crate) fn subscription(&self) -> Option<Uuid> {
        self.underlay_subscription_id.as_deref()?.parse().ok()
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Session {
    pub id: Id,
    pub livemode: bool,
    pub mode: String,
    pub status: String,
    pub created: Time,
    payment_status: String,
    pub currency: Option<Currency>,
    pub payment_intent: Option<Id>,
    pub invoice: Option<Id>,
    pub subscription: Option<Id>,
    total_details: Option<TotalDetails>,
    pub metadata: Option<Metadata>,
}

#[derive(Debug, Deserialize)]
struct TotalDetails {
    amount_discount: Amount,
}

impl Session {
    pub(crate) fn discount(&self) -> i64 {
        self.total_details
            .as_ref()
            .map_or(0, |details| details.amount_discount.0)
    }

    /// `intent` is the status of its payment intent, if it has one.
    pub(crate) fn status(&self, intent: Option<&str>) -> PaymentStatus {
        match (self.status.as_str(), self.payment_status.as_str()) {
            ("open", _) => PaymentStatus::Open,
            ("expired", _) => PaymentStatus::Ended,
            ("complete", "paid" | "no_payment_required") => PaymentStatus::Paid,
            // A finished checkout whose payment failed cannot be paid again.
            ("complete", "unpaid") => match intent {
                Some("requires_payment_method") => PaymentStatus::Ended,
                Some(status) => intent_status(status),
                None => PaymentStatus::Processing,
            },
            _ => PaymentStatus::Unknown,
        }
    }
}

pub(crate) fn intent_status(status: &str) -> PaymentStatus {
    match status {
        "requires_payment_method" | "requires_confirmation" | "requires_action" => {
            PaymentStatus::Open
        }
        "processing" | "requires_capture" => PaymentStatus::Processing,
        "succeeded" => PaymentStatus::Paid,
        "canceled" => PaymentStatus::Ended,
        _ => PaymentStatus::Unknown,
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Intent {
    pub id: Id,
    pub livemode: bool,
    pub status: String,
    pub amount_received: Amount,
    pub currency: Currency,
    /// Asked for whole, for its time.
    pub latest_charge: Option<LatestCharge>,
    pub metadata: Option<Metadata>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct LatestCharge {
    pub id: Id,
    pub created: Time,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Charge {
    pub id: Id,
    pub livemode: bool,
    status: String,
    captured: bool,
    pub amount_captured: Amount,
    pub currency: Currency,
    pub created: Time,
    pub payment_intent: Option<Id>,
    pub metadata: Option<Metadata>,
}

impl Charge {
    /// In a payment intent's words, for a charge made without one.
    pub(crate) fn status(&self) -> &'static str {
        match self.status.as_str() {
            "succeeded" if self.captured => "succeeded",
            "succeeded" => "requires_capture",
            "pending" => "processing",
            "failed" => "canceled",
            _ => "",
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Invoice {
    pub id: Id,
    pub livemode: bool,
    status: String,
    pub created: Time,
    pub currency: Currency,
    total: i64,
    billing_reason: Option<String>,
    lines: Option<Lines>,
    starting_balance: i64,
    ending_balance: Option<i64>,
    total_discount_amounts: Option<Vec<Discount>>,
    /// Only sent when asked for.
    pub amount_paid_off_stripe: Amount,
    pub pre_payment_credit_notes_amount: Amount,
    pub post_payment_credit_notes_amount: Amount,
    status_transitions: Transitions,
    parent: Option<InvoiceParent>,
    pub metadata: Option<Metadata>,
}

#[derive(Debug, Deserialize)]
struct Discount {
    amount: Amount,
}

#[derive(Debug, Deserialize)]
struct Transitions {
    paid_at: Option<Time>,
}

#[derive(Debug, Deserialize)]
struct InvoiceParent {
    subscription_details: Option<SubscriptionDetails>,
}

#[derive(Debug, Deserialize)]
struct SubscriptionDetails {
    subscription: Option<Id>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Lines {
    pub has_more: bool,
    data: Vec<Line>,
}

/// An invoice in a list. Only the first of its lines are there.
#[derive(Debug, Deserialize)]
pub(crate) struct ListedInvoice {
    pub id: Id,
    pub status: String,
    pub created: Time,
    pub lines: Lines,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Line {
    id: Id,
    period: LinePeriod,
    parent: Option<LineParent>,
}

#[derive(Debug, Deserialize)]
struct LinePeriod {
    start: Time,
    end: Time,
}

#[derive(Debug, Deserialize)]
struct LineParent {
    #[serde(rename = "type")]
    kind: String,
    subscription_item_details: Option<ItemDetails>,
}

#[derive(Debug, Deserialize)]
struct ItemDetails {
    #[serde(default)]
    proration: bool,
}

impl LineParent {
    /// Is it for the plan itself, and not for part of a period?
    fn is_plan(&self) -> bool {
        let details = self.subscription_item_details.as_ref();
        self.kind == "subscription_item_details" && !details.is_some_and(|item| item.proration)
    }
}

impl Lines {
    fn has_plan(&self) -> bool {
        let mut parents = self.data.iter().filter_map(|line| line.parent.as_ref());
        parents.any(LineParent::is_plan)
    }

    /// What these pay for, in time. A line for the plan says it best, and one
    /// that also settles an earlier change is for the later time.
    pub(crate) fn period(&self) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let line = self.data.iter().max_by_key(|line| {
            let is_plan = line.parent.as_ref().is_some_and(LineParent::is_plan);
            (is_plan, line.period.end.0)
        })?;
        Some((line.period.start.0, line.period.end.0))
    }
}

impl Invoice {
    /// `processing` is whether one of its payments is on its way.
    pub(crate) fn status(&self, processing: bool) -> PaymentStatus {
        match self.status.as_str() {
            "draft" | "open" | "uncollectible" if processing => PaymentStatus::Processing,
            "draft" | "open" | "uncollectible" => PaymentStatus::Open,
            "paid" => PaymentStatus::Paid,
            "void" => PaymentStatus::Ended,
            _ => PaymentStatus::Unknown,
        }
    }

    pub(crate) fn is_uncollectible(&self) -> bool {
        self.status == "uncollectible"
    }

    /// The customer's own credit that it used. Credit is a balance below 0, and
    /// using it moves the balance up. A void invoice gives it back.
    pub(crate) fn credit(&self) -> i64 {
        match self.ending_balance {
            Some(ending) if self.status != "void" => ending
                .saturating_sub(self.starting_balance)
                .min(self.starting_balance.saturating_neg())
                .max(0),
            _ => 0,
        }
    }

    pub(crate) fn discount(&self) -> i64 {
        let amounts = self.total_discount_amounts.iter().flatten();
        amounts.map(|discount| discount.amount.0).sum()
    }

    pub(crate) fn paid_at(&self) -> Option<DateTime<Utc>> {
        self.status_transitions.paid_at.map(|time| time.0)
    }

    pub(crate) fn has_subscription(&self) -> bool {
        self.parent
            .as_ref()
            .is_some_and(|parent| parent.subscription_details.is_some())
    }

    pub(crate) fn subscription(&self) -> Option<&Id> {
        let details = self.parent.as_ref()?.subscription_details.as_ref()?;
        details.subscription.as_ref()
    }

    /// What it asks for in all: its total, and any debt it collects from the
    /// customer's balance, less any it leaves there. Stripe marks an invoice too
    /// small to charge as paid, and adds it to the balance.
    pub(crate) fn asked(&self) -> i64 {
        let debt = |balance: i64| balance.max(0);
        let left = self.ending_balance.map_or(0, |ending| {
            debt(ending).saturating_sub(debt(self.starting_balance))
        });
        self.total.saturating_sub(left).max(0)
    }

    pub(crate) fn has_more_lines(&self) -> bool {
        self.lines.as_ref().is_some_and(|lines| lines.has_more)
    }

    pub(crate) fn set_lines(&mut self, data: Vec<Line>) {
        self.lines = Some(Lines {
            has_more: false,
            data,
        });
    }

    /// What it pays for, in time. An invoice's own period is not that.
    pub(crate) fn period(&self) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        self.lines.as_ref()?.period()
    }

    pub(crate) fn reason(&self) -> BillingReason {
        match self.billing_reason.as_deref() {
            Some("subscription_create" | "quote_accept") => BillingReason::First,
            Some("subscription_cycle") => BillingReason::Renewal,
            Some("subscription_update" | "subscription_threshold") => BillingReason::Change,
            _ => BillingReason::Manual,
        }
    }
}

/// One payment applied to one invoice.
#[derive(Debug, Deserialize)]
pub(crate) struct InvoicePayment {
    pub id: Id,
    pub invoice: Id,
    pub status: String,
    pub payment: AppliedMoney,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AppliedMoney {
    pub payment_intent: Option<Id>,
    pub charge: Option<Id>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CreditNote {
    pub id: Id,
    pub invoice: Id,
    status: String,
    post_payment_amount: Amount,
    refunds: Vec<CreditNoteRefund>,
}

#[derive(Debug, Deserialize)]
struct CreditNoteRefund {
    amount_refunded: Amount,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl CreditNote {
    /// What it gave back in a way that is not one of our refund rows.
    pub(crate) fn credited_back(&self) -> i64 {
        if self.status == "void" {
            return 0;
        }
        let refunds = self.refunds.iter();
        let refunded: i64 = refunds
            .filter(|refund| refund.kind.as_deref() != Some("payment_record_refund"))
            .map(|refund| refund.amount_refunded.0)
            .sum();
        self.post_payment_amount.0.saturating_sub(refunded).max(0)
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Refund {
    pub id: Id,
    amount: Amount,
    currency: Currency,
    status: Option<String>,
    created: Time,
    pub payment_intent: Option<Id>,
    pub charge: Option<Id>,
}

impl Refund {
    /// The row, and whether its status is one we know.
    pub(crate) fn view(&self) -> (RefundView, bool) {
        let (status, known) = match self.status.as_deref() {
            Some("pending" | "requires_action") => (RefundStatus::Pending, true),
            Some("succeeded") => (RefundStatus::Succeeded, true),
            Some("failed") => (RefundStatus::Failed, true),
            Some("canceled") => (RefundStatus::Cancelled, true),
            _ => (RefundStatus::Pending, false),
        };
        let view = RefundView {
            id: self.id.0.clone(),
            amount: Money {
                currency: self.currency.0.clone(),
                amount: self.amount.0,
            },
            status,
            requested_at: self.created.0,
        };
        (view, known)
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Dispute {
    pub id: Id,
    pub livemode: bool,
    amount: Amount,
    currency: Currency,
    status: String,
    reason: Option<String>,
    created: Time,
    evidence_details: Option<EvidenceDetails>,
    pub payment_intent: Option<Id>,
    pub charge: Option<Id>,
}

#[derive(Debug, Deserialize)]
struct EvidenceDetails {
    due_by: Option<Time>,
}

impl Dispute {
    /// The row, and whether its status is one we know.
    pub(crate) fn view(&self) -> (DisputeView, bool) {
        use {DisputeStage as Stage, DisputeStatus as Status};
        let (stage, status, known) = match self.status.as_str() {
            "warning_needs_response" | "warning_under_review" => {
                (Stage::Inquiry, Status::Open, true)
            }
            "warning_closed" => (Stage::Inquiry, Status::Closed, true),
            "needs_response" | "under_review" | "appeal_needs_response" | "appeal_under_review" => {
                (Stage::Dispute, Status::Open, true)
            }
            "won" => (Stage::Dispute, Status::Won, true),
            "lost" => (Stage::Dispute, Status::Lost, true),
            "prevented" => (Stage::Dispute, Status::Closed, true),
            _ => (Stage::Dispute, Status::Open, false),
        };
        // Stripe's codes are plain words. Anything else could be free text.
        let code = |word: &String| is_plain_id(word).then(|| word.clone());
        let view = DisputeView {
            id: self.id.0.clone(),
            amount: Money {
                currency: self.currency.0.clone(),
                amount: self.amount.0,
            },
            stage,
            status,
            provider_status: code(&self.status).unwrap_or_else(|| "unreadable".to_owned()),
            reason: self.reason.as_ref().and_then(code),
            respond_by: self
                .evidence_details
                .as_ref()
                .and_then(|details| details.due_by)
                .map(|time| time.0),
            opened_at: self.created.0,
        };
        (view, known)
    }
}

macro_rules! listed {
    ($($name:ident),+) => {$(
        impl Listed for $name {
            fn id(&self) -> &str {
                &self.id.0
            }
        }
    )+};
}

/// A subscription, with its items. Stripe keeps periods on those.
#[derive(Debug, Deserialize)]
pub(crate) struct Subscription {
    pub id: Id,
    pub livemode: bool,
    pub status: String,
    pub collection_method: Option<String>,
    /// Only compared with another's, and never stored.
    pub customer: Option<Id>,
    pub latest_invoice: Option<Id>,
    cancel_at: Option<Time>,
    cancel_at_period_end: bool,
    ended_at: Option<Time>,
    /// A change that waits for its invoice to be paid. If it never is, Stripe
    /// voids the invoice and keeps the plan as it was.
    pending_update: Option<serde::de::IgnoredAny>,
    pub items: Items,
    pub metadata: Option<Metadata>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Items {
    pub has_more: bool,
    pub data: Vec<Item>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Item {
    id: Id,
    price: Price,
    quantity: Option<i64>,
    current_period_start: Time,
    current_period_end: Time,
}

#[derive(Debug, Deserialize)]
struct Price {
    /// The seller may have chosen it, so it can hold anything.
    id: String,
}

impl Subscription {
    /// Does an invoice say whether the time it is in now is paid for? It was made
    /// since then began, or ends when that does.
    ///
    /// Money back for a plan they have left is not about now. An invoice for one
    /// that they still owe is: Stripe gives credit for it even so.
    pub(crate) fn is_for_now(&self, status: &str, made: Time, lines: &Lines) -> bool {
        let ends = lines.period().map(|(_, end)| end);
        let is_owed = !matches!(status, "paid" | "void");
        let began = (self.items.data.iter()).map(|item| item.current_period_start.0);
        let is_since = |began| made.0 >= began || (is_owed && ends > Some(began));
        ends.is_some_and(|end| self.ends(end)) || began.max().is_some_and(is_since)
    }

    fn ends(&self, at: DateTime<Utc>) -> bool {
        let mut items = self.items.data.iter();
        items.any(|item| item.current_period_end.0 == at)
    }

    /// The same, for one that was read whole. Not a void one that staff made. Not
    /// one for a change that Stripe has not made, and may never: it waits to be
    /// paid, or is void and the plan is not in the period it was for.
    pub(crate) fn counts(&self, bill: &Invoice) -> bool {
        if bill.status == "void" && bill.billing_reason.as_deref() == Some("manual") {
            return false;
        }
        let is_latest = self.latest_invoice.as_ref() == Some(&bill.id);
        if bill.reason() == BillingReason::Change {
            let waits = is_latest && self.pending_update.is_some();
            let was_made = || {
                let lines = bill.lines.as_ref().filter(|lines| lines.has_plan());
                let period = lines.and_then(Lines::period);
                period.is_some_and(|(_, end)| self.ends(end))
            };
            if waits || (bill.status == "void" && !was_made()) {
                return false;
            }
        }
        let is_for_now = |lines| self.is_for_now(&bill.status, bill.created, lines);
        is_latest || bill.lines.as_ref().is_some_and(is_for_now)
    }

    pub(crate) fn items(&self) -> Vec<SubscriptionItem> {
        let items = self.items.data.iter().map(|item| SubscriptionItem {
            price: item.price.id.clone(),
            quantity: item.quantity,
            period_start: item.current_period_start.0,
            period_end: item.current_period_end.0,
        });
        items.collect()
    }

    /// Stripe does not promise a time for one that ends with its period.
    pub(crate) fn cancel_at(&self) -> Option<DateTime<Utc>> {
        let last = || self.items.data.iter().map(|item| item.current_period_end.0);
        let period_end = self.cancel_at_period_end.then(|| last().max()).flatten();
        self.cancel_at.map(|time| time.0).or(period_end)
    }

    pub(crate) fn ended_at(&self) -> Option<DateTime<Utc>> {
        self.ended_at.map(|time| time.0)
    }
}

listed!(
    CreditNote,
    Dispute,
    InvoicePayment,
    Item,
    Line,
    ListedInvoice,
    Refund,
    Session
);

/// Enough of a listed object to see whether it carries our ID.
#[derive(Debug, Deserialize)]
pub(crate) struct Carrier {
    pub id: Id,
    pub created: Time,
    /// Only a checkout has one.
    pub mode: Option<String>,
    pub metadata: Option<Metadata>,
}

listed!(Carrier);

/// Enough of a subscription to see whose it is at Stripe.
#[derive(Debug, Deserialize)]
pub(crate) struct Billed {
    pub id: Id,
    pub livemode: bool,
    pub customer: Option<Id>,
}
