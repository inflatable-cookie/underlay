//! Subscription rows, and what Stripe says about each. They are read, applied,
//! told and moved by the code that does it for payments. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#subscription-paymentsubscription).

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use sqlx::types::Json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::event::is_plain_id;
use crate::locks;
use crate::objects::Session;
use crate::picture::{Known, Picture};
use crate::rows::{known, Lock, Row, Rows};
use crate::settings::AccountName;
use crate::view::{
    ExpectedAmount, RecordRef, StripeObject, SubscriptionId, SubscriptionItem, SubscriptionLink,
    SubscriptionView, SUBSCRIPTION,
};
use crate::words::{
    AmountRule, Attention, BillingReason, CollectionMethod, PaymentSource, PaymentStatus,
    SubscriptionStatus,
};

/// Stored among the flags, and shown as a fact of its own.
const EARLIER_UNPAID: &str = "earlier_unpaid";

/// A subscription row. Its latest payment is a row of its own.
#[derive(Debug, Clone)]
pub(crate) struct SubscriptionRow {
    pub account_id: Uuid,
    pub source: PaymentSource,
    pub erasure: Option<Uuid>,
    /// As Stripe sent it, for one we do not know.
    pub word: String,
    pub latest: Option<Uuid>,
    pub asked_at: Option<DateTime<Utc>>,
    pub read_ticket: i64,
    pub applied_ticket: i64,
    pub applied_read_at: Option<DateTime<Utc>>,
    pub version: i64,
    pub told_version: i64,
    pub created_at: DateTime<Utc>,
    /// Without its latest payment.
    pub view: SubscriptionView,
}

pub(crate) type SubscriptionRows = BTreeMap<Uuid, SubscriptionRow>;

impl SubscriptionRow {
    pub(crate) fn new(
        account_id: Uuid,
        account: AccountName,
        source: PaymentSource,
        created_at: DateTime<Utc>,
    ) -> Self {
        let mut row = Self {
            account_id,
            source,
            erasure: None,
            word: String::new(),
            latest: None,
            asked_at: None,
            read_ticket: 0,
            applied_ticket: 0,
            applied_read_at: None,
            version: 0,
            told_version: 0,
            created_at,
            view: SubscriptionView {
                id: SubscriptionId(Uuid::now_v7()),
                account,
                provider_id: None,
                record: None,
                person: None,
                status: SubscriptionStatus::Expected,
                items: Vec::new(),
                collection_method: None,
                latest_payment: None,
                earlier_unpaid: false,
                cancel_at: None,
                ended_at: None,
                flags: Vec::new(),
            },
        };
        row.set_status(SubscriptionStatus::Expected);
        row
    }

    pub(crate) fn set_status(&mut self, status: SubscriptionStatus) {
        self.view.status = status;
        status.as_str().clone_into(&mut self.word);
    }

    /// Could it still charge someone? What a product believes of an import proves
    /// nothing until we have asked Stripe.
    pub(crate) fn is_live(&self) -> bool {
        let is_unread = self.source == PaymentSource::Import
            && self.applied_ticket == 0
            && self.view.ended_at.is_none();
        is_unread || !self.view.status.is_final()
    }

    /// Could someone already be able to start it? A held account may have
    /// forgotten the ask, so its callers check that first.
    pub(crate) fn is_asked_for(&self) -> bool {
        self.asked_at.is_some()
            || self.view.provider_id.is_some()
            || self.view.status != SubscriptionStatus::Expected
    }

    /// What the product is told about, beside the latest payment.
    fn told_facts(&self) -> (SubscriptionView, Option<Uuid>) {
        let mut view = self.view.clone();
        view.flags.retain(|flag| !flag.is_from_telling());
        (view, self.latest)
    }

    pub(crate) fn set_flag(&mut self, flag: Attention, on: bool) {
        self.view.flags.retain(|known| *known != flag);
        if on {
            self.view.flags.push(flag);
        }
    }

