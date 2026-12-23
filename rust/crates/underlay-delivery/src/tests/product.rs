//! An invented product, with the previous build's tables and a stop table of its
//! own beside the new schema.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use underlay_email::{
    AccountCheck, Email, EmailAdapter, EmailAddress, EmailError, EmailResult, MailStream,
    MailStreams, ProviderEvent, ProviderStops, SendResult,
};
use underlay_testing::TestDatabase;
use uuid::Uuid;

use super::database::{database, insert, PREVIOUS};
use super::{canonical, held};
use crate::{
    Channel, Delivery, DeliveryAlert, DeliveryError, DeliveryProduct, DeliveryResult, EventKind,
    HashKeys, MessageChange, Purpose, PurposeList, PurposeRule, PurposeShape, StopAdded, StopCheck,
    DELIVERY_TABLES_SQL,
};

/// Made-up rows from before the new schema existed.
const OLD_DATA: &str = "
    INSERT INTO auth.users (id, email)
    VALUES ('00000000-0000-0000-0000-0000000000a1', 'ann@example.com'),
           ('00000000-0000-0000-0000-0000000000b0', 'bo@example.com');
    CREATE TABLE public.acme_stop (
        id TEXT PRIMARY KEY DEFAULT gen_random_uuid()::text,
        address TEXT NOT NULL, scope TEXT NOT NULL, reason TEXT NOT NULL, person_id UUID,
        stopped_at TIMESTAMPTZ NOT NULL, lifted_at TIMESTAMPTZ);";

pub(super) const ANN: Uuid = Uuid::from_u128(0xa1);
pub(super) const BO: Uuid = Uuid::from_u128(0xb0);

pub(super) struct Acme {
    pub(super) list: PurposeList,
    pub(super) writes_old_table: bool,
    pub(super) fails: AtomicBool,
    /// The old table has one row for each address.
    pub(super) one_row: bool,
    pub(super) changes: Mutex<Vec<MessageChange>>,
    pub(super) alerts: Mutex<Vec<DeliveryAlert>>,
}

impl Acme {
    pub(super) fn new(writes_old_table: bool) -> Self {
        Self {
            list: purposes(1),
            writes_old_table,
            fails: AtomicBool::new(false),
            one_row: false,
            changes: Mutex::default(),
            alerts: Mutex::default(),
        }
    }
}

pub(super) fn purposes(version: u32) -> PurposeList {
    let optional = PurposeShape::optional(PurposeRule::NeedsConsent, &[Channel::Email]);
    PurposeList::new(
        version,
        vec![
            Purpose::new("sign_in", PurposeShape::service(&[Channel::Email])),
            Purpose::new("newsletter", optional.clone()),
            Purpose::new("offers", optional),
        ],
    )
}

#[async_trait]
impl DeliveryProduct for Acme {
    fn purposes(&self) -> PurposeList {
        self.list.clone()
    }

    async fn changed(&self, _: &mut PgConnection, change: &MessageChange) -> DeliveryResult<()> {
        if self.fails.load(Ordering::Relaxed) {
            return Err(DeliveryError::product("the campaign screen is broken"));
        }
        self.changes.lock().unwrap().push(change.clone());
        Ok(())
    }

    async fn stop_added(
        &self,
        conn: &mut PgConnection,
        stop: &StopAdded,
    ) -> DeliveryResult<Option<String>> {
        let Some(address) = stop.address.as_ref().filter(|_| self.writes_old_table) else {
            return Ok(None);
        };
        Ok(Some(
            sqlx::query_scalar(
                "INSERT INTO public.acme_stop (id, address, scope, reason, person_id, stopped_at)
                 VALUES (coalesce($1, gen_random_uuid()::text), $2, $3, $4, $5, $6)
                 ON CONFLICT (id) DO UPDATE SET stopped_at = excluded.stopped_at
                 RETURNING id",
            )
            .bind(
                stop.old_key
                    .clone()
                    .or(self.one_row.then(|| address.email.clone())),
            )
            .bind(&address.email)
            .bind(stop.scope.to_string())
            .bind(stop.reason.as_str())
            .bind(stop.person_id)
            .bind(stop.stopped_at)
            .fetch_one(conn)
            .await?,
        ))
    }

    fn alert(&self, alert: &DeliveryAlert) {
        self.alerts.lock().unwrap().push(alert.clone());
    }
}

/// A provider that sends nothing and lists the stops it is given.
struct Provider(ProviderStops);

#[async_trait]
impl EmailAdapter for Provider {
    async fn send(&self, _: &Email) -> EmailResult<SendResult> {
        Err(EmailError::Rejected("sends nothing".into()))
    }
    fn name(&self) -> &'static str {
        "postmark"
    }
    async fn stops_since(&self, _: DateTime<Utc>) -> ProviderStops {
        self.0.clone()
    }
}

pub(super) struct Bench {
    pub(super) db: TestDatabase,
    pub(super) acme: Arc<Acme>,
    pub(super) delivery: Delivery,
}

pub(super) async fn started(
    pool: &PgPool,
    keys: HashKeys,
    acme: Arc<Acme>,
    stops: ProviderStops,
) -> Result<Delivery, crate::StartError> {
    let from = address("mail@acme.example");
    let stream = MailStream::new(Arc::new(Provider(stops)), from, AccountCheck::NotChecked);
    let mail = MailStreams::start(stream, None).await.unwrap();
    Delivery::start(pool.clone(), keys, mail.streams, acme).await
}

/// The previous build's data, then the new schema, then a started process.
pub(super) async fn bench() -> Bench {
    bench_with(Acme::new(false)).await
}

pub(super) async fn bench_with(acme: Acme) -> Bench {
    let files: Vec<_> = PREVIOUS
        .into_iter()
        .chain([OLD_DATA, DELIVERY_TABLES_SQL])
        .collect();
    let db = database(&files).await;
    let acme = Arc::new(acme);
    let delivery = started(
        db.pool(),
        held(None),
        acme.clone(),
        ProviderStops::NotSupported,
    )
    .await
    .unwrap();
    Bench { db, acme, delivery }
}

impl Bench {
    pub(super) fn pool(&self) -> &PgPool {
        self.db.pool()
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
