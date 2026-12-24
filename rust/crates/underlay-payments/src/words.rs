//! The words stored in `payment` tables.
//!
//! A newer build may have stored a word this one does not know, so every
//! `parse` returns `None` for it and the caller decides. Unknown never means
//! paid.

use std::fmt;

use serde::{Serialize, Serializer};
use underlay_db::stored_words;

stored_words! {
    /// Which side of Stripe an account is on, as Stripe reports it.
    Mode {
        Test => "test",
        Live => "live",
    }

    /// How an event reached us.
    EventSource {
        Webhook => "webhook",
        CatchUp => "catch_up",
        /// Found by catch-up while held after a restore.
        Restore => "restore",
    }

    /// Where an event has got to.
    EventStatus {
        Received => "received",
        Applied => "applied",
        /// A kind nobody uses.
        Ignored => "ignored",
        /// Given up on. It stays visible.
        Stuck => "stuck",
    }

    /// Where a payment came from.
    PaymentSource {
        Expected => "expected",
        Found => "found",
    }

    /// Where a payment has got to.
    PaymentStatus {
        Open => "open",
        Processing => "processing",
        Paid => "paid",
        Ended => "ended",
        /// Stripe gave a status we do not know. It is not paid.
        Unknown => "unknown",
    }

    /// How the amount paid is compared with the amount asked.
    AmountRule {
        Exact => "exact",
        /// Stripe may apply a discount.
        UpTo => "up_to",
    }

    /// A Stripe object that belongs to a payment.
    ObjectKind {
        CheckoutSession => "checkout_session",
        PaymentIntent => "payment_intent",
        Invoice => "invoice",
        Charge => "charge",
    }

    /// Where a refund has got to. An unknown word counts as pending.
    RefundStatus {
        Pending => "pending",
        Succeeded => "succeeded",
        Failed => "failed",
        Cancelled => "cancelled",
    }

    /// Whether the bank has only asked, or taken the money.
    DisputeStage {
        Inquiry => "inquiry",
        Dispute => "dispute",
    }

    /// Where a dispute has got to.
    DisputeStatus {
        Open => "open",
        Won => "won",
        Lost => "lost",
        Closed => "closed",
    }

    /// Where a subscription has got to: our own two words, then Stripe's.
    SubscriptionStatus {
        /// Stripe has not made it, as far as we know.
        Expected => "expected",
        /// Its checkout can no longer be used.
        NeverStarted => "never_started",
        Trialing => "trialing",
        /// This does not mean paid.
        Active => "active",
        PastDue => "past_due",
        Unpaid => "unpaid",
        Paused => "paused",
        Incomplete => "incomplete",
        IncompleteExpired => "incomplete_expired",
        Canceled => "canceled",
        /// Stripe gave a status we do not know. It gives nothing.
        Unknown => "unknown",
    }

    /// How a subscription is paid.
    CollectionMethod {
        ChargeAutomatically => "charge_automatically",
        SendInvoice => "send_invoice",
    }

    /// Why a subscription made an invoice.
    BillingReason {
        First => "first",
        Renewal => "renewal",
        /// A change to its plan.
        Change => "change",
        Manual => "manual",
    }
}

impl SubscriptionStatus {
    /// Is it over? Coming back is a new subscription.
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::NeverStarted | Self::IncompleteExpired | Self::Canceled
        )
    }
}

/// Staff lists and exports show the stored word.
macro_rules! shown_as_stored {
    ($($name:ident),+) => {$(
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        #[cfg(feature = "openapi")]
        impl utoipa::PartialSchema for $name {
            fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
                String::schema()
            }
        }

        #[cfg(feature = "openapi")]
        impl utoipa::ToSchema for $name {
            fn name() -> std::borrow::Cow<'static, str> {
                concat!("Payment", stringify!($name)).into()
            }
        }
    )+};
}

shown_as_stored!(
    AmountRule,
    Attention,
    BillingReason,
    CollectionMethod,
    DisputeStage,
    DisputeStatus,
    ObjectKind,
    PaymentStatus,
    RefundStatus,
    SubscriptionStatus
);

/// Why staff should look at a payment or a subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attention {
    Unmatched,
    LostRow,
    AmountDiffers,
    CurrencyDiffers,
    PaidTwice,
    StillOpen,
    GoesBackwards,
    CreditNote,
    RefundMissing,
    UnknownStatus,
    NotTold,
    /// Unmatched, and it goes on charging someone who was deleted. Cancel it first.
    PersonDeleted,
    /// A reason the product gave.
    Product(String),
}

impl Attention {
    const FIXED: [(Self, &'static str); 12] = [
        (Self::Unmatched, "unmatched"),
        (Self::LostRow, "lost_row"),
        (Self::AmountDiffers, "amount_differs"),
        (Self::CurrencyDiffers, "currency_differs"),
        (Self::PaidTwice, "paid_twice"),
        (Self::StillOpen, "still_open"),
        (Self::GoesBackwards, "goes_backwards"),
        (Self::CreditNote, "credit_note"),
        (Self::RefundMissing, "refund_missing"),
        (Self::UnknownStatus, "unknown_status"),
        (Self::NotTold, "not_told"),
        (Self::PersonDeleted, "person_deleted"),
    ];

    /// Should someone be told at once?
    pub(crate) fn alerts(&self) -> bool {
        matches!(
            self,
            Self::Unmatched
                | Self::LostRow
                | Self::CurrencyDiffers
                | Self::PaidTwice
                | Self::UnknownStatus
                | Self::NotTold
                | Self::PersonDeleted
        )
    }

    /// Set by telling the product, not by reading Stripe.
    pub(crate) fn is_from_telling(&self) -> bool {
        matches!(self, Self::NotTold | Self::Product(_))
    }

    /// Read a stored flag. `None` means this build does not know it.
    pub fn parse(word: &str) -> Option<Self> {
        if let Some(reason) = word.strip_prefix("product:") {
            return (!reason.is_empty()).then(|| Self::Product(reason.to_owned()));
        }
        Self::FIXED
            .into_iter()
            .find_map(|(flag, stored)| (stored == word).then_some(flag))
    }
}

impl fmt::Display for Attention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::Product(reason) = self {
            return write!(f, "product:{reason}");
        }
        let (_, word) = Self::FIXED
            .iter()
            .find(|(flag, _)| flag == self)
            .expect("every flag but the product's is in the list");
        f.write_str(word)
    }
}