    /// Is this news to the product, who knows `old`? A change to the latest
    /// payment is a change to the subscription.
    pub(crate) fn is_news(&self, old: Option<&Self>, before: &Rows, now: &Rows) -> bool {
        let version = |rows: &Rows| Some(rows.get(&self.latest?)?.version);
        old.is_none_or(|old| {
            old.told_facts() != self.told_facts()
                || version(before) != version(now)
                || (old.version == 0 && old.source == PaymentSource::Import)
        })
    }

    pub(crate) fn whole_view(&self, latest: Option<&Row>) -> SubscriptionView {
        SubscriptionView {
            latest_payment: latest.map(|row| row.view.clone()),
            ..self.view.clone()
        }
    }

    /// Give a payment of this subscription its record and person.
    pub(crate) fn lend(&self, payment: &mut Row) {
        payment.view.record = self.view.record.clone().map(|record| RecordRef {
            purpose: SUBSCRIPTION.to_owned(),
            ..record
        });
        if payment.erasure.is_none() {
            payment.erasure = self.erasure;
            payment.view.person = self.view.person;
        }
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
    person_id: Option<Uuid>,
    erasure_id: Option<Uuid>,
    provider_subscription_id: Option<String>,
    status: String,
    collection_method: Option<String>,
    latest_payment_id: Option<Uuid>,
    items: Json<Vec<SubscriptionItem>>,
    cancel_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
    attention: Vec<String>,
    asked_at: Option<DateTime<Utc>>,
    read_ticket: i64,
    applied_ticket: i64,
    applied_read_at: Option<DateTime<Utc>>,
    version: i64,
    told_version: i64,
    created_at: DateTime<Utc>,
}

impl Columns {
    fn into_row(self) -> PaymentResult<SubscriptionRow> {
        let record = self.record_kind.zip(self.record_id);
        Ok(SubscriptionRow {
            account_id: self.account_id,
            source: known(PaymentSource::parse(&self.source))?,
            erasure: self.erasure_id,
            latest: self.latest_payment_id,
            asked_at: self.asked_at,
            read_ticket: self.read_ticket,
            applied_ticket: self.applied_ticket,
            applied_read_at: self.applied_read_at,
            version: self.version,
            told_version: self.told_version,
            created_at: self.created_at,
            view: SubscriptionView {
                id: SubscriptionId(self.id),
                account: AccountName::stored(self.account),
                provider_id: self.provider_subscription_id,
                record: record.map(|(kind, id)| RecordRef {
                    kind,
                    id,
                    purpose: self.purpose,
                }),
                person: self.person_id,
                status: SubscriptionStatus::parse(&self.status)
                    .unwrap_or(SubscriptionStatus::Unknown),
                items: self.items.0,
                collection_method: self
                    .collection_method
                    .and_then(|word| CollectionMethod::parse(&word)),
                latest_payment: None,
                earlier_unpaid: self.attention.iter().any(|flag| flag == EARLIER_UNPAID),
                cancel_at: self.cancel_at,
                ended_at: self.ended_at,
                flags: (self.attention.iter())
                    .filter_map(|flag| Attention::parse(flag))
                    .collect(),
            },
            word: self.status,
        })
    }
}

/// Read these subscriptions. Missing ones are left out. Locks are taken in order
/// of ID.
pub(crate) async fn load(
    conn: &mut PgConnection,
    ids: impl IntoIterator<Item = Uuid>,
    lock: Lock,
) -> PaymentResult<SubscriptionRows> {
    let ids: Vec<Uuid> = ids.into_iter().collect();
    if ids.is_empty() {
        return Ok(SubscriptionRows::new());
    }
    let columns: Vec<Columns> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT s.*, a.name AS account
         FROM payment.subscription s JOIN payment.account a ON a.id = s.account_id
         WHERE s.id = ANY($1) ORDER BY s.id {}",
        match lock {
            Lock::Yes => "FOR NO KEY UPDATE OF s",
            Lock::No => "",
        }
    )))
    .bind(&ids)
    .fetch_all(conn)
    .await?;
    let rows = columns.into_iter().map(|columns| {
        let id = columns.id;
        columns.into_row().map(|row| (id, row))
    });
    rows.collect()
}

