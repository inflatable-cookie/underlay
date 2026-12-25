//! Acme with all that a deletion touches: accounts, real messages and payments, a customer
//! system elsewhere, notes with files, and code of its own that can fail in every way.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, PgConnection};
use underlay_db::audit::AuditTable;
use underlay_delivery::{
    Check, Delivery, DeliveryProduct, DeliveryResult, HashKey, HashKeys, KeyUse, MessageLinks,
    MessageRef, PurposeList, SendSettings, Template,
};
use underlay_email::{
    AccountCheck, AdapterSupport, EmailAdapter, EmailAddress, EmailContent, MailStream, MailStreams,
};
use underlay_jobs::ShutdownController;
use underlay_payments::testing::ScriptedStripe;
use underlay_payments::{
    AccountName, HookError, KeepSettings, PaymentAlert, PaymentChange, PaymentProduct,
    PaymentSettings, Payments, SubscriptionChange, Told, RECOMMENDED_PAYMENT_DAYS,
};
use uuid::Uuid;

use super::bench::{answers, audit_table, Bench, ANSWERS, BY};
use super::exports::{notes, NOTES};
use super::requests::Desk;
use super::{decided, owned};
use crate::{
    Approval, CanHold, Class, Concern, DeletionProduct, DeletionSettings, Export, Kind, KnownAs,
    LeadsTo, Leaving, Limit, Messages, OnDelete, OutsideId, Part, PartError, PaymentLinks,
    PeopleRule, Privacy, PrivacyResult, Register, RequestKind, RequestState, Table, Warning,
};

const TABLES: &str = "
    CREATE TABLE acme.customer (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID,
        crm_id TEXT NOT NULL);
    CREATE TABLE acme.diary (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID,
        words TEXT, copy TEXT);
    CREATE TABLE acme.visit (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), host_id UUID,
        guest_id UUID, guest_kind TEXT NOT NULL DEFAULT 'member', on_day TEXT, host_says TEXT,
        guest_says TEXT, photo_key TEXT, remark TEXT);
    CREATE TABLE acme.left_us (person_id UUID, address TEXT);
    CREATE TABLE acme.member (person_id UUID PRIMARY KEY, left_at TIMESTAMPTZ);";

/// What one call does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Does {
    Works,
    Fails,
    Hangs,
    Panics,
    /// It does what it was asked, and the answer is lost.
    LosesAnswers,
}

/// What became of a warning.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mail {
    Sent,
    Queued,
    /// It was accepted, and came back.
    Bounced,
    /// The app has nowhere to send it.
    Nobody,
    /// The app gives an ID that is no message's.
    MadeUp,
    /// Each ID comes twice.
    Twice,
}

type Work = Pin<Box<dyn Future<Output = ()> + Send>>;

pub(super) struct Acme {
    does: Mutex<BTreeMap<&'static str, Does>>,
    calls: Mutex<Vec<&'static str>>,
    /// What someone else does during a call, once.
    meanwhile: Mutex<BTreeMap<&'static str, Work>>,
    /// IDs that the system elsewhere never accepts.
    pub(super) bad_ids: Mutex<BTreeSet<String>>,
    pub(super) mail: Mutex<Mail>,
    pub(super) warned: Mutex<Vec<Vec<String>>>,
    pub(super) replaced: Mutex<Vec<String>>,
    pub(super) concerns: Mutex<Vec<Concern>>,
    /// The customers that the system elsewhere has.
    pub(super) crm: Mutex<BTreeSet<String>>,
    /// Who could still be charged, until someone cancels it.
    pub(super) subscribed: Mutex<BTreeSet<Uuid>>,
}

impl Acme {
    fn new() -> Self {
        Self {
            does: Mutex::default(),
            calls: Mutex::default(),
            meanwhile: Mutex::default(),
            bad_ids: Mutex::default(),
            mail: Mutex::new(Mail::Sent),
            warned: Mutex::default(),
            replaced: Mutex::default(),
            concerns: Mutex::default(),
            crm: Mutex::default(),
            subscribed: Mutex::default(),
        }
    }

    pub(super) fn does(&self, call: &'static str, does: Does) {
        self.does.lock().unwrap().insert(call, does);
    }

