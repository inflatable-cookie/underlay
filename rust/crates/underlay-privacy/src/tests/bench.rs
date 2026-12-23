//! An invented app, Acme, with answers that can be held, their marks, and files.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::{AssertSqlSafe, PgPool};
use underlay_db::audit::AuditTable;
use underlay_storage::blob::{
    BlobAdapter, BlobError, BlobResult, DownloadRequest, ObjectInfo, SignedUrl, StoredObject,
    UploadPlan, UploadRequest,
};
use underlay_testing::TestDatabase;
use uuid::Uuid;

use super::{database, decided, run, PRIVACY_SQL};
use crate::{
    parts, AlertSink, CanHold, Class, Kind, LeadsTo, Limit, NewHold, OutsideLog, Period,
    PlacedHold, Privacy, PrivacyAlert, PrivacyResult, PrivacySettings, Register, RestoreNumber,
    StartError, Table, Tables,
};

pub(super) const AUDIT: &str = "CREATE SCHEMA acme;
    CREATE TABLE acme.audit_log (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
        user_id UUID, action TEXT NOT NULL, resource_type TEXT NOT NULL, resource_id UUID NOT NULL,
        details JSONB NOT NULL DEFAULT '{}', correlation_id TEXT, ip_address TEXT
    );";

const TABLES: &str = "
    CREATE TABLE acme.answer (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID, written_at TIMESTAMPTZ,
        reply_to UUID REFERENCES acme.answer (id), words TEXT, file_key TEXT);
    CREATE TABLE acme.mark (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        answer_id UUID NOT NULL REFERENCES acme.answer (id), file_key TEXT);";

pub(super) const BY: Uuid = Uuid::from_u128(0xb1);

pub(super) fn audit_table() -> Tables {
    Tables {
        part: "audit",
        plain: vec![Table::new("acme.audit_log", LeadsTo::Nobody)
            .columns("id occurred_at user_id action resource_type", Kind::Plain)
            .columns("resource_id details correlation_id ip_address", Kind::Plain)],
        ..Tables::default()
    }
}

pub(super) fn answer() -> Table {
    Table::new("acme.answer", LeadsTo::Person("person_id"))
        .columns("id written_at", Kind::Plain)
        .columns("reply_to", Kind::Plain.same_person())
        .columns("person_id", Kind::Person)
        .columns("words", Kind::OwnText)
        .columns("file_key", Kind::File { store: "files" })
        .counts_from("written_at")
}

/// It goes with its answer.
pub(super) fn mark() -> Table {
    let answer = LeadsTo::Row {
        key: "answer_id",
        table: "acme.answer",
    };
    Table::new("acme.mark", answer)
        .columns("id answer_id", Kind::Plain)
        .columns("file_key", Kind::File { store: "files" })
}

pub(super) fn answers(days: u32) -> Class {
    let mut class = decided("acme.answers", answer());
    class.tables.push(mark());
    class.limit = Limit::After(Period::Days(days));
    class.hold = CanHold::Yes;
    class
}

pub(super) fn acme(classes: Vec<Class>) -> Register {
    Register::new(vec![
        parts::privacy(Period::Months(72)),
        audit_table(),
        Tables {
            part: "acme",
            classes,
            ..Tables::default()
        },
    ])
}

/// What storage does with the next calls.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Storage {
    Works,
    Fails,
    /// It never answers.
    Hangs,
    /// It does what it was asked, and the answer is lost.
    LosesAnswers,
}

/// Storage in memory.
pub(super) struct Store {
    pub(super) files: Mutex<BTreeMap<String, Vec<u8>>>,
    does: Mutex<Storage>,
}