/// Lock one subscription and its record.
pub(crate) async fn lock_one(
    conn: &mut PgConnection,
    id: SubscriptionId,
) -> PaymentResult<SubscriptionRow> {
    let mut looked = load(conn, [id.0], Lock::No).await?;
    let looked = (looked.remove(&id.0)).ok_or(PaymentError::SubscriptionUnknown)?;
    locks::records(conn, &looked.view.record).await?;
    let row = load(conn, [id.0], Lock::Yes).await?.remove(&id.0);
    let row = row.ok_or(PaymentError::SubscriptionUnknown)?;
    if row.view.record != looked.view.record {
        // Matched just now. The caller holds the wrong record's lock.
        return Err(PaymentError::Busy);
    }
    Ok(row)
}

/// Write the row, new or changed. [`PaymentError::Busy`] if another row was
/// made for the same one at Stripe just now.
pub(crate) async fn save(conn: &mut PgConnection, row: &SubscriptionRow) -> PaymentResult<()> {
    let view = &row.view;
    let record = view.record.as_ref();
    let mut flags: Vec<String> = view.flags.iter().map(ToString::to_string).collect();
    flags.extend(view.earlier_unpaid.then(|| EARLIER_UNPAID.to_owned()));
    let saved = sqlx::query(
        "INSERT INTO payment.subscription
             (id, account_id, source, record_kind, record_id, purpose, person_id, erasure_id,
              provider_subscription_id, status, collection_method, latest_payment_id, items,
              cancel_at, ended_at, attention, asked_at, read_ticket, applied_ticket,
              applied_read_at, version, told_version, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18,
                 $19, $20, $21, $22, $23)
         ON CONFLICT (id) DO UPDATE SET
             record_kind = EXCLUDED.record_kind, record_id = EXCLUDED.record_id,
             purpose = EXCLUDED.purpose, person_id = EXCLUDED.person_id,
             erasure_id = EXCLUDED.erasure_id,
             provider_subscription_id = EXCLUDED.provider_subscription_id,
             status = EXCLUDED.status, collection_method = EXCLUDED.collection_method,
             latest_payment_id = EXCLUDED.latest_payment_id, items = EXCLUDED.items,
             cancel_at = EXCLUDED.cancel_at, ended_at = EXCLUDED.ended_at,
             attention = EXCLUDED.attention, asked_at = EXCLUDED.asked_at,
             read_ticket = EXCLUDED.read_ticket, applied_ticket = EXCLUDED.applied_ticket,
             applied_read_at = EXCLUDED.applied_read_at, version = EXCLUDED.version,
             told_version = EXCLUDED.told_version, updated_at = now()",
    )
    .bind(view.id)
    .bind(row.account_id)
    .bind(row.source.as_str())
    .bind(record.map(RecordRef::kind))
    .bind(record.map(RecordRef::id))
    .bind(record.map_or("main", RecordRef::purpose))
    .bind(view.person)
    .bind(row.erasure)
    .bind(&view.provider_id)
    .bind(&row.word)
    .bind(view.collection_method.map(CollectionMethod::as_str))
    .bind(row.latest)
    .bind(Json(&view.items))
    .bind(view.cancel_at)
    .bind(view.ended_at)
    .bind(flags)
    .bind(row.asked_at)
    .bind(row.read_ticket)
    .bind(row.applied_ticket)
    .bind(row.applied_read_at)
    .bind(row.version)
    .bind(row.told_version)
    .bind(row.created_at)
    .execute(conn)
    .await;
    match saved {
        Err(sqlx::Error::Database(error))
            if error.constraint() == Some("subscription_provider_idx") =>
        {
            Err(PaymentError::Busy)
        }
        saved => Ok(saved.map(drop)?),
    }
}