    pub(super) fn meanwhile(
        &self,
        call: &'static str,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        self.meanwhile.lock().unwrap().insert(call, Box::pin(work));
    }

    /// Every call since the last time this was asked.
    pub(super) fn calls(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    /// Note the call. True if it is to work, and then to lose the answer.
    async fn called(&self, call: &'static str) -> Result<bool, PartError> {
        self.calls.lock().unwrap().push(call);
        let work = self.meanwhile.lock().unwrap().remove(call);
        if let Some(work) = work {
            work.await;
        }
        let does = self.does.lock().unwrap().get(call).copied();
        match does.unwrap_or(Does::Works) {
            Does::Works => Ok(false),
            Does::LosesAnswers => Ok(true),
            Does::Fails => Err(PartError::Failed("acme_failed")),
            Does::Panics => panic!("Acme's own code, about ann@example.com"),
            Does::Hangs => std::future::pending().await,
        }
    }

    async fn call<T>(&self, call: &'static str, work: impl FnOnce() -> T) -> Result<T, PartError> {
        let loses = self.called(call).await?;
        let done = work();
        match loses {
            true => std::future::pending().await,
            false => Ok(done),
        }
    }
}

/// Acme's own part. Its customers elsewhere, and a diary whose text is stored twice.
struct Own(Arc<Acme>);

#[async_trait]
impl Part for Own {
    fn classes(&self) -> Vec<&'static str> {
        vec!["acme.crm", "acme.diary"]
    }

    async fn concerns(&self, _: &mut PgConnection, _: &Leaving) -> Result<Vec<Concern>, PartError> {
        self.0
            .call("concerns", || self.0.concerns.lock().unwrap().clone())
            .await
    }

    async fn prepare(&self, who: &Leaving) -> Result<(), PartError> {
        let cancel = || {
            if let Some(person) = who.person {
                self.0.subscribed.lock().unwrap().remove(&person);
            }
        };
        self.0.call("prepare", cancel).await
    }

    async fn ready(&self, _: &mut PgConnection, who: &Leaving) -> Result<(), PartError> {
        self.0.called("ready").await?;
        let subscribed = self.0.subscribed.lock().unwrap();
        match who
            .person
            .is_some_and(|person| subscribed.contains(&person))
        {
            true => Err(PartError::StillCharging),
            false => Ok(()),
        }
    }

    async fn stop(
        &self,
        conn: &mut PgConnection,
        who: &Leaving,
    ) -> Result<Vec<OutsideId>, PartError> {
        self.0.called("stop").await?;
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT crm_id FROM acme.customer WHERE person_id = $1")
                .bind(who.person)
                .fetch_all(conn)
                .await?;
        let class = "acme.crm";
        Ok(ids.into_iter().map(|id| OutsideId { class, id }).collect())
    }

    async fn clear(
        &self,
        conn: &mut PgConnection,
        _: &str,
        who: &Leaving,
    ) -> Result<BTreeMap<String, i64>, PartError> {
        self.0.called("clear").await?;
        let cleared = sqlx::query(
            "UPDATE acme.diary SET words = NULL, copy = NULL, person_id = NULL
             WHERE person_id = $1",
        );
        let cleared = cleared.bind(who.person).execute(conn).await?;
        let rows = cleared.rows_affected() as i64;
        Ok(BTreeMap::from([("acme.diary".to_owned(), rows)]))
    }

