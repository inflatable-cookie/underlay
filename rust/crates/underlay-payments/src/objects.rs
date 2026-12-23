//! The few fields read from each Stripe object. There is none for a card, a
//! name, an address or free text, so none can be stored.

use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::event::is_plain_id;
use crate::stripe::Listed;
use crate::view::{is_currency, DisputeView, Money, RefundView};
use crate::words::{DisputeStage, DisputeStatus, PaymentStatus, RefundStatus};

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
}

impl Metadata {
    pub(crate) fn payment(&self) -> Option<Uuid> {
        self.underlay_payment_id.as_deref()?.parse().ok()
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Session {
    pub id: Id,
    pub livemode: bool,
    pub mode: String,
    status: String,
    payment_status: String,
    pub currency: Option<Currency>,
    pub payment_intent: Option<Id>,
    pub invoice: Option<Id>,
    pub subscription: Option<Id>,
    pub recovered_from: Option<Id>,
    total_details: Option<TotalDetails>,
    after_expiration: Option<AfterExpiration>,
    pub metadata: Option<Metadata>,
}

#[derive(Debug, Deserialize)]
struct TotalDetails {
    amount_discount: Amount,
}

#[derive(Debug, Deserialize)]
struct AfterExpiration {
    recovery: Option<Recovery>,
}

#[derive(Debug, Deserialize)]
struct Recovery {
    enabled: bool,
    expires_at: Option<Time>,
}

impl Session {
    pub(crate) fn discount(&self) -> i64 {
        self.total_details
            .as_ref()
            .map_or(0, |details| details.amount_discount.0)
    }

    /// Until when an expired checkout can still lead to a new one. A checkout
    /// started at the last moment gets a day more.
    pub(crate) fn recovery_until(&self) -> Option<DateTime<Utc>> {
        let recovery = self.after_expiration.as_ref()?.recovery.as_ref()?;
        let expires = recovery.expires_at.filter(|_| recovery.enabled)?;
        (self.status == "expired").then(|| expires.0 + Duration::days(1))
    }

    /// `intent` is the status of its payment intent, if it has one.
    pub(crate) fn status(&self, intent: Option<&str>, now: DateTime<Utc>) -> PaymentStatus {
        match (self.status.as_str(), self.payment_status.as_str()) {
            ("open", _) => PaymentStatus::Open,
            ("expired", _) if self.recovery_until().is_some_and(|until| now < until) => {
                PaymentStatus::Open
            }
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
    pub currency: Currency,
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
struct SubscriptionDetails {}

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

listed!(CreditNote, Dispute, InvoicePayment, Refund);

/// Enough of a listed object to see whether it carries our ID.
#[derive(Debug, Deserialize)]
pub(crate) struct Carrier {
    pub id: Id,
    pub metadata: Option<Metadata>,
}

listed!(Carrier);
