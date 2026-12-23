//! What a product calls for its subscriptions. Each is the same as the one for a
//! payment, in [`Payments`]. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#ask).

use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::ask::{asked_or_held, may_still_arrive, AskKey, Asked};
use crate::error::{PaymentError, PaymentResult};
use crate::event::is_plain_id;
use crate::objects::{Carrier, Metadata};
use crate::picture::Seeds;
use crate::read::{Outcome, Reading};
use crate::rows::{self, Lock, Rows};
use crate::settings::AccountName;
use crate::staff::{Actor, MAX_PAGE};
use crate::start::{check_reason, BEGIN};
use crate::subscriptions::{load, lock_one, save, SubscriptionRow, SubscriptionRows};
use crate::view::{RecordRef, StripeObject, SubscriptionId, SubscriptionView, Why};
use crate::words::{Attention, ObjectKind, PaymentSource, SubscriptionStatus};
use crate::{jobs, locks, LiveAccount, Payments};

/// The key in Stripe's `metadata` that holds a [`SubscriptionId`]. Set it on the
/// checkout and, through its `subscription_data`, on the subscription.
pub const SUBSCRIPTION_ID_METADATA: &str = "underlay_subscription_id";

const SUBSCRIPTION: &str = "payment_subscription";

/// What someone is about to be offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedSubscription {
    pub account: AccountName,
    pub record: RecordRef,
    pub person: Option<Uuid>,
}

/// A subscription the product already has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedSubscription {
    pub account: AccountName,
    /// Stripe's ID, `sub_…`.
    pub provider_id: String,
    pub record: Option<RecordRef>,
    pub person: Option<Uuid>,
    /// What the product believes. A read from Stripe replaces it.
    pub status: SubscriptionStatus,
    pub created_at: DateTime<Utc>,
}

/// Which subscriptions to list. The default is all of them.
#[derive(Debug, Clone, Default)]
pub struct SubscriptionFilter {
    pub account: Option<AccountName>,
    pub status: Option<SubscriptionStatus>,
    pub flag: Option<Attention>,
    /// Every subscription for this record, whatever its purpose.
    pub record: Option<RecordRef>,
}

/// A page of subscriptions, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionPage {
    pub subscriptions: Vec<SubscriptionView>,
    /// How many match the filter in all.
    pub total: u64,
}

impl Payments {
    /// Say what someone is about to be offered, and get the subscription's ID.
    /// Two tabs get the same one.
    ///
    /// Call it in your own transaction, before you lock or change your own
    /// existing rows.
    ///
    /// # Errors
    ///
    /// [`PaymentError::AlreadySubscribed`] while the record has one that is not
    /// over, [`PaymentError::ExpectedDiffers`] if someone else was asked,
    /// [`PaymentError::Held`] and [`PaymentError::PersonErased`].
    pub async fn expect_subscription(
        &self,
        conn: &mut PgConnection,
        new: ExpectedSubscription,
    ) -> PaymentResult<SubscriptionId> {
        self.product()?;
        let wait = locks::enter(conn).await?;
        let result = self.expect_subscription_locked(conn, new).await;
        locks::leave(conn, &wait, result).await
    }

    async fn expect_subscription_locked(
        &self,
        conn: &mut PgConnection,
        new: ExpectedSubscription,
    ) -> PaymentResult<SubscriptionId> {
        let live = self.account(&new.account)?;
        if self.hold(conn, live.id).await?.is_on() {
            return Err(PaymentError::Held);
        }
        if let Some(person) = new.person {
            locks::person(conn, person).await?;
        }
        let rows = lock_record(conn, &new.record).await?;
        if let Some(person) = new.person {
            if !self.is_active(conn, person).await? {
                return Err(PaymentError::PersonErased);
            }
        }
        let is_expected = |row: &SubscriptionRow| row.view.status == SubscriptionStatus::Expected;
        if rows.values().any(|row| row.is_live() && !is_expected(row)) {
            return Err(PaymentError::AlreadySubscribed);
        }
        for mut row in rows.into_values().filter(is_expected) {
            if row.account_id == live.id && row.view.person == new.person {
                return Ok(row.view.id);
            }
            if row.is_asked_for() {
                return Err(PaymentError::ExpectedDiffers);
            }
            row.set_status(SubscriptionStatus::NeverStarted);
            save(conn, &row).await?;
        }
        let made_at = rows::now(conn).await?;
        let source = PaymentSource::Expected;
        let mut row = SubscriptionRow::new(live.id, new.account, source, made_at);
        row.view.record = Some(new.record);
        row.view.person = new.person;
        save(conn, &row).await?;
        Ok(row.view.id)
    }

