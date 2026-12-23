//! Holding an account: nobody is asked to pay while our rows may have
//! forgotten something.

use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::PaymentResult;
use crate::rows::HAS_SUBSCRIPTIONS;
use crate::settings::AccountName;
use crate::staff::Actor;
use crate::start::{check_reason, ACCOUNT, BEGIN};
use crate::{locks, Payments};

/// Why an account is held.
pub(crate) struct Hold {
    /// The database was restored, and staff have not released it.
    pub restored: bool,
    pub other: bool,
}

impl Hold {
    pub(crate) fn is_on(&self) -> bool {
        self.restored || self.other
    }
}

impl Payments {
    pub(crate) async fn hold(&self, conn: &mut PgConnection, account: Uuid) -> PaymentResult<Hold> {
        let (released, other): (i32, bool) = sqlx::query_as(
            "SELECT restore_number, held_since IS NOT NULL FROM payment.account WHERE id = $1",
        )
        .bind(account)
        .fetch_one(conn)
        .await?;
        Ok(Hold {
            restored: !self.inner.restore_number.is_released(released),
            other,
        })
    }

    pub(crate) async fn is_restored(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> PaymentResult<bool> {
        Ok(self.hold(conn, account).await?.restored)
    }

    /// Is asking for money on hold? It is after a restore, until staff call
    /// [`lift_hold`](Self::lift_hold). Send no refunds while it is.
    ///
    /// # Errors
    ///
    /// Settings do not name the account, or the database did not answer.
    pub async fn is_held(&self, account: &AccountName) -> PaymentResult<bool> {
        let live = self.account(account)?;
        let mut conn = self.inner.pool.acquire().await?;
        Ok(self.hold(&mut conn, live.id).await?.is_on())
    }

    /// Let the account ask for money again.
    ///
    /// After a restore, first let missed events arrive, run the deletions made
    /// since the backup again, and close or match what has no record. The ask
    /// may have been forgotten for any payment that is still live, and any
    /// subscription that has not started, so each now
    /// counts as asked for when it was made.
    ///
    /// # Errors
    ///
    /// Refuses a blank reason.
    pub async fn lift_hold(
        &self,
        account: &AccountName,
        by: Actor,
        reason: &str,
    ) -> PaymentResult<()> {
        check_reason(reason)?;
        let live = self.account(account)?;
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        sqlx::query("SELECT 1 FROM payment.account WHERE id = $1 FOR NO KEY UPDATE")
            .bind(live.id)
            .execute(&mut *tx)
            .await?;
        if !self.hold(&mut tx, live.id).await?.is_on() {
            return Ok(());
        }
        if HAS_SUBSCRIPTIONS {
            sqlx::query(
                "UPDATE payment.subscription SET asked_at = created_at, updated_at = now()
                 WHERE id IN (SELECT id FROM payment.subscription
                     WHERE account_id = $1 AND asked_at IS NULL AND status = 'expected'
                     ORDER BY id FOR NO KEY UPDATE)",
            )
            .bind(live.id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE payment.payment SET asked_at = created_at, updated_at = now()
             WHERE id IN (SELECT id FROM payment.payment
                 WHERE account_id = $1 AND asked_at IS NULL AND status NOT IN ('paid', 'ended')
                 ORDER BY id FOR NO KEY UPDATE)",
        )
        .bind(live.id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE payment.account
             SET restore_number = $2, held_since = NULL, held_reason = NULL, updated_at = now()
             WHERE id = $1",
        )
        .bind(live.id)
        .bind(self.inner.restore_number.get())
        .execute(&mut *tx)
        .await?;
        let details = json!({ "account": account, "reason": reason });
        self.audit(
            &mut tx,
            (ACCOUNT, live.id),
            by,
            "payments.hold_lifted",
            details,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