/// Which subscription each of these payments is for.
pub(crate) async fn links_of(
    conn: &mut PgConnection,
    payments: &[Uuid],
) -> PaymentResult<Vec<(Uuid, SubscriptionLink)>> {
    type Link = (
        Uuid,
        Uuid,
        Option<DateTime<Utc>>,
        Option<DateTime<Utc>>,
        String,
    );
    let links: Vec<Link> = sqlx::query_as(
        "SELECT payment_id, subscription_id, period_start, period_end, reason
         FROM payment.subscription_payment WHERE payment_id = ANY($1)",
    )
    .bind(payments)
    .fetch_all(conn)
    .await?;
    let links = links.into_iter().map(|(payment, id, start, end, reason)| {
        let link = SubscriptionLink {
            id: SubscriptionId(id),
            period_start: start,
            period_end: end,
            reason: known(BillingReason::parse(&reason))?,
        };
        Ok((payment, link))
    });
    links.collect()
}

pub(crate) async fn save_link(conn: &mut PgConnection, row: &Row) -> PaymentResult<()> {
    let Some(link) = &row.link else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO payment.subscription_payment
             (account_id, payment_id, subscription_id, period_start, period_end, reason)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (account_id, payment_id) DO UPDATE SET
             subscription_id = EXCLUDED.subscription_id, period_start = EXCLUDED.period_start,
             period_end = EXCLUDED.period_end, reason = EXCLUDED.reason, updated_at = now()",
    )
    .bind(row.account_id)
    .bind(row.view.id)
    .bind(link.id)
    .bind(link.period_start)
    .bind(link.period_end)
    .bind(link.reason.as_str())
    .execute(conn)
    .await?;
    Ok(())
}

/// The row each subscription in a picture has. `None` means that it needs one.
///
/// It belongs to the row that has it, then to the one it names, or that its
/// checkout names, if we asked for that and nothing else has come of it.
pub(crate) fn homes(picture: &Picture, known: &Known) -> BTreeMap<String, Option<Uuid>> {
    let mut read: Vec<_> = picture.subscriptions.iter().collect();
    // Of two made for one ask, one that is not over comes first.
    read.sort_by_key(|(_, read)| {
        SubscriptionStatus::parse(&read.status).is_some_and(SubscriptionStatus::is_final)
    });
    let mut taken = HashSet::new();
    let homes = read.into_iter().map(|(id, _)| {
        let home = known.subscriptions.get(id).copied().or_else(|| {
            let mut names = picture.subscription_names(id);
            names.find(|name| known.unmade.contains(name) && taken.insert(*name))
        });
        (id.clone(), home)
    });
    homes.collect()
}

/// Link a payment to the subscription its invoice is for. Unless the product
/// asked for the payment itself, the subscription says whose it is.
pub(crate) fn bill(
    row: &mut Row,
    picture: &Picture,
    objects: &[StripeObject],
    subscriptions: &SubscriptionRows,
) {
    let mut invoices = objects.iter().filter_map(|object| {
        let invoice = &picture.invoices.get(&object.id)?.invoice;
        let id = &invoice.subscription()?.0;
        let mut subscriptions = subscriptions.values();
        let of = subscriptions.find(|row| row.view.provider_id.as_ref() == Some(id))?;
        Some((invoice, of))
    });
    let Some((invoice, of)) = invoices.next() else {
        return;
    };
    let period = invoice.period();
    let link = SubscriptionLink {
        id: of.view.id,
        period_start: period.map(|(start, _)| start),
        period_end: period.map(|(_, end)| end),
        reason: invoice.reason(),
    };
    let expected = ExpectedAmount {
        currency: invoice.currency.0.clone(),
        amount: invoice.asked(),
        rule: AmountRule::Exact,
    };
    row.set_link(link);
    if row.view.record.is_none() || row.is_subscriptions {
        row.is_subscriptions = true;
        row.view.expected = Some(expected);
        of.lend(row);
    }
}