    async fn clear_outside(&self, class: &str, id: &str) -> Result<(), PartError> {
        assert_eq!(class, "acme.crm");
        if self.0.bad_ids.lock().unwrap().contains(id) {
            return Err(PartError::Failed("bad_id"));
        }
        let gone = || {
            self.0.crm.lock().unwrap().remove(id);
        };
        self.0.call("clear_outside", gone).await
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

struct Product(Arc<Acme>);

#[async_trait]
impl DeletionProduct for Product {
    async fn warn(&self, conn: &mut PgConnection, warning: Warning) -> Result<Vec<Uuid>, BoxError> {
        let version: i32 = sqlx::query_scalar("SELECT version FROM privacy.request WHERE id = $1")
            .bind(warning.request)
            .fetch_one(&mut *conn)
            .await?;
        assert_eq!(warning.version, version);
        self.0.called("warn").await?;
        let mail = *self.0.mail.lock().unwrap();
        let status = match mail {
            Mail::Nobody => return Ok(Vec::new()),
            Mail::MadeUp => return Ok(vec![Uuid::new_v4()]),
            Mail::Sent | Mail::Twice => "sent",
            Mail::Queued => "queued",
            Mail::Bounced => "bounced",
        };
        let mut sent = Vec::new();
        for to in &warning.to {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO delivery.message (id, dedupe_hash, dedupe_key_id, channel, kind,
                     purpose, template_key, template_version, inputs, person_id, address,
                     address_hash, address_key_id, expires_at, status, status_at)
                 VALUES ($1, uuid_send($1), 'dedupe-1', 'email', 'service', 'p', 'w', '1', '{}',
                     $2, $3, 'h', 'address-1', now() + interval '1 day', $4, now())",
            )
            .bind(id)
            .bind(warning.person)
            .bind(to)
            .bind(status)
            .execute(&mut *conn)
            .await?;
            sent.push(id);
            if mail == Mail::Twice {
                sent.push(id);
            }
        }
        self.0.warned.lock().unwrap().push(warning.to);
        Ok(sent)
    }

    async fn replaced_addresses(
        &self,
        _: &mut PgConnection,
        _: Uuid,
        _: DateTime<Utc>,
    ) -> Result<Vec<String>, BoxError> {
        let replaced = || self.0.replaced.lock().unwrap().clone();
        Ok(self.0.call("replaced", replaced).await?)
    }

    async fn before_delete(&self, conn: &mut PgConnection, who: &Leaving) -> Result<(), BoxError> {
        self.0.called("before_delete").await?;
        sqlx::query("SELECT pg_advisory_xact_lock(77)")
            .execute(&mut *conn)
            .await?;
        let addresses = who.known_as.iter().map(|known| known.value.to_lowercase());
        sqlx::query(
            "INSERT INTO acme.left_us SELECT $1, a FROM unnest($2::text[]) AS a
             WHERE NOT EXISTS (SELECT FROM acme.left_us WHERE address = a)",
        )
        .bind(who.person)
        .bind(addresses.collect::<Vec<_>>())
        .execute(conn)
        .await?;
        Ok(())
    }
}

struct Mailer;

#[async_trait]
impl EmailAdapter for Mailer {
    fn name(&self) -> &'static str {
        "none"
    }
    fn supports(&self) -> AdapterSupport {
        AdapterSupport::default()
    }
}

#[async_trait]
impl DeliveryProduct for Mailer {
    fn purposes(&self) -> PurposeList {
        use underlay_delivery::{Channel, Purpose, PurposeShape};
        let shape = PurposeShape::service(&[Channel::Email]);
        PurposeList::new(1, vec![Purpose::new("p", shape)])
    }
    fn has_template(&self, _: &Template) -> bool {
        true
    }
    async fn render(&self, _: &MessageRef, _: &MessageLinks<'_>) -> DeliveryResult<EmailContent> {
        unreachable!("nothing is sent")
    }
    async fn check(&self, _: &mut PgConnection, _: &MessageRef) -> DeliveryResult<Check> {
        unreachable!("nothing is sent")
    }
}

struct Till;

#[async_trait]
impl PaymentProduct for Till {
    async fn payment_changed(
        &self,
        _: &mut PgConnection,
        _: &PaymentChange,
    ) -> Result<Told, HookError> {
        Ok(Told::Done)
    }
    async fn subscription_changed(
        &self,
        _: &mut PgConnection,
        _: &SubscriptionChange,
    ) -> Result<Told, HookError> {
        Ok(Told::Done)
    }
    async fn person_active(&self, _: &mut PgConnection, _: Uuid) -> Result<bool, HookError> {
        Ok(true)
    }
}

impl underlay_payments::AlertSink for Till {
    fn raise(&self, _: PaymentAlert) {}
}

fn visits() -> Class {
    let visit = Table::new("acme.visit", LeadsTo::Person("host_id"))
        .also("guest_id", "guest_kind = 'member'")
        .columns("id guest_kind on_day", Kind::Plain)
        .columns("host_id guest_id", Kind::Person.blanked())
        .columns("host_says", Kind::OwnText.blanked().about_first())
        .columns("guest_says", Kind::OwnText.blanked().about_second())
        .columns(
            "photo_key",
            Kind::File { store: "files" }.blanked().about_second(),
        )
        .columns("remark", Kind::OthersText.blanked());
    Class {
        on_delete: OnDelete::Blank,
        hold: CanHold::Yes,
        ..decided("acme.visits", visit)
    }
}

