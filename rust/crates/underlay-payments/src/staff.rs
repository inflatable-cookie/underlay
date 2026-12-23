//! What staff can see, and who did something.

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::error::PaymentResult;
use crate::receive::EventId;
use crate::rows::{self, Lock, HAS_SUBSCRIPTIONS};
use crate::settings::AccountName;
use crate::view::{PaymentView, RecordRef};
use crate::words::{Attention, EventStatus, PaymentStatus};
use crate::Payments;

/// Who asked for a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    /// The product's ID for a member of staff.
    Staff(Uuid),
    /// A command or job.
    System,
}

impl Actor {
    pub(crate) fn staff(self) -> Option<Uuid> {
        match self {
            Self::Staff(id) => Some(id),
            Self::System => None,
        }
    }
}

/// Which events to list. The default is all of them.
#[derive(Debug, Clone, Default)]
pub struct EventFilter {
    pub account: Option<AccountName>,
    pub status: Option<EventStatus>,
    /// Exactly this kind, such as `invoice.paid`.
    pub kind: Option<String>,
    /// Exactly this event, by Stripe's ID.
    pub event_id: Option<String>,
}

/// One stored event. It holds no personal data and no event body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentEventRow))]
pub struct EventRow {
    pub id: EventId,
    /// The product's name for the account.
    pub account: String,
    /// Stripe's ID, `evt_…`.
    pub event_id: String,
    pub kind: String,
    /// Stripe's ID for what the event is about, for the kinds Underlay uses.
    pub object_id: Option<String>,
    /// One of [`EventSource`](crate::EventSource)'s words, or a later one.
    pub source: String,
    /// One of [`EventStatus`]'s words, or a later one.
    pub status: String,
    pub reason: Option<String>,
    pub attempts: i32,
    pub next_attempt_at: Option<DateTime<Utc>>,
    /// When our own payment rows came to include it.
    pub settled_at: Option<DateTime<Utc>>,
    pub payment_id: Option<Uuid>,
    #[cfg(feature = "subscriptions")]
    pub subscription_id: Option<Uuid>,
    /// When Stripe says it happened. Nothing is ordered by it.
    pub occurred_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
}

/// A page of events, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventPage {
    pub events: Vec<EventRow>,
    /// How many match the filter in all.
    pub total: u64,
}

pub(crate) const MAX_PAGE: u32 = 200;

impl Payments {
    /// List stored events for staff, newest first. A page holds at most 200.
    /// The product decides who may see it.
    ///
    /// # Errors
    ///
    /// The database did not answer.
    pub async fn list_events(
        &self,
        filter: &EventFilter,
        limit: u32,
        offset: u64,
    ) -> PaymentResult<EventPage> {
        const MATCHES: &str = "FROM payment.provider_event e
             JOIN payment.account a ON a.id = e.account_id
             WHERE ($1::text IS NULL OR a.name = $1)
                 AND ($2::text IS NULL OR e.status = $2)
                 AND ($3::text IS NULL OR e.kind = $3)
                 AND ($4::text IS NULL OR e.event_id = $4)";
        let account = filter.account.as_ref().map(AccountName::as_str);
        let status = filter.status.map(EventStatus::as_str);
        let rows = format!(
            "SELECT e.id, a.name AS account, e.event_id, e.kind, e.object_id, e.source, e.status,
                    e.reason, e.attempts, e.next_attempt_at, e.settled_at, e.payment_id, {}
                    e.occurred_at, e.received_at
             {MATCHES} ORDER BY e.received_at DESC, e.id DESC LIMIT $5 OFFSET $6",
            if HAS_SUBSCRIPTIONS {
                "e.subscription_id,"
            } else {
                ""
            }
        );
        let events = sqlx::query_as(sqlx::AssertSqlSafe(rows))
            .bind(account)
            .bind(status)
            .bind(&filter.kind)
            .bind(&filter.event_id)
            .bind(i64::from(limit.min(MAX_PAGE)))
            .bind(i64::try_from(offset).unwrap_or(i64::MAX))
            .fetch_all(&self.inner.pool)
            .await?;
        let total: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {MATCHES}")))
                .bind(account)
                .bind(status)
                .bind(&filter.kind)
                .bind(&filter.event_id)
                .fetch_one(&self.inner.pool)
                .await?;
        Ok(EventPage {
            events,
            total: total.unsigned_abs(),
        })
    }

    /// Look up a payment by a linked Stripe object ID in the named account.
    pub async fn payment_by_stripe_id(
        &self,
        account: &AccountName,
        stripe_id: &str,
    ) -> PaymentResult<Option<PaymentView>> {
        let live = self.account(account)?;
        // Keep the link and its payment in the same snapshot if a read moves it.
        let mut tx = self
            .inner
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?;
        let objects = [stripe_id.to_owned()];
        let links = rows::links(&mut tx, live.id, &objects).await?;
        let id = links.get(stripe_id).copied();
        let rows = rows::load(&mut tx, id, Lock::No).await?;
        tx.commit().await?;
        Ok(rows.into_values().next().map(|row| row.view))
    }

    /// List payments for staff, newest first. A page holds at most 200. The
    /// product decides who may see it.
    ///
    /// # Errors
    ///
    /// The database did not answer.
    pub async fn list_payments(
        &self,
        filter: &PaymentFilter,
        limit: u32,
        offset: u64,
    ) -> PaymentResult<PaymentPage> {
        const MATCHES: &str = "FROM payment.payment p
             JOIN payment.account a ON a.id = p.account_id
             WHERE ($1::text IS NULL OR a.name = $1)
                 AND ($2::text IS NULL OR p.status = $2)
                 AND ($3::text IS NULL OR $3 = ANY (p.attention))
                 AND ($4::text IS NULL OR (p.record_kind = $4 AND p.record_id = $5))";
        let account = filter.account.as_ref().map(AccountName::as_str);
        let status = filter.status.map(PaymentStatus::as_str);
        let flag = filter.flag.as_ref().map(ToString::to_string);
        let record = filter.record.as_ref();
        let mut conn = self.inner.pool.acquire().await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT p.id {MATCHES} ORDER BY p.created_at DESC, p.id DESC LIMIT $6 OFFSET $7"
        )))
        .bind(account)
        .bind(status)
        .bind(&flag)
        .bind(record.map(RecordRef::kind))
        .bind(record.map(RecordRef::id))
        .bind(i64::from(limit.min(MAX_PAGE)))
        .bind(i64::try_from(offset).unwrap_or(i64::MAX))
        .fetch_all(&mut *conn)
        .await?;
        let total: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {MATCHES}")))
                .bind(account)
                .bind(status)
                .bind(&flag)
                .bind(record.map(RecordRef::kind))
                .bind(record.map(RecordRef::id))
                .fetch_one(&mut *conn)
                .await?;
        let mut rows = rows::load(&mut conn, ids.iter().copied(), Lock::No).await?;
        Ok(PaymentPage {
            payments: (ids.iter())
                .filter_map(|id| rows.remove(id))
                .map(|row| row.view)
                .collect(),
            total: total.unsigned_abs(),
        })
    }
}

/// Which payments to list. The default is all of them.
#[derive(Debug, Clone, Default)]
pub struct PaymentFilter {
    pub account: Option<AccountName>,
    pub status: Option<PaymentStatus>,
    pub flag: Option<Attention>,
    /// Every payment for this record, whatever its purpose.
    pub record: Option<RecordRef>,
}

/// A page of payments, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentPage {
    pub payments: Vec<PaymentView>,
    /// How many match the filter in all.
    pub total: u64,
}
