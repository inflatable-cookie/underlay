//! Asking for money once. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#ask).

use chrono::{DateTime, Duration, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::hold::Hold;
use crate::objects::Carrier;
use crate::picture::Seeds;
use crate::read::{merge_away, Outcome, Reading};
use crate::rows::{self, Lock, Row, Rows};
use crate::settings::AccountName;
use crate::start::BEGIN;
use crate::view::{ExpectedAmount, PaymentId, RecordRef, StripeObject, Why};
use crate::words::{ObjectKind, PaymentSource, PaymentStatus};
use crate::{jobs, locks, Payments};

/// The key in Stripe's `metadata` that holds a [`PaymentId`]. Set it on
/// everything made for the payment: Stripe does not copy it from one object to
/// another.
pub const PAYMENT_ID_METADATA: &str = "underlay_payment_id";

/// Asking again within this gives the same keys.
const SAME_KEYS_HOURS: i64 = 20;
/// Stripe may forget a key after 24 hours.
const USE_KEYS_HOURS: i64 = 23;
/// By then, a call that was on its way has arrived or never will.
const ARRIVES_WITHIN_HOURS: i64 = 24;

/// What the product is about to ask someone to pay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedPayment {
    pub account: AccountName,
    pub record: RecordRef,
    pub amount: ExpectedAmount,
    /// Nobody, for a guest.
    pub person: Option<Uuid>,
    /// Ask although the record is already paid.
    pub asks_again: bool,
}

/// Leave to ask Stripe for this payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskKey {
    /// The payment, or the subscription.
    id: Uuid,
    use_before: DateTime<Utc>,
}

impl AskKey {
    /// The idempotency key for one named call, such as `checkout`. Take it just
    /// before the call, and use a different name for each call.
    ///
    /// # Errors
    ///
    /// [`PaymentError::AskExpired`] once Stripe may have forgotten the key, so
    /// that a worker that slept cannot make a second checkout.
    pub fn for_call(&self, call: &'static str) -> PaymentResult<String> {
        self.for_call_at(call, Utc::now())
    }

    pub(crate) fn for_call_at(
        &self,
        call: &'static str,
        now: DateTime<Utc>,
    ) -> PaymentResult<String> {
        if now >= self.use_before {
            return Err(PaymentError::AskExpired);
        }
        Ok(format!("underlay-{}-{call}", self.id))
    }

    /// Write down that this is asked for now, unless it already was. `None`
    /// means that it was so long ago that Stripe may have forgotten.
    pub(crate) fn take(
        id: Uuid,
        asked_at: &mut Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let asked = *asked_at.get_or_insert(now);
        let is_recent = now - asked <= Duration::hours(SAME_KEYS_HOURS);
        is_recent.then(|| Self {
            id,
            use_before: asked + Duration::hours(USE_KEYS_HOURS),
        })
    }
}

/// What was already asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked<Status = PaymentStatus> {
    /// This can still take money. Send the customer back to it, or end it.
    Live(StripeObject),
    /// Nothing can take money any more, or it is on its way. If this is
    /// [`PaymentStatus::Open`], nobody ever asked, so
    /// [`may_ask`](Payments::may_ask) will do.
    Now(Status),
    /// Nothing yet, but a call may still be on its way.
    WaitUntil(DateTime<Utc>),
}

impl Payments {
    /// Say what someone is about to be asked for, and get the payment's ID.
    ///
    /// Two tabs or a retried request get the same payment. One for another
    /// amount or person replaces it only if it was never asked for.
    ///
    /// Call it in your own transaction, before you lock or change your own
    /// existing rows.
    ///
    /// # Errors
    ///
    /// [`PaymentError::Held`], [`PaymentError::ExpectedDiffers`],
    /// [`PaymentError::AlreadyPaid`] and [`PaymentError::PersonErased`].
    pub async fn expect(
        &self,
        conn: &mut PgConnection,
        new: ExpectedPayment,
    ) -> PaymentResult<PaymentId> {
        self.product()?;
        let wait = locks::enter(conn).await?;
        let result = self.expect_locked(conn, new).await;
        locks::leave(conn, &wait, result).await
    }

