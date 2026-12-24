//! Payment rows: read whole, changed in memory, and written back whole.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::settings::AccountName;
use crate::subscriptions;
use crate::view::{
    DisputeView, ExpectedAmount, Money, PaymentId, PaymentView, RecordRef, RefundView,
    StripeObject, SubscriptionLink, SUBSCRIPTION,
};
use crate::words::{
    AmountRule, Attention, DisputeStage, DisputeStatus, ObjectKind, PaymentSource, PaymentStatus,
    RefundStatus,
};

/// Without the feature, the subscription tables may not exist.
pub(crate) const HAS_SUBSCRIPTIONS: bool = cfg!(feature = "subscriptions");

/// Are there subscriptions to respect? They stay if the feature is turned off.
pub(crate) async fn has_subscription_table(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    if HAS_SUBSCRIPTIONS {
        return Ok(true);
    }
    sqlx::query_scalar("SELECT to_regclass('payment.subscription') IS NOT NULL")
        .fetch_one(conn)
        .await
}

/// A payment row, with everything that belongs to it.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub account_id: Uuid,
    pub source: PaymentSource,
    pub asks_again: bool,
    /// Whose person was cleared, by the ID of the deletion.
    pub erasure: Option<Uuid>,
    pub asked_at: Option<DateTime<Utc>>,
    pub read_ticket: i64,
    pub applied_ticket: i64,
    pub applied_read_at: Option<DateTime<Utc>>,
    pub version: i64,
    pub told_version: i64,
    pub merged_into: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    /// A subscription's own payment. It takes its record and person from there.
    pub is_subscriptions: bool,
    pub link: Option<SubscriptionLink>,
    pub view: PaymentView,
}

/// Rows by ID, which is also the order they are locked in.
pub(crate) type Rows = BTreeMap<Uuid, Row>;

impl Row {
    pub(crate) fn new(
        account_id: Uuid,
        account: AccountName,
        source: PaymentSource,
        created_at: DateTime<Utc>,
    ) -> Self {
        Self {
            account_id,
            source,
            asks_again: false,
            erasure: None,
            asked_at: None,
            read_ticket: 0,
            applied_ticket: 0,
            applied_read_at: None,
            version: 0,
            told_version: 0,
            merged_into: None,
            created_at,
            is_subscriptions: false,
            link: None,
            view: PaymentView {
                id: PaymentId(Uuid::now_v7()),
                account,
                record: None,
                person: None,
                status: PaymentStatus::Open,
                expected: None,
                paid: None,
                credit: 0,
                discount: 0,
                credited_back: 0,
                paid_at: None,
                paid_outside: false,
                uncollectible: false,
                refunds: Vec::new(),
                disputes: Vec::new(),
                objects: Vec::new(),
                flags: Vec::new(),
                #[cfg(feature = "subscriptions")]
                subscription: None,
            },
        }
    }

    pub(crate) fn set_link(&mut self, link: SubscriptionLink) {
        #[cfg(feature = "subscriptions")]
        self.view.subscription.clone_from(&Some(link.clone()));
        self.link = Some(link);
    }

    /// Could someone already be able to pay it? A held account may have
    /// forgotten the ask, so its callers check that first.
    pub(crate) fn is_asked_for(&self) -> bool {
        self.asked_at.is_some() || !self.view.objects.is_empty()
    }

    pub(crate) fn is_live(&self) -> bool {
        !matches!(self.view.status, PaymentStatus::Paid | PaymentStatus::Ended)
    }

    /// What the product is told about. The rest changes quietly.
    pub(crate) fn told_facts(&self) -> PaymentView {
        let mut view = self.view.clone().for_hook();
        view.objects.clear();
        view.flags.retain(|flag| !flag.is_from_telling());
        view
    }

    pub(crate) fn set_flag(&mut self, flag: Attention, on: bool) {
        self.view.flags.retain(|known| *known != flag);
        if on {
            self.view.flags.push(flag);
        }
    }

    /// End it with nothing taken. It never had anything at Stripe.
    pub(crate) fn end(&mut self) {
        self.view.status = PaymentStatus::Ended;
    }
}

