//! Asking Stripe for whatever never reached us, and holding the account while
//! something may be missing. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#catch-up).
//!
//! Everything it finds is stored as an event, so the same jobs read it, try it
//! again and tell staff if they cannot. A run is a chain of short jobs that
//! give way to live events, and a slow Stripe holds up none of them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as Span, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::alerts::PaymentProblem;
use crate::error::{PaymentError, PaymentResult};
use crate::event::{is_ours, kinds_we_apply, EventFacts};
use crate::objects::{Carrier, Metadata};
use crate::receive::{self, EventId};
use crate::rows::{self, known, HAS_SUBSCRIPTIONS};
use crate::settings::AccountName;
use crate::start::BEGIN;
use crate::stripe::Page;
use crate::view::PaymentId;
#[cfg(feature = "subscriptions")]
use crate::view::SubscriptionId;
use crate::words::{EventSource, ObjectKind};
use crate::{hold, jobs, locks, LiveAccount, Payments};

/// How long one job reads for before it gives way to others.
pub(crate) const SLICE: Duration = Duration::from_secs(20);
/// Stripe takes at most this many kinds in one list.
const KINDS: usize = 20;
/// Stripe keeps events for 30 days. A run reaches an hour further back than its
/// marker, and this leaves another to spare.
const EVENTS_REACH_HOURS: i64 = 29 * 24 + 1;
/// Our own rows are read this many at a time.
const ROWS: i64 = 500;

/// What catch-up found that nobody has dealt with yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeftOver {
    /// Everything at Stripe up to then is stored.
    pub caught_up_to: DateTime<Utc>,
    /// False after each start, until a catch-up finishes.
    pub is_caught_up: bool,
    /// Events that are not read yet, or that could not be.
    pub events: Vec<EventId>,
    /// Payments whose row was lost. Match each, or close its checkout at Stripe.
    pub payments: Vec<PaymentId>,
    /// Subscriptions whose row was lost.
    #[cfg(feature = "subscriptions")]
    pub subscriptions: Vec<SubscriptionId>,
}

/// One list to read to its last page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum List {
    /// Events of these kinds.
    Events(Vec<String>),
    Checkouts,
    Invoices,
    Intents,
    Subscriptions,
    /// The rest are read only when Stripe may have dropped events.
    Refunds,
    Disputes,
    OurPayments,
    OurSubscriptions,
}

/// A run, as far as it has got. It travels with its jobs, and the marker moves
/// only when the last of them is done.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Run {
    /// The marker when it began.
    marker: DateTime<Utc>,
    until: DateTime<Utc>,
    /// The marker was old, so the account was held.
    began_old: bool,
    is_restore: bool,
    is_gap: bool,
    said_missed: bool,
    left: Vec<List>,
    /// The last object read of the first list left.
    after: Option<String>,
    /// Cutoffs so catch-up does not bring back what clean-up removed.
    #[serde(default)]
    events_before: Option<DateTime<Utc>>,
    #[serde(default)]
    ignored_before: Option<DateTime<Utc>>,
    #[serde(default)]
    payments_before: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CatchUpJob {
    pub account: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
}

/// Does a missing one hold the account?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holds {
    No,
    /// If it is over an hour old, or the marker was.
    IfOld,
    Yes,
}

struct News {
    facts: EventFacts,
    holds: Holds,
}

impl Run {
    fn source(&self) -> EventSource {
        if self.is_restore {
            EventSource::Restore
        } else {
            EventSource::CatchUp
        }
    }

    fn lists(is_gap: bool) -> Vec<List> {
        let kinds: Vec<String> = kinds_we_apply().map(str::to_owned).collect();
        let events = kinds.chunks(KINDS).map(|kinds| List::Events(kinds.into()));
        let mut lists: Vec<List> = events.collect();
        lists.extend([List::Checkouts, List::Invoices, List::Intents]);
        if is_gap {
            lists.extend([List::Refunds, List::Disputes, List::OurPayments]);
        }
        if HAS_SUBSCRIPTIONS {
            lists.push(List::Subscriptions);
            if is_gap {
                lists.push(List::OurSubscriptions);
            }
        }
        lists
    }

