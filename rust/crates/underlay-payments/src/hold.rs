//! Holding an account: nobody is asked to pay while our rows may have
//! forgotten something.

use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::rows::has_subscription_table;
use crate::settings::AccountName;
use crate::staff::Actor;
use crate::start::{check_reason, ACCOUNT, BEGIN};
use crate::{locks, Payments};

/// What the audit table calls it when staff lift a hold.
pub(crate) const LIFTED: &str = "payments.hold_lifted";

/// Why an account is held.
pub(crate) struct Hold {
    /// The database was restored, and staff have not released it.
    pub restored: bool,
    /// The database may be an old one: no catch-up has finished since this
    /// process started, or for two hours.
    pub is_behind: bool,
    /// Catch-up found something that is not dealt with yet.
    found: bool,
}

impl Hold {
    pub(crate) fn is_on(&self) -> bool {
        self.restored || self.is_behind || self.found
    }
}

impl Payments {
    pub(crate) async fn hold(&self, conn: &mut PgConnection, account: Uuid) -> PaymentResult<Hold> {
        let (released, is_behind, found): (i32, bool, bool) = sqlx::query_as(
            "SELECT restore_number,
                    caught_up_to < $2 OR caught_up_to < now() - interval '2 hours',
                    held_since IS NOT NULL
             FROM payment.account WHERE id = $1",
        )
        .bind(account)
        .bind(self.inner.started)
        .fetch_one(conn)
        .await?;
        Ok(Hold {
            restored: !self.inner.restore_number.is_released(released),
            is_behind,
            found,
        })
    }

    pub(crate) async fn is_restored(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> PaymentResult<bool> {
        Ok(self.hold(conn, account).await?.restored)
    }

    /// Is asking for money on hold? Send no refunds while it is.
    ///
    /// It is for a moment after each start, until catch-up has asked Stripe what
    /// we missed, and longer if that found something. After a restore it is
    /// until staff call [`lift_hold`](Self::lift_hold).
    ///
    /// # Errors
    ///
    /// Settings do not name the account, or the database did not answer.
    pub async fn is_held(&self, account: &AccountName) -> PaymentResult<bool> {
        let live = self.account(account)?;
        let mut conn = self.inner.pool.acquire().await?;
        Ok(self.hold(&mut conn, live.id).await?.is_on())
    }

    /// [`is_held`](Self::is_held) on a connection the caller already has, such as
    /// one inside an open transaction. It takes no second connection from the pool,
    /// so it is safe to call while the caller holds one.
    ///
    /// # Errors
    ///
    /// Settings do not name the account, or the database did not answer.
    pub async fn is_held_on(
        &self,
        conn: &mut PgConnection,
        account: &AccountName,
    ) -> PaymentResult<bool> {
        let live = self.account(account)?;
        Ok(self.hold(conn, live.id).await?.is_on())
    }

    /// Let the account ask for money again.
    ///
    /// After a restore, first let catch-up finish, run the deletions made since
    /// the backup again, and clear what is [`left_over`](Self::left_over). The ask
    /// may have been forgotten for any payment that is still live, and any
    /// subscription that has not started, so each now
    /// counts as asked for when it was made.
    ///
    /// # Errors
    ///
    /// Refuses a blank reason. [`PaymentError::CatchUpFirst`] until catch-up has
    /// finished since this process started.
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
        let hold = self.hold(&mut tx, live.id).await?;
        if !hold.is_on() {
            return Ok(());
        }
        if hold.is_behind {
            return Err(PaymentError::CatchUpFirst);
        }
        count_as_asked(&mut tx, live.id).await?;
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
        self.audit(&mut tx, (ACCOUNT, live.id), by, LIFTED, details)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// While an account was held, the ask may have been forgotten for anything that
/// is still live. Write down that each was asked for when it was made.
pub(crate) async fn count_as_asked(conn: &mut PgConnection, account: Uuid) -> PaymentResult<()> {
    if has_subscription_table(conn).await? {
        sqlx::query(
            "UPDATE payment.subscription SET asked_at = created_at, updated_at = now()
             WHERE id IN (SELECT id FROM payment.subscription
                 WHERE account_id = $1 AND asked_at IS NULL AND status = 'expected'
                 ORDER BY id FOR NO KEY UPDATE)",
        )
        .bind(account)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(
        "UPDATE payment.payment SET asked_at = created_at, updated_at = now()
         WHERE id IN (SELECT id FROM payment.payment
             WHERE account_id = $1 AND asked_at IS NULL AND status NOT IN ('paid', 'ended')
             ORDER BY id FOR NO KEY UPDATE)",
    )
    .bind(account)
    .execute(conn)
    .await?;
    Ok(())
}