#[derive(sqlx::FromRow)]
struct Columns {
    id: Uuid,
    account_id: Uuid,
    account: String,
    source: String,
    record_kind: Option<String>,
    record_id: Option<String>,
    purpose: String,
    asks_again: bool,
    person_id: Option<Uuid>,
    erasure_id: Option<Uuid>,
    expected_currency: Option<String>,
    amount_expected: Option<i64>,
    amount_rule: Option<String>,
    status: String,
    currency: Option<String>,
    amount_paid: i64,
    amount_credit: i64,
    amount_discount: i64,
    amount_credited_back: i64,
    paid_at: Option<DateTime<Utc>>,
    paid_outside: bool,
    uncollectible: bool,
    attention: Vec<String>,
    asked_at: Option<DateTime<Utc>>,
    read_ticket: i64,
    applied_ticket: i64,
    applied_read_at: Option<DateTime<Utc>>,
    version: i64,
    told_version: i64,
    merged_into: Option<Uuid>,
    created_at: DateTime<Utc>,
}

pub(crate) fn known<T>(word: Option<T>) -> PaymentResult<T> {
    word.ok_or(PaymentError::StatusUnknown)
}

impl Columns {
    fn into_row(self) -> PaymentResult<Row> {
        let is_subscriptions = self.purpose == SUBSCRIPTION;
        let record = match (self.record_kind, self.record_id) {
            (Some(kind), Some(id)) => Some(RecordRef {
                kind,
                id,
                purpose: self.purpose,
            }),
            _ => None,
        };
        let expected = match (
            self.expected_currency,
            self.amount_expected,
            self.amount_rule,
        ) {
            (Some(currency), Some(amount), Some(rule)) => Some(ExpectedAmount {
                currency,
                amount,
                rule: known(AmountRule::parse(&rule))?,
            }),
            _ => None,
        };
        Ok(Row {
            account_id: self.account_id,
            source: known(PaymentSource::parse(&self.source))?,
            asks_again: self.asks_again,
            erasure: self.erasure_id,
            asked_at: self.asked_at,
            read_ticket: self.read_ticket,
            applied_ticket: self.applied_ticket,
            applied_read_at: self.applied_read_at,
            version: self.version,
            told_version: self.told_version,
            merged_into: self.merged_into,
            created_at: self.created_at,
            is_subscriptions,
            link: None,
            view: PaymentView {
                id: PaymentId(self.id),
                account: AccountName::stored(self.account),
                record,
                person: self.person_id,
                status: known(PaymentStatus::parse(&self.status))?,
                expected,
                paid: self.currency.map(|currency| Money {
                    currency,
                    amount: self.amount_paid,
                }),
                credit: self.amount_credit,
                discount: self.amount_discount,
                credited_back: self.amount_credited_back,
                paid_at: self.paid_at,
                paid_outside: self.paid_outside,
                uncollectible: self.uncollectible,
                refunds: Vec::new(),
                disputes: Vec::new(),
                objects: Vec::new(),
                flags: self
                    .attention
                    .iter()
                    .filter_map(|flag| Attention::parse(flag))
                    .collect(),
                #[cfg(feature = "subscriptions")]
                subscription: None,
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lock {
    No,
    Yes,
}

/// Read these payments, with all that belongs to them. Missing ones are left
/// out. Locks are taken in order of ID, after those of the subscriptions they
/// belong to.
pub(crate) async fn load(
    conn: &mut PgConnection,
    ids: impl IntoIterator<Item = Uuid>,
    lock: Lock,
) -> PaymentResult<Rows> {
    let ids: Vec<Uuid> = ids.into_iter().collect();
    let mut rows = Rows::new();
    if ids.is_empty() {
        return Ok(rows);
    }
    if lock == Lock::Yes {
        lock_owners(conn, &ids, &[]).await?;
    }
    let sql = format!(
        "SELECT p.id, p.account_id, a.name AS account, p.source, p.record_kind, p.record_id,
                p.purpose, p.asks_again, p.person_id, p.erasure_id, p.expected_currency,
                p.amount_expected, p.amount_rule, p.status, p.currency,
                p.amount_paid, p.amount_credit, p.amount_discount, p.amount_credited_back,
                p.paid_at, p.paid_outside, p.uncollectible, p.attention, p.asked_at, p.read_ticket,
                p.applied_ticket, p.applied_read_at, p.version, p.told_version, p.merged_into,
                p.created_at
         FROM payment.payment p JOIN payment.account a ON a.id = p.account_id
         WHERE p.id = ANY($1) ORDER BY p.id {}",
        match lock {
            Lock::Yes => "FOR NO KEY UPDATE OF p",
            Lock::No => "",
        }
    );
    let columns: Vec<Columns> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(&ids)
        .fetch_all(&mut *conn)
        .await?;
    for columns in columns {
        rows.insert(columns.id, columns.into_row()?);
    }
    if HAS_SUBSCRIPTIONS {
        for (payment, link) in subscriptions::links_of(conn, &ids).await? {
            if let Some(row) = rows.get_mut(&payment) {
                row.set_link(link);
            }
        }
    }

    let objects: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT payment_id, kind, object_id FROM payment.payment_object
         WHERE payment_id = ANY($1) ORDER BY object_id",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    for (payment, kind, id) in objects {
        if let Some(row) = rows.get_mut(&payment) {
            let kind = known(ObjectKind::parse(&kind))?;
            row.view.objects.push(StripeObject { kind, id });
        }
    }

    let refunds: Vec<(Uuid, String, i64, String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT payment_id, provider_refund_id, amount, currency, status, requested_at
         FROM payment.refund WHERE payment_id = ANY($1) ORDER BY requested_at, provider_refund_id",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    for (payment, id, amount, currency, status, requested_at) in refunds {
        if let Some(row) = rows.get_mut(&payment) {
            row.view.refunds.push(RefundView {
                id,
                amount: Money { currency, amount },
                // An unknown one counts against what is kept.
                status: RefundStatus::parse(&status).unwrap_or(RefundStatus::Pending),
                requested_at,
            });
        }
    }

    #[derive(sqlx::FromRow)]
    struct Dispute {
        payment_id: Uuid,
        provider_dispute_id: String,
        amount: i64,
        currency: String,
        stage: String,
        status: String,
        provider_status: String,
        reason: Option<String>,
        respond_by: Option<DateTime<Utc>>,
        opened_at: DateTime<Utc>,
    }
    let disputes: Vec<Dispute> = sqlx::query_as(
        "SELECT payment_id, provider_dispute_id, amount, currency, stage, status,
                provider_status, reason, respond_by, opened_at
         FROM payment.dispute WHERE payment_id = ANY($1) ORDER BY opened_at, provider_dispute_id",
    )
    .bind(&ids)
    .fetch_all(conn)
    .await?;
    for dispute in disputes {
        if let Some(row) = rows.get_mut(&dispute.payment_id) {
            row.view.disputes.push(DisputeView {
                id: dispute.provider_dispute_id,
                amount: Money {
                    currency: dispute.currency,
                    amount: dispute.amount,
                },
                stage: DisputeStage::parse(&dispute.stage).unwrap_or(DisputeStage::Dispute),
                status: DisputeStatus::parse(&dispute.status).unwrap_or(DisputeStatus::Open),
                provider_status: dispute.provider_status,
                reason: dispute.reason,
                respond_by: dispute.respond_by,
                opened_at: dispute.opened_at,
            });
        }
    }
    Ok(rows)
}

/// Lock the subscriptions these payments belong to, and `others`, all in order
/// of ID.
pub(crate) async fn lock_owners(
    conn: &mut PgConnection,
    payments: &[Uuid],
    others: &[Uuid],
) -> PaymentResult<()> {
    if HAS_SUBSCRIPTIONS {
        sqlx::query(
            "SELECT 1 FROM payment.subscription WHERE id = ANY($2) OR id IN (
                 SELECT subscription_id FROM payment.subscription_payment
                 WHERE payment_id = ANY($1))
             ORDER BY id FOR NO KEY UPDATE",
        )
        .bind(payments)
        .bind(others)
        .execute(conn)
        .await?;
    }
    Ok(())
}

/// When this transaction started, by the database's clock.
pub(crate) async fn now(conn: &mut PgConnection) -> PaymentResult<DateTime<Utc>> {
    Ok(sqlx::query_scalar("SELECT now()").fetch_one(conn).await?)
}

/// Read one payment without a lock.
pub(crate) async fn find(conn: &mut PgConnection, id: PaymentId) -> PaymentResult<Row> {
    let mut rows = load(conn, [id.0], Lock::No).await?;
    rows.remove(&id.0).ok_or(PaymentError::PaymentUnknown)
}

/// Every payment for these records and purposes, from any account. Those of a
/// subscription are no concern of each other's.
pub(crate) async fn ids_for_records(
    conn: &mut PgConnection,
    records: &[RecordRef],
) -> PaymentResult<HashSet<Uuid>> {
    if records.is_empty() {
        return Ok(HashSet::new());
    }
    let column = |part: fn(&RecordRef) -> &str| records.iter().map(part).collect::<Vec<_>>();
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT p.id FROM payment.payment p
         JOIN unnest($1::text[], $2::text[], $3::text[]) AS r (kind, id, purpose)
             ON p.record_kind = r.kind AND p.record_id = r.id AND p.purpose = r.purpose
         WHERE p.purpose <> 'subscription'",
    )
    .bind(column(RecordRef::kind))
    .bind(column(RecordRef::id))
    .bind(column(RecordRef::purpose))
    .fetch_all(conn)
    .await?;
    Ok(ids.into_iter().collect())
}

/// Write the row, new or changed. Its links, refunds and disputes are written
/// on their own. Those of a payment that gets another person are new to that person,
/// so whoever looks at them sees it.
pub(crate) async fn save(conn: &mut PgConnection, row: &Row) -> PaymentResult<()> {
    let view = &row.view;
    let record = view.record.as_ref();
    let expected = view.expected.as_ref();
    let flags: Vec<String> = view.flags.iter().map(ToString::to_string).collect();
    sqlx::query(
        "WITH gets_person AS (
             SELECT id FROM payment.payment WHERE id = $1 AND person_id IS DISTINCT FROM $8
                 AND $8 IS NOT NULL
         ), refunds AS (
             UPDATE payment.refund SET updated_at = now()
             WHERE payment_id = (SELECT id FROM gets_person)
         ), disputes AS (
             UPDATE payment.dispute SET updated_at = now()
             WHERE payment_id = (SELECT id FROM gets_person)
         )
         INSERT INTO payment.payment AS p
             (id, account_id, source, record_kind, record_id, purpose, asks_again, person_id,
              expected_currency, amount_expected, amount_rule, status, currency, amount_paid,
              amount_credit, amount_discount, amount_credited_back, paid_at, paid_outside,
              uncollectible, attention, asked_at, read_ticket, applied_ticket, applied_read_at,
              version, told_version, merged_into, created_at, erasure_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18,
                 $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30)
         ON CONFLICT (id) DO UPDATE SET
             record_kind = EXCLUDED.record_kind, record_id = EXCLUDED.record_id,
             purpose = EXCLUDED.purpose, person_id = EXCLUDED.person_id,
             expected_currency = EXCLUDED.expected_currency,
             amount_expected = EXCLUDED.amount_expected, amount_rule = EXCLUDED.amount_rule,
             status = EXCLUDED.status, currency = EXCLUDED.currency,
             amount_paid = EXCLUDED.amount_paid, amount_credit = EXCLUDED.amount_credit,
             amount_discount = EXCLUDED.amount_discount,
             amount_credited_back = EXCLUDED.amount_credited_back, paid_at = EXCLUDED.paid_at,
             paid_outside = EXCLUDED.paid_outside, uncollectible = EXCLUDED.uncollectible,
             attention = EXCLUDED.attention,
             asked_at = EXCLUDED.asked_at, read_ticket = EXCLUDED.read_ticket,
             applied_ticket = EXCLUDED.applied_ticket, applied_read_at = EXCLUDED.applied_read_at,
             version = EXCLUDED.version, told_version = EXCLUDED.told_version,
             merged_into = EXCLUDED.merged_into, erasure_id = EXCLUDED.erasure_id,
             updated_at = now()",
    )
    .bind(view.id)
    .bind(row.account_id)
    .bind(row.source.as_str())
    .bind(record.map(RecordRef::kind))
    .bind(record.map(RecordRef::id))
    .bind(if row.is_subscriptions {
        SUBSCRIPTION
    } else {
        record.map_or("main", RecordRef::purpose)
    })
    .bind(row.asks_again)
    .bind(view.person)
    .bind(expected.map(ExpectedAmount::currency))
    .bind(expected.map(ExpectedAmount::amount))
    .bind(expected.map(|expected| expected.rule.as_str()))
    .bind(view.status.as_str())
    .bind(view.paid.as_ref().map(|paid| &paid.currency))
    .bind(view.paid.as_ref().map_or(0, |paid| paid.amount))
    .bind(view.credit)
    .bind(view.discount)
    .bind(view.credited_back)
    .bind(view.paid_at)
    .bind(view.paid_outside)
    .bind(view.uncollectible)
    .bind(flags)
    .bind(row.asked_at)
    .bind(row.read_ticket)
    .bind(row.applied_ticket)
    .bind(row.applied_read_at)
    .bind(row.version)
    .bind(row.told_version)
    .bind(row.merged_into)
    .bind(row.created_at)
    .bind(row.erasure)
    .execute(conn)
    .await?;
    Ok(())
}

/// Link an object to a payment, moving it from the one that has it.
///
/// False means that someone else linked it first, so what was decided is out of
/// date.
pub(crate) async fn link(
    conn: &mut PgConnection,
    row: &Row,
    object: &StripeObject,
    from: Option<Uuid>,
) -> PaymentResult<bool> {
    let query = if let Some(from) = from {
        sqlx::query(
            "UPDATE payment.payment_object SET payment_id = $4, updated_at = now()
             WHERE account_id = $1 AND object_id = $2 AND kind = $3 AND payment_id = $5",
        )
        .bind(row.account_id)
        .bind(&object.id)
        .bind(object.kind.as_str())
        .bind(row.view.id)
        .bind(from)
    } else {
        sqlx::query(
            "INSERT INTO payment.payment_object (account_id, object_id, kind, payment_id)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(row.account_id)
        .bind(&object.id)
        .bind(object.kind.as_str())
        .bind(row.view.id)
    };
    Ok(query.execute(conn).await?.rows_affected() == 1)
}

/// Which payment each of these objects is linked to.
pub(crate) async fn links(
    conn: &mut PgConnection,
    account: Uuid,
    objects: &[String],
) -> PaymentResult<std::collections::HashMap<String, Uuid>> {
    let links: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT object_id, payment_id FROM payment.payment_object
         WHERE account_id = $1 AND object_id = ANY($2)",
    )
    .bind(account)
    .bind(objects)
    .fetch_all(conn)
    .await?;
    Ok(links.into_iter().collect())
}

/// Write a payment's refunds and disputes, moving any that another payment has.
/// `updated_at` is when one last changed, not when it was last read.
pub(crate) async fn save_given_back(conn: &mut PgConnection, row: &Row) -> PaymentResult<()> {
    for refund in &row.view.refunds {
        sqlx::query(
            "INSERT INTO payment.refund AS r
                 (id, account_id, payment_id, provider_refund_id, amount, currency, status,
                  requested_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (account_id, provider_refund_id) DO UPDATE SET
                 payment_id = EXCLUDED.payment_id, amount = EXCLUDED.amount,
                 currency = EXCLUDED.currency, status = EXCLUDED.status,
                 updated_at = CASE WHEN (r.payment_id, r.amount, r.currency, r.status)
                     IS DISTINCT FROM (EXCLUDED.payment_id, EXCLUDED.amount, EXCLUDED.currency,
                         EXCLUDED.status) THEN now() ELSE r.updated_at END",
        )
        .bind(Uuid::now_v7())
        .bind(row.account_id)
        .bind(row.view.id)
        .bind(&refund.id)
        .bind(refund.amount.amount)
        .bind(&refund.amount.currency)
        .bind(refund.status.as_str())
        .bind(refund.requested_at)
        .execute(&mut *conn)
        .await?;
    }
    for dispute in &row.view.disputes {
        sqlx::query(
            "INSERT INTO payment.dispute AS d
                 (id, account_id, payment_id, provider_dispute_id, amount, currency, stage, status,
                  provider_status, reason, respond_by, opened_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             ON CONFLICT (account_id, provider_dispute_id) DO UPDATE SET
                 payment_id = EXCLUDED.payment_id, amount = EXCLUDED.amount,
                 currency = EXCLUDED.currency, stage = EXCLUDED.stage, status = EXCLUDED.status,
                 provider_status = EXCLUDED.provider_status, reason = EXCLUDED.reason,
                 respond_by = EXCLUDED.respond_by,
                 updated_at = CASE WHEN (d.payment_id, d.amount, d.currency, d.stage, d.status,
                         d.provider_status, d.reason, d.respond_by)
                     IS DISTINCT FROM (EXCLUDED.payment_id, EXCLUDED.amount, EXCLUDED.currency,
                         EXCLUDED.stage, EXCLUDED.status, EXCLUDED.provider_status,
                         EXCLUDED.reason, EXCLUDED.respond_by)
                     THEN now() ELSE d.updated_at END",
        )
        .bind(Uuid::now_v7())
        .bind(row.account_id)
        .bind(row.view.id)
        .bind(&dispute.id)
        .bind(dispute.amount.amount)
        .bind(&dispute.amount.currency)
        .bind(dispute.stage.as_str())
        .bind(dispute.status.as_str())
        .bind(&dispute.provider_status)
        .bind(&dispute.reason)
        .bind(dispute.respond_by)
        .bind(dispute.opened_at)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}
