//! Everything Stripe has about a set of objects, read before any row is locked,
//! and which payment each object belongs to.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::objects::{
    Charge, CreditNote, Dispute, Id, Intent, Invoice, InvoicePayment, ListedInvoice, Metadata,
    Refund, Session, Subscription,
};
use crate::stripe::{Answer, StripeClient};
use crate::view::StripeObject;
use crate::words::ObjectKind;

/// A payment intent, or a charge made without one.
#[derive(Debug)]
pub(crate) struct MoneyRead {
    pub object: StripeObject,
    pub status: String,
    pub received: i64,
    pub currency: String,
    pub taken_at: Option<DateTime<Utc>>,
    charge: Option<String>,
    metadata: Option<Metadata>,
    /// The invoices it is applied to, in the order that was done.
    invoices: Vec<String>,
    pub refunds: Vec<Refund>,
    pub disputes: Vec<Dispute>,
}

#[derive(Debug)]
pub(crate) struct InvoiceRead {
    pub invoice: Invoice,
    applied: Vec<InvoicePayment>,
    pub credit_notes: Vec<CreditNote>,
}

#[derive(Debug, Default)]
pub(crate) struct Picture {
    pub sessions: BTreeMap<String, Session>,
    pub invoices: BTreeMap<String, InvoiceRead>,
    pub money: BTreeMap<String, MoneyRead>,
    /// Invoices Stripe no longer has, and checkouts that take no payment of
    /// their own.
    pub gone: HashSet<StripeObject>,
    pub subscriptions: BTreeMap<String, Subscription>,
    /// Checkouts that start a subscription.
    starts: BTreeMap<String, Session>,
    /// Subscriptions still to be read. Empty if they are left to old code.
    wanted: Vec<String>,
    pub takes_subscriptions: bool,
    /// Other IDs an event may use, and the object each leads to.
    pub aliases: Vec<(String, String)>,
}

/// What our rows say about the objects in a picture.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Known {
    /// The payment each object is linked to.
    pub links: HashMap<String, Uuid>,
    /// Payments in this account that an object names.
    pub named: HashSet<Uuid>,
    /// Payments that have an invoice.
    pub invoiced: HashSet<Uuid>,
    /// Payments that are a subscription's own.
    pub subscriptions_own: BTreeSet<Uuid>,
    /// The subscription each payment is for.
    pub owners: BTreeMap<Uuid, Uuid>,
    /// Our row for each subscription, by Stripe's ID.
    pub subscriptions: BTreeMap<String, Uuid>,
    /// Subscriptions that Stripe has not made, and an object names.
    pub unmade: HashSet<Uuid>,
}

/// What to read from Stripe.
#[derive(Debug, Default)]
pub(crate) struct Seeds {
    pub objects: Vec<StripeObject>,
    pub subscriptions: Vec<String>,
}

/// The payment an object belongs to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Home {
    Payment(Uuid),
    /// None yet. Objects that share this Stripe ID belong together.
    New(String),
}

fn object(kind: ObjectKind, id: &str) -> StripeObject {
    StripeObject {
        kind,
        id: id.to_owned(),
    }
}

/// An object in the other mode is as good as missing.
fn check_mode(is_live: bool, live: bool) -> PaymentResult<()> {
    if is_live == live {
        Ok(())
    } else {
        Err(PaymentError::ObjectNotOurs)
    }
}

/// The answer must be about what was asked for.
fn check(
    id: &crate::objects::Id,
    is_live: bool,
    asked: &StripeObject,
    live: bool,
) -> PaymentResult<()> {
    if id.0 != asked.id {
        return Err(PaymentError::StripeUnreadable);
    }
    check_mode(is_live, live)
}

