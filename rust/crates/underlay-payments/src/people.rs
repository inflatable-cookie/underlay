//! Bringing in payments the product already has, and clearing or exporting a
//! person. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#personal-data-and-deleting-a-person).

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sqlx::PgConnection;
use underlay_db::ask_before_delete;
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::rows::{self, Lock, Row, Rows, HAS_SUBSCRIPTIONS};
use crate::settings::AccountName;
use crate::subscriptions;
use crate::view::{ExpectedAmount, Money, PaymentId, PaymentView, RecordRef, StripeObject};
#[cfg(feature = "subscriptions")]
use crate::view::{SubscriptionId, SubscriptionView};
use crate::words::{Attention, PaymentSource, PaymentStatus};
use crate::{jobs, locks, Payments};

/// A bank can return a refund this long after it was made.
const RECENT_DAYS: i64 = 60;

/// A payment the product already has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedPayment {
    pub account: AccountName,
    /// Every Stripe object it is known by. At least one.
    pub objects: Vec<StripeObject>,
    pub record: Option<RecordRef>,
    pub person: Option<Uuid>,
    pub expected: Option<ExpectedAmount>,
    /// What the product believes. A read from Stripe replaces it.
    pub status: PaymentStatus,
    pub paid: Option<Money>,
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Was any of it refunded or disputed? Then it is read from Stripe, however
    /// old it is.
    pub given_back: bool,
}

/// What [`Payments::import`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Imported {
    Added(PaymentId),
    /// We had it, and it was missing its record, person or expected amount.
    Filled(PaymentId),
    /// We had it already.
    Unchanged(PaymentId),
}

/// A new random ID for one deletion. Keep it nowhere beside the person, and use
/// it for nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ErasureId(pub Uuid);

/// The rows that a deletion cleared. It does not say whose they were.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErasureReceipt {
    pub erasure: ErasureId,
    pub payments: Vec<PaymentId>,
    #[cfg(feature = "subscriptions")]
    pub subscriptions: Vec<SubscriptionId>,
}

/// Everything stored about one person's payments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersonPayments {
    /// With their refunds and disputes.
    pub payments: Vec<PaymentView>,
    /// Each with its latest payment.
    #[cfg(feature = "subscriptions")]
    pub subscriptions: Vec<SubscriptionView>,
}

impl Payments {
    /// Add a payment the product already has. Running it again changes nothing.
    ///
    /// It never changes what Stripe has told us, and never puts back a person
    /// who was cleared. One that is live counts as asked for. One that is live,
    /// recent, refunded or disputed is then read from Stripe, and the read wins.
    /// The product is told of no other.
    ///
    /// Call it in your own transaction, before you lock or change your own
    /// existing rows. Leave out the payments of subscriptions.
    ///
    /// # Errors
    ///
    /// Refuses a payment with no Stripe object, or with an amount that is not
    /// one.
    pub async fn import(
        &self,
        conn: &mut PgConnection,
        import: ImportedPayment,
    ) -> PaymentResult<Imported> {
        self.product()?;
        if import.objects.is_empty() {
            return Err(PaymentError::Invalid("an import needs a Stripe object"));
        }
        if let Some(paid) = &import.paid {
            ExpectedAmount::new(&paid.currency, paid.amount, crate::AmountRule::Exact)?;
        }
        let wait = locks::enter(conn).await?;
        let result = self.import_locked(conn, import).await;
        locks::leave(conn, &wait, result).await
    }