    /// Both ends are whole seconds and included, as Stripe's times are.
    fn window(&self) -> String {
        let from = (self.marker - Span::hours(1)).timestamp();
        let until = self.until.timestamp();
        format!("created[gte]={from}&created[lte]={until}")
    }

    /// An event of our own, to have an object read. The same one is stored once,
    /// or once for each gap.
    fn unseen(&self, kind: &str, object: String, at: DateTime<Utc>, holds: Holds) -> News {
        let id = if self.is_gap {
            format!("gap_{}_{object}", self.marker.timestamp())
        } else {
            format!("unseen_{object}")
        };
        let facts = EventFacts {
            id,
            kind: format!("{kind}.unseen"),
            live: true,
            account: None,
            object_id: Some(object),
            occurred_at: at,
        };
        News { facts, holds }
    }
}

impl Payments {
    /// What catch-up found and nobody has dealt with yet. After a restore, clear
    /// it before [`lift_hold`](Self::lift_hold).
    ///
    /// # Errors
    ///
    /// Settings do not name the account, or the database did not answer.
    pub async fn left_over(&self, account: &AccountName) -> PaymentResult<LeftOver> {
        let live = self.account(account)?;
        let mut conn = self.inner.pool.acquire().await?;
        let caught_up_to =
            sqlx::query_scalar("SELECT caught_up_to FROM payment.account WHERE id = $1")
                .bind(live.id)
                .fetch_one(&mut *conn)
                .await?;
        let is_caught_up = !self.hold(&mut conn, live.id).await?.is_behind;
        #[cfg(feature = "subscriptions")]
        let subscriptions = lost_rows(&mut conn, "subscription", live.id, None).await?;
        let payments = lost_rows(&mut conn, "payment", live.id, None).await?;
        let payments = payments.into_iter().map(|(id, _)| PaymentId(id)).collect();
        Ok(LeftOver {
            caught_up_to,
            is_caught_up,
            events: unread(&mut conn, live.id, None, None).await?,
            payments,
            #[cfg(feature = "subscriptions")]
            subscriptions: (subscriptions.into_iter())
                .map(|(id, _)| SubscriptionId(id))
                .collect(),
        })
    }

    /// Do one job's worth of a run.
    pub(crate) async fn run_catch_up(&self, job: CatchUpJob, slice: Duration) -> PaymentResult<()> {
        let Ok((account, live)) = self.account_by_id(job.account) else {
            // Settings no longer name it.
            return Ok(());
        };
        let result = self.catch_up(account, live, job.run, slice).await;
        if let Err(error) = &result {
            if matches!(error, PaymentError::KeyRefused)
                && live.watch().read_refused(Instant::now())
            {
                self.alert(account, PaymentProblem::ReadRefused);
            }
            let is_late: bool = sqlx::query_scalar(
                "SELECT caught_up_to < now() - interval '2 hours' FROM payment.account
                 WHERE id = $1",
            )
            .bind(live.id)
            .fetch_one(&self.inner.pool)
            .await?;
            if is_late && live.watch().late(Instant::now()) {
                self.alert(account, PaymentProblem::CatchUpLate);
            }
        }
        result
    }

    async fn catch_up(
        &self,
        account: &AccountName,
        live: &LiveAccount,
        run: Option<Run>,
        slice: Duration,
    ) -> PaymentResult<()> {
        self.confirm(live).await?;
        let mut run = match run {
            Some(run) => run,
            None => self.begin_run(account, live).await?,
        };
        let began = Instant::now();
        while let Some(list) = run.left.first().cloned() {
            run.after = self.read_page(account, live, &mut run, &list).await?;
            if run.after.is_none() {
                run.left.remove(0);
            }
            if !run.left.is_empty() && began.elapsed() >= slice {
                let mut conn = self.inner.pool.acquire().await?;
                return jobs::queue_catch_up(&mut conn, live.id, Some(run)).await;
            }
        }
        self.end_run(live, &run).await
    }