    async fn expect_locked(
        &self,
        conn: &mut PgConnection,
        new: ExpectedPayment,
    ) -> PaymentResult<PaymentId> {
        let live = self.account(&new.account)?;
        if self.hold(conn, live.id).await?.is_on() {
            return Err(PaymentError::Held);
        }
        if let Some(person) = new.person {
            locks::person(conn, person).await?;
        }
        let mut rows = lock_record(conn, &new.record).await?;
        if let Some(person) = new.person {
            if !self.is_active(conn, person).await? {
                return Err(PaymentError::PersonErased);
            }
        }
        let is_paid = rows
            .values()
            .any(|row| row.view.status == PaymentStatus::Paid);
        if is_paid && !new.asks_again {
            return Err(PaymentError::AlreadyPaid);
        }
        let mut same = None;
        let mut differs = Vec::new();
        for (id, row) in rows.iter().filter(|(_, row)| row.is_live()) {
            let is_same = row.account_id == live.id
                && row.view.person == new.person
                && row.view.expected.as_ref() == Some(&new.amount)
                && (row.asks_again || !new.asks_again);
            if is_same && same.is_none() {
                same = Some(row.view.id);
            } else if row.is_asked_for() {
                return Err(PaymentError::ExpectedDiffers);
            } else {
                differs.push(*id);
            }
        }
        // A tab that still holds one of these is told that it has ended.
        end_unasked(conn, &mut rows, &differs).await?;
        if let Some(same) = same {
            return Ok(same);
        }
        let created_at = rows::now(conn).await?;
        let mut row = Row::new(live.id, new.account, PaymentSource::Expected, created_at);
        row.asks_again = new.asks_again;
        row.view.record = Some(new.record);
        row.view.person = new.person;
        row.view.expected = Some(new.amount);
        rows::save(conn, &row).await?;
        Ok(row.view.id)
    }

    /// May Stripe be asked for this payment now? It is written down as asked for
    /// before this returns.
    ///
    /// Call it outside a transaction, just before calling Stripe. Put the
    /// payment's ID in the [`metadata`](PAYMENT_ID_METADATA) of everything you
    /// make, then [`attach`](Self::attach) the object that takes the money. One
    /// payment makes one such object.
    ///
    /// # Errors
    ///
    /// Each refusal says what to do. [`PaymentError::LookFirst`] means
    /// something may already exist: call [`find_asked`](Self::find_asked).
    pub async fn may_ask(&self, id: PaymentId) -> PaymentResult<AskKey> {
        self.product()?;
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let (mut row, others) = lock_with_twins(&mut tx, id).await?;
        self.account_by_id(row.account_id)?;
        if self.hold(&mut tx, row.account_id).await?.is_on() {
            return Err(PaymentError::Held);
        }
        if row.erasure.is_some() {
            return Err(PaymentError::PersonErased);
        }
        let mut others = others.values();
        match row.view.status {
            PaymentStatus::Paid => return Err(PaymentError::AlreadyPaid),
            _ if !row.asks_again
                && (others.clone()).any(|row| row.view.status == PaymentStatus::Paid) =>
            {
                return Err(PaymentError::AlreadyPaid);
            }
            PaymentStatus::Processing => return Err(PaymentError::Processing),
            PaymentStatus::Unknown => return Err(PaymentError::Unknown),
            PaymentStatus::Ended => return Err(PaymentError::Ended),
            PaymentStatus::Open => {}
        }
        // One found at Stripe or imported since this was expected.
        if others.any(|row| row.is_live() && row.is_asked_for()) {
            return Err(PaymentError::ExpectedDiffers);
        }
        let now = rows::now(&mut tx).await?;
        let is_ours = row.source == PaymentSource::Expected;
        let is_known = row.asked_at.is_some() || row.view.objects.is_empty();
        let key = AskKey::take(id.0, &mut row.asked_at, now);
        let Some(key) = key.filter(|_| is_ours && is_known) else {
            return Err(PaymentError::LookFirst);
        };
        rows::save(&mut tx, &row).await?;
        tx.commit().await?;
        Ok(key)
    }

