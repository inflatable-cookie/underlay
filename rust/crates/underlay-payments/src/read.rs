//! Read a payment from Stripe and apply what it says. This is the only place
//! that changes a payment's money. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#the-read-ticket).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::alerts::PaymentProblem;
use crate::error::{PaymentError, PaymentResult};
use crate::figures::{self, Found};
use crate::picture::{Home, Known, Picture, Seeds};
use crate::receive::EventId;
use crate::rows::{self, Lock, Row, Rows, HAS_SUBSCRIPTIONS};
use crate::settings::{AccountName, Product};
use crate::start::BEGIN;
use crate::subscriptions::{self, SubscriptionRow, SubscriptionRows};
use crate::view::{Money, PaymentChange, StripeObject, SubscriptionChange, Told, Why};
use crate::words::{Attention, EventStatus, PaymentSource, PaymentStatus, SubscriptionStatus};
use crate::{locks, LiveAccount, Payments};

/// How often a read starts again because something changed under it.
const ROUNDS: usize = 8;

/// Whether an event belongs to a subscription, as far as we know.
pub(crate) const OF_SUBSCRIPTION: &str = if HAS_SUBSCRIPTIONS {
    "(subscription_id IS NOT NULL OR kind LIKE 'customer.subscription.%')"
} else {
    "kind LIKE 'customer.subscription.%'"
};

/// What to read, and why.
pub(crate) struct Reading<'a> {
    pub account: &'a AccountName,
    /// The payment to read. An event may not know its own yet.
    pub payment: Option<Uuid>,
    /// Or the subscription to read.
    pub subscription: Option<Uuid>,
    /// Where to look, beside everything they have.
    pub seeds: Seeds,
    /// The event being handled, and the object it names.
    pub event: Option<(EventId, String)>,
    pub why: Why,
    /// Save what is read, and leave the product to be told later.
    pub skip_hook: bool,
}

pub(crate) enum Outcome {
    Applied(Found),
    /// It belongs to a subscription that old code still handles.
    OldCode,
}

enum Applied {
    Done(Found),
    /// Something changed since the read started, so it proves nothing.
    Changed,
}

/// The rows a read is about, by ID.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Involved {
    subscriptions: BTreeSet<Uuid>,
    payments: BTreeSet<Uuid>,
}

impl Involved {
    fn extend(&mut self, other: Self) {
        self.subscriptions.extend(other.subscriptions);
        self.payments.extend(other.payments);
    }
}

/// The product's hook, for what it may be called about.
pub(crate) struct Hooks<'a> {
    pub payments: Option<&'a Product>,
    pub subscriptions: Option<&'a Product>,
}

impl<'a> Hooks<'a> {
    pub(crate) fn of(&self, payment: &Row) -> Option<&'a Product> {
        if payment.is_subscriptions {
            self.subscriptions
        } else {
            self.payments
        }
    }
}

impl Payments {
    /// Read, then apply, as often as it takes for nothing to have changed in
    /// between.
    pub(crate) async fn read(&self, reading: &Reading<'_>) -> PaymentResult<Outcome> {
        let live = self.account(reading.account)?;
        self.confirm(live).await?;
        let mut set = Involved {
            subscriptions: reading.subscription.into_iter().collect(),
            payments: reading.payment.into_iter().collect(),
        };
        let takes = self.takes_subscriptions();
        for _ in 0..ROUNDS {
            // 1. The ticket and the time, committed before anything is read.
            let (tickets, started) = self.take_tickets(&set).await?;
            let mut conn = self.inner.pool.acquire().await?;
            let own = rows::load(&mut conn, set.payments.iter().copied(), Lock::No).await?;
            let ids = set.subscriptions.iter().copied();
            let subscriptions = subscriptions::load(&mut conn, ids, Lock::No).await?;
            drop(conn);

            // 2. The whole picture. No transaction is open.
            let own = own.into_values().flat_map(|row| row.view.objects);
            let made = (subscriptions.into_values()).filter_map(|row| row.view.provider_id);
            let seeds = Seeds {
                objects: own.chain(reading.seeds.objects.iter().cloned()).collect(),
                subscriptions: made
                    .chain(reading.seeds.subscriptions.iter().cloned())
                    .collect(),
            };
            let is_live = live.mode == crate::Mode::Live;
            let mut picture = Picture::gather(&live.stripe, is_live, seeds, takes).await?;
            if let (Some((_, object)), [seed]) = (&reading.event, &reading.seeds.objects[..]) {
                picture.aliases.push((object.clone(), seed.id.clone()));
            }

            let mut conn = self.inner.pool.acquire().await?;
            let known = know(&mut conn, live.id, &picture).await?;
            let involved = involved(&picture, &known);
            check_gone(&mut conn, live.id, &picture, &known).await?;
            drop(conn);
            if self.has_old_subscriptions() && is_old_codes(&picture, &known, &involved) {
                return Ok(Outcome::OldCode);
            }
            let had = set.clone();
            set.extend(involved);
            if set != had {
                // Each needs its own ticket, from before it was read.
                continue;
            }

            // 3. Apply it, if nothing newer has been.
            match self.apply(reading, live, &picture, &tickets, started).await {
                Ok(Applied::Done(found)) => return Ok(Outcome::Applied(found)),
                Ok(Applied::Changed) | Err(PaymentError::Busy) => {}
                Err(error) => return Err(error),
            }
        }
        Err(PaymentError::Busy)
    }

