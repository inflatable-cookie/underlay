//! What a payment comes to, worked out from everything Stripe has for it. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#working-out-a-payment).

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::objects::{intent_status, Session};
use crate::picture::{InvoiceRead, MoneyRead, Picture};
use crate::rows::{Row, Rows};
use crate::view::{Money, StripeObject};
use crate::words::{Attention, ObjectKind, PaymentSource, PaymentStatus};

/// The parts of a picture that belong to one payment.
struct Parts<'a> {
    sessions: Vec<&'a Session>,
    invoices: Vec<&'a InvoiceRead>,
    money: Vec<&'a MoneyRead>,
    gone: usize,
}

/// What one Stripe object says about the payment.
struct Says<'a> {
    object: &'a str,
    kind: ObjectKind,
    status: PaymentStatus,
    paid_at: Option<DateTime<Utc>>,
    discount: i64,
    currency: Option<&'a str>,
}

/// The first of these that any object has wins.
const ORDER: [PaymentStatus; 5] = [
    PaymentStatus::Paid,
    PaymentStatus::Unknown,
    PaymentStatus::Processing,
    PaymentStatus::Open,
    PaymentStatus::Ended,
];

impl<'a> Parts<'a> {
    fn of(picture: &'a Picture, objects: &[StripeObject]) -> Self {
        let has = |kind, id: &str| {
            let mut objects = objects.iter();
            objects.any(|object| object.kind == kind && object.id == id)
        };
        Self {
            sessions: (picture.sessions.values())
                .filter(|session| has(ObjectKind::CheckoutSession, &session.id.0))
                .collect(),
            invoices: (picture.invoices.values())
                .filter(|read| has(ObjectKind::Invoice, &read.invoice.id.0))
                .collect(),
            money: (picture.money.values())
                .filter(|money| has(money.object.kind, &money.object.id))
                .collect(),
            gone: (picture.gone.iter())
                .filter(|gone| has(gone.kind, &gone.id))
                .count(),
        }
    }

    fn money_of(&self, session: &Session) -> Option<&'a MoneyRead> {
        let intent = session.payment_intent.as_ref()?;
        let mut money = self.money.iter();
        money.find(|money| money.object.id == intent.0).copied()
    }

    fn say(&self, now: DateTime<Utc>) -> Vec<Says<'a>> {
        let mut says = Vec::new();
        for session in &self.sessions {
            let money = self.money_of(session);
            says.push(Says {
                object: &session.id.0,
                kind: ObjectKind::CheckoutSession,
                status: session.status(money.map(|money| money.status.as_str()), now),
                paid_at: money.and_then(|money| money.taken_at),
                discount: session.discount(),
                currency: session
                    .currency
                    .as_ref()
                    .map(|currency| currency.0.as_str()),
            });
        }
        for read in &self.invoices {
            let processing = self.money.iter().any(|money| {
                money.is_applied_to(&read.invoice.id.0)
                    && intent_status(&money.status) == PaymentStatus::Processing
            });
            says.push(Says {
                object: &read.invoice.id.0,
                kind: ObjectKind::Invoice,
                status: read.invoice.status(processing),
                paid_at: read.invoice.paid_at(),
                discount: read.invoice.discount(),
                currency: Some(&read.invoice.currency.0),
            });
        }
        for money in &self.money {
            // A checkout or an invoice speaks for the payments it made. One it
            // made and dropped has taken nothing.
            let made_by_another = money.is_applied()
                || (self.sessions.iter()).any(|session| {
                    let intent = session.payment_intent.as_ref();
                    intent.is_some_and(|intent| intent.0 == money.object.id)
                })
                || (money.received == 0
                    && !self.invoices.is_empty()
                    && intent_status(&money.status) != PaymentStatus::Processing);
            if !made_by_another {
                says.push(Says {
                    object: &money.object.id,
                    kind: money.object.kind,
                    status: intent_status(&money.status),
                    paid_at: money.taken_at,
                    discount: 0,
                    currency: Some(&money.currency),
                });
            }
        }
        says
    }
}

/// What a read found for one payment, beside what it wrote on the row.
#[derive(Debug, Default)]
pub(crate) struct Found {
    /// Something that can still take money. Send the customer back to it.
    pub live: Option<StripeObject>,
    /// When a checkout's recovery link runs out. No event says so.
    pub look_again: Option<DateTime<Utc>>,
}