    /// May Stripe be asked for this subscription now? As
    /// [`may_ask`](Self::may_ask). Put its ID in the
    /// [`metadata`](SUBSCRIPTION_ID_METADATA) of the checkout and of the
    /// subscription.
    ///
    /// # Errors
    ///
    /// Each refusal says what to do. [`PaymentError::LookFirst`] means call
    /// [`find_asked_subscription`](Self::find_asked_subscription).
    pub async fn may_ask_subscription(&self, id: SubscriptionId) -> PaymentResult<AskKey> {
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
        match row.view.status {
            SubscriptionStatus::Expected if row.view.provider_id.is_none() => {}
            status if status.is_final() => return Err(PaymentError::Ended),
            _ => return Err(PaymentError::AlreadySubscribed),
        }
        // One found at Stripe or imported since this was expected.
        if others.values().any(SubscriptionRow::is_live) {
            return Err(PaymentError::AlreadySubscribed);
        }
        let now = rows::now(&mut tx).await?;
        let Some(key) = AskKey::take(id.0, &mut row.asked_at, now) else {
            return Err(PaymentError::LookFirst);
        };
        save(&mut tx, &row).await?;
        tx.commit().await?;
        Ok(key)
    }

    /// Look at Stripe for what was already asked for, as
    /// [`find_asked`](Self::find_asked) does. Not in a transaction.
    ///
    /// # Errors
    ///
    /// If a list did not finish. Nothing has changed, so try again.
    pub async fn find_asked_subscription(
        &self,
        id: SubscriptionId,
    ) -> PaymentResult<Asked<SubscriptionStatus>> {
        self.product()?;
        let mut conn = self.inner.pool.acquire().await?;
        let row = find(&mut conn, id).await?;
        // The clock starts before the first list.
        let started = rows::now(&mut conn).await?;
        drop(conn);
        let (account, live) = self.account_by_id(row.account_id)?;
        self.confirm(live).await?;

        let since = (row.created_at - Duration::hours(1)).timestamp();
        let is_ours =
            |made: &Carrier| made.metadata.as_ref().and_then(Metadata::subscription) == Some(id.0);
        let filter = format!("created[gte]={since}");
        let starts: Vec<Carrier> = live.stripe.list("/v1/checkout/sessions", &filter).await?;
        let filter = format!("status=all&{filter}");
        let made: Vec<Carrier> = live.stripe.list("/v1/subscriptions", &filter).await?;
        let starts = starts.into_iter().filter(is_ours);
        let made = made.into_iter().filter(is_ours);
        let seeds = Seeds {
            objects: starts
                .map(|start| StripeObject {
                    kind: ObjectKind::CheckoutSession,
                    id: start.id.0,
                })
                .collect(),
            subscriptions: made.map(|made| made.id.0).collect(),
        };
        let is_nothing = seeds.objects.is_empty() && seeds.subscriptions.is_empty();
        if is_nothing && row.view.provider_id.is_none() {
            return self.no_subscription_found(id, started).await;
        }
        let reading = Reading {
            account,
            payment: None,
            subscription: Some(id.0),
            seeds,
            event: None,
            why: Why::Event,
            skip_hook: false,
        };
        let Outcome::Applied(found) = self.read(&reading).await? else {
            return Err(PaymentError::ObjectNotOurs);
        };
        let mut conn = self.inner.pool.acquire().await?;
        let status = find(&mut conn, id).await?.view.status;
        Ok(match found.live {
            Some(live) if status == SubscriptionStatus::Expected => Asked::Live(live),
            _ => Asked::Now(status),
        })
    }