    async fn import_locked(
        &self,
        conn: &mut PgConnection,
        import: ImportedPayment,
    ) -> PaymentResult<Imported> {
        let live = self.account(&import.account)?;
        let ids: Vec<String> = import
            .objects
            .iter()
            .map(|object| object.id.clone())
            .collect();
        if let Some(person) = import.person {
            locks::person(conn, person).await?;
        }
        let looked = known(conn, live.id, &ids).await?;
        let had = looked.as_ref().and_then(|row| row.view.record.as_ref());
        locks::records(conn, had.into_iter().chain(&import.record)).await?;
        let person = match import.person {
            Some(person) if self.is_active(conn, person).await? => Some(person),
            _ => None,
        };

        let looked = looked.map(|row| row.view.id.0);
        let twins = match &import.record {
            Some(record) => rows::ids_for_records(conn, std::slice::from_ref(record)).await?,
            None => Default::default(),
        };
        let mut now = rows::load(conn, twins.into_iter().chain(looked), Lock::Yes).await?;
        if known(conn, live.id, &ids).await?.map(|row| row.view.id.0) != looked {
            return Err(PaymentError::Busy);
        }
        if let Some(id) = looked {
            let row = now.get_mut(&id).ok_or(PaymentError::Busy)?;
            if row.is_subscriptions {
                // The subscription says whose it is.
                return Ok(Imported::Unchanged(PaymentId(id)));
            }
            let was = row.view.clone();
            fill(row, &import, person);
            if row.view == was {
                return Ok(Imported::Unchanged(PaymentId(id)));
            }
            // What Stripe said about it has not changed, but whether it is
            // settled has.
            crate::figures::flag_all(&mut now);
            save_quietly(conn, &mut now).await?;
            return Ok(Imported::Filled(PaymentId(id)));
        }

        let created_at = import.created_at;
        let mut row = Row::new(
            live.id,
            import.account.clone(),
            PaymentSource::Import,
            created_at,
        );
        fill(&mut row, &import, person);
        row.view.status = import.status;
        if import.status == PaymentStatus::Paid {
            row.view.paid_at = Some(import.paid_at.unwrap_or(created_at));
        }
        row.set_flag(Attention::Unmatched, row.view.record.is_none());
        let is_live = row.is_live();
        if is_live {
            row.asked_at = Some(created_at);
        }
        row.view.paid.clone_from(&import.paid);
        let latest = import.paid_at.unwrap_or(created_at).max(created_at);
        let is_recent = latest > rows::now(conn).await? - Duration::days(RECENT_DAYS);
        let needs_read = is_live || is_recent || import.given_back;
        row.read_ticket = i64::from(needs_read);
        rows::save(conn, &row).await?;
        for object in &import.objects {
            // One that another payment has is that payment's.
            rows::link(conn, &row, object, None).await?;
        }
        if needs_read {
            jobs::queue_read(conn, row.view.id).await?;
        }
        Ok(Imported::Added(row.view.id))
    }

    /// Clear a person from every payment and subscription. The amounts, dates and records stay.
    ///
    /// Call it in the transaction that deletes them, once
    /// [`person_active`](crate::PaymentProduct::person_active) says no and
    /// before the account row goes. The same ID again clears anything it now
    /// finds, and gives back every row that carries the ID.
    ///
    /// # Errors
    ///
    /// The transaction must be read committed. [`PaymentError::Busy`] means run
    /// the whole of it again. [`PaymentError::SubscriptionLive`] means that they
    /// have a subscription that can still charge, or a checkout for one. Cancel
    /// the first at Stripe and call `refresh_subscription`, or expire the second
    /// and call `find_asked_subscription`. [`PaymentError::NotNow`]
    /// means a hold keeps the link.
    pub async fn forget_person(
        &self,
        conn: &mut PgConnection,
        id: ErasureId,
        person: Uuid,
    ) -> PaymentResult<ErasureReceipt> {
        let wait = locks::enter(conn).await?;
        let guard = self.inner.delete_guard.as_deref();
        let result = match ask_before_delete(guard, conn, "payment.link", Some(person)).await {
            Ok(()) => self.forget(conn, id, person).await,
            Err(refused) => Err(refused.into()),
        };
        locks::leave(conn, &wait, result).await
    }