    /// Look at Stripe for what was already asked for.
    ///
    /// It lists everything made since the payment was, and reads what carries
    /// its ID and what is linked to it. Not in a transaction.
    ///
    /// # Errors
    ///
    /// [`PaymentError::StripeUnclear`] or [`PaymentError::StripeUnreadable`] if
    /// a list did not finish. Nothing has changed, so try again.
    pub async fn find_asked(&self, id: PaymentId) -> PaymentResult<Asked> {
        self.product()?;
        let mut conn = self.inner.pool.acquire().await?;
        let row = rows::find(&mut conn, id).await?;
        // The clock starts before the first list.
        let started = rows::now(&mut conn).await?;
        drop(conn);
        let (account, live) = self.account_by_id(row.account_id)?;
        self.confirm(live).await?;

        let since = (row.created_at - Duration::hours(1)).timestamp();
        let filter = format!("created[gte]={since}");
        let mut seeds = Vec::new();
        for (kind, path) in [
            (ObjectKind::CheckoutSession, "/v1/checkout/sessions"),
            (ObjectKind::Invoice, "/v1/invoices"),
            (ObjectKind::PaymentIntent, "/v1/payment_intents"),
        ] {
            let made: Vec<Carrier> = live.stripe.list(path, &filter).await?;
            let ours = made.into_iter().filter(|object| {
                let metadata = object.metadata.as_ref();
                metadata.and_then(|metadata| metadata.payment()) == Some(id.0)
            });
            seeds.extend(ours.map(|object| StripeObject {
                kind,
                id: object.id.0,
            }));
        }
        if seeds.is_empty() && row.view.objects.is_empty() {
            return self.nothing_found(id, started).await;
        }
        let reading = Reading {
            account,
            payment: Some(id.0),
            subscription: None,
            seeds: Seeds {
                objects: seeds,
                ..Seeds::default()
            },
            event: None,
            why: Why::Event,
            skip_hook: false,
        };
        let Outcome::Applied(found) = self.read(&reading).await? else {
            return Err(PaymentError::ObjectNotOurs);
        };
        let mut conn = self.inner.pool.acquire().await?;
        let status = rows::find(&mut conn, id).await?.view.status;
        // One that is paid or on its way needs nobody to pay again, whatever
        // else is still open.
        let needs_nothing = matches!(status, PaymentStatus::Paid | PaymentStatus::Processing);
        Ok(match found.live {
            Some(live) if !needs_nothing => Asked::Live(live),
            _ => Asked::Now(status),
        })
    }

