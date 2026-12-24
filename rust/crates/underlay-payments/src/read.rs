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
use crate::settings::AccountName;
use crate::start::BEGIN;
use crate::subscriptions::{self, SubscriptionRow, SubscriptionRows};
use crate::view::{Money, PaymentChange, StripeObject, SubscriptionChange, Told, Why};
use crate::words::{Attention, PaymentSource, PaymentStatus, SubscriptionStatus};
use crate::{locks, LiveAccount, Payments};

/// How often a read starts again because something changed under it.
const ROUNDS: usize = 8;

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

impl Payments {
    /// Read, then apply, as often as it takes for nothing to have changed in
    /// between.
    pub(crate) async fn read(&self, reading: &Reading<'_>) -> PaymentResult<Found> {
        let live = self.account(reading.account)?;
        self.confirm(live).await?;
        let mut set = Involved {
            subscriptions: reading.subscription.into_iter().collect(),
            payments: reading.payment.into_iter().collect(),
        };
        let takes = HAS_SUBSCRIPTIONS;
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
            let had = set.clone();
            set.extend(involved);
            if set != had {
                // Each needs its own ticket, from before it was read.
                continue;
            }
            (picture.read_customers(&live.stripe, is_live, &known)).await?;

            // 3. Apply it, if nothing newer has been.
            match self.apply(reading, live, &picture, &tickets, started).await {
                Ok(Applied::Done(found)) => return Ok(found),
                Ok(Applied::Changed) | Err(PaymentError::Busy) => {}
                Err(error) => return Err(error),
            }
        }
        Err(PaymentError::Busy)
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
        if let Some((event, _)) = &reading.event {
            if !is_waiting(&mut tx, *event).await? {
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
        let twins = rows::ids_for_records(&mut tx, &records).await?;
        // One that nobody knows may take a person, and lend them to all of these.
        let loose = looked_bills.iter().filter(|(_, row)| row.is_nobodys());
        let loose: Vec<Uuid> = loose.map(|(id, _)| *id).collect();
        let theirs = subscriptions::payments_of(&mut tx, &loose).await?;
        let all = ids.iter().copied().chain(twins).chain(theirs);
        let all: Vec<Uuid> = all.collect();
        // Every subscription at once, so that they are locked in order of ID.
        let own_bills: Vec<Uuid> = bills.iter().copied().collect();
        let named = known.asked.keys().copied();
        let named: Vec<Uuid> = named.filter(|id| !bills.contains(id)).collect();
        rows::lock_owners(&mut tx, &all, &[&own_bills[..], &named].concat()).await?;
        let named = subscriptions::load(&mut tx, named, Lock::Yes).await?;
        let mut subs = subscriptions::load(&mut tx, own_bills, Lock::Yes).await?;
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
        for (name, made) in picture.open_starts() {
            if let Some(row) = subs.get_mut(&name) {
                // Someone can start it, whatever our row remembers of asking.
                row.asked_at.get_or_insert(row.created_at);
            } else if has_no_row(&mut tx, "subscription", &[name]).await? {
                // The row was lost. It gets its own ID back, so that whatever
                // the checkout makes is known to be for it.
                let account = reading.account.clone();
                let mut row = SubscriptionRow::new(live.id, account, PaymentSource::Found, started);
                row.view.id.0 = name;
                row.read_ticket = 1;
                row.asked_at = Some(made);
                row.set_flag(Attention::LostRow, true);
                if !subscriptions::claim(&mut tx, &row).await? {
                    return Ok(Applied::Changed);
                }
                subs.insert(name, row);
            }
        }
        let Some(took) = subscriptions::take_persons(&mut subs, &named, picture) else {
            return Ok(Applied::Changed);
        };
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
        let mut lent = HashSet::new();
        for (id, row) in now.iter_mut().filter(|(id, _)| !objects.contains_key(id)) {
            let link = row.link.as_ref().filter(|_| row.is_subscriptions);
            let of = link.filter(|link| took.contains(&link.id.0));
            if let Some(of) = of.and_then(|link| subs.get(&link.id.0)) {
                of.lend(row);
                lent.insert(*id);
            }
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
            let is_unmatched = row.view.record.is_none();
            let provider = row.view.provider_id.as_deref().unwrap_or_default();
            let named: Vec<Uuid> = picture.subscription_names(provider).collect();
            // One that has its lost ID back has a row, and was still lost.
            let was_lost = row.view.flags.contains(&Attention::LostRow);
            let is_lost =
                is_unmatched && (was_lost || has_no_row(&mut tx, "subscription", &named).await?);
            row.set_flag(Attention::Unmatched, is_unmatched);
            row.set_flag(Attention::LostRow, is_lost);
            let is_gone = is_unmatched && row.erasure.is_some() && row.is_live();
            row.set_flag(Attention::PersonDeleted, is_gone);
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

        for id in objects.keys() {
            let row = now.get_mut(id).ok_or(PaymentError::PaymentUnknown)?;
            let link = row.link.as_ref().filter(|_| row.is_subscriptions);
            let of = link.and_then(|link| subs.get(&link.id.0));
            let is_gone = of.is_some_and(|of| of.view.flags.contains(&Attention::PersonDeleted));
            row.set_flag(Attention::PersonDeleted, is_gone);
        }

        for (id, row) in &mut now {
            let old = before.get(id);
            let is_news = old.is_none_or(|old| old.told_facts() != row.told_facts());
            if is_news {
                row.version += 1;
            }
            if is_news || objects.contains_key(id) || lent.contains(id) {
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

        if !reading.skip_hook {
            for row in now.values_mut() {
                self.tell(&mut tx, live, row, reading.why).await?;
            }
            for row in subs.values_mut() {
                let latest = row.latest.and_then(|id| now.get(&id));
                self.tell_subscription(&mut tx, live, row, latest, reading.why)
                    .await?;
            }
        } else {
            for row in now
                .values_mut()
                .filter(|row| row.told_version < row.version)
            {
                row.set_flag(Attention::NotTold, true);
                rows::save(&mut tx, row).await?;
            }
            for row in subs
                .values_mut()
                .filter(|row| row.told_version < row.version)
            {
                row.set_flag(Attention::NotTold, true);
                subscriptions::save(&mut tx, row).await?;
            }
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
            };
            let ids = settling.settle(&mut tx, live.id, covered.collect()).await?;
            settled.extend(ids);
        }
        for (id, row) in &subs {
            let settling = Settling {
                started,
                payment: None,
                subscription: Some(row),
            };
            let covered = picture.covered_by_subscription(*id, row.view.provider_id.as_deref());
            settled.extend(settling.settle(&mut tx, live.id, covered).await?);
        }
        if let Some((event, _)) = &reading.event {
            if !settled.contains(event) {
                settle_without_payment(&mut tx, *event).await?;
            }
        }
        tx.commit().await?;

        self.alert_new_flags(&before, &now);
        self.alert_subscriptions(&subs_before, &subs);
        Ok(Applied::Done(found))
    }

    /// Raise an alert for each alerting flag that was not there before, and for
    /// money that arrives on something already unmatched.
    pub(crate) fn alert_new_flags(&self, before: &Rows, now: &Rows) {
        let taken = |row: &Row| row.view.taken().map_or(0, |taken| taken.amount);
        for (id, row) in now {
            let old = before.get(id);
            let has_more = old.is_some_and(|old| taken(row) > taken(old));
            for flag in row.view.flags.iter().filter(|flag| flag.alerts()) {
                let had = old.is_some_and(|old| old.view.flags.contains(flag));
                let again = matches!(flag, Attention::Unmatched | Attention::PersonDeleted);
                if !had || (again && has_more) {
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

    /// Call the hook if it is behind, and write down what it said.
    pub(crate) async fn tell(
        &self,
        conn: &mut PgConnection,
        live: &LiveAccount,
        row: &mut Row,
        why: Why,
    ) -> PaymentResult<()> {
        if row.told_version >= row.version {
            return Ok(());
        }
        let change = PaymentChange {
            now: row.view.clone().for_hook(),
            why: self.why(conn, live, why).await?,
        };
        let told = self
            .inner
            .product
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
        row: &mut SubscriptionRow,
        latest: Option<&Row>,
        why: Why,
    ) -> PaymentResult<()> {
        if row.told_version >= row.version {
            return Ok(());
        }
        let change = SubscriptionChange {
            now: row.whole_view(latest).for_hook(),
            why: self.why(conn, live, why).await?,
        };
        #[cfg(feature = "subscriptions")]
        let told = (self.inner.product.subscription_changed(conn, &change).await)
            .map_err(PaymentError::Hook)?;
        #[cfg(not(feature = "subscriptions"))]
        let told = {
            let _ = change;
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

/// Lock the event. An in-flight read can still settle one that another try
/// gave up on before saving any facts.
async fn is_waiting(conn: &mut PgConnection, event: EventId) -> PaymentResult<bool> {
    let waiting: Option<bool> = sqlx::query_scalar(
        "SELECT status = 'received' OR (status = 'stuck' AND settled_at IS NULL)
         FROM payment.provider_event WHERE id = $1 FOR NO KEY UPDATE",
    )
    .bind(event)
    .fetch_optional(conn)
    .await?;
    waiting.ok_or(PaymentError::EventUnknown)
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
    let mut known = Known {
        links,
        named: named.into_iter().collect(),
        invoiced: invoiced.into_iter().collect(),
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
        // Only this account's, here too.
        let asked: Vec<(Uuid, Option<String>, bool)> = sqlx::query_as(
            "SELECT id, provider_subscription_id,
                    provider_subscription_id IS NULL AND status = $3
             FROM payment.subscription WHERE account_id = $1 AND id = ANY($2)",
        )
        .bind(account)
        .bind(picture.all_subscription_names())
        .bind(SubscriptionStatus::Expected.as_str())
        .fetch_all(conn)
        .await?;
        let unmade = asked.iter().filter(|(_, _, is_unmade)| *is_unmade);
        known.unmade = unmade.map(|(id, ..)| *id).collect();
        known.asked = (asked.into_iter())
            .map(|(id, made, _)| (id, made))
            .collect();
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
    view.uncollectible = false;
    view.objects.clear();
    view.flags.clear();
}

/// Which rows now include some events, and what becomes of each.
struct Settling<'a> {
    started: DateTime<Utc>,
    payment: Option<&'a Row>,
    subscription: Option<&'a SubscriptionRow>,
}

impl Settling<'_> {
    /// Settle every event about these objects that came before the read
    /// started. Ones another process holds are left for their own jobs.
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
                 status = CASE WHEN $5 THEN 'applied' ELSE 'stuck' END,
                 reason = CASE WHEN $5 THEN NULL ELSE 'hook_failed' END,
                 next_attempt_at = NULL,
                 updated_at = now()
             WHERE id IN (SELECT id FROM payment.provider_event
                 WHERE account_id = $1 AND object_id = ANY($2) AND received_at <= $4
                     AND (status = 'received' OR (status = 'stuck' AND settled_at IS NULL))
                 FOR NO KEY UPDATE SKIP LOCKED)
             RETURNING id",
            if self.subscription.is_some() {
                "subscription_id = $6,"
            } else {
                ""
            }
        );
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(account)
            .bind(objects)
            .bind(self.payment.map(|row| row.view.id))
            .bind(self.started)
            .bind(was_told);
        if let Some(row) = self.subscription {
            query = query.bind(row.view.id);
        }
        Ok(query.fetch_all(conn).await?)
    }
}

/// An event that led to no payment, such as a checkout that only saves a card.
async fn settle_without_payment(conn: &mut PgConnection, event: EventId) -> PaymentResult<()> {
    sqlx::query(
        "UPDATE payment.provider_event SET
             settled_at = coalesce(settled_at, now()),
             status = 'applied', reason = 'no_payment', next_attempt_at = NULL,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(event)
    .execute(conn)
    .await?;
    Ok(())
}
