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
use crate::picture::{Home, Known, Picture};
use crate::receive::EventId;
use crate::rows::{self, Lock, Row, Rows};
use crate::settings::{AccountName, Product};
use crate::start::BEGIN;
use crate::view::{Money, PaymentChange, StripeObject, Told, Why};
use crate::words::{Attention, EventStatus, PaymentSource, PaymentStatus};
use crate::{jobs, locks, LiveAccount, Payments};

/// How often a read starts again because something changed under it.
const ROUNDS: usize = 8;

/// Kinds this step owns. A subscription's own events stay with old code.
pub(crate) const OWNED: &str = "object_id IS NOT NULL AND kind NOT LIKE 'customer.subscription.%'";

/// What to read, and why.
pub(crate) struct Reading<'a> {
    pub account: &'a AccountName,
    /// The payment to read. An event may not know its own yet.
    pub payment: Option<Uuid>,
    /// Where to look, beside everything the payment has.
    pub seeds: Vec<StripeObject>,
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

impl Payments {
    /// Read, then apply, as often as it takes for nothing to have changed in
    /// between.
    pub(crate) async fn read(&self, reading: &Reading<'_>) -> PaymentResult<Outcome> {
        let live = self.account(reading.account)?;
        self.confirm(live).await?;
        let mut set: BTreeSet<Uuid> = reading.payment.into_iter().collect();
        for _ in 0..ROUNDS {
            // 1. The ticket and the time, committed before anything is read.
            let (tickets, started) = self.take_tickets(&set).await?;
            let mut conn = self.inner.pool.acquire().await?;
            let own = rows::load(&mut conn, set.iter().copied(), Lock::No).await?;
            drop(conn);

            // 2. The whole picture. No transaction is open.
            let own = own.into_values().flat_map(|row| row.view.objects);
            let seeds = own.chain(reading.seeds.iter().cloned());
            let is_live = live.mode == crate::Mode::Live;
            let mut picture = Picture::gather(&live.stripe, is_live, seeds).await?;
            if let (Some((_, object)), [seed]) = (&reading.event, &reading.seeds[..]) {
                picture.aliases.push((object.clone(), seed.id.clone()));
            }

            let mut conn = self.inner.pool.acquire().await?;
            let known = know(&mut conn, live.id, &picture).await?;
            let involved = involved(&picture, &known);
            check_gone(&mut conn, live.id, &picture, &known).await?;
            drop(conn);
            if involved.is_empty() && self.has_old_subscriptions() && picture.has_subscription() {
                return Ok(Outcome::OldCode);
            }
            if !involved.is_subset(&set) {
                // Each needs its own ticket, from before it was read.
                set.extend(involved);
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

    async fn take_tickets(
        &self,
        set: &BTreeSet<Uuid>,
    ) -> PaymentResult<(BTreeMap<Uuid, i64>, DateTime<Utc>)> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let started = rows::now(&mut tx).await?;
        let tickets: Vec<(Uuid, i64)> = sqlx::query_as(
            "UPDATE payment.payment SET read_ticket = read_ticket + 1, updated_at = now()
             WHERE id IN (SELECT id FROM payment.payment WHERE id = ANY($1)
                 ORDER BY id FOR NO KEY UPDATE)
             RETURNING id, read_ticket",
        )
        .bind(set.iter().copied().collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((tickets.into_iter().collect(), started))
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
        let hook = self.hook(&mut tx, live.id).await?;
        if let Some((event, _)) = &reading.event {
            if !is_waiting(&mut tx, *event, hook.is_some()).await? {
                return Ok(Applied::Done(Found::default()));
            }
        }

        // Look, lock, look again.
        let known = know(&mut tx, live.id, picture).await?;
        let mut ids = involved(picture, &known);
        ids.extend(reading.payment);
        let looked = rows::load(&mut tx, ids.iter().copied(), Lock::No).await?;
        let records = records_of(&looked);
        locks::records(&mut tx, &records).await?;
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
        let is_same = records_of(&own) == records
            && still_known.links == known.links
            && ids.iter().all(|id| match (own.get(id), tickets.get(id)) {
                (Some(row), Some(ticket)) => row.applied_ticket < *ticket,
                _ => false,
            })
            && (own.values())
                .all(|row| row.view.objects.iter().all(|object| read.contains(object)));
        if !is_same {
            return Ok(Applied::Changed);
        }
        let before = now.clone();

        // Whose is each object? One that is nobody's gets a payment of its own.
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
            let this = figures::work_out(row, picture, objects, started);
            if let Some(until) = this.look_again {
                jobs::queue_read(&mut tx, *id, Some(until)).await?;
            }
            if reading.payment.is_none_or(|payment| payment == *id) {
                found = this;
            }
            let named: Vec<Uuid> = picture.names(objects).collect();
            let is_lost = row.view.record.is_none() && has_no_row(&mut tx, &named).await?;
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
        }

        if let Some(product) = hook.filter(|_| !reading.skip_hook) {
            for (id, row) in &mut now {
                let is_first = (before.get(id))
                    .is_some_and(|old| old.told_version < old.version && !is_not_told(old));
                let why = if is_first { Why::Takeover } else { reading.why };
                self.tell(&mut tx, live, product, row, why).await?;
            }
        } else if hook.is_some() {
            for row in now
                .values_mut()
                .filter(|row| row.told_version < row.version)
            {
                row.set_flag(Attention::NotTold, true);
                rows::save(&mut tx, row).await?;
            }
        }
        let settling = Settling {
            account: live.id,
            started,
            hook_on: hook.is_some(),
            waits: hook.is_none() && self.switched().is_some(),
        };
        let mut settled = HashSet::new();
        for (id, objects) in &objects {
            let covered = objects.iter().flat_map(|object| picture.covered(object));
            let row = &now[id];
            settled.extend(settling.settle(&mut tx, row, covered.collect()).await?);
        }
        if let Some((event, _)) = &reading.event {
            if !settled.contains(event) {
                settling.settle_without_payment(&mut tx, *event).await?;
            }
        }
        tx.commit().await?;

        self.alert_new_flags(&before, &now);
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

    /// The product's hook, while it may be called. In Switch it stays off until
    /// every event that old code finished has been read, or staff accept that
    /// it was not.
    pub(crate) async fn hook(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> PaymentResult<Option<&Product>> {
        let Some(product) = self.switched() else {
            return Ok(None);
        };
        let unread: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM payment.provider_event
                 WHERE account_id = $1 AND {UNREAD})"
        )))
        .bind(account)
        .fetch_one(conn)
        .await?;
        Ok((!unread).then_some(product))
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
        let is_restored = self.is_restored(conn, live.id).await?;
        let change = PaymentChange {
            now: row.view.clone(),
            why: if is_restored { Why::Restore } else { why },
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
        // The events the hook failed on before are now done.
        sqlx::query(
            "UPDATE payment.provider_event SET status = 'applied', reason = NULL, updated_at = now()
             WHERE id IN (SELECT id FROM payment.provider_event
                 WHERE payment_id = $1 AND status = 'stuck' AND reason = 'hook_failed'
                 FOR NO KEY UPDATE SKIP LOCKED)",
        )
        .bind(row.view.id)
        .execute(conn)
        .await?;
        Ok(())
    }
}

/// Finished by old code, and not in our rows.
pub(crate) const UNREAD: &str = "status = 'applied' AND settled_at IS NULL
     AND object_id IS NOT NULL AND kind NOT LIKE 'customer.subscription.%'
     AND coalesce(reason, '') NOT IN ('old_code', 'accepted')";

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
    let invoiced: Vec<Uuid> = sqlx::query_scalar(
        "SELECT payment_id FROM payment.payment_object
         WHERE payment_id = ANY($1) AND kind = 'invoice'",
    )
    .bind(links.values().copied().collect::<Vec<_>>())
    .fetch_all(conn)
    .await?;
    Ok(Known {
        links,
        named: named.into_iter().collect(),
        invoiced: invoiced.into_iter().collect(),
    })
}

