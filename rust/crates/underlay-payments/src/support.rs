//! What support can do. None of it can make up a payment that Stripe does not
//! report. The product decides who may.

use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::ask::end_unasked;
use crate::error::{PaymentError, PaymentResult};
use crate::figures::flag_all;
use crate::picture::Seeds;
use crate::read::Reading;
use crate::receive::EventId;
use crate::rows::{self, Lock};
use crate::staff::Actor;
use crate::start::{check_reason, BEGIN};
use crate::view::{ExpectedAmount, PaymentId, PaymentView, RecordRef, Why};
use crate::{jobs, locks, Payments};

const PAYMENT: &str = "payment";

impl Payments {
    /// Lock these payments and read them, so that your transaction can decide on
    /// them. Call it before you lock or change your own existing rows. Ones that
    /// do not exist are left out.
    ///
    /// # Errors
    ///
    /// [`PaymentError::Busy`] if one stays locked too long. Run the whole
    /// transaction again.
    pub async fn lock_payments(
        &self,
        conn: &mut PgConnection,
        ids: &[PaymentId],
    ) -> PaymentResult<Vec<PaymentView>> {
        let wait = locks::enter(conn).await?;
        let result = async {
            let ids = || ids.iter().map(|id| id.0);
            let looked = rows::load(conn, ids(), Lock::No).await?;
            let records = |rows: &rows::Rows| -> Vec<RecordRef> {
                let records = rows.values().filter_map(|row| row.view.record.clone());
                records.collect()
            };
            locks::records(conn, &records(&looked)).await?;
            let now = rows::load(conn, ids(), Lock::Yes).await?;
            if records(&now) != records(&looked) {
                return Err(PaymentError::Busy);
            }
            Ok(now.into_values().map(|row| row.view).collect())
        }
        .await;
        locks::leave(conn, &wait, result).await
    }