    /// Is it about a subscription that old code looks after? This asks Stripe
    /// for nothing about the subscription itself, so it can answer when we
    /// cannot read that.
    pub(crate) async fn is_for_old_code(&self, reading: &Reading<'_>) -> PaymentResult<bool> {
        if !reading.seeds.subscriptions.is_empty() {
            return Ok(true);
        }
        let live = self.account(reading.account)?;
        let seeds = Seeds {
            objects: reading.seeds.objects.clone(),
            subscriptions: Vec::new(),
        };
        let is_live = live.mode == crate::Mode::Live;
        let picture = Picture::gather(&live.stripe, is_live, seeds, false).await?;
        let mut conn = self.inner.pool.acquire().await?;
        let known = know(&mut conn, live.id, &picture).await?;
        Ok(is_old_codes(&picture, &known, &involved(&picture, &known)))
    }

    async fn take_tickets(
        &self,
        set: &Involved,
    ) -> PaymentResult<(BTreeMap<Uuid, i64>, DateTime<Utc>)> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let started = rows::now(&mut tx).await?;
        let mut all = BTreeMap::new();
        for (table, ids) in [
            ("subscription", &set.subscriptions),
            ("payment", &set.payments),
        ] {
            if ids.is_empty() {
                continue;
            }
            let tickets: Vec<(Uuid, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "UPDATE payment.{table} SET read_ticket = read_ticket + 1, updated_at = now()
                 WHERE id IN (SELECT id FROM payment.{table} WHERE id = ANY($1)
                     ORDER BY id FOR NO KEY UPDATE)
                 RETURNING id, read_ticket"
            )))
            .bind(ids.iter().copied().collect::<Vec<_>>())
            .fetch_all(&mut *tx)
            .await?;
            all.extend(tickets);
        }
        tx.commit().await?;
        Ok((all, started))
    }

    async fn apply(
        &self,
        reading: &Reading<'_>,
        live: &LiveAccount,
        picture: &Picture,
        tickets: &BTreeMap<Uuid, i64>,
        started: DateTime<Utc>,
    ) -> PaymentResult<Applied> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let hooks = self.hooks(&mut tx, live.id).await?;
        if let Some((event, _)) = &reading.event {
            let hook_on = hooks.payments.is_some() || hooks.subscriptions.is_some();
            if !is_waiting(&mut tx, *event, hook_on).await? {
                return Ok(Applied::Done(Found::default()));
            }
        }

        // Look, lock, look again.
        let known = know(&mut tx, live.id, picture).await?;
        let Involved {
            payments: mut ids,
            subscriptions: mut bills,
        } = involved(picture, &known);
        ids.extend(reading.payment);
        bills.extend(reading.subscription);
        let looked = rows::load(&mut tx, ids.iter().copied(), Lock::No).await?;
        let looked_bills = subscriptions::load(&mut tx, bills.iter().copied(), Lock::No).await?;
        let records = records_of(&looked, &looked_bills);
        locks::records(&mut tx, &records).await?;
        let mut subs = subscriptions::load(&mut tx, bills.iter().copied(), Lock::Yes).await?;
        let twins = rows::ids_for_records(&mut tx, &records).await?;
        let all = ids.iter().copied().chain(twins);
        let mut now = rows::load(&mut tx, all, Lock::Yes).await?;
        let own: Rows = (now.iter())
            .filter(|(id, _)| ids.contains(id))
            .map(|(id, row)| (*id, row.clone()))
            .collect();
        let still_known = know(&mut tx, live.id, picture).await?;
        let read: HashSet<StripeObject> = (picture.objects().into_iter())
            .chain(picture.gone.iter().cloned())
            .collect();
        let is_newest = |id: &Uuid, applied: Option<i64>| matches!((applied, tickets.get(id)), (Some(applied), Some(ticket)) if applied < *ticket);
        let is_same = records_of(&own, &subs) == records
            && still_known == known
            && (ids.iter()).all(|id| is_newest(id, own.get(id).map(|row| row.applied_ticket)))
            && (bills.iter()).all(|id| is_newest(id, subs.get(id).map(|row| row.applied_ticket)))
            && (own.values())
                .all(|row| row.view.objects.iter().all(|object| read.contains(object)))
            && (subs
                .values()
                .filter_map(|row| row.view.provider_id.as_ref()))
            .all(|id| picture.subscriptions.contains_key(id));
        if !is_same {
            return Ok(Applied::Changed);
        }
        let before = now.clone();
        let subs_before = subs.clone();

        // Whose is each object? One that is nobody's gets a payment of its own.
        for (provider, home) in subscriptions::homes(picture, &known) {
            let home = home.unwrap_or_else(|| {
                let account = reading.account.clone();
                let mut row = SubscriptionRow::new(live.id, account, PaymentSource::Found, started);
                row.read_ticket = 1;
                let id = row.view.id.0;
                subs.insert(id, row);
                id
            });
            let row = subs.get_mut(&home).ok_or(PaymentError::Busy)?;
            row.view.provider_id = Some(provider);
        }
        let mut new: BTreeMap<String, Uuid> = BTreeMap::new();
        let mut objects: BTreeMap<Uuid, Vec<StripeObject>> =
            ids.iter().map(|id| (*id, Vec::new())).collect();
        for object in picture.objects() {
            let id = match picture.home(&object, &known) {
                Home::Payment(id) => id,
                Home::New(key) => *new.entry(key).or_insert_with(Uuid::now_v7),
            };
            objects.entry(id).or_default().push(object);
        }
        for object in &picture.gone {
            if let Some(id) = known.links.get(&object.id) {
                objects.entry(*id).or_default().push(object.clone());
            }
        }
        for id in new.into_values() {
            let mut row = Row::new(
                live.id,
                reading.account.clone(),
                PaymentSource::Found,
                started,
            );
            row.view.id.0 = id;
            row.read_ticket = 1;
            now.insert(id, row);
        }

        let mut found = Found::default();
        for (id, objects) in &objects {
            let row = now.get_mut(id).ok_or(PaymentError::PaymentUnknown)?;
            let had_objects = !row.view.objects.is_empty();
            subscriptions::bill(row, picture, objects, &subs);
            let this = figures::work_out(row, picture, objects, started);
            if reading.payment.is_none_or(|payment| payment == *id) {
                found = this;
            }
            let named: Vec<Uuid> = picture.names(objects).collect();
            let is_lost =
                row.view.record.is_none() && has_no_row(&mut tx, "payment", &named).await?;
            row.set_flag(Attention::LostRow, is_lost);
            if row.view.record.is_none() && had_objects && objects.is_empty() {
                let to = (before.get(id).into_iter())
                    .flat_map(|row| &row.view.objects)
                    .find_map(|object| home_of(picture, object, &known));
                merge_away(row, to.filter(|to| to != id));
            }
            row.applied_ticket = tickets.get(id).copied().unwrap_or(1);
            row.applied_read_at = Some(started);
        }
        figures::flag_all(&mut now);
        for (id, row) in &mut subs {
            let bills = picture.bills(row.view.provider_id.as_deref().unwrap_or_default());
            let payments = bills.into_iter().filter_map(|bill| {
                let has = |objects: &[StripeObject]| objects.iter().any(|has| has.id == bill.id.0);
                let mut objects = objects.iter();
                objects.find(|(_, objects)| has(objects)).map(|(id, _)| *id)
            });
            let payments: Vec<&Row> = payments.filter_map(|id| now.get(&id)).collect();
            subscriptions::work_out(row, picture, &payments);
            if let Some(start) = picture.starts_of(*id).find(|start| start.status == "open") {
                if reading.subscription == Some(*id) {
                    found.live = Some(StripeObject {
                        kind: crate::ObjectKind::CheckoutSession,
                        id: start.id.0.clone(),
                    });
                }
            }
            let is_unmatched = row.view.record.is_none() && row.view.provider_id.is_some();
            let provider = row.view.provider_id.as_deref().unwrap_or_default();
            let named: Vec<Uuid> = picture.subscription_names(provider).collect();
            let is_lost = is_unmatched && has_no_row(&mut tx, "subscription", &named).await?;
            row.set_flag(Attention::Unmatched, is_unmatched);
            row.set_flag(Attention::LostRow, is_lost);
            let is_second = subscriptions::has_twin(&mut tx, row).await?;
            row.set_flag(Attention::PaidTwice, is_second);
            row.applied_ticket = tickets.get(id).copied().unwrap_or(1);
            row.applied_read_at = Some(started);
            if !subs_before.contains_key(id) {
                // Its payments point at it, and it at them.
                let bare = SubscriptionRow {
                    latest: None,
                    ..row.clone()
                };
                subscriptions::save(&mut tx, &bare).await?;
            }
        }

        for (id, row) in &mut now {
            let old = before.get(id);
            let is_news = old.is_none_or(|old| {
                // The product has never been told about an import.
                old.told_facts() != row.told_facts() || (old.version == 0 && is_import(old))
            });
            if is_news {
                row.version += 1;
            }
            if is_news || objects.contains_key(id) {
                rows::save(&mut tx, row).await?;
            }
        }
        for (id, objects) in &objects {
            let row = &now[id];
            for object in objects {
                let from = known.links.get(&object.id).copied();
                if from != Some(*id) && !rows::link(&mut tx, row, object, from).await? {
                    return Ok(Applied::Changed);
                }
            }
            rows::save_given_back(&mut tx, row).await?;
            subscriptions::save_link(&mut tx, row).await?;
        }
        for (id, row) in &mut subs {
            if row.is_news(subs_before.get(id), &before, &now) {
                row.version += 1;
            }
            subscriptions::save(&mut tx, row).await?;
        }

        for (id, row) in &mut now {
            let Some(product) = hooks.of(row) else {
                continue;
            };
            if reading.skip_hook {
                if row.told_version < row.version {
                    row.set_flag(Attention::NotTold, true);
                    rows::save(&mut tx, row).await?;
                }
                continue;
            }
            let is_first = (before.get(id)).is_some_and(|old| {
                old.told_version < old.version && !old.view.flags.contains(&Attention::NotTold)
            });
            let why = if is_first { Why::Takeover } else { reading.why };
            self.tell(&mut tx, live, product, row, why).await?;
        }
        for (id, row) in &mut subs {
            let Some(product) = hooks.subscriptions else {
                continue;
            };
            if reading.skip_hook {
                if row.told_version < row.version {
                    row.set_flag(Attention::NotTold, true);
                    subscriptions::save(&mut tx, row).await?;
                }
                continue;
            }
            let is_first = (subs_before.get(id)).is_some_and(|old| {
                old.told_version < old.version && !old.view.flags.contains(&Attention::NotTold)
            });
            let why = if is_first { Why::Takeover } else { reading.why };
            let latest = row.latest.and_then(|id| now.get(&id));
            self.tell_subscription(&mut tx, live, product, row, latest, why)
                .await?;
        }

        let mut settled = HashSet::new();
        for (id, objects) in &objects {
            let covered = objects.iter().flat_map(|object| picture.covered(object));
            let row = &now[id];
            let of = (row.link.as_ref())
                .filter(|_| row.is_subscriptions)
                .and_then(|link| subs.get(&link.id.0));
            let settling = Settling {
                started,
                payment: Some(row),
                subscription: of,
                hook_on: hooks.of(row).is_some(),
                waits: hooks.of(row).is_none() && self.switched().is_some(),
            };
            let ids = settling.settle(&mut tx, live.id, covered.collect()).await?;
            settled.extend(ids);
        }
        for (id, row) in &subs {
            let settling = Settling {
                started,
                payment: None,
                subscription: Some(row),
                hook_on: hooks.subscriptions.is_some(),
                waits: hooks.subscriptions.is_none() && self.switched().is_some(),
            };
            let covered = picture.covered_by_subscription(*id, row.view.provider_id.as_deref());
            settled.extend(settling.settle(&mut tx, live.id, covered).await?);
        }
        if let Some((event, _)) = &reading.event {
            if !settled.contains(event) {
                let hook_on = hooks.payments.is_some();
                let waits = !hook_on && self.switched().is_some();
                settle_without_payment(&mut tx, *event, hook_on, waits).await?;
            }
        }
        tx.commit().await?;

        self.alert_new_flags(&before, &now);
        self.alert_subscriptions(&subs_before, &subs);
        Ok(Applied::Done(found))
    }

    /// Raise an alert for each alerting flag that was not there before.
    pub(crate) fn alert_new_flags(&self, before: &Rows, now: &Rows) {
        for (id, row) in now {
            let had = |flag| {
                before
                    .get(id)
                    .is_some_and(|old| old.view.flags.contains(flag))
            };
            for flag in row.view.flags.iter().filter(|flag| flag.alerts()) {
                if !had(flag) {
                    self.alert(
                        &row.view.account,
                        PaymentProblem::PaymentFlagged {
                            payment: row.view.id,
                            flag: flag.clone(),
                        },
                    );
                }
            }
        }
    }

    pub(crate) fn alert_subscriptions(&self, before: &SubscriptionRows, now: &SubscriptionRows) {
        for (id, row) in now {
            let had = before
                .get(id)
                .map(|old| &old.view.flags[..])
                .unwrap_or_default();
            for flag in row.view.flags.iter().filter(|flag| flag.alerts()) {
                if !had.contains(flag) {
                    let problem = PaymentProblem::SubscriptionFlagged {
                        subscription: row.view.id,
                        flag: flag.clone(),
                    };
                    self.alert(&row.view.account, problem);
                }
            }
        }
    }

    /// The product's hook, while it may be called. In Switch it stays off until
    /// every event that old code finished has been read, or staff accept that
    /// it was not. What belongs to a subscription moves in a step of its own.
    pub(crate) async fn hooks(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> PaymentResult<Hooks<'_>> {
        let Some(product) = self.switched() else {
            return Ok(Hooks {
                payments: None,
                subscriptions: None,
            });
        };
        let payments = (!is_any(conn, account, UNREAD).await?).then_some(product);
        let subscriptions = if product.old_subscriptions {
            None
        } else if self.takes_subscriptions() {
            (!is_any(conn, account, UNREAD_BY_ALL).await?).then_some(product)
        } else {
            payments
        };
        Ok(Hooks {
            payments,
            subscriptions,
        })
    }

    /// Call the hook if it is behind, and write down what it said.
    pub(crate) async fn tell(
        &self,
        conn: &mut PgConnection,
        live: &LiveAccount,
        product: &Product,
        row: &mut Row,
        why: Why,
    ) -> PaymentResult<()> {
        if row.told_version >= row.version {
            return Ok(());
        }
        let change = PaymentChange {
            now: row.view.clone(),
            why: self.why(conn, live, why).await?,
        };
        let told = product
            .hook
            .payment_changed(conn, &change)
            .await
            .map_err(PaymentError::Hook)?;
        row.told_version = row.version;
        row.view.flags.retain(|flag| !flag.is_from_telling());
        if let Told::Flag(reason) = told {
            row.view.flags.push(Attention::Product(reason.to_owned()));
        }
        rows::save(conn, row).await?;
        events_are_told(conn, "payment_id", row.view.id.0).await
    }

    /// The same, about a subscription.
    pub(crate) async fn tell_subscription(
        &self,
        conn: &mut PgConnection,
        live: &LiveAccount,
        product: &Product,
        row: &mut SubscriptionRow,
        latest: Option<&Row>,
        why: Why,
    ) -> PaymentResult<()> {
        if row.told_version >= row.version {
            return Ok(());
        }
        let change = SubscriptionChange {
            now: row.whole_view(latest),
            why: self.why(conn, live, why).await?,
        };
        #[cfg(feature = "subscriptions")]
        let told =
            (product.hook.subscription_changed(conn, &change).await).map_err(PaymentError::Hook)?;
        #[cfg(not(feature = "subscriptions"))]
        let told = {
            let _ = (product, change);
            Told::Done
        };
        row.told_version = row.version;
        row.view.flags.retain(|flag| !flag.is_from_telling());
        if let Told::Flag(reason) = told {
            let flag = Attention::Product(reason.to_owned());
            row.view.flags.push(flag);
        }
        subscriptions::save(conn, row).await?;
        events_are_told(conn, "subscription_id", row.view.id.0).await
    }

    async fn why(
        &self,
        conn: &mut PgConnection,
        live: &LiveAccount,
        why: Why,
    ) -> PaymentResult<Why> {
        let is_restored = self.is_restored(conn, live.id).await?;
        Ok(if is_restored { Why::Restore } else { why })
    }
}

