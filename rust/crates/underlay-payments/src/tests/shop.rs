//! A small product with orders, to stand in for a real one.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use underlay_jobs::postgres::JobRepository;
use underlay_jobs::{JobRegistry, JobRunner};
use uuid::Uuid;

use super::messages::Post;
use super::objects::{intent, session, with};
use super::{database, main_account, settings, Alerts, PRODUCT_TABLES, TABLES};
use crate::testing::ScriptedStripe;
use crate::{
    Actor, AmountRule, Asked, EventFilter, EventHandler, EventRow, ExpectedAmount, ExpectedPayment,
    HookError, ObjectKind, PaymentChange, PaymentId, PaymentProduct, PaymentSettings, PaymentView,
    Payments, Product, RecordRef, RestoreNumber, Stage, StoredEvent, StripeObject, Told, Why,
};

const SHOP_TABLES: &str = "
    CREATE TABLE product.person (id UUID PRIMARY KEY);
    CREATE TABLE product.orders (
        id TEXT PRIMARY KEY, has_access BOOLEAN NOT NULL DEFAULT FALSE,
        receipts INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE product.told (
        number BIGINT GENERATED ALWAYS AS IDENTITY, payment UUID NOT NULL, why TEXT NOT NULL,
        facts JSONB NOT NULL
    );
    CREATE TABLE product.plan (
        id TEXT PRIMARY KEY, has_access BOOLEAN NOT NULL, opened INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE product.plan_told (
        number BIGINT GENERATED ALWAYS AS IDENTITY, subscription UUID NOT NULL, why TEXT NOT NULL,
        facts JSONB NOT NULL
    );";

pub(super) const JOB_TABLES: [&str; 4] = [
    include_str!("../../../underlay-jobs/migrations/0001_create_job_tables.sql"),
    include_str!("../../../underlay-jobs/migrations/0002_add_job_notify.sql"),
    include_str!("../../../underlay-jobs/migrations/0004_add_job_dead_letters.sql"),
    include_str!("../../../underlay-jobs/migrations/0005_add_shutdown_resolution.sql"),
];

pub(super) const WORKS: u8 = 0;
pub(super) const FAILS: u8 = 1;
pub(super) const PANICS: u8 = 2;
pub(super) const FLAGS: u8 = 3;

/// The product's hook. Access follows what is kept, and the first time an order
/// gets it, a receipt goes out.
#[derive(Default)]
pub(super) struct Hook {
    pub does: AtomicU8,
    pub takes_ms: AtomicU64,
    /// Once set, each call for someone queues them a message.
    pub post: OnceLock<Post>,
}

pub(super) fn has_access(view: &PaymentView) -> bool {
    view.is_settled()
        && match (view.kept(), view.owed()) {
            (Some(kept), Some(owed)) => kept.amount >= owed.amount,
            _ => false,
        }
}

async fn set_access(
    conn: &mut PgConnection,
    order: &str,
    access: bool,
    receipt: bool,
) -> Result<(), HookError> {
    sqlx::query(
        "INSERT INTO product.orders AS o (id, has_access, receipts)
         VALUES ($1, $2, CASE WHEN $2 AND $3 THEN 1 ELSE 0 END)
         ON CONFLICT (id) DO UPDATE SET has_access = $2,
             receipts = o.receipts + CASE WHEN $2 AND $3 AND NOT o.has_access THEN 1 ELSE 0 END",
    )
    .bind(order)
    .bind(access)
    .bind(receipt)
    .execute(conn)
    .await?;
    Ok(())
}

/// `opened` counts how often it went from no access to access.
async fn set_plan(conn: &mut PgConnection, plan: &str, access: bool) -> Result<(), HookError> {
    sqlx::query(
        "INSERT INTO product.plan AS p (id, has_access, opened) VALUES ($1, $2, $2::int)
         ON CONFLICT (id) DO UPDATE SET has_access = $2,
             opened = p.opened + ($2 AND NOT p.has_access)::int",
    )
    .bind(plan)
    .bind(access)
    .execute(conn)
    .await?;
    Ok(())
}

impl Hook {
    async fn answer(&self) -> Result<Told, HookError> {
        let takes = self.takes_ms.load(Ordering::Relaxed);
        tokio::time::sleep(std::time::Duration::from_millis(takes)).await;
        match self.does.load(Ordering::Relaxed) {
            FAILS => Err(HookError::new("stock_unavailable").with_source("zephyrine.LEAK")),
            PANICS => panic!("the hook panicked"),
            FLAGS => Ok(Told::Flag("no_seats")),
            _ => Ok(Told::Done),
        }
    }
}

#[async_trait]
impl PaymentProduct for Hook {
    async fn payment_changed(
        &self,
        conn: &mut PgConnection,
        change: &PaymentChange,
    ) -> Result<Told, HookError> {
        let told: i64 = sqlx::query_scalar(
            "INSERT INTO product.told (payment, why, facts) VALUES ($1, $2, $3) RETURNING number",
        )
        .bind(change.now.id)
        .bind(format!("{:?}", change.why))
        .bind(serde_json::to_value(&change.now).unwrap())
        .fetch_one(&mut *conn)
        .await?;
        let record = change.now.record.as_ref();
        // The subscription's own call says what its payments come to.
        if let Some(record) = record.filter(|record| record.purpose() != "subscription") {
            // Another payment for the order may already give access.
            let others: Vec<PaymentId> = sqlx::query_scalar(
                "SELECT DISTINCT payment FROM product.told
                 WHERE facts->'record'->>'id' = $1 AND payment <> $2",
            )
            .bind(record.id())
            .bind(change.now.id)
            .fetch_all(&mut *conn)
            .await?;
            if others.is_empty() || has_access(&change.now) {
                let receipt = change.why != Why::Restore;
                set_access(conn, record.id(), has_access(&change.now), receipt).await?;
            }
        }
        if let (Some(post), Some(person)) = (self.post.get(), change.now.person) {
            let queued = post.queue(conn, &[person], Some(told)).await;
            queued.map_err(|error| HookError::new("message_not_queued").with_source(error))?;
        }
        self.answer().await
    }

    #[cfg(feature = "subscriptions")]
    async fn subscription_changed(
        &self,
        conn: &mut PgConnection,
        change: &crate::SubscriptionChange,
    ) -> Result<Told, HookError> {
        use crate::SubscriptionStatus::{Active, Trialing};
        let now = &change.now;
        sqlx::query("INSERT INTO product.plan_told (subscription, why, facts) VALUES ($1, $2, $3)")
            .bind(now.id)
            .bind(format!("{:?}", change.why))
            .bind(serde_json::to_value(now).unwrap())
            .execute(&mut *conn)
            .await?;
        if let Some(record) = &now.record {
            let access = matches!(now.status, Active | Trialing) && now.is_paid_up();
            set_plan(conn, record.id(), access).await?;
        }
        self.answer().await
    }

    async fn person_active(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
    ) -> Result<bool, HookError> {
        let sql = "SELECT EXISTS (SELECT 1 FROM product.person WHERE id = $1)";
        Ok(sqlx::query_scalar(sql).bind(person).fetch_one(conn).await?)
    }
}

/// What the product did before. It knows orders by the Stripe IDs it is given,
/// gives access when a checkout is paid, and takes it away on a refund.
#[derive(Default)]
pub(super) struct OldCode {
    pub fails: AtomicU8,
}

#[async_trait]
impl EventHandler for OldCode {
    async fn handle(
        &self,
        conn: &mut PgConnection,
        event: &StoredEvent,
        body: &[u8],
    ) -> Result<(), HookError> {
        if self.fails.load(Ordering::Relaxed) == FAILS {
            return Err(HookError::new("old_code_failed"));
        }
        sqlx::query("INSERT INTO product.fulfilled VALUES ($1, $2)")
            .bind(&event.event_id)
            .bind(&event.kind)
            .execute(&mut *conn)
            .await?;
        let body: Value = serde_json::from_slice(body).unwrap();
        let order = body["data"]["object"]["test_order"]
            .as_str()
            .unwrap_or("o1");
        match event.kind.as_str() {
            "checkout.session.completed" => set_access(conn, order, true, true).await,
            "refund.created" => set_access(conn, order, false, false).await,
            kind if kind.starts_with("customer.subscription.") => {
                let object = &body["data"]["object"];
                let plan = object["test_plan"].as_str().unwrap_or("club");
                set_plan(conn, plan, object["status"] == "active").await
            }
            _ => Ok(()),
        }
    }
}

pub(super) struct Shop {
    pub db: underlay_testing::TestDatabase,
    pub stripe: ScriptedStripe,
    pub alerts: Arc<Alerts>,
    pub hook: Arc<Hook>,
    pub old: Arc<OldCode>,
    pub payments: Payments,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum At {
    Receive,
    Ready,
    /// The hook decides, except about subscriptions.
    Switch,
    /// The same, in the build before subscriptions.
    Step2,
    /// The hook decides everything.
    #[cfg(feature = "subscriptions")]
    All,
}

impl Shop {
    /// A shop that has switched over, with nothing sold yet.
    pub(super) async fn open() -> Self {
        Self::open_at(At::Switch).await
    }

    pub(super) async fn open_at(at: At) -> Self {
        let mut files = vec![PRODUCT_TABLES, SHOP_TABLES, TABLES];
        files.extend(JOB_TABLES);
        let db = database(&files).await;
        let stripe = ScriptedStripe::start().await;
        let alerts = Arc::new(Alerts::default());
        let (hook, old) = (Arc::new(Hook::default()), Arc::new(OldCode::default()));
        let payments = Payments::start(
            db.pool().clone(),
            settings_at(&stripe, at, &hook, &old),
            alerts.clone(),
        )
        .await
        .unwrap();
        let shop = Self {
            db,
            stripe,
            alerts,
            hook,
            old,
            payments,
        };
        shop.run_jobs().await;
        shop.alerts.take();
        shop
    }

    pub(super) fn settings_at(&self, at: At) -> PaymentSettings {
        settings_at(&self.stripe, at, &self.hook, &self.old)
    }

    /// Stop this build and start another on the same database.
    pub(super) async fn restart(&mut self, at: At) {
        self.restart_with(self.settings_at(at)).await;
    }

    pub(super) async fn restart_with(&mut self, settings: PaymentSettings) {
        let alerts = self.alerts.clone();
        self.payments = Payments::start(self.db.pool().clone(), settings, alerts)
            .await
            .unwrap();
    }

    pub(super) fn pool(&self) -> &PgPool {
        self.db.pool()
    }

    pub(super) async fn sql(&self, sql: &'static str) -> u64 {
        let done = sqlx::query(sql).execute(self.pool()).await.unwrap();
        done.rows_affected()
    }

    /// Something happened to `object`: Stripe has it, and sends an event.
    pub(super) async fn happen(&self, kind: &str, object: Value) -> u16 {
        self.stripe.put(object.clone());
        self.send(kind, object).await
    }

    /// Send an event about an object, whatever Stripe has now.
    pub(super) async fn send(&self, kind: &str, object: Value) -> u16 {
        let body = self.stripe.make_event(kind, object);
        self.deliver(&body).await
    }

    pub(super) async fn deliver(&self, body: &[u8]) -> u16 {
        let signature = self.stripe.signer().sign(body);
        self.payments
            .receive_with(&main_account(), &signature, body, self.old.as_ref())
            .await
            .map_or_else(|error| error.http_status(), |()| 200)
    }

    pub(super) fn runner(&self) -> JobRunner<JobRepository> {
        let mut registry = JobRegistry::new();
        self.payments.register_jobs(&mut registry);
        JobRunner::new(JobRepository::new(self.pool().clone()), registry)
    }

    /// Run every job that is due.
    pub(super) async fn run_jobs(&self) {
        let runner = self.runner();
        while runner.run_once().await.unwrap() {}
    }

    /// Let every wait pass, then run what is due.
    pub(super) async fn run_later(&self) {
        self.sql(
            "UPDATE payment.provider_event SET next_attempt_at = now()
                  WHERE next_attempt_at > now()",
        )
        .await;
        self.sql(
            "UPDATE platform.job SET scheduled_for = now()
                  WHERE status = 'pending' AND scheduled_for > now()",
        )
        .await;
        self.run_jobs().await;
    }

    pub(super) async fn sweep(&self) {
        self.payments.sweep().await.unwrap();
        self.run_jobs().await;
    }

    pub(super) async fn expect(&self, order: &str) -> PaymentId {
        self.try_expect(expected(order, 5000)).await.unwrap()
    }

    pub(super) async fn try_expect(&self, new: ExpectedPayment) -> crate::PaymentResult<PaymentId> {
        let mut tx = self.pool().begin().await.unwrap();
        let id = self.payments.expect(&mut tx, new).await?;
        tx.commit().await.unwrap();
        Ok(id)
    }

    /// An order with an open checkout, as the product makes one.
    pub(super) async fn checkout(&self, order: &str, session_id: &str) -> PaymentId {
        let id = self.expect(order).await;
        self.payments.may_ask(id).await.unwrap();
        self.stripe.put(session(session_id, Some(&id.to_string())));
        self.attach(id, ObjectKind::CheckoutSession, session_id)
            .await
            .unwrap();
        self.run_jobs().await;
        id
    }

    pub(super) async fn attach(
        &self,
        id: PaymentId,
        kind: ObjectKind,
        object: &str,
    ) -> crate::PaymentResult<()> {
        let mut tx = self.pool().begin().await.unwrap();
        let object = StripeObject::new(kind, object).unwrap();
        self.payments
            .attach(&mut tx, id, &main_account(), object)
            .await?;
        tx.commit().await.unwrap();
        Ok(())
    }

    /// The customer pays in full.
    pub(super) async fn pay(&self, id: PaymentId, session_id: &str, intent_id: &str) {
        self.stripe.put(intent(intent_id, "succeeded", 5000));
        let paid = paid_session(session_id, &id, intent_id);
        assert_eq!(self.happen("checkout.session.completed", paid).await, 200);
        self.run_jobs().await;
    }

    pub(super) async fn view(&self, id: PaymentId) -> PaymentView {
        let mut tx = self.pool().begin().await.unwrap();
        let mut views = self.payments.lock_payments(&mut tx, &[id]).await.unwrap();
        views.remove(0)
    }

    pub(super) async fn all(&self) -> Vec<PaymentView> {
        let filter = crate::PaymentFilter::default();
        let page = self.payments.list_payments(&filter, 200, 0).await.unwrap();
        assert_eq!(page.total, page.payments.len() as u64);
        page.payments
    }

    /// `(why, facts)` of each call of the hook that was kept, oldest first.
    pub(super) async fn told(&self) -> Vec<(String, Value)> {
        sqlx::query_as("SELECT why, facts FROM product.told ORDER BY number")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }

    /// `(has_access, receipts)`.
    pub(super) async fn order(&self, id: &str) -> (bool, i32) {
        sqlx::query_as("SELECT has_access, receipts FROM product.orders WHERE id = $1")
            .bind(id)
            .fetch_optional(self.pool())
            .await
            .unwrap()
            .unwrap_or_default()
    }

    /// `(has_access, opened)`.
    pub(super) async fn plan(&self, id: &str) -> (bool, i32) {
        sqlx::query_as("SELECT has_access, opened FROM product.plan WHERE id = $1")
            .bind(id)
            .fetch_optional(self.pool())
            .await
            .unwrap()
            .unwrap_or_default()
    }

    pub(super) async fn events(&self) -> Vec<EventRow> {
        let filter = EventFilter::default();
        let page = self.payments.list_events(&filter, 200, 0).await.unwrap();
        page.events
    }

    /// Every event is applied, and our rows include it.
    pub(super) async fn assert_settled(&self) {
        for event in self.events().await {
            assert!(
                event.status == "applied" && event.settled_at.is_some(),
                "{event:?}"
            );
        }
    }

    pub(super) async fn find_asked(&self, id: PaymentId) -> Asked {
        self.payments.find_asked(id).await.unwrap()
    }

    pub(super) async fn new_person(&self) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO product.person VALUES ($1)")
            .bind(id)
            .execute(self.pool())
            .await
            .unwrap();
        id
    }

    pub(super) async fn close(self) {
        self.db.cleanup().await.unwrap();
    }
}

fn settings_at(
    stripe: &ScriptedStripe,
    at: At,
    hook: &Arc<Hook>,
    old: &Arc<OldCode>,
) -> PaymentSettings {
    let product = Product {
        hook: hook.clone(),
        old_handler: old.clone(),
        old_subscriptions: matches!(at, At::Receive | At::Ready | At::Switch | At::Step2),
    };
    PaymentSettings {
        stage: match at {
            At::Receive => Stage::Receive,
            At::Ready => Stage::Ready(product),
            _ => Stage::Switch(product),
        },
        is_previous_build: at == At::Step2,
        ..settings(vec![stripe.settings(main_account())])
    }
}

pub(super) fn restored(mut settings: PaymentSettings) -> PaymentSettings {
    settings.restore_number = RestoreNumber::new(settings.restore_number.get() + 1).unwrap();
    settings
}

pub(super) fn gbp(amount: i64, rule: AmountRule) -> ExpectedAmount {
    ExpectedAmount::new("gbp", amount, rule).unwrap()
}

pub(super) fn order(id: &str) -> RecordRef {
    RecordRef::new("order", id).unwrap()
}

pub(super) fn expected(id: &str, amount: i64) -> ExpectedPayment {
    ExpectedPayment {
        account: main_account(),
        record: order(id),
        amount: gbp(amount, AmountRule::Exact),
        person: None,
        asks_again: false,
    }
}

pub(super) fn paid_session(id: &str, payment: &PaymentId, intent: &str) -> Value {
    with(
        session(id, Some(&payment.to_string())),
        json!({ "status": "complete", "payment_status": "paid", "payment_intent": intent }),
    )
}

pub(super) fn staff() -> Actor {
    Actor::Staff(Uuid::nil())
}

pub(super) fn flags(view: &PaymentView) -> Vec<String> {
    let mut flags: Vec<_> = view.flags.iter().map(ToString::to_string).collect();
    flags.sort();
    flags
}

pub(super) fn kept(view: &PaymentView) -> i64 {
    view.kept().map_or(-1, |kept| kept.amount)
}
