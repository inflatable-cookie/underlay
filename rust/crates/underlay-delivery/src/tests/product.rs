//! An invented product and provider for the delivery tests.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use tokio::sync::Notify;
use underlay_email::{
    AccountCheck, AdapterSupport, DeliveryOutcome, EmailAdapter, EmailAddress, EmailContent,
    MailStream, MailStreams, MessageLookup, OutgoingEmail, ProviderEvent, ProviderStops,
};
use underlay_jobs::postgres::JobRepository;
use underlay_jobs::{JobRegistry, JobRunner, ShutdownController};
use underlay_testing::TestDatabase;
use uuid::Uuid;

use super::consent::publish;
use super::database::{database, insert, PREVIOUS};
use super::{canonical, held};
use crate::{
    Channel, Check, ClickSettings, Delivery, DeliveryAlert, DeliveryError, DeliveryProduct,
    DeliveryResult, EventKind, HashKeys, MessageChange, MessageLinks, MessageRef, Purpose,
    PurposeList, PurposeRule, PurposeShape, QuietHours, RestoreNumber, SendSettings, StopCheck,
    Template, Throttle, UnsubscribeSettings, DELIVERY_LIFT_SQL, DELIVERY_LIST_SQL,
    DELIVERY_RETENTION_SQL, DELIVERY_SOURCE_SQL, DELIVERY_TABLES_SQL, DELIVERY_TOTALS_SQL,
};

/// Accounts for the delivery fixtures.
const PEOPLE: &str = "
    INSERT INTO auth.users (id, email)
    VALUES ('00000000-0000-0000-0000-0000000000a1', 'ann@example.com'),
           ('00000000-0000-0000-0000-0000000000b0', 'bo@example.com');";

/// Where the links in optional mail go.
pub(super) const LINK: &str = "https://acme.example/unsubscribe/";

/// Where click links start, and where the one in every campaign leads.
pub(super) const CLICK: &str = "https://acme.example/c/";
pub(super) const SHOP: &str = "https://acme.example/shop?from=news&item=1";

pub(super) const ANN: Uuid = Uuid::from_u128(0xa1);
pub(super) const BO: Uuid = Uuid::from_u128(0xb0);

pub(super) struct Acme {
    pub(super) list: PurposeList,
    pub(super) fails: AtomicBool,
    /// The purpose or the address whose screen is broken.
    pub(super) fails_for: Mutex<Option<&'static str>>,
    /// Why nothing is wanted any more.
    pub(super) unwanted: Mutex<Option<&'static str>>,
    pub(super) no_template: AtomicBool,
    /// The limits on every message.
    pub(super) quiet: Mutex<Option<QuietHours>>,
    pub(super) throttle: Mutex<Option<Throttle>>,
    /// Where the product says that everyone's mail goes now.
    pub(super) moves_to: Mutex<Option<&'static str>>,
    /// How long the product takes to answer.
    pub(super) slow: Mutex<Duration>,
    /// What every message says.
    pub(super) says: Mutex<String>,
    pub(super) changes: Mutex<Vec<MessageChange>>,
    pub(super) alerts: Mutex<Vec<DeliveryAlert>>,
}

impl Acme {
    pub(super) fn new() -> Self {
        Self {
            list: purposes(1),
            fails: AtomicBool::new(false),
            fails_for: Mutex::default(),
            unwanted: Mutex::default(),
            no_template: AtomicBool::new(false),
            quiet: Mutex::default(),
            throttle: Mutex::default(),
            moves_to: Mutex::default(),
            slow: Mutex::default(),
            says: Mutex::new("Thank you".into()),
            changes: Mutex::default(),
            alerts: Mutex::default(),
        }
    }
}

/// Offers may go to the app too, and changes to a class go nowhere else.
pub(super) fn app_purposes(version: u32, offers: &[Channel]) -> PurposeList {
    let offers = PurposeShape::optional(PurposeRule::NeedsConsent, offers);
    app_purposes_with(version, offers)
}

pub(super) fn app_purposes_with(version: u32, offers: PurposeShape) -> PurposeList {
    let email = PurposeShape::optional(PurposeRule::NeedsConsent, &[Channel::Email]);
    PurposeList::new(
        version,
        vec![
            Purpose::new("sign_in", PurposeShape::service(&[Channel::Email])),
            Purpose::new("newsletter", email).asking_with("news"),
            Purpose::new("offers", offers).asking_with("offers"),
            Purpose::new("class_changed", PurposeShape::service(&[Channel::InApp])),
        ],
    )
    .lifting_with("all")
}

