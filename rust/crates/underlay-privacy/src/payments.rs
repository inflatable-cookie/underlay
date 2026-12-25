//! Contract 062's records, in a deletion.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_payments::{ErasureId, PaymentError, Payments};
use uuid::Uuid;

use crate::deletion::{Concern, Leaving, Part, PartError};

/// Takes a person off their payments, and holds a deletion back while one could still
/// charge them. Give the [`Payments`] this app's `Privacy` as its guard first.
///
/// It cancels nothing at Stripe: a [`Part`] of your own does, in its
/// [`prepare`](Part::prepare).
pub struct PaymentLinks(pub Payments);

impl From<PaymentError> for PartError {
    fn from(error: PaymentError) -> Self {
        match error {
            PaymentError::SubscriptionLive => Self::StillCharging,
            PaymentError::NotNow(refused) => Self::Refused(refused),
            other => Self::Failed(other.code()),
        }
    }
}

#[async_trait]
impl Part for PaymentLinks {
    fn classes(&self) -> Vec<&'static str> {
        vec!["payment.link"]
    }

    async fn concerns(
        &self,
        conn: &mut PgConnection,
        who: &Leaving,
    ) -> Result<Vec<Concern>, PartError> {
        let Some(person) = who.person else {
            return Ok(Vec::new());
        };
        let money = self.0.before_forgetting(conn, person).await?;
        let concern =
            |code, since: Option<DateTime<Utc>>| since.map(|since| Concern { code, since });
        let dispute = concern("open_dispute", money.open_dispute);
        let refund = concern("pending_refund", money.pending_refund);
        Ok(dispute.into_iter().chain(refund).collect())
    }

    async fn ready(&self, conn: &mut PgConnection, who: &Leaving) -> Result<(), PartError> {
        if let Some(person) = who.person {
            let money = self.0.before_forgetting(conn, person).await?;
            if money.can_still_charge {
                return Err(PartError::StillCharging);
            }
        }
        Ok(())
    }

    async fn clear(
        &self,
        conn: &mut PgConnection,
        _: &str,
        who: &Leaving,
    ) -> Result<BTreeMap<String, i64>, PartError> {
        let Some(person) = who.person else {
            return Ok(BTreeMap::new());
        };
        // Kept nowhere, or it would lead from the payments to this request.
        let once = ErasureId(Uuid::new_v4());
        let receipt = self.0.forget_person(conn, once, person).await?;
        let rows = |many: usize| i64::try_from(many).unwrap_or(i64::MAX);
        Ok(BTreeMap::from([
            ("payment.payment".to_owned(), rows(receipt.payments.len())),
            (
                "payment.subscription".to_owned(),
                rows(receipt.subscription_count()),
            ),
        ]))
    }
}