/// The events the hook failed on before are done, once it knows of everything
/// that each led to.
async fn events_are_told(conn: &mut PgConnection, column: &str, id: Uuid) -> PaymentResult<()> {
    let behind = |table: &str| {
        format!(
            "AND NOT EXISTS (SELECT 1 FROM payment.{table} t
                 WHERE t.id = e.{table}_id AND t.told_version < t.version)"
        )
    };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE payment.provider_event SET status = 'applied', reason = NULL, updated_at = now()
         WHERE id IN (SELECT id FROM payment.provider_event e
             WHERE {column} = $1 AND status = 'stuck' AND reason = 'hook_failed' {} {}
             FOR NO KEY UPDATE SKIP LOCKED)",
        behind("payment"),
        if HAS_SUBSCRIPTIONS {
            behind("subscription")
        } else {
            String::new()
        }
    )))
    .bind(id)
    .execute(conn)
    .await?;
    Ok(())
}

async fn is_any(conn: &mut PgConnection, account: Uuid, events: &str) -> PaymentResult<bool> {
    let is_any = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM payment.provider_event WHERE account_id = $1 AND {events})"
    )));
    Ok(is_any.bind(account).fetch_one(conn).await?)
}

/// Finished by old code, and not in our rows. One found to be about a
/// subscription says so in its reason, with why we could not read it after that.
pub(crate) const UNREAD: &str = "status = 'applied' AND settled_at IS NULL
     AND object_id IS NOT NULL AND kind NOT LIKE 'customer.subscription.%'
     AND coalesce(reason, '') <> 'accepted'
     AND NOT starts_with(coalesce(reason, ''), 'old_code')";