pub(super) async fn app_bench() -> Bench {
    let mut acme = Acme::new();
    acme.list = app_purposes(1, &[Channel::Email, Channel::InApp]);
    bench_with(acme).await
}

pub(super) fn purposes(version: u32) -> PurposeList {
    let optional = PurposeShape::optional(PurposeRule::NeedsConsent, &[Channel::Email]);
    PurposeList::new(
        version,
        vec![
            Purpose::new("sign_in", PurposeShape::service(&[Channel::Email])),
            Purpose::new("newsletter", optional.clone()).asking_with("news"),
            Purpose::new("offers", optional).asking_with("offers"),
        ],
    )
    .lifting_with("all")
}

#[async_trait]
impl DeliveryProduct for Acme {
    fn purposes(&self) -> PurposeList {
        self.list.clone()
    }

    fn has_template(&self, template: &Template) -> bool {
        #[cfg(feature = "accounts")]
        let notice = crate::SavedNotice::read(template).is_some();
        #[cfg(not(feature = "accounts"))]
        let notice = false;
        (template.key == "receipt" || notice) && !self.no_template.load(Ordering::Relaxed)
    }

    async fn render(
        &self,
        message: &MessageRef,
        links: &MessageLinks<'_>,
    ) -> DeliveryResult<EmailContent> {
        let template = message.template.as_ref().expect("a code is never rendered");
        #[cfg(feature = "accounts")]
        if let Some(notice) = crate::SavedNotice::read(template) {
            return super::accounts::words(&notice);
        }
        let mut says = self.says.lock().unwrap().clone();
        assert_ne!(says, "panic", "no template for ann@example.com");
        // One template, broken for some of the people it goes to.
        let is_for = |list: &str| {
            let to = message.address.as_ref().map(|to| to.email.as_str());
            let list = template.inputs[list].as_array();
            to.is_some_and(|to| list.is_some_and(|list| list.iter().any(|one| one == to)))
        };
        if is_for("broken") {
            return Err(DeliveryError::product("the template is broken"));
        }
        if let Some(stop) = links.unsubscribe() {
            let shop = links.click(SHOP)?;
            says = format!("{says}\n{shop}\n{stop}");
            if is_for("no_link") {
                let content = EmailContent::new("News", says).map_err(DeliveryError::product)?;
                return Ok(content.with_html("<p>News</p>"));
            }
            if is_for("no_text_link") {
                let content = EmailContent::new("News", "News").map_err(DeliveryError::product)?;
                return Ok(content.with_html(says));
            }
        }
        EmailContent::new("Receipt", says).map_err(DeliveryError::product)
    }

    async fn check(&self, conn: &mut PgConnection, message: &MessageRef) -> DeliveryResult<Check> {
        let slow = *self.slow.lock().unwrap();
        tokio::time::sleep(slow).await;
        let answer = self.wanted(conn, message).await?;
        Ok(self.limited(answer))
    }

    async fn changed(&self, _: &mut PgConnection, change: &MessageChange) -> DeliveryResult<()> {
        let broken = *self.fails_for.lock().unwrap();
        if self.fails.load(Ordering::Relaxed)
            || broken.is_some_and(|broken| {
                let to = change.address.as_ref().map(|to| to.email.as_str());
                broken == change.purpose || Some(broken) == to
            })
        {
            return Err(DeliveryError::product("the campaign screen is broken"));
        }
        let says = self.says.lock().unwrap().clone();
        assert_ne!(says, "panic", "no such message");
        self.changes.lock().unwrap().push(change.clone());
        Ok(())
    }

    fn alert(&self, alert: &DeliveryAlert) {
        self.alerts.lock().unwrap().push(alert.clone());
    }
}