    async fn no_subscription_found(
        &self,
        id: SubscriptionId,
        looked: DateTime<Utc>,
    ) -> PaymentResult<Asked<SubscriptionStatus>> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let mut row = lock_one(&mut tx, id).await?;
        let status = row.view.status;
        if status != SubscriptionStatus::Expected {
            return Ok(Asked::Now(status));
        }
        let hold = self.hold(&mut tx, row.account_id).await?;
        let Some(asked) = asked_or_held(row.asked_at, row.created_at, &hold) else {
            return Ok(Asked::Now(status));
        };
        if let Some(arrived) = may_still_arrive(asked, looked, &hold) {
            return Ok(Asked::WaitUntil(arrived));
        }
        if asked > looked {
            return Err(PaymentError::Busy);
        }
        row.set_status(SubscriptionStatus::NeverStarted);
        let (_, live) = self.account_by_id(row.account_id)?;
        self.save_and_tell_subscription(&mut tx, live, &mut row, Why::Event)
            .await?;
        tx.commit().await?;
        Ok(Asked::Now(SubscriptionStatus::NeverStarted))
    }

    /// Give up on a subscription that nobody was asked for, as
    /// [`cancel_expected`](Self::cancel_expected) does for a payment.
    ///
    /// # Errors
    ///
    /// [`PaymentError::LookFirst`] once it was asked for: close the checkout at
    /// Stripe, or let it expire. [`PaymentError::AlreadySubscribed`] once it has
    /// started: cancel it at Stripe.
    pub async fn cancel_expected_subscription(
        &self,
        conn: &mut PgConnection,
        id: SubscriptionId,
    ) -> PaymentResult<()> {
        self.product()?;
        let wait = locks::enter(conn).await?;
        let result = async {
            let mut row = lock_one(conn, id).await?;
            match row.view.status {
                SubscriptionStatus::Expected => {}
                status if status.is_final() => return Ok(()),
                _ => return Err(PaymentError::AlreadySubscribed),
            }
            if row.is_asked_for() || self.hold(conn, row.account_id).await?.is_on() {
                return Err(PaymentError::LookFirst);
            }
            row.set_status(SubscriptionStatus::NeverStarted);
            save(conn, &row).await
        }
        .await;
        locks::leave(conn, &wait, result).await
    }

    /// Link the subscription that Stripe made, by its ID, and read it soon.
    /// Repeating it changes nothing. A checkout's own ID is not needed.
    ///
    /// Call it in your own transaction, before you lock or change your own
    /// existing rows.
    ///
    /// # Errors
    ///
    /// [`PaymentError::ObjectWrongAccount`] if `account` is not this one's,
    /// [`PaymentError::ObjectTaken`] if another matched row has it, and
    /// [`PaymentError::AlreadySubscribed`] if this row has another, or is over.
    pub async fn attach_subscription(
        &self,
        conn: &mut PgConnection,
        id: SubscriptionId,
        account: &AccountName,
        provider_id: &str,
    ) -> PaymentResult<()> {
        self.product()?;
        check_id(provider_id)?;
        let wait = locks::enter(conn).await?;
        let result = self
            .attach_subscription_locked(conn, id, account, provider_id)
            .await;
        locks::leave(conn, &wait, result).await
    }

    async fn attach_subscription_locked(
        &self,
        conn: &mut PgConnection,
        id: SubscriptionId,
        account: &AccountName,
        provider_id: &str,
    ) -> PaymentResult<()> {
        let looked = find(conn, id).await?;
        if self.account(account)?.id != looked.account_id {
            return Err(PaymentError::ObjectWrongAccount);
        }
        let holder = holder(conn, looked.account_id, provider_id).await?;
        if holder == Some(id.0) {
            return Ok(());
        }
        locks::records(conn, &looked.view.record).await?;
        let mut now = load(conn, holder.into_iter().chain([id.0]), Lock::Yes).await?;
        let mut row = now.remove(&id.0).ok_or(PaymentError::SubscriptionUnknown)?;
        let still = self::holder(conn, looked.account_id, provider_id).await?;
        if row.view.record != looked.view.record || still != holder {
            return Err(PaymentError::Busy);
        }
        if row.view.status != SubscriptionStatus::Expected || row.view.provider_id.is_some() {
            return Err(PaymentError::AlreadySubscribed);
        }
        if let Some(mut other) = now.into_values().next() {
            if other.view.record.is_some() {
                return Err(PaymentError::ObjectTaken);
            }
            // All of it was one subscription, so all of it moves. The read, a
            // moment from now, gives its payments their record.
            for table in ["subscription_payment", "provider_event"] {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE payment.{table} SET subscription_id = $2, updated_at = now()
                     WHERE subscription_id = $1"
                )))
                .bind(other.view.id)
                .bind(id)
                .execute(&mut *conn)
                .await?;
            }
            other.view.provider_id = None;
            other.latest = None;
            other.view.earlier_unpaid = false;
            other.view.flags.clear();
            other.set_status(SubscriptionStatus::NeverStarted);
            other.version += 1;
            save(conn, &other).await?;
        }
        row.view.provider_id = Some(provider_id.to_owned());
        // A read is now owed. A sweep sees that it is, if the job is lost.
        row.read_ticket += 1;
        save(conn, &row).await?;
        jobs::queue_subscription(conn, id).await
    }

    /// Lock these subscriptions and read them, as
    /// [`lock_payments`](Self::lock_payments) does.
    ///
    /// # Errors
    ///
    /// [`PaymentError::Busy`] if one stays locked too long. Run the whole
    /// transaction again.
    pub async fn lock_subscriptions(
        &self,
        conn: &mut PgConnection,
        ids: &[SubscriptionId],
    ) -> PaymentResult<Vec<SubscriptionView>> {
        let wait = locks::enter(conn).await?;
        let result = async {
            let ids = || ids.iter().map(|id| id.0);
            let records = |rows: &SubscriptionRows| -> Vec<RecordRef> {
                let records = rows.values().filter_map(|row| row.view.record.clone());
                records.collect()
            };
            let looked = load(conn, ids(), Lock::No).await?;
            locks::records(conn, &records(&looked)).await?;
            let now = load(conn, ids(), Lock::Yes).await?;
            if records(&now) != records(&looked) {
                return Err(PaymentError::Busy);
            }
            whole_views(conn, now.into_values()).await
        }
        .await;
        locks::leave(conn, &wait, result).await
    }

    /// Read a subscription from Stripe again now, and give back what it says.
    /// Call it after changing or cancelling it at Stripe.
    ///
    /// # Errors
    ///
    /// Refuses a blank reason. [`PaymentError::LookFirst`] if it was asked for
    /// and is not known to have started.
    pub async fn refresh_subscription(
        &self,
        id: SubscriptionId,
        by: Actor,
        reason: &str,
    ) -> PaymentResult<SubscriptionView> {
        self.product()?;
        let action = "payments.subscription_refreshed";
        let row = self.note_subscription(id, by, action, reason).await?;
        if row.view.provider_id.is_some() {
            self.read(&Reading {
                account: &row.view.account,
                payment: None,
                subscription: Some(id.0),
                seeds: Seeds::default(),
                event: None,
                why: Why::Support,
                skip_hook: false,
            })
            .await?;
        } else if row.is_live() && row.is_asked_for() {
            return Err(PaymentError::LookFirst);
        }
        let mut conn = self.inner.pool.acquire().await?;
        let row = find(&mut conn, id).await?;
        let mut views = whole_views(&mut conn, [row]).await?;
        views.pop().ok_or(PaymentError::SubscriptionUnknown)
    }

    /// Call the product's hook again with what we already know.
    ///
    /// # Errors
    ///
    /// Refuses a blank reason, and a hook that is off
    /// ([`PaymentError::HookOff`]).
    pub async fn tell_subscription_again(
        &self,
        id: SubscriptionId,
        by: Actor,
        reason: &str,
    ) -> PaymentResult<()> {
        self.product()?;
        let action = "payments.subscription_told_again";
        self.note_subscription(id, by, action, reason).await?;
        self.tell_subscription_now(id, true).await
    }

    /// Say which record an unmatched subscription is for. Its payments get the
    /// same record.
    ///
    /// # Errors
    ///
    /// [`PaymentError::AlreadyMatched`], and [`PaymentError::RecordBusy`] while
    /// the record has another that is not over.
    pub async fn match_subscription(
        &self,
        id: SubscriptionId,
        record: RecordRef,
        person: Option<Uuid>,
        by: Actor,
        reason: &str,
    ) -> PaymentResult<()> {
        self.product()?;
        check_reason(reason)?;
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        if let Some(person) = person {
            locks::person(&mut tx, person).await?;
        }
        locks::records(&mut tx, [&record]).await?;
        let twins = ids_for_record(&mut tx, &record).await?;
        let mut now = load(&mut tx, twins.into_iter().chain([id.0]), Lock::Yes).await?;
        let mut row = now.remove(&id.0).ok_or(PaymentError::SubscriptionUnknown)?;
        if row.view.record.is_some() || row.view.provider_id.is_none() {
            return Err(PaymentError::AlreadyMatched);
        }
        if let Some(person) = person {
            if !self.is_active(&mut tx, person).await? {
                return Err(PaymentError::PersonErased);
            }
        }
        let is_held = self.hold(&mut tx, row.account_id).await?.is_on();
        for mut twin in now.into_values().filter(SubscriptionRow::is_live) {
            if is_held || twin.is_asked_for() {
                return Err(PaymentError::RecordBusy);
            }
            twin.set_status(SubscriptionStatus::NeverStarted);
            save(&mut tx, &twin).await?;
        }
        let details = json!({
            "record_kind": record.kind, "record_id": record.id, "purpose": record.purpose,
            "reason": reason,
        });
        let about = (SUBSCRIPTION, id.0);
        self.audit(&mut tx, about, by, "payments.subscription_matched", details)
            .await?;
        let (_, live) = self.account_by_id(row.account_id)?;
        fill(&mut row, Some(record), person);
        let mut payments = lend_to_payments(&mut tx, &row).await?;
        self.save_and_tell(&mut tx, &mut payments, live, Why::Support)
            .await?;
        self.save_and_tell_subscription(&mut tx, live, &mut row, Why::Support)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Add a subscription the product already has, or say whose it is if we found
    /// it first. Running it again changes nothing. One that is not over is then
    /// read from Stripe, with its latest payment, and the read wins.
    ///
    /// Call it in your own transaction, before you lock or change your own
    /// existing rows.
    ///
    /// # Errors
    ///
    /// Refuses what is not a Stripe ID, and one that Stripe has yet to make.
    pub async fn import_subscription(
        &self,
        conn: &mut PgConnection,
        import: ImportedSubscription,
    ) -> PaymentResult<SubscriptionId> {
        self.product()?;
        check_id(&import.provider_id)?;
        if matches!(
            import.status,
            SubscriptionStatus::Expected | SubscriptionStatus::NeverStarted
        ) {
            return Err(PaymentError::Invalid("import only what Stripe has made"));
        }
        let wait = locks::enter(conn).await?;
        let result = self.import_subscription_locked(conn, import).await;
        locks::leave(conn, &wait, result).await
    }

    async fn import_subscription_locked(
        &self,
        conn: &mut PgConnection,
        import: ImportedSubscription,
    ) -> PaymentResult<SubscriptionId> {
        let live = self.account(&import.account)?;
        if let Some(person) = import.person {
            locks::person(conn, person).await?;
        }
        locks::records(conn, &import.record).await?;
        let person = match import.person {
            Some(person) if self.is_active(conn, person).await? => Some(person),
            _ => None,
        };
        let known = holder(conn, live.id, &import.provider_id).await?;
        if let Some(row) = load(conn, known, Lock::Yes).await?.into_values().next() {
            let mut row = row;
            let id = row.view.id;
            let had = row.view.clone();
            if had.record.is_none() || had.record == import.record {
                fill(&mut row, import.record, person);
            }
            if row.view != had {
                let mut payments = lend_to_payments(conn, &row).await?;
                crate::figures::flag_all(&mut payments);
                for payment in payments.values_mut() {
                    payment.version += 1;
                    rows::save(conn, payment).await?;
                }
                // A sweep tells the product, once the hook is on. One never read
                // from Stripe is told when it is.
                row.version += i64::from(row.applied_ticket > 0);
                save(conn, &row).await?;
            }
            return Ok(id);
        }
        let source = PaymentSource::Import;
        let mut row = SubscriptionRow::new(live.id, import.account, source, import.created_at);
        row.view.provider_id = Some(import.provider_id);
        row.set_status(import.status);
        row.set_flag(Attention::Unmatched, import.record.is_none());
        fill(&mut row, import.record, person);
        let needs_read = row.is_live();
        row.read_ticket = i64::from(needs_read);
        save(conn, &row).await?;
        if needs_read {
            jobs::queue_subscription(conn, row.view.id).await?;
        }
        Ok(row.view.id)
    }

    /// List subscriptions for staff, newest first, as
    /// [`list_payments`](Self::list_payments) does.
    ///
    /// # Errors
    ///
    /// The database did not answer.
    pub async fn list_subscriptions(
        &self,
        filter: &SubscriptionFilter,
        limit: u32,
        offset: u64,
    ) -> PaymentResult<SubscriptionPage> {
        let mut conn = self.inner.pool.acquire().await?;
        let record = filter.record.as_ref();
        let found: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT s.id, count(*) OVER () FROM payment.subscription s
             JOIN payment.account a ON a.id = s.account_id
             WHERE ($1::text IS NULL OR a.name = $1)
                 AND ($2::text IS NULL OR s.status = $2)
                 AND ($3::text IS NULL OR $3 = ANY (s.attention))
                 AND ($4::text IS NULL OR (s.record_kind = $4 AND s.record_id = $5))
             ORDER BY s.created_at DESC, s.id DESC LIMIT $6 OFFSET $7",
        )
        .bind(filter.account.as_ref().map(AccountName::as_str))
        .bind(filter.status.map(SubscriptionStatus::as_str))
        .bind(filter.flag.as_ref().map(ToString::to_string))
        .bind(record.map(RecordRef::kind))
        .bind(record.map(RecordRef::id))
        .bind(i64::from(limit.min(MAX_PAGE)))
        .bind(i64::try_from(offset).unwrap_or(i64::MAX))
        .fetch_all(&mut *conn)
        .await?;
        let mut rows = load(&mut conn, found.iter().map(|(id, _)| *id), Lock::No).await?;
        let rows: Vec<_> = (found.iter())
            .filter_map(|(id, _)| rows.remove(id))
            .collect();
        Ok(SubscriptionPage {
            subscriptions: whole_views(&mut conn, rows).await?,
            total: found.first().map_or(0, |(_, total)| total.unsigned_abs()),
        })
    }

    /// Save a change of our own to a row, and tell the product.
    async fn save_and_tell_subscription(
        &self,
        conn: &mut PgConnection,
        live: &LiveAccount,
        row: &mut SubscriptionRow,
        why: Why,
    ) -> PaymentResult<()> {
        row.version += 1;
        save(conn, row).await?;
        if let Some(product) = self.hooks(conn, live.id).await?.subscriptions {
            let latest = rows::load(conn, row.latest, Lock::No).await?;
            let latest = latest.values().next();
            self.tell_subscription(conn, live, product, row, latest, why)
                .await?;
        }
        Ok(())
    }

    /// Write down who asked before anything is done.
    async fn note_subscription(
        &self,
        id: SubscriptionId,
        by: Actor,
        action: &str,
        reason: &str,
    ) -> PaymentResult<SubscriptionRow> {
        check_reason(reason)?;
        let mut conn = self.inner.pool.acquire().await?;
        let row = find(&mut conn, id).await?;
        let details = json!({ "reason": reason });
        self.audit(&mut conn, (SUBSCRIPTION, id.0), by, action, details)
            .await?;
        Ok(row)
    }
}