/// The same, with those about subscriptions.
pub(crate) const UNREAD_BY_ALL: &str = "status = 'applied' AND settled_at IS NULL
     AND object_id IS NOT NULL AND coalesce(reason, '') <> 'accepted'";

/// Lock the event. False means that nothing is left to do for it.
async fn is_waiting(conn: &mut PgConnection, event: EventId, hook_on: bool) -> PaymentResult<bool> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT status, settled_at IS NULL FROM payment.provider_event
         WHERE id = $1 FOR NO KEY UPDATE",
    )
    .bind(event)
    .fetch_optional(conn)
    .await?;
    let (status, unsettled) = row.ok_or(PaymentError::EventUnknown)?;
    Ok(unsettled || (hook_on && status == EventStatus::Received.as_str()))
}

async fn know(conn: &mut PgConnection, account: Uuid, picture: &Picture) -> PaymentResult<Known> {
    let objects = picture.objects();
    let gone = picture.gone.iter();
    let ids: Vec<String> = (objects.iter().chain(gone))
        .map(|object| object.id.clone())
        .collect();
    let links = rows::links(conn, account, &ids).await?;
    // Only this account's. An ID from another account names nobody.
    let named: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM payment.payment
         WHERE account_id = $1 AND id = ANY($2) AND merged_into IS NULL",
    )
    .bind(account)
    .bind(picture.names(&objects).collect::<Vec<_>>())
    .fetch_all(&mut *conn)
    .await?;
    let own: Vec<Uuid> = links.values().chain(&named).copied().collect();
    let invoiced: Vec<Uuid> = sqlx::query_scalar(
        "SELECT payment_id FROM payment.payment_object
         WHERE payment_id = ANY($1) AND kind = 'invoice'",
    )
    .bind(links.values().copied().collect::<Vec<_>>())
    .fetch_all(&mut *conn)
    .await?;
    let subscriptions_own: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM payment.payment WHERE id = ANY($1) AND purpose = 'subscription'",
    )
    .bind(&own)
    .fetch_all(&mut *conn)
    .await?;
    let mut known = Known {
        links,
        named: named.into_iter().collect(),
        invoiced: invoiced.into_iter().collect(),
        subscriptions_own: subscriptions_own.into_iter().collect(),
        ..Known::default()
    };
    if picture.takes_subscriptions {
        let owners = subscriptions::links_of(conn, &own).await?;
        known.owners = (owners.into_iter())
            .map(|(payment, link)| (payment, link.id.0))
            .collect();
        let made: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT provider_subscription_id, id FROM payment.subscription
             WHERE account_id = $1 AND provider_subscription_id = ANY($2)",
        )
        .bind(account)
        .bind(picture.subscriptions.keys().collect::<Vec<_>>())
        .fetch_all(&mut *conn)
        .await?;
        known.subscriptions = made.into_iter().collect();
        let unmade: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM payment.subscription
             WHERE account_id = $1 AND id = ANY($2) AND provider_subscription_id IS NULL
                 AND status = $3",
        )
        .bind(account)
        .bind(picture.all_subscription_names())
        .bind(SubscriptionStatus::Expected.as_str())
        .fetch_all(conn)
        .await?;
        known.unmade = unmade.into_iter().collect();
    }
    Ok(known)
}