fn holdable(class: Class) -> Class {
    Class {
        hold: CanHold::Yes,
        ..class
    }
}

pub(super) fn register() -> Register {
    let mut parts = super::underlay();
    let mut acme = super::parts::product();
    let crm = Class {
        tables: Vec::new(),
        export: Export::LeftOut { why: "a test" },
        ..decided("acme.crm", owned("acme.none"))
    };
    let diary = Table::new("acme.diary", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person.blanked_by_own_code())
        .columns("words copy", Kind::OwnText.blanked_by_own_code());
    let diary = Class {
        on_delete: OnDelete::Blank,
        ..decided("acme.diary", diary)
    };
    let customers = owned("acme.customer").columns("crm_id", Kind::Personal);
    let left = Table::new("acme.left_us", LeadsTo::Person("person_id"))
        .columns("person_id", Kind::Person)
        .columns("address", Kind::Personal);
    let left = Class {
        on_delete: OnDelete::Keep {
            reason: "an old import still runs",
        },
        limit: Limit::None { why: "a test" },
        ..decided("acme.left_us", left)
    };
    let member = Table::new("acme.member", LeadsTo::Person("person_id"))
        .columns("person_id", Kind::Person)
        .columns("left_at", Kind::Plain);
    acme.classes.extend([
        holdable(notes()),
        visits(),
        answers(30),
        holdable(decided("acme.customers", customers)),
        holdable(crm),
        holdable(diary),
        left,
        decided("acme.members", member),
    ]);
    parts.extend([audit_table(), acme]);
    Register::new(parts)
}

pub(super) struct Office {
    pub(super) desk: Desk,
    pub(super) acme: Arc<Acme>,
    pub(super) approval: Approval,
    pub(super) people: Vec<PeopleRule>,
    /// None for what an app gets that says nothing.
    pub(super) cooling_off_days: Option<u32>,
    stripe: ScriptedStripe,
}

/// How a test asks for a deletion that is ready to start.
pub(super) const WAIT: &str = "7 days 1 hour";

impl Office {
    pub(super) async fn open() -> Self {
        Self::with(Approval::OnePerson, Vec::new()).await
    }