/// The first object to read for an event about `id`. `None` means that no
/// payment is involved.
pub(crate) async fn seed(
    stripe: &StripeClient,
    live: bool,
    kind: &str,
    id: &str,
) -> PaymentResult<Option<StripeObject>> {
    let money = |intent: Option<crate::objects::Id>, charge: Option<crate::objects::Id>| {
        let intent = intent.map(|id| object(ObjectKind::PaymentIntent, &id.0));
        intent.or_else(|| charge.map(|id| object(ObjectKind::Charge, &id.0)))
    };
    if kind.starts_with("checkout.session.") {
        return Ok(Some(object(ObjectKind::CheckoutSession, id)));
    }
    if kind.starts_with("payment_intent.") {
        return Ok(Some(object(ObjectKind::PaymentIntent, id)));
    }
    if kind.starts_with("invoice_payment.") {
        let path = format!("/v1/invoice_payments/{id}");
        let applied: InvoicePayment = stripe.get(&path).await.found()?;
        return Ok(Some(object(ObjectKind::Invoice, &applied.invoice.0)));
    }
    if kind.starts_with("invoice.") {
        return Ok(Some(object(ObjectKind::Invoice, id)));
    }
    if kind.starts_with("credit_note.") {
        let note: CreditNote = stripe
            .get(&format!("/v1/credit_notes/{id}"))
            .await
            .found()?;
        return Ok(Some(object(ObjectKind::Invoice, &note.invoice.0)));
    }
    if kind.starts_with("charge.dispute.") {
        let dispute: Dispute = stripe.get(&format!("/v1/disputes/{id}")).await.found()?;
        check_mode(dispute.livemode, live)?;
        return Ok(money(dispute.payment_intent, dispute.charge));
    }
    if kind.starts_with("refund.") || kind == "charge.refund.updated" {
        let refund: Refund = stripe.get(&format!("/v1/refunds/{id}")).await.found()?;
        return Ok(money(refund.payment_intent, refund.charge));
    }
    if kind.starts_with("charge.") {
        return Ok(Some(object(ObjectKind::Charge, id)));
    }
    Ok(None)
}

impl Picture {
    /// Read `seeds` and everything joined to them. Follows every page of every
    /// list.
    pub(crate) async fn gather(
        stripe: &StripeClient,
        live: bool,
        seeds: Seeds,
        takes_subscriptions: bool,
    ) -> PaymentResult<Self> {
        let mut picture = Self {
            wanted: seeds.subscriptions,
            takes_subscriptions,
            ..Self::default()
        };
        let mut queue: VecDeque<_> = seeds.objects.into();
        // Whatever a checkout leads to is read after it, which saves asking for
        // the checkout of each payment intent.
        queue
            .make_contiguous()
            .sort_by_key(|object| object.kind != ObjectKind::CheckoutSession);
        let mut seen = HashSet::new();
        loop {
            let Some(next) = queue.pop_front() else {
                let Some(id) = picture.wanted.pop() else {
                    break;
                };
                if !picture.subscriptions.contains_key(&id) {
                    picture.subscription(stripe, live, id, &mut queue).await?;
                }
                continue;
            };
            if !seen.insert(next.clone()) {
                continue;
            }
            match next.kind {
                ObjectKind::CheckoutSession => {
                    picture.session(stripe, live, next, &mut queue).await?;
                }
                ObjectKind::Invoice => picture.invoice(stripe, live, next, &mut queue).await?,
                ObjectKind::PaymentIntent => picture.intent(stripe, live, next, &mut queue).await?,
                ObjectKind::Charge => picture.charge(stripe, live, next, &mut queue).await?,
            }
        }
        Ok(picture)
    }

    async fn session(
        &mut self,
        stripe: &StripeClient,
        live: bool,
        next: StripeObject,
        queue: &mut VecDeque<StripeObject>,
    ) -> PaymentResult<()> {
        let path = format!("/v1/checkout/sessions/{}", next.id);
        let session: Session = stripe.get(&path).await.found()?;
        check(&session.id, session.livemode, &next, live)?;
        if session.mode == "setup" {
            self.gone.insert(next);
            return Ok(());
        }
        let joined = [
            (ObjectKind::Invoice, &session.invoice),
            (ObjectKind::PaymentIntent, &session.payment_intent),
        ];
        for (kind, id) in joined {
            queue.extend(id.as_ref().map(|id| object(kind, &id.0)));
        }
        if self.takes_subscriptions && session.mode == "subscription" {
            // The invoice is what gets paid.
            self.want(session.subscription.as_ref());
            self.starts.insert(next.id.clone(), session);
            self.gone.insert(next);
            return Ok(());
        }
        self.sessions.insert(next.id, session);
        Ok(())
    }

    fn want(&mut self, subscription: Option<&Id>) {
        if self.takes_subscriptions {
            self.wanted.extend(subscription.map(|id| id.0.clone()));
        }
    }