    async fn begin_run(&self, account: &AccountName, live: &LiveAccount) -> PaymentResult<Run> {
        let mut conn = self.inner.pool.acquire().await?;
        let (marker, until): (DateTime<Utc>, DateTime<Utc>) =
            sqlx::query_as("SELECT caught_up_to, now() FROM payment.account WHERE id = $1")
                .bind(live.id)
                .fetch_one(&mut *conn)
                .await?;
        let hold = self.hold(&mut conn, live.id).await?;
        let removed = self.removed_before(&mut conn, live.id, until).await?;
        let is_gap = until - marker > Span::hours(EVENTS_REACH_HOURS);
        if is_gap && live.watch().long_gap(Instant::now()) {
            self.alert(account, PaymentProblem::LongGap);
        }
        Ok(Run {
            marker,
            until,
            began_old: hold.is_behind,
            is_restore: hold.restored,
            is_gap,
            said_missed: false,
            left: Run::lists(is_gap),
            after: None,
            events_before: Some(removed.applied_events),
            ignored_before: Some(removed.ignored_events),
            payments_before: removed.payments,
        })
    }

    /// Read one page and store what is new on it. Gives back where the next one
    /// starts.
    async fn read_page(
        &self,
        account: &AccountName,
        live: &LiveAccount,
        run: &mut Run,
        list: &List,
    ) -> PaymentResult<Option<String>> {
        let after = run.after.as_deref();
        let window = run.window();
        let (path, kind) = match list {
            List::Events(kinds) => {
                let kinds: String = kinds
                    .iter()
                    .map(|kind| format!("types[]={kind}&"))
                    .collect();
                let filter = format!("{kinds}{window}");
                let page: Page<EventFacts> =
                    live.stripe.one_page("/v1/events", &filter, after).await?;
                let next = page.next();
                let is_live = live.mode == crate::Mode::Live;
                for facts in &page.data {
                    if facts.live != is_live {
                        return Err(PaymentError::WrongMode);
                    }
                    if (facts.account.as_ref()).is_some_and(|id| *id != live.provider_account_id) {
                        return Err(PaymentError::WrongAccount);
                    }
                }
                let kept: Vec<EventFacts> = page
                    .data
                    .into_iter()
                    .filter(|facts| {
                        let before = if is_ours(&facts.kind) {
                            run.events_before
                        } else {
                            run.ignored_before
                        };
                        before.is_none_or(|before| facts.occurred_at >= before)
                    })
                    .collect();
                let mut tx = self.begin_page(live).await?;
                let ids: Vec<String> = kept.iter().map(|facts| facts.id.clone()).collect();
                let gone = self.removed_event_ids(&mut tx, live.id, &ids).await?;
                let news = kept
                    .into_iter()
                    .filter(|facts| !gone.contains(&facts.id))
                    .map(|facts| News {
                        facts,
                        holds: Holds::IfOld,
                    });
                let missed = store(&mut tx, live.id, run, news.collect()).await?;
                tx.commit().await?;
                if missed && !run.said_missed {
                    run.said_missed = true;
                    self.alert(account, PaymentProblem::EventsMissed);
                }
                return Ok(next);
            }
            List::OurPayments | List::OurSubscriptions => {
                let is_payments = *list == List::OurPayments;
                let mut tx = self.begin_page(live).await?;
                let (news, next) = our_rows(&mut tx, live.id, run, is_payments).await?;
                store(&mut tx, live.id, run, news).await?;
                tx.commit().await?;
                return Ok(next);
            }
            List::Checkouts => ("/v1/checkout/sessions", "checkout.session"),
            List::Invoices => ("/v1/invoices", "invoice"),
            List::Intents => ("/v1/payment_intents", "payment_intent"),
            List::Subscriptions => ("/v1/subscriptions", "customer.subscription"),
            List::Refunds => ("/v1/refunds", "refund"),
            List::Disputes => ("/v1/disputes", "charge.dispute"),
        };
        let filter = if *list == List::Subscriptions {
            format!("status=all&{window}")
        } else {
            window
        };
        let page: Page<Carrier> = live.stripe.one_page(path, &filter, after).await?;
        let next = page.next();
        let data: Vec<Carrier> = page
            .data
            .into_iter()
            .filter(|made| {
                run.payments_before
                    .is_none_or(|before| made.created.0 >= before)
            })
            .collect();
        let mut tx = self.begin_page(live).await?;
        let made = if run.is_gap {
            data.into_iter().map(|made| (made, Holds::Yes)).collect()
        } else {
            unknown(&mut tx, live.id, data, *list == List::Subscriptions).await?
        };
        let news = made
            .into_iter()
            .map(|(made, holds)| run.unseen(kind, made.id.0, made.created.0, holds));
        store(&mut tx, live.id, run, news.collect()).await?;
        tx.commit().await?;
        Ok(next)
    }

