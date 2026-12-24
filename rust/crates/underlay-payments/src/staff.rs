//! What staff can see, and who did something.

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::receive::EventId;
use crate::rows::{self, Lock, HAS_SUBSCRIPTIONS};
use crate::settings::AccountName;
use crate::view::{PaymentId, PaymentView, RecordRef};
use crate::words::{Attention, EventStatus, PaymentStatus, RefundStatus};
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
    /// Only events naming this payment.
    pub payment: Option<PaymentId>,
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

/// The longest span [`Payments::refunds_by_day`] will read.
const MAX_REFUND_RANGE_DAYS: i64 = 400;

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
                 AND ($4::text IS NULL OR e.event_id = $4)
                 AND ($5::uuid IS NULL OR e.payment_id = $5)";
        let account = filter.account.as_ref().map(AccountName::as_str);
        let status = filter.status.map(EventStatus::as_str);
        let payment = filter.payment.map(|payment| payment.0);
        let rows = format!(
            "SELECT e.id, a.name AS account, e.event_id, e.kind, e.object_id, e.source, e.status,
                    e.reason, e.attempts, e.next_attempt_at, e.settled_at, e.payment_id, {}
                    e.occurred_at, e.received_at
             {MATCHES} ORDER BY e.received_at DESC, e.id DESC LIMIT $6 OFFSET $7",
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
            .bind(payment)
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
                .bind(payment)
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

    /// Refunds requested in each UTC day and currency, oldest day first.
    /// `start` counts and `end` does not, both by `requested_at`. Only
    /// `pending` and `succeeded` refunds count, and currencies are never
    /// added together. Days with no refunds have no row: fill the gaps in
    /// the product. A row holds nothing about a person.
    ///
    /// # Errors
    ///
    /// [`PaymentError::Invalid`] if `end` is before `start`, or the range is
    /// longer than 400 days.
    /// [`PaymentError::AccountUnknown`] if settings do not name the account.
    /// The database did not answer.
    pub async fn refunds_by_day(
        &self,
        account: &AccountName,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> PaymentResult<Vec<RefundDay>> {
        if end < start {
            return Err(PaymentError::Invalid(
                "the end of this range is before its start",
            ));
        }
        if end - start > chrono::Duration::days(MAX_REFUND_RANGE_DAYS) {
            return Err(PaymentError::Invalid("this range is longer than 400 days"));
        }
        let live = self.account(account)?;
        sqlx::query_as(
            "SELECT (r.requested_at AT TIME ZONE 'UTC')::date AS day, r.currency,
                    count(*)::bigint AS count, sum(r.amount)::bigint AS total
             FROM payment.refund r
             WHERE r.account_id = $1
                 AND r.requested_at >= $2 AND r.requested_at < $3
                 AND r.status IN ($4, $5)
             GROUP BY day, r.currency
             ORDER BY day, r.currency",
        )
        .bind(live.id)
        .bind(start)
        .bind(end)
        .bind(RefundStatus::Pending.as_str())
        .bind(RefundStatus::Succeeded.as_str())
        .fetch_all(&self.inner.pool)
        .await
        .map_err(PaymentError::from)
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

/// One UTC day's refunds in one currency, for one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = PaymentRefundDay))]
pub struct RefundDay {
    /// The UTC day the refunds were requested.
    pub day: NaiveDate,
    pub currency: String,
    /// How many refunds were requested that day.
    pub count: i64,
    /// Their sum, in the currency's smallest unit.
    pub total: i64,
}
