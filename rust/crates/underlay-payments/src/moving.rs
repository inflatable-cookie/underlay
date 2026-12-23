//! Moving a product's payments over without missing an event. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#moving-without-losing-or-repeating).

use serde_json::json;

use crate::error::PaymentResult;
use crate::receive::EventId;
use crate::settings::AccountName;
use crate::staff::Actor;
use crate::start::{check_reason, ACCOUNT, BEGIN};
use crate::{locks, Payments};

/// How far one account has moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moving {
    /// Events that old code finished and we have not read. In
    /// [`Stage::Switch`](crate::Stage::Switch) the hook stays off until this is
    /// 0. List them with [`EventFilter::unread`](crate::EventFilter::unread).
    pub unread: u64,
    /// Events that nobody has finished. Going from
    /// [`Stage::Ready`](crate::Stage::Ready) to a build before it is safe only
    /// while this is 0.
    pub unfinished: u64,
    /// Payments and subscriptions the product has not been told about.
    pub untold: u64,
}

impl Payments {
    /// How far has this account moved?
    ///
    /// # Errors
    ///
    /// Settings do not name the account, or the database did not answer.
    pub async fn moving(&self, account: &AccountName) -> PaymentResult<Moving> {
        let live = self.account(account)?;
        let (owned, is_unread) = (self.owned(), self.unread());
        let subscriptions = if self.takes_subscriptions() {
            "+ (SELECT count(*) FROM payment.subscription
                WHERE account_id = $1 AND told_version < version)"
        } else {
            ""
        };
        let (unread, unfinished, untold): (i64, i64, i64) =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT (SELECT count(*) FROM payment.provider_event
                         WHERE account_id = $1 AND {is_unread}),
                     (SELECT count(*) FROM payment.provider_event
                         WHERE account_id = $1 AND {owned} AND status IN ('received', 'stuck')),
                     (SELECT count(*) FROM payment.payment
                         WHERE account_id = $1 AND told_version < version) {subscriptions}"
            )))
            .bind(live.id)
            .fetch_one(&self.inner.pool)
            .await?;
        Ok(Moving {
            unread: unread.unsigned_abs(),
            unfinished: unfinished.unsigned_abs(),
            untold: untold.unsigned_abs(),
        })
    }

    /// Let the hook come on although these events were never read. Check first
    /// that each is about something that no longer matters: a refund nobody read
    /// would give access back.
    ///
    /// # Errors
    ///
    /// Refuses a blank reason. An event that is not unread is left alone.
    pub async fn accept_unread(
        &self,
        account: &AccountName,
        events: &[EventId],
        by: Actor,
        reason: &str,
    ) -> PaymentResult<()> {
        check_reason(reason)?;
        let live = self.account(account)?;
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let accepted: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "UPDATE payment.provider_event
             SET reason = 'accepted', next_attempt_at = NULL, updated_at = now()
             WHERE id IN (SELECT id FROM payment.provider_event
                 WHERE account_id = $1 AND id = ANY($2) AND {}
                 ORDER BY id FOR NO KEY UPDATE)
             RETURNING event_id",
            self.unread()
        )))
        .bind(live.id)
        .bind(events)
        .fetch_all(&mut *tx)
        .await?;
        if accepted.is_empty() {
            return Ok(());
        }
        let details = json!({ "account": account, "events": accepted, "reason": reason });
        let action = "payments.unread_accepted";
        self.audit(&mut tx, (ACCOUNT, live.id), by, action, details)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