/// Write on `row` what Stripe says about `objects`, which are all of the
/// payment's own. `read_at` is when the read started.
pub(crate) fn work_out(
    row: &mut Row,
    picture: &Picture,
    objects: &[StripeObject],
    read_at: DateTime<Utc>,
) -> Found {
    let parts = Parts::of(picture, objects);
    let says = parts.say(read_at);
    let status = ORDER
        .into_iter()
        .find(|status| says.iter().any(|says| says.status == *status))
        .or((parts.gone > 0).then_some(PaymentStatus::Ended));

    let before = row.view.status;
    let is_final = matches!(before, PaymentStatus::Paid | PaymentStatus::Ended)
        // An imported row is only what the product believed.
        && !(row.source == PaymentSource::Import && row.applied_ticket == 0);
    let undoes = is_final
        && match (before, status) {
            (PaymentStatus::Paid, Some(status)) => status != PaymentStatus::Paid,
            // It had money, and every object has gone to another payment.
            (PaymentStatus::Paid, None) => row.applied_ticket > 0,
            (_, Some(PaymentStatus::Paid | PaymentStatus::Ended) | None) => false,
            _ => true,
        };

    let expected = row
        .view
        .expected
        .as_ref()
        .map(|expected| expected.currency.as_str());
    let currencies: Vec<&str> = (parts.money.iter())
        .filter(|money| money.received > 0)
        .map(|money| money.currency.as_str())
        .chain(
            (parts.invoices.iter())
                .filter(|read| read.invoice.amount_paid_off_stripe.0 > 0)
                .map(|read| read.invoice.currency.0.as_str()),
        )
        .collect();
    // Money in what was asked for comes first, then any money, then what an
    // unpaid object says it would take.
    let currency = (currencies.iter().copied())
        .find(|currency| Some(*currency) == expected)
        .or_else(|| currencies.first().copied())
        .or_else(|| says.iter().find_map(|says| says.currency))
        .map(str::to_owned)
        .or_else(|| row.view.paid.as_ref().map(|paid| paid.currency.clone()));
    let mixed = (currencies.iter()).any(|found| Some(*found) != currency.as_deref());

    let mut refunds = Vec::new();
    let mut disputes = Vec::new();
    let mut all_known = true;
    for money in &parts.money {
        for refund in &money.refunds {
            let (view, known) = refund.view();
            refunds.push(view);
            all_known &= known;
        }
        for dispute in &money.disputes {
            let (view, known) = dispute.view();
            disputes.push(view);
            all_known &= known;
        }
    }
    // A refund that is no longer listed is kept, and so is a dispute.
    let mut refund_missing = false;
    for old in &row.view.refunds {
        let moved = is_in(picture, |money| {
            money.refunds.iter().any(|refund| refund.id.0 == old.id)
        });
        if !moved {
            refunds.push(old.clone());
            refund_missing = true;
        }
    }
    for old in &row.view.disputes {
        let moved = is_in(picture, |money| {
            money.disputes.iter().any(|dispute| dispute.id.0 == old.id)
        });
        if !moved {
            disputes.push(old.clone());
        }
    }
    refunds.sort_by(|a, b| (a.requested_at, &a.id).cmp(&(b.requested_at, &b.id)));
    disputes.sort_by(|a, b| (a.opened_at, &a.id).cmp(&(b.opened_at, &b.id)));

    let in_currency = |found: &str| Some(found) == currency.as_deref();
    let taken: i64 = (parts.money.iter())
        .filter(|money| in_currency(&money.currency))
        .fold(0, |sum: i64, money| sum.saturating_add(money.received));
    let invoices: Vec<_> = (parts.invoices.iter())
        .filter(|read| in_currency(&read.invoice.currency.0))
        .collect();
    let sum = |part: fn(&InvoiceRead) -> i64| {
        let parts = invoices.iter().map(|read| part(read));
        parts.fold(0, i64::saturating_add)
    };
    let outside = sum(|read| read.invoice.amount_paid_off_stripe.0);
    // Only the discount on what was paid explains a lower price, and never two
    // of them at once.
    let is_paid = status == Some(PaymentStatus::Paid);
    let discount = (says.iter())
        .filter(|says| !is_paid || says.status == PaymentStatus::Paid)
        .filter(|says| says.currency.is_some_and(in_currency))
        .map(|says| says.discount)
        .max();
    let credit_note = parts.invoices.iter().any(|read| {
        let invoice = &read.invoice;
        invoice.pre_payment_credit_notes_amount.0 + invoice.post_payment_credit_notes_amount.0 > 0
    });

    let view = &mut row.view;
    view.credit = sum(|read| read.invoice.credit());
    view.discount = discount.unwrap_or(0);
    view.credited_back = sum(|read| {
        let notes = read.credit_notes.iter().map(|note| note.credited_back());
        notes.fold(0, i64::saturating_add)
    });
    view.paid_outside = outside > 0;
    view.paid = currency.map(|currency| Money {
        currency,
        amount: taken.saturating_add(outside),
    });
    view.refunds = refunds;
    view.disputes = disputes;
    view.objects = objects.to_vec();
    if let Some(status) = status.filter(|_| !undoes) {
        view.status = status;
        view.paid_at = if status == PaymentStatus::Paid {
            (says.iter())
                .filter(|says| says.status == PaymentStatus::Paid)
                .filter_map(|says| says.paid_at)
                .min()
                .or(view.paid_at)
                .or(Some(read_at))
        } else {
            None
        };
    }

    let still =
        |says: &&Says<'_>| !matches!(says.status, PaymentStatus::Paid | PaymentStatus::Ended);
    let unknown = !all_known || (says.iter()).any(|says| says.status == PaymentStatus::Unknown);
    row.set_flag(Attention::GoesBackwards, undoes);
    row.set_flag(
        Attention::StillOpen,
        row.view.status == PaymentStatus::Paid && !undoes && says.iter().any(|says| still(&says)),
    );
    row.set_flag(Attention::CreditNote, credit_note);
    row.set_flag(Attention::RefundMissing, refund_missing);
    row.set_flag(Attention::UnknownStatus, unknown);
    // Finished off by `flag_all`, which knows the refunds' currency too.
    row.set_flag(Attention::CurrencyDiffers, mixed);

    // A recovery link makes another checkout, so one that is open comes first.
    let recovering = |says: &&Says<'_>| {
        let mut sessions = parts.sessions.iter();
        sessions.any(|session| session.id.0 == says.object && session.recovery_until().is_some())
    };
    let open = (says.iter())
        .filter(|says| says.status == PaymentStatus::Open)
        .min_by_key(recovering);
    Found {
        live: open.map(|says| StripeObject {
            kind: says.kind,
            id: says.object.to_owned(),
        }),
        look_again: (parts.sessions.iter())
            .filter_map(|session| session.recovery_until())
            .filter(|until| *until > read_at)
            .max(),
    }
}