impl Acme {
    async fn wanted(&self, conn: &mut PgConnection, message: &MessageRef) -> DeliveryResult<Check> {
        if let Some(reason) = *self.unwanted.lock().unwrap() {
            return Ok(Check::skip(reason));
        }
        if message.channel == Channel::InApp {
            return Ok(Check::show());
        }
        if let Some(to) = *self.moves_to.lock().unwrap() {
            return Ok(Check::send(address(to)));
        }
        if let Some(address) = &message.address {
            return Ok(Check::send(address.clone()));
        }
        let email: Option<String> =
            sqlx::query_scalar("SELECT email FROM auth.users WHERE id = $1")
                .bind(message.person_id)
                .fetch_optional(conn)
                .await?;
        Ok(match email {
            Some(email) => Check::send(address(&email)),
            None => Check::skip("no_account"),
        })
    }

    fn limited(&self, mut check: Check) -> Check {
        if let Some(hours) = self.quiet.lock().unwrap().clone() {
            check = check.quiet(hours);
        }
        if let Some(throttle) = self.throttle.lock().unwrap().clone() {
            check = check.throttle(throttle);
        }
        check
    }

    pub(super) fn limit(&self, throttle: impl Into<Option<Throttle>>) {
        *self.throttle.lock().unwrap() = throttle.into();
    }
}

/// What the provider does with one call.
pub(super) enum Act {
    Say(DeliveryOutcome),
    /// Take the message, then keep the caller waiting until told to answer.
    Hold(Arc<Notify>, DeliveryOutcome),
}

/// A provider that follows a script, and accepts everything once it runs out.
#[derive(Default)]
pub(super) struct Provider {
    pub(super) stops: Option<ProviderStops>,
    pub(super) script: Mutex<VecDeque<Act>>,
    /// Every call, with the message, the address and the text.
    pub(super) calls: Mutex<Vec<(Uuid, String, String)>>,
    pub(super) refuses_duplicates: AtomicBool,
    pub(super) finds: AtomicBool,
    pub(super) lookup_panics: AtomicBool,
    /// Looks at the database during a call.
    pub(super) watch: Mutex<Option<PgPool>>,
}

pub(super) fn accepted(id: &str) -> DeliveryOutcome {
    DeliveryOutcome::Accepted {
        provider_message_id: Some(id.into()),
    }
}

impl Provider {
    pub(super) fn will(&self, acts: impl IntoIterator<Item = DeliveryOutcome>) {
        let mut script = self.script.lock().unwrap();
        script.extend(acts.into_iter().map(Act::Say));
    }

