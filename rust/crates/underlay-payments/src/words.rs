//! The words stored in `payment` tables.
//!
//! A newer build may have stored a word this one does not know, so every
//! `parse` returns `None` for it and the caller decides. Unknown never means
//! paid.

use std::fmt;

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

    /// Where an event has got to, whoever handled it.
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
        Import => "import",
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
}

/// Why staff should look at a payment.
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
    /// A reason the product gave.
    Product(String),
}

impl Attention {
    const FIXED: [(Self, &'static str); 11] = [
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
    ];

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