/// Write on `row` what Stripe says. `payments` are those for the time that is
/// paid for now, the latest first.
pub(crate) fn work_out(row: &mut SubscriptionRow, picture: &Picture, payments: &[&Row]) {
    let read = (row.view.provider_id.as_ref()).and_then(|id| picture.subscriptions.get(id));
    let Some(read) = read else {
        // Only its checkout can say anything, or that another row has what it
        // was for: an import can be first.
        let expired = |session: &&Session| session.status == "expired";
        let mut starts = picture.starts_of(row.view.id.0).peekable();
        let is_over = if starts.peek().is_some() {
            starts.all(|session| expired(&session))
        } else {
            picture.has_made(row.view.id.0)
        };
        if row.view.status == SubscriptionStatus::Expected && is_over {
            row.set_status(SubscriptionStatus::NeverStarted);
        }
        return;
    };
    let status = SubscriptionStatus::parse(&read.status)
        // Our own words mean nothing from Stripe.
        .filter(|status| {
            use SubscriptionStatus::{Expected, NeverStarted, Unknown};
            !matches!(status, Expected | NeverStarted | Unknown)
        });
    let undoes = !row.is_live() && status != Some(row.view.status);
    if !undoes {
        row.view.status = status.unwrap_or(SubscriptionStatus::Unknown);
        row.word = match status {
            Some(status) => status.as_str().to_owned(),
            None => unknown_word(&read.status),
        };
        row.view.ended_at = read.ended_at();
    }
    let view = &mut row.view;
    view.items = read.items();
    view.collection_method = (read.collection_method.as_deref()).and_then(CollectionMethod::parse);
    view.cancel_at = read.cancel_at();
    let mut counted = (payments.iter()).filter(|payment| !is_replaced(payment, payments));
    let latest = counted.next();
    // The latest may be for a small change, made after a renewal that failed or
    // was given back. With none, nothing is owed: Stripe has yet to bill, or did
    // so only for a change that it never made.
    view.earlier_unpaid = if latest.is_some() {
        counted.any(|payment| !payment.view.is_kept_in_full())
    } else {
        let bill = read.latest_invoice.as_ref();
        bill.is_some_and(|bill| !picture.invoices.contains_key(&bill.0))
    };
    row.latest = latest.map(|payment| payment.view.id.0);
    row.set_flag(Attention::GoesBackwards, undoes);
    row.set_flag(Attention::UnknownStatus, status.is_none());
}

/// Is this one void, and the same time paid for in another way?
fn is_replaced(void: &Row, payments: &[&Row]) -> bool {
    let period = |row: &Row| {
        let link = row.link.as_ref()?;
        link.period_start.zip(link.period_end)
    };
    let is_change = |row: &Row| {
        let link = row.link.as_ref();
        link.is_some_and(|link| link.reason == BillingReason::Change)
    };
    let replaces = |row: &&Row| {
        row.view.is_kept_in_full()
            && !is_change(row)
            && period(row).is_some()
            && period(row) == period(void)
    };
    void.view.status == PaymentStatus::Ended && payments.iter().any(replaces)
}

/// Stripe's word, unless it is free text or one of ours.
fn unknown_word(word: &str) -> String {
    let is_ours = SubscriptionStatus::parse(word).is_some();
    if is_plain_id(word) && !is_ours {
        word.to_owned()
    } else {
        SubscriptionStatus::Unknown.as_str().to_owned()
    }
}

/// Does the record have another that Stripe has made and that is not over? Then
/// someone may be paying for both.
pub(crate) async fn has_twin(
    conn: &mut PgConnection,
    row: &SubscriptionRow,
) -> PaymentResult<bool> {
    let (Some(record), Some(_), true) = (&row.view.record, &row.view.provider_id, row.is_live())
    else {
        return Ok(false);
    };
    let has_twin = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM payment.subscription
             WHERE record_kind = $1 AND record_id = $2 AND purpose = $3 AND id <> $4
                 AND provider_subscription_id IS NOT NULL
                 AND status NOT IN ('canceled', 'incomplete_expired', 'never_started'))",
    );
    Ok(has_twin
        .bind(record.kind())
        .bind(record.id())
        .bind(record.purpose())
        .bind(row.view.id)
        .fetch_one(conn)
        .await?)
}