    pub(super) async fn with(approval: Approval, people: Vec<PeopleRule>) -> Self {
        let migrations = super::parts::migrations();
        let own = { migrations.iter() }
            .map(String::as_str)
            .filter(|sql| !sql.contains("privacy.restore_mark"));
        let stripe = ScriptedStripe::start().await;
        let account = format!(
            "INSERT INTO payment.account (id, name, provider_account_id, mode,
                 api_key_fingerprint, checked_at, caught_up_to)
             VALUES ('{BY}', 'main', '{}', 'test', 'f', now(), now());
             INSERT INTO auth.users (id, email, status) VALUES ('{BY}', 'by@acme.example', 'active');",
            stripe.account_id()
        );
        let sql: Vec<_> = own.chain([NOTES, ANSWERS, TABLES, &account]).collect();
        let bench = Bench::with(register(), &sql).await;
        let office = Self {
            desk: Desk::on(bench).await,
            acme: Arc::new(Acme::new()),
            approval,
            people,
            cooling_off_days: None,
            stripe,
        };
        office.allow().await;
        office
    }

    /// What an app does once its parts have started.
    async fn allow(&self) {
        let settings = self.settings().await;
        self.privacy().allow_deletions(settings).unwrap();
    }

    pub(super) async fn settings(&self) -> DeletionSettings {
        let bench = &self.desk.bench;
        let (pool, number) = (bench.pool().clone(), bench.privacy.settings().restore);
        let guard: Arc<dyn crate::DeleteGuard> = Arc::new(bench.privacy.clone());
        let keys = [
            ("address-1", KeyUse::Address, b'a'),
            ("dedupe-1", KeyUse::Dedupe, b'd'),
            ("event-1", KeyUse::Event, b'e'),
        ];
        let keys = keys.map(|(id, of, letter)| HashKey::new(id, of, vec![letter; 32]).unwrap());
        let from = EmailAddress::new("post@acme.example").unwrap();
        let service = MailStream::new(Arc::new(Mailer), from, AccountCheck::NotChecked);
        let streams = MailStreams::start(service, None).await.unwrap().streams;
        let sends = SendSettings {
            restore: number,
            unsubscribe: None,
            clicks: None,
            history_days: 30,
            shutdown: ShutdownController::new().receiver(),
            delete_guard: Some(guard.clone()),
        };
        let keys = HashKeys::new(keys.to_vec()).unwrap();
        let delivery = Delivery::start(pool.clone(), keys, streams, Arc::new(Mailer), sends);
        let delivery = delivery.await.unwrap();
        let settings = PaymentSettings {
            accounts: vec![self.stripe.settings(AccountName::new("main").unwrap())],
            product: Arc::new(Till),
            restore_number: number,
            keep: KeepSettings::new(RECOMMENDED_PAYMENT_DAYS),
            audit: AuditTable::parse("acme.audit_log").unwrap(),
            delete_guard: Some(guard),
        };
        let payments = Payments::start(pool, settings, Arc::new(Till))
            .await
            .unwrap();
        let product = Arc::new(Product(self.acme.clone()));
        let usual = DeletionSettings::new(self.approval, product);
        DeletionSettings {
            cooling_off_days: self.cooling_off_days.unwrap_or(usual.cooling_off_days),
            parts: vec![
                Arc::new(Own(self.acme.clone())),
                Arc::new(PaymentLinks(payments)),
                Arc::new(Messages::new(delivery)),
            ],
            people: self.people.clone(),
            ..usual
        }
    }

    pub(super) async fn restart_with(&mut self, register: Register, number: i32) {
        let settings = self.desk.bench.settings(number);
        self.desk.bench.restart(register, settings).await.unwrap();
        self.allow().await;
    }

    /// A new build, whose classes may be other ones.
    pub(super) async fn rebuild(&mut self, change: impl FnOnce(&mut Register)) {
        let mut next = register();
        change(&mut next);
        self.restart_with(next, 0).await;
        assert_eq!(self.privacy().paused_by(), []);
    }

    pub(super) async fn restart_at(&mut self, number: i32) {
        self.restart_with(register(), number).await;
    }

    pub(super) fn bench(&self) -> &Bench {
        &self.desk.bench
    }

    pub(super) fn privacy(&self) -> &Privacy {
        &self.desk.bench.privacy
    }

    /// Someone who has a row in every table that a deletion clears, a file in two of them,
    /// a customer elsewhere, and visits with Bob.
    pub(super) async fn join(&self, person: Uuid, who: &str) {
        let bench = self.bench();
        let sql = format!(
            "INSERT INTO auth.users (id, email, status, role, email_verified_at)
                 VALUES ('{person}', '{who}@example.com', 'active', 'member', now());"
        );
        bench.run(sql).await;
        super::exports::fill(bench, person, who).await;
        let crm = format!("{who}-crm");
        bench
            .run(format!(
                "INSERT INTO auth.session (id, user_id, roles, is_active, status, revoked_at,
                     access_token_fingerprint, refresh_token_fingerprint, refresh_token_id,
                     refresh_token_version, access_token_expires_at, refresh_token_expires_at,
                     user_agent, last_used_at, created_at)
                 VALUES (gen_random_uuid(), '{person}', '[]', FALSE, 'revoked', now(), 'a', 'b',
                     gen_random_uuid(), 1, now(), now(), '{who}-agent', now() - interval '20 days',
                     now() - interval '20 days');
                 INSERT INTO acme.customer (person_id, crm_id) VALUES ('{person}', '{crm}');
                 INSERT INTO acme.diary (person_id, words, copy)
                     VALUES ('{person}', '{who}-day', '{who}-day');
                 INSERT INTO acme.member VALUES ('{person}', NULL);
                 INSERT INTO acme.visit (host_id, guest_id, on_day, host_says, guest_says,
                     photo_key, remark) VALUES
                     ('{person}', '{HOST}', 'monday', '{who}-hosted', 'other-guest',
                         'other/{who}.jpg', '{who}-remark'),
                     ('{HOST}', '{person}', 'tuesday', 'other-host', '{who}-guest',
                         '{who}/visit.jpg', '{who}-remark');
                 INSERT INTO acme.answer (id, person_id, written_at, words, file_key)
                     VALUES ('{person}', '{person}', now(), '{who}-answer', '{who}/answer.pdf');
                 INSERT INTO acme.mark (answer_id, file_key) VALUES ('{person}', '{who}/mark.pdf');"
            ))
            .await;
        for file in ["visit.jpg", "answer.pdf", "mark.pdf"] {
            bench.files.save(&format!("{who}/{file}"), b"words");
        }
        bench.files.save(&format!("other/{who}.jpg"), b"other");
        self.acme.crm.lock().unwrap().insert(crm);
    }

    /// Staff save a request that is checked at once.
    pub(super) async fn ask(&self, person: Option<Uuid>, known_as: Vec<KnownAs>) -> Uuid {
        let new = crate::NewRequest {
            kind: RequestKind::Deletion,
            person,
            known_as,
            received_at: Utc::now() - chrono::Duration::minutes(1),
            by: BY,
        };
        let asked = self.privacy().ask_for(new).await.unwrap();
        let identity = crate::Identity {
            method: "phone_call".into(),
            known_as: Vec::new(),
            reader: None,
        };
        let confirmed = self
            .privacy()
            .confirm_identity(asked.id, asked.version, BY, identity);
        confirmed.await.unwrap();
        asked.id
    }

    /// A colleague reads the plan and allows it.
    pub(super) async fn approve(&self, request: Uuid) -> PrivacyResult<RequestState> {
        let plan = self.privacy().plan(request, BY).await?;
        let approved = self
            .privacy()
            .approve(request, plan.version, plan.read_at, BY)
            .await?;
        Ok(approved.state)
    }

    /// Time passes for a request and its warnings.
    pub(super) async fn pass(&self, request: Uuid, time: &str) {
        self.bench()
            .run(format!(
                "UPDATE delivery.message SET status_at = status_at - interval '{time}'
                     WHERE id = ANY (SELECT unnest(notice_ids) FROM privacy.request
                         WHERE id = '{request}');
                 UPDATE privacy.request SET approved_at = approved_at - interval '{time}',
                     received_at = received_at - interval '{time}',
                     start_after = start_after - interval '{time}' WHERE id = '{request}';"
            ))
            .await;
    }

    /// Asked, approved, and past its cooling-off.
    pub(super) async fn waited(&self, person: Uuid) -> Uuid {
        let request = self.ask(Some(person), Vec::new()).await;
        assert_eq!(self.approve(request).await.unwrap(), RequestState::Approved);
        self.pass(request, WAIT).await;
        request
    }

    /// The job runs.
    pub(super) async fn run(&self, request: Uuid) -> RequestState {
        self.privacy().run_deletion(request).await.unwrap();
        self.state(request).await
    }

    pub(super) async fn state(&self, request: Uuid) -> RequestState {
        let state = sqlx::query_scalar("SELECT state FROM privacy.request WHERE id = $1");
        state
            .bind(request)
            .fetch_one(self.bench().pool())
            .await
            .unwrap()
    }

    /// The settling time passes, and the files go.
    pub(super) async fn settle(&self) {
        self.time_passes().await;
        self.privacy().remove_files().await.unwrap();
    }

    pub(super) async fn time_passes(&self) {
        self.bench()
            .run(
                "UPDATE privacy.step SET cleared_at = cleared_at - interval '2 hours';
                 UPDATE privacy.file_removal SET created_at = created_at - interval '2 hours';",
            )
            .await;
    }

    /// Everything goes well from here on.
    pub(super) async fn finish(&self, request: Uuid) {
        for _ in 0..4 {
            if self.run(request).await == RequestState::Done {
                return;
            }
            self.settle().await;
        }
        let steps = self.steps(request).await;
        panic!("still {:?}: {steps:?}", self.state(request).await);
    }

    /// The job runs until nothing more changes.
    pub(super) async fn turns(&self, request: Uuid) -> RequestState {
        for _ in 0..5 {
            if self.run(request).await == RequestState::Done {
                break;
            }
            self.settle().await;
        }
        self.state(request).await
    }

    /// Each step that is not done, with its state and last error.
    pub(super) async fn steps(&self, request: Uuid) -> Vec<(String, String, Option<String>)> {
        sqlx::query_as(
            "SELECT class, state, last_error FROM privacy.step
             WHERE request_id = $1 AND state <> 'done' ORDER BY class",
        )
        .bind(request)
        .fetch_all(self.bench().pool())
        .await
        .unwrap()
    }

    /// Every table with these words in any column of any row, and how many rows.
    pub(super) async fn find(&self, words: &str) -> Vec<(String, i64)> {
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT schemaname || '.' || tablename FROM pg_tables
             WHERE schemaname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1",
        )
        .fetch_all(self.bench().pool())
        .await
        .unwrap();
        let looks: Vec<String> = { tables.iter() }
            .map(|t| format!("SELECT '{t}' AS t, count(*) AS n FROM {t} AS r WHERE r::text ~* $1"))
            .collect();
        let sql = format!(
            "SELECT t, n FROM ({}) AS found WHERE n > 0 ORDER BY t",
            looks.join(" UNION ALL ")
        );
        sqlx::query_as(AssertSqlSafe(sql))
            .bind(words)
            .fetch_all(self.bench().pool())
            .await
            .unwrap()
    }

    /// Nothing anywhere names them but what "What is left after a deletion" lists.
    pub(super) async fn assert_gone(&self, person: Uuid, who: &str) {
        let named = self.find(&format!("{person}")).await;
        let named: Vec<_> = named.iter().map(|(table, _)| table.as_str()).collect();
        // The shell, contract 061's mark until its history goes, and Acme's own list.
        assert_eq!(
            named,
            ["acme.left_us", "auth.users", "delivery.erasure"],
            "{who}"
        );
        // A payment's own purpose and refund are records of money. `other/` is Bob's file.
        let left = self.find(&format!("(?<!other/){who}(-|@|/)")).await;
        let left: Vec<_> = left.iter().map(|(table, _)| table.as_str()).collect();
        assert_eq!(
            left,
            ["acme.left_us", "payment.payment", "payment.refund"],
            "{who}"
        );
        let status = format!("auth.users WHERE id = '{person}' AND status = 'deleted'");
        assert_eq!(self.bench().count(&status).await, 1);
        let files = self.bench().files.names();
        assert!(
            !files
                .iter()
                .any(|file| file.starts_with(&format!("{who}/"))),
            "{files:?}"
        );
        assert!(files.contains(&format!("other/{who}.jpg")), "{files:?}");
        assert!(!self
            .acme
            .crm
            .lock()
            .unwrap()
            .contains(&format!("{who}-crm")));
        // What each visit said about the other person stays.
        let others = "acme.visit WHERE on_day = 'monday' AND guest_says = 'other-guest'
             AND host_id IS NULL AND host_says IS NULL AND remark IS NULL";
        assert!(self.bench().count(others).await >= 1);
        let others = "acme.visit WHERE on_day = 'tuesday' AND host_says = 'other-host'
             AND guest_id IS NULL AND guest_says IS NULL AND photo_key IS NULL";
        assert!(self.bench().count(others).await >= 1);
    }

    pub(super) async fn done(self) {
        self.desk.bench.done().await;
    }
}

/// Who the others visit. They stay.
pub(super) const HOST: Uuid = Uuid::from_u128(0x4057);

/// A name for one of many, short enough for every column.
pub(super) fn nick(number: usize) -> String {
    let letter = |at: usize| char::from(b'a' + (at % 26) as u8);
    format!("z{}{}", letter(number / 26), letter(number))
}

/// A person's row from every table, to see that nothing about them changed.
pub(super) async fn everything_of(office: &Office, person: Uuid, who: &str) -> Vec<(String, i64)> {
    office.find(&format!("{person}|{who}(-|@|/)")).await
}

impl Register {
    pub(super) fn add(&mut self, class: Class) {
        self.led_through = Default::default();
        self.parts.last_mut().unwrap().classes.push(class);
    }

    /// Another build says something else about one class.
    pub(super) fn change(&mut self, name: &str, change: impl FnOnce(&mut Class)) {
        self.led_through = Default::default();
        let mut classes = self.parts.iter_mut().flat_map(|part| &mut part.classes);
        change(classes.find(|class| class.name == name).unwrap());
    }
}