/// Every payment and subscription that has one of these objects, or should have.
fn involved(picture: &Picture, known: &Known) -> Involved {
    let mut payments: BTreeSet<Uuid> = known.links.values().copied().collect();
    for object in picture.objects() {
        if let Home::Payment(id) = picture.home(&object, known) {
            payments.insert(id);
        }
    }
    let homes = subscriptions::homes(picture, known).into_values().flatten();
    let owners = payments
        .iter()
        .filter_map(|id| known.owners.get(id).copied());
    let named = known.unmade.iter().copied();
    let subscriptions = homes.chain(owners).chain(named).collect();
    Involved {
        subscriptions,
        payments,
    }
}

fn is_old_codes(picture: &Picture, known: &Known, involved: &Involved) -> bool {
    picture.has_subscription()
        && picture.subscriptions.is_empty()
        && involved.subscriptions.is_empty()
        && involved.payments.is_subset(&known.subscriptions_own)
}

fn home_of(picture: &Picture, object: &StripeObject, known: &Known) -> Option<Uuid> {
    match picture.home(object, known) {
        Home::Payment(id) => Some(id),
        Home::New(_) => None,
    }
}

fn records_of(rows: &Rows, subscriptions: &SubscriptionRows) -> Vec<crate::view::RecordRef> {
    let of_payments = rows.values().map(|row| &row.view.record);
    let records = of_payments.chain(subscriptions.values().map(|row| &row.view.record));
    records.flatten().cloned().collect()
}