/// Every payment that has one of these objects, or should have.
fn involved(picture: &Picture, known: &Known) -> BTreeSet<Uuid> {
    let mut ids: BTreeSet<Uuid> = known.links.values().copied().collect();
    for object in picture.objects() {
        if let Home::Payment(id) = picture.home(&object, known) {
            ids.insert(id);
        }
    }
    ids
}

fn home_of(picture: &Picture, object: &StripeObject, known: &Known) -> Option<Uuid> {
    match picture.home(object, known) {
        Home::Payment(id) => Some(id),
        Home::New(_) => None,
    }
}

fn records_of(rows: &Rows) -> Vec<crate::view::RecordRef> {
    let records = rows.values().filter_map(|row| row.view.record.clone());
    records.collect()
}

fn is_import(row: &Row) -> bool {
    row.source == PaymentSource::Import
}

fn is_not_told(row: &Row) -> bool {
    row.view.flags.contains(&Attention::NotTold)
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
async fn has_no_row(conn: &mut PgConnection, ids: &[Uuid]) -> PaymentResult<bool> {
    if ids.is_empty() {
        return Ok(false);
    }
    let known: i64 = sqlx::query_scalar("SELECT count(*) FROM payment.payment WHERE id = ANY($1)")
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

struct Settling {
    account: Uuid,
    started: DateTime<Utc>,
    hook_on: bool,
    /// The hook is about to come on, so events nobody finished keep their job.
    waits: bool,
}

impl Settling {
    /// Settle every event about these objects that came before the read
    /// started. Ones another process holds are left for their own jobs.
    ///
    /// While the hook is off, only `settled_at` moves: `status` still says
    /// whether old code finished the event.
    async fn settle(
        &self,
        conn: &mut PgConnection,
        row: &Row,
        objects: Vec<String>,
    ) -> PaymentResult<Vec<EventId>> {
        let was_told = row.told_version == row.version;
        let ids = sqlx::query_scalar(
            "UPDATE payment.provider_event SET
                 settled_at = coalesce(settled_at, now()),
                 payment_id = $3,
                 status = CASE WHEN NOT $5 THEN status WHEN $6 THEN 'applied' ELSE 'stuck' END,
                 reason = CASE WHEN $5 AND $6 THEN NULL WHEN $5 THEN 'hook_failed'
                     WHEN status = 'stuck' THEN reason END,
                 next_attempt_at = CASE WHEN $7 AND status = 'received' THEN next_attempt_at END,
                 updated_at = now()
             WHERE id IN (SELECT id FROM payment.provider_event
                 WHERE account_id = $1 AND object_id = ANY($2) AND received_at <= $4
                     AND status <> 'ignored'
                     AND (settled_at IS NULL OR ($5 AND status = 'received'))
                 FOR NO KEY UPDATE SKIP LOCKED)
             RETURNING id",
        )
        .bind(self.account)
        .bind(objects)
        .bind(row.view.id)
        .bind(self.started)
        .bind(self.hook_on)
        .bind(was_told)
        .bind(self.waits)
        .fetch_all(conn)
        .await?;
        Ok(ids)
    }

    /// An event that led to no payment, such as a checkout that only saves a
    /// card.
    async fn settle_without_payment(
        &self,
        conn: &mut PgConnection,
        event: EventId,
    ) -> PaymentResult<()> {
        sqlx::query(
            "UPDATE payment.provider_event SET
                 settled_at = coalesce(settled_at, now()),
                 status = CASE WHEN $2 THEN 'applied' ELSE status END,
                 reason = CASE WHEN $2 OR status <> 'stuck' THEN 'no_payment' ELSE reason END,
                 next_attempt_at = CASE WHEN $3 AND status = 'received' THEN next_attempt_at END,
                 updated_at = now()
             WHERE id = $1",
        )
        .bind(event)
        .bind(self.hook_on)
        .bind(self.waits)
        .execute(conn)
        .await?;
        Ok(())
    }
}