impl SubscriptionRow {
    /// Could someone already be able to start it? A held account may have
    /// forgotten the ask, so its callers check that first.
    pub(crate) fn is_asked_for(&self) -> bool {
        self.asked_at.is_some()
            || self.view.provider_id.is_some()
            || self.view.status != SubscriptionStatus::Expected
    }
}

fn check_id(provider_id: &str) -> PaymentResult<()> {
    if is_plain_id(provider_id) {
        Ok(())
    } else {
        Err(PaymentError::Invalid("that is not a Stripe ID"))
    }
}

async fn find(conn: &mut PgConnection, id: SubscriptionId) -> PaymentResult<SubscriptionRow> {
    let mut rows = load(conn, [id.0], Lock::No).await?;
    rows.remove(&id.0).ok_or(PaymentError::SubscriptionUnknown)
}

/// The row that has this subscription of Stripe's.
async fn holder(
    conn: &mut PgConnection,
    account: Uuid,
    provider_id: &str,
) -> PaymentResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM payment.subscription
         WHERE account_id = $1 AND provider_subscription_id = $2",
    )
    .bind(account)
    .bind(provider_id)
    .fetch_optional(conn)
    .await?)
}

/// Every subscription for this record and purpose, from any account.
async fn ids_for_record(
    conn: &mut PgConnection,
    record: &RecordRef,
) -> PaymentResult<HashSet<Uuid>> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM payment.subscription
         WHERE record_kind = $1 AND record_id = $2 AND purpose = $3",
    )
    .bind(record.kind())
    .bind(record.id())
    .bind(record.purpose())
    .fetch_all(conn)
    .await?;
    Ok(ids.into_iter().collect())
}