impl Store {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            files: Mutex::default(),
            does: Mutex::new(Storage::Works),
        })
    }

    pub(super) fn does(&self, storage: Storage) {
        *self.does.lock().unwrap() = storage;
    }

    pub(super) fn names(&self) -> Vec<String> {
        self.files.lock().unwrap().keys().cloned().collect()
    }

    pub(super) fn save(&self, key: &str, bytes: &[u8]) {
        let mut files = self.files.lock().unwrap();
        files.insert(key.to_owned(), bytes.to_vec());
    }

    async fn call<T>(
        &self,
        work: impl FnOnce(&mut BTreeMap<String, Vec<u8>>) -> BlobResult<T>,
    ) -> BlobResult<T> {
        let lost = || Err(BlobError::TransportError("no answer".into()));
        let does = *self.does.lock().unwrap();
        match does {
            Storage::Works => work(&mut self.files.lock().unwrap()),
            Storage::Fails => lost(),
            Storage::Hangs => std::future::pending().await,
            Storage::LosesAnswers => {
                let _ = work(&mut self.files.lock().unwrap());
                lost()
            }
        }
    }
}

#[async_trait]
impl BlobAdapter for Store {
    async fn initiate_upload(&self, _: UploadRequest) -> BlobResult<UploadPlan> {
        unreachable!()
    }
    async fn finalise_upload(&self, _: &str) -> BlobResult<StoredObject> {
        unreachable!()
    }
    fn public_url(&self, _: &str) -> String {
        unreachable!()
    }
    async fn signed_download_url(&self, _: DownloadRequest) -> BlobResult<SignedUrl> {
        unreachable!()
    }
    async fn head(&self, _: &str) -> BlobResult<ObjectInfo> {
        unreachable!()
    }
    async fn get_bytes(&self, _: &str) -> BlobResult<Vec<u8>> {
        unreachable!("it may be of any size")
    }
    async fn put_bytes(&self, _: &str, _: &[u8], _: &str) -> BlobResult<StoredObject> {
        unreachable!("it could overwrite")
    }

    async fn delete(&self, key: &str) -> BlobResult<()> {
        self.call(|files| {
            files.remove(key);
            Ok(())
        })
        .await
    }

    async fn get_bytes_bounded(&self, key: &str, most: u64) -> BlobResult<Vec<u8>> {
        self.call(|files| {
            let bytes = files.get(key).cloned();
            let bytes = bytes.ok_or_else(|| BlobError::NotFound(key.to_owned()))?;
            if bytes.len() as u64 > most {
                return Err(BlobError::TooLarge(bytes.len() as u64, most));
            }
            Ok(bytes)
        })
        .await
    }

    async fn put_bytes_create_only(
        &self,
        key: &str,
        data: &[u8],
        kind: &str,
    ) -> BlobResult<StoredObject> {
        self.call(|files| {
            if files.contains_key(key) {
                return Err(BlobError::DestinationExists(key.to_owned()));
            }
            files.insert(key.to_owned(), data.to_vec());
            Ok(StoredObject::new("memory", "b", key, 0, kind))
        })
        .await
    }

    async fn list_keys(&self, prefix: &str) -> BlobResult<Vec<String>> {
        self.call(|files| {
            let names = files.keys().filter(|key| key.starts_with(prefix));
            Ok(names.cloned().collect())
        })
        .await
    }

    fn name(&self) -> &'static str {
        "memory"
    }
    fn bucket(&self) -> &str {
        "b"
    }
}

#[derive(Default)]
pub(super) struct Alerts(Mutex<Vec<PrivacyAlert>>);

impl AlertSink for Alerts {
    fn raise(&self, alert: PrivacyAlert) {
        self.0.lock().unwrap().push(alert);
    }
}

pub(super) struct Bench {
    pub(super) db: TestDatabase,
    pub(super) log: Arc<Store>,
    pub(super) files: Arc<Store>,
    pub(super) alerts: Arc<Alerts>,
    pub(super) privacy: Privacy,
}

pub(super) const SECRET: &[u8] = &[7; 32];

impl Bench {
    pub(super) async fn new() -> Self {
        Self::with(acme(vec![answers(30)]), &[TABLES]).await
    }