fn is_import(row: &Row) -> bool {
    row.source == PaymentSource::Import
}

/// An invoice may be missing because it was a draft that was deleted. One we
/// have never seen and never heard was deleted is not ours.
async fn check_gone(
    conn: &mut PgConnection,
    account: Uuid,
    picture: &Picture,
    known: &Known,
) -> PaymentResult<()> {
    for object in &picture.gone {
        if object.kind != crate::ObjectKind::Invoice {
            continue;
        }
        let explained: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM payment.provider_event
                 WHERE account_id = $1 AND object_id = $2 AND kind = 'invoice.deleted')
             OR EXISTS (SELECT 1 FROM payment.payment WHERE id = $3 AND applied_ticket > 0)",
        )
        .bind(account)
        .bind(&object.id)
        .bind(known.links.get(&object.id))
        .fetch_one(&mut *conn)
        .await?;
        if !explained {
            return Err(PaymentError::ObjectNotOurs);
        }
    }
    Ok(())
}

/// Do these include an ID of ours that no account has?
async fn has_no_row(conn: &mut PgConnection, table: &str, ids: &[Uuid]) -> PaymentResult<bool> {
    if ids.is_empty() {
        return Ok(false);
    }
    let known: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM payment.{table} WHERE id = ANY($1)"
    )))
    .bind(ids)
    .fetch_one(conn)
    .await?;
    let distinct: HashSet<_> = ids.iter().collect();
    Ok(known.unsigned_abs() < distinct.len() as u64)
}