    async fn subscription(
        &mut self,
        stripe: &StripeClient,
        live: bool,
        id: String,
        queue: &mut VecDeque<StripeObject>,
    ) -> PaymentResult<()> {
        let path = format!("/v1/subscriptions/{id}");
        let mut subscription: Subscription = stripe.get(&path).await.found()?;
        if subscription.id.0 != id {
            return Err(PaymentError::StripeUnreadable);
        }
        check_mode(subscription.livemode, live)?;
        let filter = format!("subscription={id}");
        if subscription.items.has_more {
            subscription.items.data = stripe.list("/v1/subscription_items", &filter).await?;
        }
        let metadata = subscription.metadata.as_ref();
        if metadata.and_then(Metadata::subscription).is_none() {
            // Only its checkout may say whose it is.
            let starts: Vec<Session> = stripe.list("/v1/checkout/sessions", &filter).await?;
            let starts = starts.into_iter().map(|start| (start.id.0.clone(), start));
            self.starts.extend(starts);
        }
        let latest = subscription.latest_invoice.as_ref();
        queue.extend(latest.map(|id| object(ObjectKind::Invoice, &id.0)));
        // The latest may be for a small change, made after a renewal failed.
        if let Some(since) = subscription.since() {
            let since = (since - chrono::Duration::days(1)).timestamp();
            let filter = format!("{filter}&created[gte]={since}");
            let bills: Vec<ListedInvoice> = stripe.list("/v1/invoices", &filter).await?;
            let bills = bills.into_iter().filter(|bill| {
                let ends = bill.lines.period().map(|(_, end)| end);
                bill.lines.has_more || subscription.is_for_now(bill.created, ends)
            });
            queue.extend(bills.map(|bill| object(ObjectKind::Invoice, &bill.id.0)));
        }
        self.subscriptions.insert(id, subscription);
        Ok(())
    }

    async fn invoice(
        &mut self,
        stripe: &StripeClient,
        live: bool,
        next: StripeObject,
        queue: &mut VecDeque<StripeObject>,
    ) -> PaymentResult<()> {
        let path = format!("/v1/invoices/{}?expand[]=amount_paid_off_stripe", next.id);
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Reply {
            Deleted {
                #[serde(rename = "deleted")]
                _deleted: bool,
            },
            Here(Box<Invoice>),
        }
        let mut invoice = match stripe.get::<Reply>(&path).await {
            Answer::Missing | Answer::Is(Reply::Deleted { .. }) => {
                self.gone.insert(next);
                return Ok(());
            }
            Answer::Is(Reply::Here(invoice)) => invoice,
            unclear => return unclear.found().map(drop),
        };
        check(&invoice.id, invoice.livemode, &next, live)?;
        self.want(invoice.subscription());
        if self.takes_subscriptions && invoice.has_subscription() && invoice.has_more_lines() {
            let path = format!("/v1/invoices/{}/lines", next.id);
            invoice.set_lines(stripe.list(&path, "").await?);
        }
        let filter = format!("invoice={}", next.id);
        let applied: Vec<InvoicePayment> = stripe.list("/v1/invoice_payments", &filter).await?;
        for payment in applied
            .iter()
            .filter(|payment| payment.status != "canceled")
        {
            let intent = payment.payment.payment_intent.as_ref();
            let charge = payment.payment.charge.as_ref();
            queue.extend(intent.map(|id| object(ObjectKind::PaymentIntent, &id.0)));
            queue.extend(charge.map(|id| object(ObjectKind::Charge, &id.0)));
        }
        let credited =
            invoice.pre_payment_credit_notes_amount.0 + invoice.post_payment_credit_notes_amount.0;
        let credit_notes = if credited > 0 {
            stripe.list("/v1/credit_notes", &filter).await?
        } else {
            Vec::new()
        };
        self.invoices.insert(
            next.id,
            InvoiceRead {
                invoice: *invoice,
                applied,
                credit_notes,
            },
        );
        Ok(())
    }

