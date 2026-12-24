//! Clearing or exporting a person. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#personal-data-and-deleting-a-person).

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgConnection;
use underlay_db::ask_before_delete;
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::rows::{self, Lock};
use crate::subscriptions;
use crate::view::{PaymentId, PaymentView};
#[cfg(feature = "subscriptions")]
use crate::view::{SubscriptionId, SubscriptionView};
use crate::{locks, Payments};

/// The class of contract 063 that every payment row is in, events included.
pub(crate) const LINK: &str = "payment.link";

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

impl ErasureReceipt {
    /// How many subscriptions it cleared. None without the `subscriptions` feature.
    pub fn subscription_count(&self) -> usize {
        #[cfg(feature = "subscriptions")]
        return self.subscriptions.len();
        #[cfg(not(feature = "subscriptions"))]
        0
    }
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

/// What to look at before a person is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeforeForgetting {
    /// They have a subscription that can still charge, or a checkout for one, so
    /// [`Payments::forget_person`] would refuse.
    pub can_still_charge: bool,
    /// When an open dispute last changed, or its payment became theirs. The bank may want
    /// evidence.
    pub open_dispute: Option<DateTime<Utc>>,
    /// The same for a refund that has not gone through.
    pub pending_refund: Option<DateTime<Utc>>,
}

impl Payments {
    /// Is there anything about this person's money that a deletion should wait for? It
    /// reads, and locks nothing.
    ///
    /// # Errors
    ///
    /// The database did not answer.
    pub async fn before_forgetting(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
    ) -> PaymentResult<BeforeForgetting> {
        let can_still_charge = self.can_still_charge(conn, person).await?;
        let (open_dispute, pending_refund) = sqlx::query_as(
            "SELECT (SELECT max(d.updated_at) FROM payment.dispute d
                     JOIN payment.payment p ON p.id = d.payment_id
                     WHERE p.person_id = $1 AND d.status = 'open'),
                 (SELECT max(r.updated_at) FROM payment.refund r
                     JOIN payment.payment p ON p.id = r.payment_id
                     WHERE p.person_id = $1 AND r.status = 'pending')",
        )
        .bind(person)
        .fetch_one(conn)
        .await?;
        Ok(BeforeForgetting {
            can_still_charge,
            open_dispute,
            pending_refund,
        })
    }

    /// As [`forget_person`](Self::forget_person) asks it, without its locks.
    async fn can_still_charge(&self, conn: &mut PgConnection, person: Uuid) -> PaymentResult<bool> {
        if !rows::has_subscription_table(conn).await? {
            return Ok(false);
        }
        let ids: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM payment.subscription WHERE person_id = $1")
                .bind(person)
                .fetch_all(&mut *conn)
                .await?;
        let rows = subscriptions::load(conn, ids, Lock::No).await?;
        for row in rows.values().filter(|row| row.is_live()) {
            if self.hold(conn, row.account_id).await?.is_on() || row.is_asked_for() {
                return Ok(true);
            }
        }
        Ok(false)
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
    /// and call `find_asked_subscription`. It can be an unmatched one that the same
    /// ask made: [`export_person`](Self::export_person) lists them all.
    /// [`PaymentError::NotNow`] means a hold keeps the link.
    pub async fn forget_person(
        &self,
        conn: &mut PgConnection,
        id: ErasureId,
        person: Uuid,
    ) -> PaymentResult<ErasureReceipt> {
        let wait = locks::enter(conn).await?;
        let guard = self.inner.delete_guard.as_deref();
        let result = match ask_before_delete(guard, conn, LINK, Some(person)).await {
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
        // If the feature was turned off, one could still charge.
        let has_table = rows::has_subscription_table(conn).await?;
        if has_table {
            // A read can give this person another subscription, but only while it
            // holds the lock of one they have. So look again after locking, until
            // there is nothing new. Any later one finds them gone.
            let mut locked: Vec<Uuid> = Vec::new();
            loop {
                let ids: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM payment.subscription
                     WHERE person_id = $1 AND id <> ALL ($2)",
                )
                .bind(person)
                .bind(&locked)
                .fetch_all(&mut *conn)
                .await?;
                if ids.is_empty() {
                    break;
                }
                let rows = subscriptions::load(conn, ids.iter().copied(), Lock::Yes).await?;
                // Staff may have just given one to someone else.
                let theirs = rows.values().filter(|row| row.view.person == Some(person));
                for row in theirs.filter(|row| row.is_live()) {
                    let is_held = self.hold(conn, row.account_id).await?.is_on();
                    if is_held || row.is_asked_for() {
                        return Err(PaymentError::SubscriptionLive);
                    }
                }
                locked.extend(ids);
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