    pub(super) fn sent(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl EmailAdapter for Provider {
    fn name(&self) -> &'static str {
        "postmark"
    }
    fn supports(&self) -> AdapterSupport {
        let mut can = AdapterSupport::default();
        can.lookup = self.finds.load(Ordering::Relaxed);
        can.refuses_duplicates_for = self
            .refuses_duplicates
            .load(Ordering::Relaxed)
            .then_some(Duration::from_secs(24 * 60 * 60));
        can
    }
    async fn lookup(&self, id: Uuid) -> MessageLookup {
        assert!(!self.lookup_panics.load(Ordering::Relaxed), "no lookup");
        MessageLookup::Found {
            provider_message_id: format!("found-{id}"),
        }
    }
    async fn deliver(&self, _: &EmailAddress, message: &OutgoingEmail) -> DeliveryOutcome {
        let watch = self.watch.lock().unwrap().clone();
        if let Some(pool) = watch {
            let held: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks l JOIN pg_database d ON d.oid = l.database
                 WHERE l.locktype = 'advisory' AND d.datname = current_database()",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(held, 0, "a call was made under a lock");
        }
        let call = {
            let mut calls = self.calls.lock().unwrap();
            let (to, text) = (message.to().email.clone(), message.text().to_owned());
            calls.push((message.message_id(), to, text));
            calls.len()
        };
        let act = self.script.lock().unwrap().pop_front();
        match act {
            None => accepted(&format!("pm-call-{call}")),
            Some(Act::Say(outcome)) => outcome,
            Some(Act::Hold(until, outcome)) => {
                until.notified().await;
                outcome
            }
        }
    }
    async fn stops_since(&self, _: DateTime<Utc>) -> ProviderStops {
        self.stops.clone().unwrap_or(ProviderStops::NotSupported)
    }
}

pub(super) struct Bench {
    pub(super) db: TestDatabase,
    pub(super) acme: Arc<Acme>,
    pub(super) provider: Arc<Provider>,
    pub(super) delivery: Delivery,
}

pub(super) fn settings(restore: i32) -> SendSettings {
    SendSettings {
        restore: RestoreNumber::new(restore).unwrap(),
        history_days: 30,
        unsubscribe: Some(UnsubscribeSettings::new(vec![b'u'; 32], LINK).unwrap()),
        clicks: Some(ClickSettings::new(vec![b'c'; 32], CLICK).unwrap()),
        shutdown: ShutdownController::new().receiver(),
        delete_guard: None,
    }
}

/// A process with a provider of its own.
pub(super) async fn started(
    pool: &PgPool,
    keys: HashKeys,
    acme: Arc<Acme>,
    stops: ProviderStops,
) -> Result<Delivery, crate::StartError> {
    let provider = Arc::new(Provider {
        stops: Some(stops),
        ..Provider::default()
    });
    started_with(pool, keys, acme, provider, settings(0)).await
}

pub(super) async fn started_with(
    pool: &PgPool,
    keys: HashKeys,
    acme: Arc<Acme>,
    provider: Arc<Provider>,
    settings: SendSettings,
) -> Result<Delivery, crate::StartError> {
    let stream = |from| MailStream::new(provider.clone(), address(from), AccountCheck::NotChecked);
    // A provider that lists its stops has one stream, so that it lists each once.
    let news = provider
        .stops
        .is_none()
        .then(|| stream("news@acme.example"));
    let mail = MailStreams::start(stream("mail@acme.example"), news)
        .await
        .unwrap();
    Delivery::start(pool.clone(), keys, mail.streams, acme, settings).await
}

/// A fresh delivery schema, with accounts to send to.
pub(super) async fn bench() -> Bench {
    bench_with(Acme::new()).await
}

pub(super) async fn bench_with(acme: Acme) -> Bench {
    let bench = fresh(acme, settings(0)).await;
    publish(&bench, "news", 1).await;
    publish(&bench, "offers", 1).await;
    publish(&bench, "all", 1).await;
    bench
}

pub(super) async fn fresh(acme: Acme, how: SendSettings) -> Bench {
    let files: Vec<_> = PREVIOUS
        .into_iter()
        .chain([
            PEOPLE,
            DELIVERY_TABLES_SQL,
            DELIVERY_LIST_SQL,
            DELIVERY_LIFT_SQL,
            DELIVERY_RETENTION_SQL,
            DELIVERY_TOTALS_SQL,
            DELIVERY_SOURCE_SQL,
        ])
        .collect();
    let db = database(&files).await;
    let (acme, provider) = (Arc::new(acme), Arc::new(Provider::default()));
    let delivery = started_with(db.pool(), held(None), acme.clone(), provider.clone(), how)
        .await
        .unwrap();
    Bench {
        db,
        acme,
        provider,
        delivery,
    }
}

impl Bench {
    /// Another process of the same product, with the same provider.
    pub(super) async fn process(&self, restore: i32) -> Delivery {
        started_with(
            self.pool(),
            held(None),
            self.acme.clone(),
            self.provider.clone(),
            settings(restore),
        )
        .await
        .unwrap()
    }

    /// Run every job that is due, as a worker would.
    pub(super) async fn work(&self) {
        self.work_as(&self.delivery).await;
    }

    pub(super) async fn work_as(&self, delivery: &Delivery) {
        let mut registry = JobRegistry::new();
        delivery.register_jobs(&mut registry);
        let store = JobRepository::new(self.pool().clone());
        let runner = JobRunner::new(store, registry);
        while runner.run_once().await.unwrap() {}
    }

    /// Let every wait and lease run out, but not the messages themselves.
    pub(super) async fn later(&self) {
        self.run(
            "UPDATE platform.job SET scheduled_for = now() WHERE scheduled_for IS NOT NULL;
             UPDATE delivery.message SET not_before = now() WHERE not_before IS NOT NULL;
             UPDATE delivery.message SET created_at = created_at - interval '2 minutes';
             UPDATE delivery.marker SET set_at = set_at - interval '2 minutes'
             WHERE name LIKE 'paused:%';
             UPDATE delivery.attempt SET lease_until = now() - interval '1 second'
             WHERE outcome IS NULL",
        )
        .await;
    }

    pub(super) fn pool(&self) -> &PgPool {
        self.db.pool()
    }