/// Lock a record, then every subscription for it and its purpose.
async fn lock_record(
    conn: &mut PgConnection,
    record: &RecordRef,
) -> PaymentResult<SubscriptionRows> {
    locks::records(conn, [record]).await?;
    let ids = ids_for_record(conn, record).await?;
    load(conn, ids, Lock::Yes).await
}

/// Lock one subscription, and every other for its record and purpose.
async fn lock_with_twins(
    conn: &mut PgConnection,
    id: SubscriptionId,
) -> PaymentResult<(SubscriptionRow, SubscriptionRows)> {
    let looked = find(conn, id).await?;
    let mut rows = match &looked.view.record {
        Some(record) => lock_record(conn, record).await?,
        None => load(conn, [id.0], Lock::Yes).await?,
    };
    // Gone if it was matched to something else just now.
    let row = rows.remove(&id.0).ok_or(PaymentError::Busy)?;
    if row.view.record != looked.view.record {
        return Err(PaymentError::Busy);
    }
    Ok((row, rows))
}

/// With the latest payment of each.
pub(crate) async fn whole_views(
    conn: &mut PgConnection,
    subscriptions: impl IntoIterator<Item = SubscriptionRow>,
) -> PaymentResult<Vec<SubscriptionView>> {
    let subscriptions: Vec<_> = subscriptions.into_iter().collect();
    let latest = subscriptions.iter().filter_map(|row| row.latest);
    let latest = rows::load(conn, latest, Lock::No).await?;
    let views = subscriptions.iter().map(|row| {
        let latest = row.latest.and_then(|id| latest.get(&id));
        row.whole_view(latest)
    });
    Ok(views.collect())
}

/// Fill what is empty, and nothing else.
fn fill(row: &mut SubscriptionRow, record: Option<RecordRef>, person: Option<Uuid>) {
    if row.view.record.is_none() {
        row.view.record = record;
    }
    if row.view.person.is_none() && row.erasure.is_none() {
        row.view.person = person;
    }
    if row.view.record.is_some() {
        row.set_flag(Attention::Unmatched, false);
        row.set_flag(Attention::LostRow, false);
    }
}

/// Lock the payments of a subscription, and give each its record and person.
async fn lend_to_payments(conn: &mut PgConnection, row: &SubscriptionRow) -> PaymentResult<Rows> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT payment_id FROM payment.subscription_payment WHERE subscription_id = $1",
    )
    .bind(row.view.id)
    .fetch_all(&mut *conn)
    .await?;
    let mut payments = rows::load(conn, ids, Lock::Yes).await?;
    payments.retain(|_, payment| payment.is_subscriptions);
    for payment in payments.values_mut() {
        row.lend(payment);
    }
    Ok(payments)
}
