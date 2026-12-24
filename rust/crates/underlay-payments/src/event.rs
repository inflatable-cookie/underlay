//! The few fields kept from an event, and the kinds Underlay uses.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::receive::kind_is_subscription;
use crate::rows::HAS_SUBSCRIPTIONS;
use crate::stripe::Listed;

/// The largest event that is read.
pub const MAX_EVENT_BYTES: usize = 256 * 1024;

/// Every kind Underlay reads, now or in a later step. The subscription ones are
/// here from the start, so step 3 can read what older code finished.
///
/// `invoice.upcoming` is left out: its invoice has no ID.
const OURS: [&str; 56] = [
    "charge.captured",
    "charge.dispute.closed",
    "charge.dispute.created",
    "charge.dispute.funds_reinstated",
    "charge.dispute.funds_withdrawn",
    "charge.dispute.updated",
    "charge.expired",
    "charge.failed",
    "charge.pending",
    "charge.refund.updated",
    "charge.refunded",
    "charge.succeeded",
    "charge.updated",
    "checkout.session.async_payment_failed",
    "checkout.session.async_payment_succeeded",
    "checkout.session.completed",
    "checkout.session.expired",
    "credit_note.created",
    "credit_note.updated",
    "credit_note.voided",
    "customer.subscription.created",
    "customer.subscription.deleted",
    "customer.subscription.paused",
    "customer.subscription.pending_update_applied",
    "customer.subscription.pending_update_expired",
    "customer.subscription.resumed",
    "customer.subscription.trial_will_end",
    "customer.subscription.updated",
    "invoice.created",
    "invoice.deleted",
    "invoice.finalization_failed",
    "invoice.finalized",
    "invoice.marked_uncollectible",
    "invoice.overdue",
    "invoice.overpaid",
    "invoice.paid",
    "invoice.payment_action_required",
    "invoice.payment_attempt_required",
    "invoice.payment_failed",
    "invoice.payment_succeeded",
    "invoice.sent",
    "invoice.updated",
    "invoice.voided",
    "invoice.will_be_due",
    "invoice_payment.paid",
    "payment_intent.amount_capturable_updated",
    "payment_intent.canceled",
    "payment_intent.created",
    "payment_intent.partially_funded",
    "payment_intent.payment_failed",
    "payment_intent.processing",
    "payment_intent.requires_action",
    "payment_intent.succeeded",
    "refund.created",
    "refund.failed",
    "refund.updated",
];

/// The kinds this build can apply.
pub(crate) fn kinds_we_apply() -> impl Iterator<Item = &'static str> {
    let applies = |kind: &&str| HAS_SUBSCRIPTIONS || !kind_is_subscription(kind);
    OURS.into_iter().filter(applies)
}

/// Is this a kind Underlay uses?
pub(crate) fn is_ours(kind: &str) -> bool {
    OURS.contains(&kind)
}

/// Letters, digits and underscores. Everything stored, sent to staff or put in
/// a URL passes this, so none of it can be a name or an address.
pub(crate) fn is_plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn is_plain_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 100
        && kind
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.'))
}

/// What is taken from an event. The rest is dropped as it is read.
///
/// `object_id` may name a customer, so it is stored only for [our kinds](is_ours).
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Envelope")]
pub(crate) struct EventFacts {
    pub id: String,
    pub kind: String,
    pub live: bool,
    pub account: Option<String>,
    pub object_id: Option<String>,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Deserialize)]
struct Envelope {
    id: String,
    object: String,
    #[serde(rename = "type")]
    kind: String,
    livemode: bool,
    created: i64,
    #[serde(default)]
    account: Option<String>,
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    object: Object,
}

#[derive(Deserialize)]
struct Object {
    #[serde(default)]
    id: Value,
}

/// Not an event we can read. It holds nothing, because a parser's error can
/// quote what it was reading.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Unreadable {
    /// The event's ID, if at least that could be read.
    pub event_id: Option<String>,
}

impl Listed for EventFacts {
    fn id(&self) -> &str {
        &self.id
    }
}

pub(crate) fn read(body: &[u8]) -> Result<EventFacts, Unreadable> {
    serde_json::from_slice(body).map_err(|_| {
        #[derive(Deserialize)]
        struct OnlyId {
            id: String,
        }
        Unreadable {
            event_id: serde_json::from_slice::<OnlyId>(body)
                .ok()
                .map(|event| event.id)
                .filter(|id| is_plain_id(id)),
        }
    })
}

impl TryFrom<Envelope> for EventFacts {
    type Error = &'static str;

    fn try_from(event: Envelope) -> Result<Self, Self::Error> {
        let object_id = match event.data.object.id {
            Value::String(id) if is_plain_id(&id) => Some(id),
            _ => None,
        };
        let readable = event.object == "event"
            && is_plain_id(&event.id)
            && is_plain_kind(&event.kind)
            && (object_id.is_some() || !is_ours(&event.kind));
        if !readable {
            return Err("not an event");
        }
        Ok(Self {
            occurred_at: DateTime::from_timestamp(event.created, 0).ok_or("not a time")?,
            id: event.id,
            kind: event.kind,
            live: event.livemode,
            account: event.account,
            object_id,
        })
    }
}