fn is_in(picture: &Picture, listed: impl Fn(&MoneyRead) -> bool) -> bool {
    picture.money.values().any(listed)
}

/// Work out the flags that depend on our own rows. `rows` holds every payment
/// for each record and purpose in it.
///
/// Only a read can see money in two currencies, so `currency_differs` stays on
/// a row until its next read.
pub(crate) fn flag_all(rows: &mut Rows) {
    let kept: Vec<(Uuid, Option<crate::view::RecordRef>)> = rows
        .iter()
        .filter(|(_, row)| row.view.status == PaymentStatus::Paid && !row.asks_again)
        .filter(|(_, row)| row.view.kept().is_some_and(|kept| kept.amount > 0))
        .map(|(id, row)| (*id, row.view.record.clone()))
        .collect();
    for (id, row) in rows.iter_mut() {
        let view = &row.view;
        let is_paid = view.status == PaymentStatus::Paid;
        let is_matched = view.record.is_some();
        let taken = view.taken();
        let owed = view.owed();
        let has_money = taken.as_ref().is_some_and(|taken| taken.amount > 0);
        let comparable = matches!((&taken, &owed), (Some(taken), Some(owed))
            if taken.currency == owed.currency);
        let other_currency = matches!((&taken, &owed), (Some(taken), Some(owed))
            if taken.currency != owed.currency && (is_paid || has_money));
        let other_loss = view.given_back().any(|lost| {
            taken
                .as_ref()
                .is_none_or(|taken| taken.currency != lost.currency)
        });
        let is_short = comparable
            && matches!((&taken, &owed), (Some(taken), Some(owed)) if taken.amount < owed.amount);
        let is_over = comparable
            && matches!((view.kept(), &owed), (Some(kept), Some(owed)) if kept.amount > owed.amount);
        let is_kept = kept.iter().any(|(kept, _)| kept == id);
        let has_twin = is_matched
            && is_kept
            && (kept.iter()).any(|(other, record)| other != id && *record == view.record);
        let ended_with_money = view.status == PaymentStatus::Ended && has_money;
        let was_mixed = view.flags.contains(&Attention::CurrencyDiffers);

        row.set_flag(
            Attention::Unmatched,
            !is_matched && row.merged_into.is_none(),
        );
        if is_matched {
            row.set_flag(Attention::LostRow, false);
        }
        row.set_flag(
            Attention::AmountDiffers,
            (is_paid && is_short) || ended_with_money,
        );
        row.set_flag(Attention::PaidTwice, is_paid && is_over || has_twin);
        row.set_flag(
            Attention::CurrencyDiffers,
            other_currency || other_loss || was_mixed,
        );
    }
}