    async fn nothing_found(&self, id: PaymentId, looked: DateTime<Utc>) -> PaymentResult<Asked> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let (account, mut row) = self.lock_one(&mut tx, id).await?;
        if !row.is_live() {
            return Ok(Asked::Now(row.view.status));
        }
        let hold = self.hold(&mut tx, account).await?;
        let Some(asked) = asked_or_held(row.asked_at, row.created_at, &hold) else {
            return Ok(Asked::Now(row.view.status));
        };
        if let Some(arrived) = may_still_arrive(asked, looked, &hold) {
            return Ok(Asked::WaitUntil(arrived));
        }
        if !row.view.objects.is_empty() || asked > looked {
            // Something turned up since we looked.
            return Err(PaymentError::Busy);
        }
        row.end();
        row.version += 1;
        rows::save(&mut tx, &row).await?;
        if let Some(product) = self.hooks(&mut tx, account).await?.payments {
            let (_, live) = self.account_by_id(account)?;
            self.tell(&mut tx, live, product, &mut row, Why::Event)
                .await?;
        }
        tx.commit().await?;
        Ok(Asked::Now(PaymentStatus::Ended))
    }

    /// End the payment for an abandoned order. Call it in your own transaction,
    /// before you lock or change your own existing rows.
    ///
    /// # Errors
    ///
    /// [`PaymentError::LookFirst`] once it was asked for: close the checkout at
    /// Stripe, or let it expire, and the payment ends by itself.
    pub async fn cancel_expected(
        &self,
        conn: &mut PgConnection,
        id: PaymentId,
    ) -> PaymentResult<()> {
        self.product()?;
        let wait = locks::enter(conn).await?;
        let result = self.cancel_locked(conn, id).await;
        locks::leave(conn, &wait, result).await
    }

    async fn cancel_locked(&self, conn: &mut PgConnection, id: PaymentId) -> PaymentResult<()> {
        let (account, mut row) = self.lock_one(conn, id).await?;
        match row.view.status {
            PaymentStatus::Ended => return Ok(()),
            PaymentStatus::Paid => return Err(PaymentError::AlreadyPaid),
            _ => {}
        }
        if row.is_asked_for() || self.hold(conn, account).await?.is_on() {
            return Err(PaymentError::LookFirst);
        }
        row.end();
        rows::save(conn, &row).await
    }

    /// Link the Stripe object that was made for a payment, and read it soon.
    /// Repeating it changes nothing.
    ///
    /// Call it in your own transaction, before you lock or change your own
    /// existing rows.
    ///
    /// # Errors
    ///
    /// [`PaymentError::ObjectWrongAccount`] if `account` is not the payment's,
    /// and [`PaymentError::ObjectTaken`] if another matched payment has it.
    pub async fn attach(
        &self,
        conn: &mut PgConnection,
        id: PaymentId,
        account: &AccountName,
        object: StripeObject,
    ) -> PaymentResult<()> {
        self.product()?;
        let wait = locks::enter(conn).await?;
        let result = self.attach_locked(conn, id, account, &object).await;
        locks::leave(conn, &wait, result).await
    }

    async fn attach_locked(
        &self,
        conn: &mut PgConnection,
        id: PaymentId,
        account: &AccountName,
        object: &StripeObject,
    ) -> PaymentResult<()> {
        let looked = rows::find(conn, id).await?;
        if self.account(account)?.id != looked.account_id {
            return Err(PaymentError::ObjectWrongAccount);
        }
        let ids = [object.id.clone()];
        let holder = rows::links(conn, looked.account_id, &ids).await?;
        let holder = holder.get(&object.id).copied();
        let both: Rows = rows::load(conn, holder.into_iter().chain([id.0]), Lock::No).await?;
        let records = both.values().filter_map(|row| row.view.record.as_ref());
        locks::records(conn, records).await?;
        let mut now = rows::load(conn, both.keys().copied(), Lock::Yes).await?;
        let is_same = (both.iter()).all(|(id, row)| {
            now.get(id)
                .is_some_and(|now| now.view.record == row.view.record)
        });
        let links = rows::links(conn, looked.account_id, &ids).await?;
        if !is_same || links.get(&object.id).copied() != holder {
            return Err(PaymentError::Busy);
        }
        let mut row = now.remove(&id.0).ok_or(PaymentError::PaymentUnknown)?;
        match holder.filter(|holder| *holder != id.0) {
            None if holder.is_some() => return Ok(()),
            None => {
                if !rows::link(conn, &row, object, None).await? {
                    return Err(PaymentError::Busy);
                }
            }
            Some(holder) => {
                let mut other = now.remove(&holder).ok_or(PaymentError::Busy)?;
                if other.view.record.is_some() || other.is_subscriptions {
                    return Err(PaymentError::ObjectTaken);
                }
                // All of it was one payment, so all of it moves. It counts
                // nowhere until it is read, a moment from now.
                move_all(conn, holder, id.0).await?;
                merge_away(&mut other, Some(id.0));
                other.version += 1;
                rows::save(conn, &other).await?;
            }
        }
        // A read is now owed. A sweep sees that it is, if the job is lost.
        row.read_ticket += 1;
        rows::save(conn, &row).await?;
        jobs::queue_read(conn, id).await
    }

    pub(crate) async fn is_active(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
    ) -> PaymentResult<bool> {
        let product = self.product()?;
        let active = product.hook.person_active(conn, person).await;
        active.map_err(PaymentError::Hook)
    }

    /// Lock one payment and its record. Gives back the account it is in.
    pub(crate) async fn lock_one(
        &self,
        conn: &mut PgConnection,
        id: PaymentId,
    ) -> PaymentResult<(Uuid, Row)> {
        let looked = rows::find(conn, id).await?;
        locks::records(conn, &looked.view.record).await?;
        let row = rows::load(conn, [id.0], Lock::Yes).await?.remove(&id.0);
        let row = row.ok_or(PaymentError::PaymentUnknown)?;
        if row.view.record != looked.view.record {
            // Matched just now. The caller holds the wrong record's lock.
            return Err(PaymentError::Busy);
        }
        Ok((row.account_id, row))
    }
}