    pub(super) async fn with(register: Register, sql: &[&str]) -> Self {
        let mut all = vec![AUDIT, PRIVACY_SQL];
        all.extend(sql);
        let db = database(&all).await;
        let (log, files) = (Store::new(), Store::new());
        let alerts = Arc::new(Alerts::default());
        let settings = settings(&log, &files, 0);
        let privacy = Privacy::start(db.pool().clone(), register, settings, alerts.clone())
            .await
            .unwrap();
        let bench = Self {
            db,
            log,
            files,
            alerts,
            privacy,
        };
        assert_eq!(bench.alerts(), []);
        bench
    }

    pub(super) fn settings(&self, number: i32) -> PrivacySettings {
        settings(&self.log, &self.files, number)
    }

    /// The app is started again, with other settings or another register.
    pub(super) async fn restart(
        &mut self,
        register: Register,
        settings: PrivacySettings,
    ) -> Result<(), StartError> {
        let pool = self.db.pool().clone();
        self.privacy = Privacy::start(pool, register, settings, self.alerts.clone()).await?;
        Ok(())
    }

    /// The same, with nothing changed but the restore number.
    pub(super) async fn restart_at(&mut self, number: i32) {
        let register = self.privacy.register().clone();
        let settings = self.settings(number);
        self.restart(register, settings).await.unwrap();
    }

    pub(super) fn pool(&self) -> &PgPool {
        self.db.pool()
    }

    pub(super) async fn run(&self, sql: impl AsRef<str>) {
        run(self.db.pool(), sql.as_ref()).await;
    }

    pub(super) async fn count(&self, from: &str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {from}")))
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// Every alert since the last call.
    pub(super) fn alerts(&self) -> Vec<PrivacyAlert> {
        std::mem::take(&mut *self.alerts.0.lock().unwrap())
    }

    /// `count` answers this many days old, one second apart.
    pub(super) async fn answers(&self, person: Option<Uuid>, count: i32, days: i32) {
        sqlx::query(
            "INSERT INTO acme.answer (person_id, written_at)
             SELECT $1, now() - make_interval(days => $3, secs => n) FROM generate_series(1, $2) n",
        )
        .bind(person)
        .bind(count)
        .bind(days)
        .execute(self.pool())
        .await
        .unwrap();
    }

    pub(super) async fn hold(
        &self,
        class: &str,
        person: Option<Uuid>,
    ) -> PrivacyResult<PlacedHold> {
        self.privacy.place_hold(new_hold(class, person)).await
    }

    /// Ask in a transaction of its own.
    pub(super) async fn may_delete(
        &self,
        class: &str,
        person: Option<Uuid>,
    ) -> Result<(), &'static str> {
        use crate::DeleteGuard;
        let mut tx = self.pool().begin().await.unwrap();
        let asked = self.privacy.may_delete(&mut tx, class, person).await;
        asked.map_err(|refused| refused.code())
    }

    pub(super) async fn done(self) {
        self.pool().close().await;
        self.db.cleanup().await.unwrap();
    }
}

pub(super) fn new_hold(class: &str, person: Option<Uuid>) -> NewHold {
    NewHold {
        class: class.to_owned(),
        person,
        reason: "legal_claim".into(),
        case_ref: Some("case 42".into()),
        review_on: NaiveDate::from_ymd_opt(2999, 1, 1).unwrap(),
        future_rows: false,
        by: BY,
    }
}

fn settings(log: &Arc<Store>, files: &Arc<Store>, number: i32) -> PrivacySettings {
    PrivacySettings {
        restore: RestoreNumber::new(number).unwrap(),
        audit: AuditTable::parse("acme.audit_log").unwrap(),
        log: OutsideLog::new(log.clone(), &[SECRET]).unwrap(),
        oldest_backup_days: 30,
        settling: Duration::from_secs(3600),
        stores: BTreeMap::from([("files", files.clone() as Arc<dyn BlobAdapter>)]),
        deleted_elsewhere: Vec::new(),
        own_code: BTreeMap::new(),
    }
}