    async fn begin_page(
        &self,
        live: &LiveAccount,
    ) -> PaymentResult<sqlx::Transaction<'static, sqlx::Postgres>> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        lock_account(&mut tx, live.id).await?;
        Ok(tx)
    }

    /// Every list was read to its end, so the marker can move. In the same
    /// transaction, set or lift the hold that takes over from the old marker.
    async fn end_run(&self, live: &LiveAccount, run: &Run) -> PaymentResult<()> {
        let mut tx = self.begin_page(live).await?;
        let marker: DateTime<Utc> =
            sqlx::query_scalar("SELECT caught_up_to FROM payment.account WHERE id = $1")
                .bind(live.id)
                .fetch_one(&mut *tx)
                .await?;
        if marker < run.marker {
            // An older database was put back while this ran. It may not have what
            // this stored.
            return Err(PaymentError::Busy);
        }
        if run.began_old {
            self.hold_for_what_is_here(&mut tx, live.id, run).await?;
        }
        let held_since: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT held_since FROM payment.account WHERE id = $1")
                .bind(live.id)
                .fetch_one(&mut *tx)
                .await?;
        if self.is_clear(&mut tx, live.id).await? {
            if held_since.is_some_and(|since| since <= run.until) {
                hold::count_as_asked(&mut tx, live.id).await?;
                sqlx::query(
                    "UPDATE payment.account SET held_since = NULL, held_reason = NULL
                     WHERE id = $1",
                )
                .bind(live.id)
                .execute(&mut *tx)
                .await?;
            } else {
                queue_if_none_waits(&mut tx, live.id).await?;
            }
        }
        sqlx::query(
            "UPDATE payment.account
             SET caught_up_to = greatest(caught_up_to, $2), updated_at = now() WHERE id = $1",
        )
        .bind(live.id)
        .bind(run.until)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The database may be an old one. So an event that arrived just before the
    /// run and is not read yet holds the account as a missing one does, and so
    /// does a lost row found since the marker. What staff accepted by lifting a
    /// hold does not.
    async fn hold_for_what_is_here(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        run: &Run,
    ) -> PaymentResult<()> {
        let lifted: Option<DateTime<Utc>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT max(occurred_at) FROM {} WHERE action = $1 AND resource_id = $2",
            self.inner.audit.quoted()
        )))
        .bind(hold::LIFTED)
        .bind(account)
        .fetch_one(&mut *conn)
        .await?;
        let event: Option<DateTime<Utc>> = sqlx::query_scalar(
            "WITH waiting AS (
                 UPDATE payment.provider_event
                 SET source = CASE source WHEN 'webhook' THEN $2 ELSE source END,
                     updated_at = now()
                 WHERE account_id = $1 AND status = 'received' AND settled_at IS NULL
                     AND received_at > coalesce($3, '-infinity')
                     AND ($4 OR kind NOT LIKE 'customer.subscription.%')
                 RETURNING received_at)
             SELECT min(received_at) FROM waiting",
        )
        .bind(account)
        .bind(run.source().as_str())
        .bind(lifted)
        .bind(HAS_SUBSCRIPTIONS)
        .fetch_one(&mut *conn)
        .await?;
        // A row that an event led to just now is seen here, because this looks
        // after that event was locked.
        let since = lifted.map_or(run.marker, |lifted| lifted.max(run.marker));
        let mut lost = lost_rows(conn, "payment", account, Some(since)).await?;
        if HAS_SUBSCRIPTIONS {
            lost.extend(lost_rows(conn, "subscription", account, Some(since)).await?);
        }
        let lost = lost.into_iter().map(|(_, made)| made).min();
        for (since, reason) in [(event, "missing_event"), (lost, "lost_row")] {
            if let Some(since) = since {
                set_hold(conn, account, since, reason).await?;
            }
        }
        Ok(())
    }

    /// Is there a hold that waits for nothing that is left over? After a restore,
    /// only staff can lift it.
    async fn is_clear(&self, conn: &mut PgConnection, account: Uuid) -> PaymentResult<bool> {
        let since: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT held_since FROM payment.account WHERE id = $1")
                .bind(account)
                .fetch_one(&mut *conn)
                .await?;
        if since.is_none() || self.is_restored(conn, account).await? {
            return Ok(false);
        }
        Ok(unread(conn, account, since, Some(1)).await?.is_empty()
            && lost_rows(conn, "payment", account, since).await?.is_empty()
            && (!HAS_SUBSCRIPTIONS
                || lost_rows(conn, "subscription", account, since)
                    .await?
                    .is_empty()))
    }

    /// Run again as soon as what holds the account is dealt with.
    pub(crate) async fn catch_up_if_clear(&self, account: Uuid) -> PaymentResult<()> {
        let mut conn = self.inner.pool.acquire().await?;
        if self.is_clear(&mut conn, account).await? {
            queue_if_none_waits(&mut conn, account).await?;
        }
        Ok(())
    }

    /// Start the hourly run, or one that a crash lost.
    pub(crate) async fn sweep_catch_up(&self, account: Uuid) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        // Two sweeps can overlap. Only one of them starts a run.
        lock_account(&mut tx, account).await?;
        let is_due: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM payment.account WHERE id = $1 AND retired_at IS NULL
                     AND (caught_up_to < now() - interval '1 hour' OR caught_up_to < $2))
                 AND NOT EXISTS (SELECT 1 FROM platform.job
                     WHERE job_type = $3 AND payload->>'account' = $1::text
                         AND status IN ('pending', 'claimed', 'running'))",
        )
        .bind(account)
        .bind(self.inner.started)
        .bind(jobs::CATCH_UP)
        .fetch_one(&mut *tx)
        .await?;
        if is_due {
            jobs::queue_catch_up(&mut tx, account, None).await?;
            tx.commit().await?;
            return Ok(());
        }
        drop(tx);
        self.catch_up_if_clear(account).await
    }
}

