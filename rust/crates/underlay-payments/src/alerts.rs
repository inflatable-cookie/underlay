//! What staff should be told, and how often.

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

use crate::settings::AccountName;
use crate::view::{PaymentId, SubscriptionId};
use crate::words::Attention;

/// Where alerts go. The product decides who sees them.
pub trait AlertSink: Send + Sync + 'static {
    /// Called while a request or start-up waits, so hand the alert on and
    /// return. Stripe repeats a refused event for days, and so does its alert.
    fn raise(&self, alert: PaymentAlert);
}

/// Something staff should look at. It never holds a credential, a body or
/// anything about a customer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentAlert {
    pub account: AccountName,
    pub problem: PaymentProblem,
}

/// What a [`PaymentAlert`] is about.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PaymentProblem {
    /// Started with another key for the same account and mode.
    KeyChanged,
    /// Started with signing secrets that no event has proved yet.
    SecretsUnproved { count: usize },
    /// Stripe did not answer at start-up. The key is the last confirmed one.
    KeyUnconfirmed,
    /// The account's row was made after a restore, so an older one may be lost.
    MadeAfterRestore,
    /// Settings still use an account that was retired.
    Retired,
    /// Ten events in ten minutes had a missing, wrong or old signature. The
    /// signing secret in settings may be wrong.
    SignaturesRefused,
    /// An event was over the size limit.
    EventTooLarge,
    /// Signed, but not an event we can read.
    EventUnreadable { event_id: Option<String> },
    /// Signed, but for the other mode.
    EventWrongMode { event_id: String },
    /// Signed, but for another account.
    EventWrongAccount { event_id: String },
    /// Signed with an unproved secret, and our key cannot find the event or
    /// finds a different one. The secret belongs to someone else's account.
    EventNotOurs { event_id: String },
    /// Stripe refused our key while an unproved secret was being checked.
    KeyRefused { event_id: String },
    /// An event ID we have came again with a different kind or object.
    EventDiffers { event_id: String },
    /// We stopped trying to apply an event. `reason` is why it last failed.
    EventStuck { event_id: String, reason: String },
    /// Stripe refused our key while a payment was being read. Nothing is applied
    /// until it is fixed. At most once an hour.
    ReadRefused,
    /// Catch-up found an event that is over an hour old and never reached us.
    /// The account is held until it is read.
    EventsMissed,
    /// We were away for longer than Stripe keeps events, so everything made
    /// since is being read. The account is held until that is done.
    LongGap,
    /// Catch-up fails, and last finished over two hours ago. The account is held
    /// until it finishes. At most once an hour.
    CatchUpLate,
    /// A payment now has a flag that staff should see at once.
    PaymentFlagged { payment: PaymentId, flag: Attention },
    /// So does a subscription.
    SubscriptionFlagged {
        subscription: SubscriptionId,
        flag: Attention,
    },
}

impl PaymentProblem {
    /// A fixed code for the problem.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::KeyChanged => "payments.key_changed",
            Self::SecretsUnproved { .. } => "payments.secret_unproved",
            Self::KeyUnconfirmed => "payments.key_unconfirmed",
            Self::MadeAfterRestore => "payments.made_after_restore",
            Self::Retired => "payments.account_retired",
            Self::SignaturesRefused => "payments.signatures_refused",
            Self::EventTooLarge => "payments.event_too_large",
            Self::EventUnreadable { .. } => "payments.event_unreadable",
            Self::EventWrongMode { .. } => "payments.event_wrong_mode",
            Self::EventWrongAccount { .. } => "payments.event_wrong_account",
            Self::EventNotOurs { .. } => "payments.event_not_ours",
            Self::KeyRefused { .. } => "payments.key_refused",
            Self::EventDiffers { .. } => "payments.event_differs",
            Self::EventStuck { .. } => "payments.event_stuck",
            Self::ReadRefused => "payments.read_refused",
            Self::EventsMissed => "payments.events_missed",
            Self::LongGap => "payments.long_gap",
            Self::CatchUpLate => "payments.catch_up_late",
            Self::PaymentFlagged { flag, .. } | Self::SubscriptionFlagged { flag, .. } => {
                match flag {
                    Attention::Unmatched => "payments.unmatched",
                    Attention::LostRow => "payments.lost_row",
                    Attention::CurrencyDiffers => "payments.currency_differs",
                    Attention::PaidTwice => "payments.paid_twice",
                    Attention::UnknownStatus => "payments.unknown_status",
                    Attention::NotTold => "payments.not_told",
                    Attention::PersonDeleted => "payments.person_deleted",
                    _ => "payments.flagged",
                }
            }
        }
    }

    /// Stripe's ID for the event, if the problem is about one.
    pub fn event_id(&self) -> Option<&str> {
        match self {
            Self::EventUnreadable { event_id } => event_id.as_deref(),
            Self::EventWrongMode { event_id }
            | Self::EventWrongAccount { event_id }
            | Self::EventNotOurs { event_id }
            | Self::KeyRefused { event_id }
            | Self::EventStuck { event_id, .. }
            | Self::EventDiffers { event_id } => Some(event_id),
            _ => None,
        }
    }
}

impl fmt::Display for PaymentAlert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: account {}", self.problem.code(), self.account)?;
        if let Some(event) = self.problem.event_id() {
            write!(f, ", event {event}")?;
        }
        if let PaymentProblem::PaymentFlagged { payment, .. } = &self.problem {
            write!(f, ", payment {payment}")?;
        }
        if let PaymentProblem::SubscriptionFlagged { subscription, .. } = &self.problem {
            write!(f, ", subscription {subscription}")?;
        }
        Ok(())
    }
}

const REFUSALS: usize = 10;
const REFUSED_WITHIN: Duration = Duration::from_secs(10 * 60);
const QUIET_FOR: Duration = Duration::from_secs(60 * 60);

/// Anyone can send these requests, so they must not be able to flood staff.
/// Counted in each process.
#[derive(Debug, Default)]
pub(crate) struct RefusalWatch {
    refused: VecDeque<Instant>,
    refused_alert: Option<Instant>,
    too_large_alert: Option<Instant>,
    read_alert: Option<Instant>,
    late_alert: Option<Instant>,
    gap_alert: Option<Instant>,
}

impl RefusalWatch {
    /// Note a refused signature. True if staff should hear about it.
    pub(crate) fn refused(&mut self, now: Instant) -> bool {
        self.refused.push_back(now);
        if self.refused.len() > REFUSALS {
            self.refused.pop_front();
        }
        self.refused.len() == REFUSALS
            && now.duration_since(self.refused[0]) <= REFUSED_WITHIN
            && not_lately(&mut self.refused_alert, now)
    }

    /// Note a read that Stripe refused. True if staff should hear about it.
    pub(crate) fn read_refused(&mut self, now: Instant) -> bool {
        not_lately(&mut self.read_alert, now)
    }

    /// Note a late catch-up that failed. True if staff should hear about it.
    pub(crate) fn late(&mut self, now: Instant) -> bool {
        not_lately(&mut self.late_alert, now)
    }

    /// Note a run over a long gap. True if staff should hear about it.
    pub(crate) fn long_gap(&mut self, now: Instant) -> bool {
        not_lately(&mut self.gap_alert, now)
    }

    /// Note an event that was too large. True if staff should hear about it.
    pub(crate) fn too_large(&mut self, now: Instant) -> bool {
        not_lately(&mut self.too_large_alert, now)
    }
}

fn not_lately(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|last| now.duration_since(last) < QUIET_FOR) {
        return false;
    }
    *last = Some(now);
    true
}