    /// The database's clock. Stops and answers are dated by it, so a test that
    /// compares them with a time of its own must ask it, not this machine.
    pub(super) async fn now(&self) -> DateTime<Utc> {
        sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// Nothing the previous build owns may change. Then drop the database.
    pub(super) async fn done(self) {
        assert_eq!(self.count("auth.users").await, 2);
        self.db.cleanup().await.unwrap();
    }

    pub(super) async fn count(&self, from: &str) -> i64 {
        let sql = format!("SELECT count(*) FROM {from}");
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// Every row of a table as JSON, in ID order.
    pub(super) async fn rows(&self, table: &str) -> Vec<Value> {
        let sql = format!("SELECT to_jsonb(t) FROM delivery.{table} t ORDER BY id");
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_all(self.pool())
            .await
            .unwrap()
    }

    pub(super) async fn run(&self, sql: &'static str) {
        sqlx::raw_sql(sql).execute(self.pool()).await.expect(sql);
    }

    pub(super) async fn check(&self, person: Option<Uuid>, to: &str, purpose: &str) -> StopCheck {
        let who = match person {
            Some(person) => crate::Recipient::person(person, Some(address(to))),
            None => crate::Recipient::contact(address(to)),
        };
        let mut tx = self.pool().begin().await.unwrap();
        let check = self.delivery.check_stops(&mut tx, &who, purpose).await;
        tx.commit().await.unwrap();
        check.unwrap()
    }

    /// Add a message with one open or finished attempt, as a sender would leave it.
    pub(super) async fn message(
        &self,
        person: Option<Uuid>,
        to: &str,
        purpose: &str,
        status: &str,
    ) -> Uuid {
        let id = Uuid::now_v7();
        let hash = held(None).address_hashes(&canonical(to)).remove(0);
        let hash = format!("\\x{}", hex(hash.hash()));
        let service = purpose == "sign_in";
        let mut conn = self.pool().acquire().await.unwrap();
        insert(
            &mut conn,
            "message",
            &json!({
                "id": id, "dedupe_hash": format!("\\x{}", hex(id.as_bytes())),
                "dedupe_key_id": "dedupe-1", "channel": "email",
                "kind": if service { "service" } else { "optional" }, "purpose": purpose,
                "inputs": { "name": "Ann" }, "person_id": person, "address": to,
                "address_hash": hash, "address_key_id": "address-1",
                "expires_at": "2099-01-01T00:00:00Z", "status": status,
                "status_at": "2026-01-01T00:00:00Z",
            }),
        )
        .await
        .unwrap();
        let open = status == "sending";
        insert(
            &mut conn,
            "attempt",
            &json!({
                "id": Uuid::now_v7(), "message_id": id, "number": 1, "provider": "postmark",
                "stream": "outbound", "address": to, "address_hash": hash,
                "address_key_id": "address-1", "content_hash": "\\x01",
                "content_key_id": "event-1", "started_at": "2026-01-01T00:00:00Z",
                "lease_until": "2026-01-01T00:01:00Z",
                "finished_at": (!open).then_some("2026-01-01T00:00:01Z"),
                "outcome": (!open).then_some("accepted"),
                "provider_message_id": (!open).then(|| format!("pm-{id}")),
            }),
        )
        .await
        .unwrap();
        id
    }

    pub(super) async fn status(&self, message: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM delivery.message WHERE id = $1")
            .bind(message)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn address(address: &str) -> EmailAddress {
    EmailAddress::new(address).unwrap()
}

/// An event whose key and content are both `key`.
pub(super) fn event(kind: EventKind, key: &str, message: Option<Uuid>, to: &str) -> ProviderEvent {
    ProviderEvent::new("postmark", kind, key, key)
        .with_message_id(message)
        .with_recipient(Some(address(to)))
}

/// Run one call in its own committed transaction.
macro_rules! committed {
    ($bench:expr, |$conn:ident| $call:expr) => {{
        let mut tx = $bench.pool().begin().await.unwrap();
        let $conn = &mut *tx;
        let result = $call.await;
        match &result {
            Ok(_) => tx.commit().await.unwrap(),
            Err(_) => tx.rollback().await.unwrap(),
        }
        result
    }};
}
pub(super) use committed;