/// End an unmatched payment whose objects all went to another.
pub(crate) fn merge_away(row: &mut Row, to: Option<Uuid>) {
    row.merged_into = to;
    let view = &mut row.view;
    view.status = PaymentStatus::Ended;
    view.paid_at = None;
    view.paid = view.paid.take().map(|paid| Money { amount: 0, ..paid });
    view.credit = 0;
    view.discount = 0;
    view.credited_back = 0;
    view.paid_outside = false;
    view.objects.clear();
    view.flags.clear();
}

/// Which rows now include some events, and what becomes of each.
struct Settling<'a> {
    started: DateTime<Utc>,
    payment: Option<&'a Row>,
    subscription: Option<&'a SubscriptionRow>,
    hook_on: bool,
    /// The hook is about to come on, or old code is about to be given the event,
    /// so one nobody finished keeps its job, or gets one.
    waits: bool,
}

impl Settling<'_> {
    /// Settle every event about these objects that came before the read
    /// started. Ones another process holds are left for their own jobs.
    ///
    /// While the hook is off, only `settled_at` moves: `status` still says
    /// whether old code finished the event.
    async fn settle(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        objects: Vec<String>,
    ) -> PaymentResult<Vec<EventId>> {
        let was_told = (self.payment).is_none_or(|row| row.told_version == row.version)
            && (self.subscription).is_none_or(|row| row.told_version == row.version);
        let sql = format!(
            "UPDATE payment.provider_event SET
                 settled_at = coalesce(settled_at, now()),
                 payment_id = $3, {}
                 status = CASE WHEN $5 AND $6 THEN 'applied' WHEN $5 THEN 'stuck'
                     WHEN $7 AND status = 'stuck' THEN 'received' ELSE status END,
                 reason = CASE WHEN $5 AND $6 THEN NULL WHEN $5 THEN 'hook_failed'
                     WHEN status = 'stuck' THEN reason END,
                 next_attempt_at = CASE WHEN $7 AND status = 'received' THEN next_attempt_at
                     WHEN $7 AND status = 'stuck' THEN now() END,
                 updated_at = now()
             WHERE id IN (SELECT id FROM payment.provider_event
                 WHERE account_id = $1 AND object_id = ANY($2) AND received_at <= $4
                     AND status <> 'ignored'
                     AND (settled_at IS NULL OR ($5 AND status = 'received'))
                 FOR NO KEY UPDATE SKIP LOCKED)
             RETURNING id",
            if self.subscription.is_some() {
                "subscription_id = $8,"
            } else {
                ""
            }
        );
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(account)
            .bind(objects)
            .bind(self.payment.map(|row| row.view.id))
            .bind(self.started)
            .bind(self.hook_on)
            .bind(was_told)
            .bind(self.waits);
        if let Some(row) = self.subscription {
            query = query.bind(row.view.id);
        }
        Ok(query.fetch_all(conn).await?)
    }
}

/// An event that led to no payment, such as a checkout that only saves a card.
async fn settle_without_payment(
    conn: &mut PgConnection,
    event: EventId,
    hook_on: bool,
    waits: bool,
) -> PaymentResult<()> {
    sqlx::query(
        "UPDATE payment.provider_event SET
             settled_at = coalesce(settled_at, now()),
             status = CASE WHEN $2 THEN 'applied' WHEN $3 AND status = 'stuck' THEN 'received'
                 ELSE status END,
             reason = CASE WHEN $2 OR status <> 'stuck' THEN 'no_payment' ELSE reason END,
             next_attempt_at = CASE WHEN $3 AND status = 'received' THEN next_attempt_at
                 WHEN $3 AND status = 'stuck' THEN now() END,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(event)
    .bind(hook_on)
    .bind(waits)
    .execute(conn)
    .await?;
    Ok(())
}