async fn lock_account(conn: &mut PgConnection, account: Uuid) -> PaymentResult<()> {
    sqlx::query("SELECT 1 FROM payment.account WHERE id = $1 FOR NO KEY UPDATE")
        .bind(account)
        .execute(conn)
        .await?;
    Ok(())
}

/// Queue a run at start-up, unless the account was made just now.
pub(crate) async fn queue_at_start(conn: &mut PgConnection, account: Uuid) -> PaymentResult<()> {
    let is_behind: bool =
        sqlx::query_scalar("SELECT caught_up_to < now() FROM payment.account WHERE id = $1")
            .bind(account)
            .fetch_one(&mut *conn)
            .await?;
    if is_behind {
        queue_if_none_waits(conn, account).await?;
    }
    Ok(())
}

/// One that has not begun yet will see everything up to when it does.
async fn queue_if_none_waits(conn: &mut PgConnection, account: Uuid) -> PaymentResult<()> {
    let waits: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM platform.job
             WHERE job_type = $1 AND status = 'pending' AND payload->>'account' = $2
                 AND payload->'run' IS NULL
                 AND (scheduled_for IS NULL OR scheduled_for <= now()))",
    )
    .bind(jobs::CATCH_UP)
    .bind(account.to_string())
    .fetch_one(&mut *conn)
    .await?;
    if !waits {
        jobs::queue_catch_up(conn, account, None).await?;
    }
    Ok(())
}