/// When it was asked for. A held account may have forgotten the ask.
pub(crate) fn asked_or_held(
    asked_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    hold: &Hold,
) -> Option<DateTime<Utc>> {
    asked_at.or(hold.is_on().then_some(created_at))
}

/// Until when something asked for may still turn up, if it was not there when we
/// `looked`. After a restore, every process that could still ask was stopped.
pub(crate) fn may_still_arrive(
    asked: DateTime<Utc>,
    looked: DateTime<Utc>,
    hold: &Hold,
) -> Option<DateTime<Utc>> {
    let arrived = asked + Duration::hours(ARRIVES_WITHIN_HOURS);
    (looked < arrived && !hold.restored).then_some(arrived)
}

/// Lock a record, then every payment for it and its purpose.
pub(crate) async fn lock_record(
    conn: &mut PgConnection,
    record: &RecordRef,
) -> PaymentResult<Rows> {
    locks::records(conn, [record]).await?;
    let ids = rows::ids_for_records(conn, std::slice::from_ref(record)).await?;
    rows::load(conn, ids, Lock::Yes).await
}

/// Lock one payment, and every other for its record and purpose.
async fn lock_with_twins(conn: &mut PgConnection, id: PaymentId) -> PaymentResult<(Row, Rows)> {
    let looked = rows::find(conn, id).await?;
    let mut rows = match &looked.view.record {
        Some(record) => lock_record(conn, record).await?,
        None => rows::load(conn, [id.0], Lock::Yes).await?,
    };
    // Gone if it was matched to something else just now.
    let row = rows.remove(&id.0).ok_or(PaymentError::Busy)?;
    if row.view.record != looked.view.record {
        return Err(PaymentError::Busy);
    }
    Ok((row, rows))
}

/// End payments that nobody was asked for. The product is the one replacing
/// them, so it is not told.
pub(crate) async fn end_unasked(
    conn: &mut PgConnection,
    rows: &mut Rows,
    ids: &[Uuid],
) -> PaymentResult<()> {
    for id in ids {
        if let Some(row) = rows.get_mut(id) {
            row.end();
            rows::save(conn, row).await?;
        }
    }
    Ok(())
}

async fn move_all(conn: &mut PgConnection, from: Uuid, to: Uuid) -> PaymentResult<()> {
    for table in ["payment_object", "refund", "dispute"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE payment.{table} SET payment_id = $2, updated_at = now() WHERE payment_id = $1"
        )))
        .bind(from)
        .bind(to)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}