    async fn intent(
        &mut self,
        stripe: &StripeClient,
        live: bool,
        next: StripeObject,
        queue: &mut VecDeque<StripeObject>,
    ) -> PaymentResult<()> {
        let path = format!("/v1/payment_intents/{}?expand[]=latest_charge", next.id);
        let intent: Intent = stripe.get(&path).await.found()?;
        check(&intent.id, intent.livemode, &next, live)?;

        let filter = format!(
            "payment[type]=payment_intent&payment[payment_intent]={}",
            next.id
        );
        let mut applied: Vec<InvoicePayment> = stripe.list("/v1/invoice_payments", &filter).await?;
        // Lists are newest first.
        applied.reverse();
        let invoices: Vec<String> = applied
            .into_iter()
            .filter(|payment| payment.status != "canceled")
            .map(|payment| payment.invoice.0)
            .collect();
        queue.extend(invoices.iter().map(|id| object(ObjectKind::Invoice, id)));

        let filter = format!("payment_intent={}", next.id);
        let has_session = self.sessions.values().any(|session| {
            session
                .payment_intent
                .as_ref()
                .is_some_and(|intent| intent.0 == next.id)
        });
        if !has_session {
            let sessions: Vec<crate::objects::Carrier> =
                stripe.list("/v1/checkout/sessions", &filter).await?;
            queue.extend(
                sessions
                    .iter()
                    .map(|session| object(ObjectKind::CheckoutSession, &session.id.0)),
            );
        }
        // Stripe also makes a refund when an unused hold on a card runs out.
        // Nothing was taken, so nothing went back.
        let (refunds, disputes) = if intent.amount_received.0 > 0 {
            taken_back(stripe, &filter).await?
        } else {
            Default::default()
        };
        self.money.insert(
            next.id.clone(),
            MoneyRead {
                object: next,
                received: intent.amount_received.0,
                currency: intent.currency.0,
                taken_at: intent.latest_charge.as_ref().map(|charge| charge.created.0),
                charge: intent.latest_charge.map(|charge| charge.id.0),
                metadata: intent.metadata,
                status: intent.status,
                invoices,
                refunds,
                disputes,
            },
        );
        Ok(())
    }

    async fn charge(
        &mut self,
        stripe: &StripeClient,
        live: bool,
        next: StripeObject,
        queue: &mut VecDeque<StripeObject>,
    ) -> PaymentResult<()> {
        let charge: Charge = stripe
            .get(&format!("/v1/charges/{}", next.id))
            .await
            .found()?;
        check(&charge.id, charge.livemode, &next, live)?;
        if let Some(intent) = charge.payment_intent {
            queue.push_back(object(ObjectKind::PaymentIntent, &intent.0));
            self.aliases.push((next.id, intent.0));
            return Ok(());
        }
        let (refunds, disputes) = if charge.amount_captured.0 > 0 {
            taken_back(stripe, &format!("charge={}", next.id)).await?
        } else {
            Default::default()
        };
        self.money.insert(
            next.id.clone(),
            MoneyRead {
                status: charge.status().to_owned(),
                received: charge.amount_captured.0,
                currency: charge.currency.0,
                taken_at: Some(charge.created.0),
                charge: None,
                metadata: charge.metadata,
                // Stripe lists these by invoice only.
                invoices: self
                    .invoices
                    .iter()
                    .filter(|(_, read)| read.applies(&next.id))
                    .map(|(id, _)| id.clone())
                    .collect(),
                object: next,
                refunds,
                disputes,
            },
        );
        Ok(())
    }

    /// Does any of it belong to a subscription?
    pub(crate) fn has_subscription(&self) -> bool {
        !self.starts.is_empty()
            || (self.sessions.values())
                .any(|session| session.mode == "subscription" || session.subscription.is_some())
            || self
                .invoices
                .values()
                .any(|read| read.invoice.has_subscription())
    }

    /// Our payment ID on each object that carries one.
    fn metadata(&self, object: &StripeObject) -> Option<Uuid> {
        let metadata = match object.kind {
            ObjectKind::CheckoutSession => self.sessions.get(&object.id)?.metadata.as_ref(),
            ObjectKind::Invoice => self.invoices.get(&object.id)?.invoice.metadata.as_ref(),
            ObjectKind::PaymentIntent | ObjectKind::Charge => {
                self.money.get(&object.id)?.metadata.as_ref()
            }
        };
        metadata?.payment()
    }