/// Hold the account from `since`, or from earlier if it already is.
async fn set_hold(
    conn: &mut PgConnection,
    account: Uuid,
    since: DateTime<Utc>,
    reason: &str,
) -> PaymentResult<()> {
    sqlx::query(
        "UPDATE payment.account SET held_since = least(held_since, $2),
             held_reason = coalesce(held_reason, $3), updated_at = now()
         WHERE id = $1",
    )
    .bind(account)
    .bind(since)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

/// Store what we do not have, with its jobs and the hold it sets. True if an
/// event over an hour old was missing.
async fn store(
    conn: &mut PgConnection,
    account: Uuid,
    run: &Run,
    news: Vec<News>,
) -> PaymentResult<bool> {
    let (now, made): (DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
        "SELECT now(), date_trunc('second', created_at) FROM payment.account WHERE id = $1",
    )
    .bind(account)
    .fetch_one(&mut *conn)
    .await?;
    let mut holds = false;
    let mut missed = false;
    for News { facts, holds: how } in news {
        let is_new = receive::insert(conn, account, &facts, run.source(), true).await?;
        // What happened before we knew the account is not missing.
        if !is_new || facts.occurred_at < made {
            continue;
        }
        let is_old = facts.occurred_at < now - Span::hours(1);
        missed |= how == Holds::IfOld && is_old;
        holds |= match how {
            Holds::No => false,
            Holds::IfOld => is_old || run.began_old,
            Holds::Yes => true,
        };
    }
    if holds {
        set_hold(conn, account, now, "missing_event").await?;
    }
    Ok(missed)
}

/// Of what was made at Stripe, what carries our ID and is not linked to its row.
///
/// If the row is there and says that nobody was asked, the ask was forgotten. If
/// there is no row at all, it was lost. Both hold the account.
async fn unknown(
    conn: &mut PgConnection,
    account: Uuid,
    made: Vec<Carrier>,
    are_subscriptions: bool,
) -> PaymentResult<Vec<(Carrier, Holds)>> {
    type Named = (Uuid, Uuid, bool);
    let starts = |made: &Carrier| {
        HAS_SUBSCRIPTIONS && (are_subscriptions || made.mode.as_deref() == Some("subscription"))
    };
    let mut named = Vec::new();
    for made in made {
        let metadata = made.metadata.as_ref();
        let name = if starts(&made) {
            metadata.and_then(Metadata::subscription)
        } else {
            metadata.and_then(Metadata::payment)
        };
        // One that only saves a card takes nothing.
        if let Some(name) = name.filter(|_| made.mode.as_deref() != Some("setup")) {
            named.push((name, made));
        }
    }
    let names: Vec<Uuid> = named.iter().map(|(name, _)| *name).collect();
    let ids: Vec<String> = named.iter().map(|(_, made)| made.id.0.clone()).collect();
    let mut linked: HashSet<String> = rows::links(conn, account, &ids)
        .await?
        .into_keys()
        .collect();
    let mut rows: Vec<Named> = sqlx::query_as(
        "SELECT id, account_id, asked_at IS NULL AND status NOT IN ('paid', 'ended')
         FROM payment.payment WHERE id = ANY($1)",
    )
    .bind(&names)
    .fetch_all(&mut *conn)
    .await?;
    if HAS_SUBSCRIPTIONS {
        let subscriptions: Vec<Named> = sqlx::query_as(
            "SELECT id, account_id, asked_at IS NULL AND status = 'expected'
             FROM payment.subscription WHERE id = ANY($1)",
        )
        .bind(&names)
        .fetch_all(&mut *conn)
        .await?;
        rows.extend(subscriptions);
        let made: Vec<String> = sqlx::query_scalar(
            "SELECT provider_subscription_id FROM payment.subscription
             WHERE account_id = $1 AND provider_subscription_id = ANY($2)",
        )
        .bind(account)
        .bind(&ids)
        .fetch_all(conn)
        .await?;
        linked.extend(made);
    }
    let rows: HashMap<Uuid, (Uuid, bool)> = (rows.into_iter())
        .map(|(id, account, forgotten)| (id, (account, forgotten)))
        .collect();
    let holds = |name: &Uuid, made: &Carrier| {
        if linked.contains(&made.id.0) {
            return None;
        }
        match rows.get(name) {
            None => Some(Holds::Yes),
            // Another account's ID names nobody here.
            Some((of, _)) if *of != account => None,
            Some((_, true)) => Some(Holds::Yes),
            // A subscription's checkout is not linked to its row.
            Some(_) if starts(made) && !are_subscriptions => None,
            Some(_) => Some(Holds::No),
        }
    };
    let found = named.into_iter().filter_map(|(name, made)| {
        let holds = holds(&name, &made)?;
        Some((made, holds))
    });
    Ok(found.collect())
}

/// After a long gap, an event for each of our own rows that could have changed.
async fn our_rows(
    conn: &mut PgConnection,
    account: Uuid,
    run: &Run,
    are_payments: bool,
) -> PaymentResult<(Vec<News>, Option<String>)> {
    let sql = if are_payments {
        "SELECT DISTINCT ON (p.id) p.id, o.kind, o.object_id
         FROM payment.payment p JOIN payment.payment_object o ON o.payment_id = p.id
         WHERE p.account_id = $1 AND p.id > $2
             AND (p.status NOT IN ('paid', 'ended')
                 OR EXISTS (SELECT 1 FROM payment.payment_object i
                     WHERE i.payment_id = p.id AND i.kind = 'invoice')
                 OR EXISTS (SELECT 1 FROM payment.dispute d
                     WHERE d.payment_id = p.id AND d.status <> 'won')
                 OR EXISTS (SELECT 1 FROM payment.refund r WHERE r.payment_id = p.id
                     AND (r.status = 'pending' OR r.requested_at > $3 - interval '60 days')))
         ORDER BY p.id, o.kind, o.object_id LIMIT $4"
    } else {
        "SELECT id, 'subscription', provider_subscription_id FROM payment.subscription
         WHERE account_id = $1 AND id > $2 AND provider_subscription_id IS NOT NULL
             AND status NOT IN ('canceled', 'incomplete_expired', 'never_started')
             AND $3::timestamptz IS NOT NULL
         ORDER BY id LIMIT $4"
    };
    let after = run.after.as_deref().map(str::parse).transpose();
    let after: Option<Uuid> = after.map_err(|_| PaymentError::Invalid("not one of our jobs"))?;
    let found: Vec<(Uuid, String, String)> = sqlx::query_as(sql)
        .bind(account)
        .bind(after.unwrap_or_default())
        .bind(run.marker)
        .bind(ROWS)
        .fetch_all(conn)
        .await?;
    let is_full = i64::try_from(found.len()).is_ok_and(|found| found == ROWS);
    let next = found
        .last()
        .filter(|_| is_full)
        .map(|(id, ..)| id.to_string());
    let mut news = Vec::new();
    for (_, kind, object) in found {
        let kind = if are_payments {
            match known(ObjectKind::parse(&kind))? {
                ObjectKind::CheckoutSession => "checkout.session",
                ObjectKind::Invoice => "invoice",
                ObjectKind::PaymentIntent => "payment_intent",
                ObjectKind::Charge => "charge",
            }
        } else {
            "customer.subscription"
        };
        news.push(run.unseen(kind, object, run.until, Holds::Yes));
    }
    Ok((news, next))
}

/// Events that catch-up added, or that set the hold, and are not settled.
async fn unread(
    conn: &mut PgConnection,
    account: Uuid,
    since: Option<DateTime<Utc>>,
    most: Option<i64>,
) -> PaymentResult<Vec<EventId>> {
    let ids = sqlx::query_scalar(
        "SELECT id FROM payment.provider_event
         WHERE account_id = $1 AND status IN ('received', 'stuck') AND settled_at IS NULL
             AND source <> 'webhook' AND received_at >= coalesce($2, '-infinity')
             AND ($3 OR kind NOT LIKE 'customer.subscription.%')
         ORDER BY received_at, id LIMIT $4",
    );
    let ids = ids
        .bind(account)
        .bind(since)
        .bind(HAS_SUBSCRIPTIONS)
        .bind(most);
    Ok(ids.fetch_all(conn).await?)
}

/// Rows that stand for a lost one, and when each was made. One that is over and
/// took nothing no longer counts.
async fn lost_rows(
    conn: &mut PgConnection,
    table: &str,
    account: Uuid,
    since: Option<DateTime<Utc>>,
) -> PaymentResult<Vec<(Uuid, DateTime<Utc>)>> {
    let took_nothing = if table == "payment" {
        "l.status = 'ended' AND l.amount_paid = 0 AND l.amount_credit = 0"
    } else {
        "l.status IN ('canceled', 'incomplete_expired', 'never_started')
         AND NOT EXISTS (SELECT 1 FROM payment.subscription_payment s
             JOIN payment.payment p ON p.id = s.payment_id
             WHERE s.subscription_id = l.id AND p.amount_paid + p.amount_credit > 0)"
    };
    let sql = format!(
        "SELECT l.id, l.created_at FROM payment.{table} l
         WHERE l.account_id = $1 AND l.attention <> '{{}}' AND 'lost_row' = ANY (l.attention)
             AND l.created_at >= coalesce($2, '-infinity') AND NOT ({took_nothing})
         ORDER BY l.id"
    );
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(sql));
    Ok(rows.bind(account).bind(since).fetch_all(conn).await?)
}