    /// Try a stuck event again. One that is not stuck is left alone.
    ///
    /// # Errors
    ///
    /// Refuses a blank reason and an unknown event.
    pub async fn replay(&self, event: EventId, by: Actor, reason: &str) -> PaymentResult<()> {
        self.product()?;
        check_reason(reason)?;
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        // One that old code finished but we gave up reading keeps its status.
        let event_id: Option<String> = sqlx::query_scalar(
            "UPDATE payment.provider_event
             SET status = CASE WHEN status = 'stuck' THEN 'received' ELSE status END,
                 reason = CASE WHEN starts_with(reason, 'old_code') THEN 'old_code' END,
                 settled_at = NULL, attempts = 0, next_attempt_at = now(),
                 updated_at = now()
             WHERE id = $1 AND object_id IS NOT NULL
                 AND (status = 'stuck' OR (status = 'applied' AND settled_at IS NULL
                     AND next_attempt_at IS NULL AND reason IS DISTINCT FROM 'old_code'))
             RETURNING event_id",
        )
        .bind(event)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(event_id) = event_id else {
            let known: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM payment.provider_event WHERE id = $1)",
            )
            .bind(event)
            .fetch_one(&mut *tx)
            .await?;
            return if known {
                Ok(())
            } else {
                Err(PaymentError::EventUnknown)
            };
        };
        jobs::queue_event(&mut tx, event, None).await?;
        let details = json!({ "event": event_id, "reason": reason });
        let about = ("payment_event", event.0);
        self.audit(&mut tx, about, by, "payments.event_replayed", details)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Read a payment from Stripe again now, and give back what it says. Call it
    /// before a refund, and after ending something at Stripe.
    ///
    /// # Errors
    ///
    /// Refuses a blank reason. [`PaymentError::LookFirst`] if it was asked for
    /// and nothing at Stripe is linked to it yet: call
    /// [`find_asked`](Self::find_asked).
    pub async fn refresh(
        &self,
        id: PaymentId,
        by: Actor,
        reason: &str,
    ) -> PaymentResult<PaymentView> {
        self.product()?;
        self.note(id, by, "payments.payment_refreshed", reason)
            .await?;
        let mut conn = self.inner.pool.acquire().await?;
        let row = rows::find(&mut conn, id).await?;
        if row.view.objects.is_empty() {
            return if row.is_live() && row.is_asked_for() {
                Err(PaymentError::LookFirst)
            } else {
                Ok(row.view)
            };
        }
        drop(conn);
        self.read(&Reading {
            account: &row.view.account,
            payment: Some(id.0),
            subscription: None,
            seeds: Seeds::default(),
            event: None,
            why: Why::Support,
            skip_hook: false,
        })
        .await?;
        let mut conn = self.inner.pool.acquire().await?;
        Ok(rows::find(&mut conn, id).await?.view)
    }

    /// Call the product's hook again with what we already know.
    ///
    /// # Errors
    ///
    /// Refuses a blank reason, a payment never read from Stripe
    /// ([`PaymentError::LookFirst`]), and a hook that is off
    /// ([`PaymentError::HookOff`]).
    pub async fn tell_again(&self, id: PaymentId, by: Actor, reason: &str) -> PaymentResult<()> {
        self.product()?;
        self.note(id, by, "payments.payment_told_again", reason)
            .await?;
        self.tell_now(id, true).await
    }

    /// Say which record an unmatched payment is for, and what was expected.
    ///
    /// # Errors
    ///
    /// [`PaymentError::AlreadyMatched`], also for a subscription's payment, which
    /// follows its subscription. And [`PaymentError::RecordBusy`] while
    /// someone could still pay another payment for the record. A record that is
    /// already paid is allowed: the money is real, so both are flagged.
    pub async fn match_record(
        &self,
        id: PaymentId,
        record: RecordRef,
        expected: ExpectedAmount,
        person: Option<Uuid>,
        by: Actor,
        reason: &str,
    ) -> PaymentResult<()> {
        self.product()?;
        check_reason(reason)?;
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let looked = rows::find(&mut tx, id).await?;
        let (_, live) = self.account_by_id(looked.account_id)?;
        if let Some(person) = person {
            locks::person(&mut tx, person).await?;
        }
        locks::records(&mut tx, [&record]).await?;
        let twins = rows::ids_for_records(&mut tx, std::slice::from_ref(&record)).await?;
        let mut now = rows::load(&mut tx, twins.into_iter().chain([id.0]), Lock::Yes).await?;
        let mut row = now.remove(&id.0).ok_or(PaymentError::PaymentUnknown)?;
        if row.view.record.is_some() || row.merged_into.is_some() || row.is_subscriptions {
            return Err(PaymentError::AlreadyMatched);
        }
        if let Some(person) = person {
            if !self.is_active(&mut tx, person).await? {
                return Err(PaymentError::PersonErased);
            }
        }
        let live_twins = || now.iter().filter(|(_, row)| row.is_live());
        let is_held = self.hold(&mut tx, live.id).await?.is_on();
        if live_twins().any(|(_, row)| is_held || row.is_asked_for()) {
            return Err(PaymentError::RecordBusy);
        }
        let unasked: Vec<Uuid> = live_twins().map(|(id, _)| *id).collect();
        end_unasked(&mut tx, &mut now, &unasked).await?;

        let details = json!({
            "record_kind": record.kind, "record_id": record.id, "purpose": record.purpose,
            "currency": expected.currency, "amount": expected.amount,
            "rule": expected.rule.as_str(), "reason": reason,
        });
        let about = (PAYMENT, id.0);
        self.audit(&mut tx, about, by, "payments.payment_matched", details)
            .await?;
        row.view.record = Some(record);
        row.view.expected = Some(expected);
        if row.erasure.is_none() {
            row.view.person = person;
        }
        now.insert(id.0, row);
        self.save_and_tell(&mut tx, &mut now, live, Why::Support)
            .await?;
        // Alerts are for what nobody knew. Whoever did this can see the flags.
        tx.commit().await?;
        Ok(())
    }

    /// Work the flags out again after a change of our own, and tell the product
    /// about every payment that changed.
    pub(crate) async fn save_and_tell(
        &self,
        conn: &mut PgConnection,
        rows: &mut rows::Rows,
        live: &crate::LiveAccount,
        why: Why,
    ) -> PaymentResult<()> {
        flag_all(rows);
        let before = rows::load(conn, rows.keys().copied(), Lock::No).await?;
        let hooks = self.hooks(conn, live.id).await?;
        for (id, row) in rows.iter_mut() {
            let is_same = (before.get(id)).is_some_and(|old| old.told_facts() == row.told_facts());
            if is_same {
                continue;
            }
            row.version += 1;
            rows::save(conn, row).await?;
            if let Some(product) = hooks.of(row) {
                self.tell(conn, live, product, row, why).await?;
            }
        }
        Ok(())
    }

    /// Write down who asked before anything is done, so it is there even if
    /// Stripe does not answer.
    async fn note(
        &self,
        id: PaymentId,
        by: Actor,
        action: &str,
        reason: &str,
    ) -> PaymentResult<()> {
        check_reason(reason)?;
        let mut conn = self.inner.pool.acquire().await?;
        rows::find(&mut conn, id).await?;
        self.audit(
            &mut conn,
            (PAYMENT, id.0),
            by,
            action,
            json!({ "reason": reason }),
        )
        .await
    }
}