    /// Everything stored about a person's payments, for them to have.
    ///
    /// # Errors
    ///
    /// The database did not answer.
    pub async fn export_person(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
    ) -> PaymentResult<PersonPayments> {
        let ids: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM payment.payment WHERE person_id = $1 ORDER BY id")
                .bind(person)
                .fetch_all(&mut *conn)
                .await?;
        let rows = rows::load(conn, ids, Lock::No).await?;
        #[cfg(feature = "subscriptions")]
        let subscriptions = {
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM payment.subscription WHERE person_id = $1 ORDER BY id",
            )
            .bind(person)
            .fetch_all(&mut *conn)
            .await?;
            let rows = subscriptions::load(conn, ids, Lock::No).await?;
            crate::subscription_calls::whole_views(conn, rows.into_values()).await?
        };
        Ok(PersonPayments {
            payments: rows.into_values().map(|row| row.view).collect(),
            #[cfg(feature = "subscriptions")]
            subscriptions,
        })
    }

    async fn forget(
        &self,
        conn: &mut PgConnection,
        id: ErasureId,
        person: Uuid,
    ) -> PaymentResult<ErasureReceipt> {
        locks::person(conn, person).await?;
        // If the feature was turned off, its rows are still there to clear.
        let has_table = HAS_SUBSCRIPTIONS
            || sqlx::query_scalar("SELECT to_regclass('payment.subscription') IS NOT NULL")
                .fetch_one(&mut *conn)
                .await?;
        if HAS_SUBSCRIPTIONS {
            let ids: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM payment.subscription WHERE person_id = $1")
                    .bind(person)
                    .fetch_all(&mut *conn)
                    .await?;
            let rows = subscriptions::load(conn, ids, Lock::Yes).await?;
            for row in rows.values().filter(|row| row.is_live()) {
                let is_held = self.hold(conn, row.account_id).await?.is_on();
                if is_held || row.is_asked_for() {
                    return Err(PaymentError::SubscriptionLive);
                }
            }
        }
        sqlx::query("INSERT INTO payment.erasure (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(id.0)
            .execute(&mut *conn)
            .await?;
        if has_table {
            sqlx::query(
                "UPDATE payment.subscription
                 SET person_id = NULL, erasure_id = $1, updated_at = now(),
                     status = CASE WHEN status = 'expected' AND asked_at IS NULL
                         THEN 'never_started' ELSE status END
                 WHERE id IN (SELECT id FROM payment.subscription WHERE person_id = $2
                     ORDER BY id FOR NO KEY UPDATE)",
            )
            .bind(id.0)
            .bind(person)
            .execute(&mut *conn)
            .await?;
        }
        #[cfg(feature = "subscriptions")]
        let subscriptions = sqlx::query_scalar(
            "SELECT id FROM payment.subscription WHERE erasure_id = $1 ORDER BY id",
        )
        .bind(id.0)
        .fetch_all(&mut *conn)
        .await?;
        sqlx::query(
            "UPDATE payment.payment SET person_id = NULL, erasure_id = $1, updated_at = now()
         WHERE id IN (SELECT id FROM payment.payment WHERE person_id = $2
             ORDER BY id FOR NO KEY UPDATE)",
        )
        .bind(id.0)
        .bind(person)
        .execute(&mut *conn)
        .await?;
        let payments =
            sqlx::query_scalar("SELECT id FROM payment.payment WHERE erasure_id = $1 ORDER BY id")
                .bind(id.0)
                .fetch_all(conn)
                .await?;
        Ok(ErasureReceipt {
            erasure: id,
            payments,
            #[cfg(feature = "subscriptions")]
            subscriptions,
        })
    }
}

/// The payment that has any of these objects.
async fn known(
    conn: &mut PgConnection,
    account: Uuid,
    objects: &[String],
) -> PaymentResult<Option<Row>> {
    let links = rows::links(conn, account, objects).await?;
    // The first object given is the one that says most.
    let id = objects.iter().find_map(|object| links.get(object)).copied();
    let rows = rows::load(conn, id, Lock::No).await?;
    Ok(rows.into_values().next())
}

/// Fill what is empty, and nothing else.
fn fill(row: &mut Row, import: &ImportedPayment, person: Option<Uuid>) {
    let had_record = row.view.record.is_some();
    if !had_record {
        row.view.record.clone_from(&import.record);
    }
    // What is said about one record says nothing about another.
    if had_record && row.view.record != import.record {
        return;
    }
    if row.view.expected.is_none() {
        row.view.expected.clone_from(&import.expected);
    }
    if row.view.person.is_none() && row.erasure.is_none() {
        row.view.person = person;
    }
}

/// Save what changed, and leave a sweep to tell the product.
async fn save_quietly(conn: &mut PgConnection, now: &mut Rows) -> PaymentResult<()> {
    let before = rows::load(conn, now.keys().copied(), Lock::No).await?;
    for (id, row) in now {
        let is_same = (before.get(id)).is_some_and(|old| old.told_facts() == row.told_facts());
        if !is_same {
            // One never read from Stripe is not told, as when it was added.
            row.version += i64::from(row.applied_ticket > 0);
            rows::save(conn, row).await?;
        }
    }
    Ok(())
}