    /// Every payment ID of ours that `objects` carry.
    pub(crate) fn names<'a>(
        &'a self,
        objects: impl IntoIterator<Item = &'a StripeObject> + 'a,
    ) -> impl Iterator<Item = Uuid> + 'a {
        objects
            .into_iter()
            .filter_map(|object| self.metadata(object))
    }

    /// The subscription IDs of ours that a subscription carries, or its
    /// checkouts do.
    pub(crate) fn subscription_names<'a>(&'a self, id: &'a str) -> impl Iterator<Item = Uuid> + 'a {
        let own = self.subscriptions.get(id).into_iter();
        let starts = self.starts.values().filter(move |start| {
            let started = start.subscription.as_ref();
            started.is_some_and(|started| started.0 == id)
        });
        own.map(|subscription| subscription.metadata.as_ref())
            .chain(starts.map(|start| start.metadata.as_ref()))
            .filter_map(|metadata| metadata?.subscription())
    }

    /// Every subscription ID of ours in the picture.
    pub(crate) fn all_subscription_names(&self) -> Vec<Uuid> {
        let own = (self.subscriptions.values()).map(|read| read.metadata.as_ref());
        own.chain(self.starts.values().map(|start| start.metadata.as_ref()))
            .filter_map(|metadata| metadata?.subscription())
            .collect()
    }

    /// Checkouts that name this subscription of ours and have not made one.
    pub(crate) fn starts_of(&self, id: Uuid) -> impl Iterator<Item = &Session> {
        self.starts.values().filter(move |start| {
            let metadata = start.metadata.as_ref();
            start.subscription.is_none() && metadata.and_then(Metadata::subscription) == Some(id)
        })
    }

    /// The invoices that say whether a subscription is paid for now, its latest
    /// first.
    pub(crate) fn bills(&self, id: &str) -> Vec<&Invoice> {
        let Some(subscription) = self.subscriptions.get(id) else {
            return Vec::new();
        };
        let is_latest = |bill: &Invoice| subscription.latest_invoice.as_ref() == Some(&bill.id);
        let all = self.invoices.values().map(|read| &read.invoice);
        let mut bills: Vec<_> = all
            .filter(|bill| bill.subscription().is_some_and(|of| of.0 == id))
            .filter(|bill| {
                let ends = bill.period().map(|(_, end)| end);
                is_latest(bill) || subscription.is_for_now(bill.created, ends)
            })
            .filter(|bill| !subscription.has_not_made(bill))
            .collect();
        bills.sort_by_key(|bill| std::cmp::Reverse((is_latest(bill), bill.created.0)));
        bills
    }

    /// The IDs an event could name for a subscription.
    pub(crate) fn covered_by_subscription(&self, id: Uuid, provider: Option<&str>) -> Vec<String> {
        let started = self.starts.values().filter(|start| {
            let started = start.subscription.as_ref();
            started.is_some_and(|started| Some(started.0.as_str()) == provider)
        });
        let ids = started
            .chain(self.starts_of(id))
            .map(|start| start.id.0.clone());
        provider.map(str::to_owned).into_iter().chain(ids).collect()
    }

    /// Every object that can be linked to a payment.
    pub(crate) fn objects(&self) -> Vec<StripeObject> {
        let sessions = self.sessions.keys();
        let invoices = self.invoices.keys();
        sessions
            .map(|id| object(ObjectKind::CheckoutSession, id))
            .chain(invoices.map(|id| object(ObjectKind::Invoice, id)))
            .chain(self.money.values().map(|money| money.object.clone()))
            .collect()
    }

    /// The payment `object` belongs to.
    ///
    /// Money belongs with the invoice it is applied to, then with our ID, then
    /// with its checkout.
    pub(crate) fn home(&self, object: &StripeObject, known: &Known) -> Home {
        let named = |object: &StripeObject| {
            self.metadata(object)
                .filter(|id| known.named.contains(id))
                .map(Home::Payment)
        };
        let linked = |id: &str| known.links.get(id).copied();
        let new = || Home::New(object.id.clone());
        match object.kind {
            ObjectKind::CheckoutSession => named(object)
                .or_else(|| linked(&object.id).map(Home::Payment))
                .unwrap_or_else(new),
            ObjectKind::Invoice => named(object)
                .or_else(|| linked(&object.id).map(Home::Payment))
                .or_else(|| {
                    let mut sessions = self.sessions.iter();
                    let (id, _) = sessions.find(|(_, session)| {
                        session.invoice.as_ref().is_some_and(|id| id.0 == object.id)
                    })?;
                    let session = self::object(ObjectKind::CheckoutSession, id);
                    Some(self.home(&session, known))
                })
                .or_else(|| {
                    let mut money = self.money.values();
                    money.find_map(|money| {
                        let first = money.invoices.first();
                        first.filter(|id| **id == object.id)?;
                        self.home_of_money(money, known)
                    })
                })
                .unwrap_or_else(new),
            ObjectKind::PaymentIntent | ObjectKind::Charge => {
                let Some(money) = self.money.get(&object.id) else {
                    return linked(&object.id).map_or_else(new, Home::Payment);
                };
                let invoice = money.invoices.first();
                if let Some(id) = invoice.filter(|id| self.invoices.contains_key(*id)) {
                    return self.home(&self::object(ObjectKind::Invoice, id), known);
                }
                self.home_of_money(money, known).unwrap_or_else(new)
            }
        }
    }

    /// Whose money it is, leaving aside any invoice it is applied to.
    fn home_of_money(&self, money: &MoneyRead, known: &Known) -> Option<Home> {
        let named = self.metadata(&money.object);
        if let Some(id) = named.filter(|id| known.named.contains(id)) {
            return Some(Home::Payment(id));
        }
        if let Some(session) = self.session_of_money(&money.object.id) {
            return Some(self.home(&session, known));
        }
        // Money that came through an invoice follows invoices. Once it is taken
        // off, nothing else says whose it is.
        let linked = known.links.get(&money.object.id).copied();
        linked
            .filter(|id| money.received == 0 || !known.invoiced.contains(id))
            .map(Home::Payment)
    }

    pub(crate) fn session_of_money(&self, money: &str) -> Option<StripeObject> {
        self.sessions
            .iter()
            .find(|(_, session)| {
                session
                    .payment_intent
                    .as_ref()
                    .is_some_and(|intent| intent.0 == money)
            })
            .map(|(id, _)| object(ObjectKind::CheckoutSession, id))
    }

    /// The IDs an event could name for this object and what hangs from it.
    pub(crate) fn covered(&self, object: &StripeObject) -> Vec<String> {
        let mut ids = vec![object.id.clone()];
        if let Some(money) = self.money.get(&object.id) {
            ids.extend(money.charge.clone());
            for refund in &money.refunds {
                ids.push(refund.id.0.clone());
                ids.extend(refund.charge.as_ref().map(|id| id.0.clone()));
            }
            for dispute in &money.disputes {
                ids.push(dispute.id.0.clone());
                ids.extend(dispute.charge.as_ref().map(|id| id.0.clone()));
            }
        }
        if let Some(read) = self.invoices.get(&object.id) {
            ids.extend(read.applied.iter().map(|payment| payment.id.0.clone()));
            ids.extend(read.credit_notes.iter().map(|note| note.id.0.clone()));
        }
        // An alias can lead to another: a dispute to a charge to its intent.
        let mut at = 0;
        while let Some(id) = ids.get(at).cloned() {
            let aliases = self.aliases.iter().filter(|(_, target)| *target == id);
            let new: Vec<String> = (aliases.map(|(alias, _)| alias))
                .filter(|alias| !ids.contains(alias))
                .cloned()
                .collect();
            ids.extend(new);
            at += 1;
        }
        ids
    }
}

impl InvoiceRead {
    fn applies(&self, charge: &str) -> bool {
        self.applied.iter().any(|payment| {
            let applied = payment.payment.charge.as_ref();
            payment.status != "canceled" && applied.is_some_and(|id| id.0 == charge)
        })
    }
}

impl MoneyRead {
    pub(crate) fn is_applied(&self) -> bool {
        !self.invoices.is_empty()
    }

    pub(crate) fn is_applied_to(&self, invoice: &str) -> bool {
        self.invoices.iter().any(|id| id == invoice)
    }
}

async fn taken_back(
    stripe: &StripeClient,
    filter: &str,
) -> PaymentResult<(Vec<Refund>, Vec<Dispute>)> {
    Ok((
        stripe.list("/v1/refunds", filter).await?,
        stripe.list("/v1/disputes", filter).await?,
    ))
}
