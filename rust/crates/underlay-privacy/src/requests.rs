//! Asking for an export or a deletion, proving who asks, and fetching the file.
//!
//! Nothing here approves or starts a deletion yet. Such a request is kept, and waits.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, Postgres, Transaction};
use underlay_auth::accounts::{AccountProduct, Accounts, Action, ProductPurpose, Purpose};
use underlay_db::{lock_named, LockSide, HOLD_LOCK};
use underlay_storage::blob::DownloadRequest;
use uuid::Uuid;

use crate::error::{PrivacyError, PrivacyResult};
use crate::files::{drop_files, name_file};
use crate::holds::lock_live_account;
use crate::log::in_time;
use crate::parts::EXPORTS;
use crate::start::By;
use crate::Privacy;

/// The longest a link to a file works.
const LINK: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum RequestKind {
    Export,
    Deletion,
}

impl RequestKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Export => "export",
            Self::Deletion => "deletion",
        }
    }

    /// What an action proof for it must be for.
    pub fn purpose(self) -> Purpose {
        let name = format!("product.privacy_{}", self.as_str());
        Purpose::Product(ProductPurpose::new(name).expect("it starts with product."))
    }
}

/// See the flows in contract 063.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum RequestState {
    /// Nobody has checked who asked.
    Received,
    Checked,
    Approved,
    Running,
    Held,
    Done,
    Refused,
    Withdrawn,
}

/// What a reference shows, to anyone who has it: a state and dates, never whose it is.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct RequestStatus {
    /// The reference.
    pub id: Uuid,
    pub kind: RequestKind,
    pub state: RequestState,
    /// Goes up with each change. Staff send it back as `If-Match`.
    pub version: i32,
    pub received_at: DateTime<Utc>,
    pub due_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    /// When the file goes, while there is one to fetch.
    pub file_until: Option<DateTime<Utc>>,
}

/// All of a request, for staff. It cannot be printed.
#[derive(FromRow)]
pub struct RequestDetails {
    #[sqlx(flatten)]
    pub status: RequestStatus,
    pub person_id: Option<Uuid>,
    #[sqlx(json(nullable))]
    pub known_as: Option<Vec<KnownAs>>,
    pub asked_by: String,
    pub checked_at: Option<DateTime<Utc>>,
    pub check_method: Option<String>,
    pub close_reason: Option<String>,
    /// The one colleague who may fetch the file, for someone with no account.
    pub reader_id: Option<Uuid>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnownAsKind {
    Address,
    OldId,
}

/// An address or old ID someone gives as theirs. It cannot be printed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownAs {
    pub kind: KnownAsKind,
    pub value: String,
    /// When and how staff checked it. An address alone proves nothing.
    pub proved_at: Option<DateTime<Utc>>,
    pub how: Option<String>,
    /// Rows that hold only this value are theirs if they were written from `from` until
    /// `to`. Set both only with recorded evidence that nobody else had it in that time.
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
}

impl KnownAs {
    /// Not checked by anyone yet.
    pub fn new(kind: KnownAsKind, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
            proved_at: None,
            how: None,
            from: None,
            to: None,
        }
    }

    fn is_proved(&self) -> bool {
        let says_how = { self.how.as_deref() }.is_some_and(|how| !how.trim().is_empty());
        self.proved_at.is_some() && says_how
    }

    fn is_sound(&self, now: DateTime<Utc>) -> bool {
        let time = match (self.from, self.to) {
            (None, None) => true,
            (Some(from), Some(to)) => self.is_proved() && from < to && to <= now,
            _ => false,
        };
        time && !self.value.trim().is_empty()
    }
}

/// A request that staff save for someone who cannot sign in. It cannot be printed.
pub struct NewRequest {
    pub kind: RequestKind,
    /// Their account, if they have one.
    pub person: Option<Uuid>,
    /// Needed with no account.
    pub known_as: Vec<KnownAs>,
    /// The time to reply counts from this.
    pub received_at: DateTime<Utc>,
    pub by: Uuid,
}

/// How staff checked who asked. It cannot be printed.
pub struct Identity {
    /// A code, such as `phone_call`. Never a copy of a document.
    pub method: String,
    /// Replaces what the request had, unless it is empty.
    pub known_as: Vec<KnownAs>,
    /// Who may fetch the file, for an export of someone with no account. They read it for
    /// other people's data before they pass it on.
    pub reader: Option<Uuid>,
}

/// Someone signed in, with an action proof they just earned. For [`Privacy::ask`] the proof
/// has the [purpose](RequestKind::purpose) of the request and no target. For
/// [`Privacy::open_export`] it is for an export, and its target is the request's ID.
pub struct Proved<'a, P> {
    pub accounts: &'a Accounts<P>,
    pub account: Uuid,
    pub session: Uuid,
    pub proof: Uuid,
}

impl<P: AccountProduct> Proved<'_, P> {
    /// Spend the proof, with the account locked. Returns how it was earned.
    async fn claim(
        &self,
        conn: &mut PgConnection,
        purpose: &Purpose,
        target: Option<&str>,
    ) -> PrivacyResult<&'static str> {
        let action = Action {
            account: self.account.into(),
            session: self.session.into(),
            purpose,
            target,
        };
        let claimed = self.accounts.claim_proof(conn, &action, self.proof.into());
        Ok(claimed.await.map_err(PrivacyError::Proof)?.as_str())
    }
}

/// A link to an export. Send it with `private, no-store`, and never log it: until it ends,
/// whoever has it has the file. It cannot be printed.
pub struct ExportLink {
    pub url: String,
    pub expires_at: DateTime<Utc>,
}

macro_rules! status {
    ($more:literal, $rest:literal) => {
        concat!(
            "SELECT r.id, r.kind, r.state, r.version, r.received_at, r.due_at, r.closed_at,
                 (SELECT f.expires_at FROM privacy.export_file f WHERE f.request_id = r.id
                     AND f.deleted_at IS NULL AND f.expires_at > now()) AS file_until",
            $more,
            " FROM privacy.request r ",
            $rest
        )
    };
}

async fn status(conn: &mut PgConnection, id: Uuid) -> PrivacyResult<RequestStatus> {
    let found = sqlx::query_as(status!("", "WHERE r.id = $1"));
    let found = found.bind(id).fetch_optional(conn).await?;
    found.ok_or(PrivacyError::NotFound)
}

/// A request whose row is locked.
#[derive(FromRow)]
pub(crate) struct Locked {
    id: Uuid,
    kind: RequestKind,
    pub(crate) state: RequestState,
    version: i32,
    pub(crate) person_id: Option<Uuid>,
    known_as: Option<Json<Vec<KnownAs>>>,
    now: DateTime<Utc>,
}

impl Locked {
    pub(crate) async fn read(conn: &mut PgConnection, id: Uuid) -> PrivacyResult<Self> {
        let found = sqlx::query_as(
            "SELECT id, kind, state, version, person_id, known_as, now()
             FROM privacy.request WHERE id = $1 FOR UPDATE",
        );
        let found = found.bind(id).fetch_optional(conn).await?;
        found.ok_or(PrivacyError::NotFound)
    }

    pub(crate) fn is_over(&self) -> bool {
        use RequestState::{Done, Refused, Withdrawn};
        matches!(self.state, Done | Refused | Withdrawn)
    }
}

impl Privacy {
    /// Save a request from someone signed in, in your transaction, and spend their proof.
    /// Give them the ID as a reference. A job builds an export and says when it is ready. A
    /// deletion waits until this crate can carry one out.
    ///
    /// # Errors
    ///
    /// Roll back on all of them, and the proof still works.
    /// [`PrivacyError::AlreadyAsked`] has the reference of the open one, and
    /// [`PrivacyError::Proof`] says why the proof does not count.
    pub async fn ask<P: AccountProduct>(
        &self,
        conn: &mut PgConnection,
        kind: RequestKind,
        who: &Proved<'_, P>,
    ) -> PrivacyResult<RequestStatus> {
        self.check_open(conn).await?;
        let method = who.claim(conn, &kind.purpose(), None).await?;
        refuse_second(conn, kind, who.account).await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO privacy.request (kind, person_id, asked_by, state, received_at, due_at,
                 checked_at, check_method)
             VALUES ($1, $2, 'person', 'checked', now(), now() + make_interval(days => $3), now(),
                 $4)
             RETURNING id",
        )
        .bind(kind)
        .bind(who.account)
        .bind(self.settings().exports.reply_days())
        .bind(method)
        .fetch_one(&mut *conn)
        .await?;
        self.tell(
            conn,
            By::Person,
            "request_received",
            id,
            json!({ "kind": kind.as_str() }),
        )
        .await?;
        if kind == RequestKind::Export {
            Self::queue_export(conn, id).await?;
        }
        status(conn, id).await
    }

    /// Save a request for someone who cannot sign in. Nothing happens until
    /// [`confirm_identity`](Self::confirm_identity).
    ///
    /// # Errors
    ///
    /// [`PrivacyError::PersonGone`] if the account is closed or was never there,
    /// [`PrivacyError::AlreadyAsked`], or something is missing.
    pub async fn ask_for(&self, new: NewRequest) -> PrivacyResult<RequestStatus> {
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        if let Some(person) = new.person {
            if !lock_live_account(&mut tx, person).await? {
                return Err(PrivacyError::PersonGone);
            }
            refuse_second(&mut tx, new.kind, person).await?;
        } else if new.known_as.is_empty() {
            return Err(PrivacyError::Invalid("say who it is about"));
        }
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *tx)
            .await?;
        if new.received_at > now || !new.known_as.iter().all(|one| one.is_sound(now)) {
            return Err(PrivacyError::Invalid("a time or an address is wrong"));
        }
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO privacy.request (kind, person_id, known_as, asked_by, received_at, due_at)
             VALUES ($1, $2, $3, 'staff', $4, $4 + make_interval(days => $5)) RETURNING id",
        )
        .bind(new.kind)
        .bind(new.person)
        .bind((!new.known_as.is_empty()).then_some(Json(&new.known_as)))
        .bind(new.received_at)
        .bind(self.settings().exports.reply_days())
        .fetch_one(&mut *tx)
        .await?;
        let details = json!({ "kind": new.kind.as_str() });
        self.tell(&mut tx, new.by.into(), "request_received", id, details)
            .await?;
        let status = status(&mut tx, id).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Record how staff checked who asked. An export is then built. Repeating it changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::Stale`], or something is missing: with no account, at least one
    /// address or old ID must be proved, and an export needs a reader.
    pub async fn confirm_identity(
        &self,
        request: Uuid,
        version: i32,
        by: Uuid,
        identity: Identity,
    ) -> PrivacyResult<RequestStatus> {
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let locked = Locked::read(&mut tx, request).await?;
        if locked.state != RequestState::Received {
            return status(&mut tx, request).await;
        }
        if locked.version != version {
            return Err(PrivacyError::Stale);
        }
        let before = locked.known_as.map(|known| known.0).unwrap_or_default();
        let known_as = if identity.known_as.is_empty() {
            before
        } else {
            identity.known_as
        };
        let sound = known_as.iter().all(|one| one.is_sound(locked.now));
        if identity.method.trim().is_empty() || !sound {
            return Err(PrivacyError::Invalid("a method, time or address is wrong"));
        }
        let nameless = locked.person_id.is_none();
        if nameless && !known_as.iter().any(KnownAs::is_proved) {
            return Err(PrivacyError::Invalid("no address or old ID is proved"));
        }
        let is_export = locked.kind == RequestKind::Export;
        if identity.reader.is_some() != (nameless && is_export) {
            return Err(PrivacyError::Invalid(
                "an export has a reader exactly when the person has no account",
            ));
        }
        sqlx::query(
            "UPDATE privacy.request SET state = 'checked', checked_at = now(), check_method = $2,
                 known_as = $3, version = version + 1 WHERE id = $1",
        )
        .bind(request)
        .bind(&identity.method)
        .bind((!known_as.is_empty()).then_some(Json(&known_as)))
        .execute(&mut *tx)
        .await?;
        if let Some(reader) = identity.reader {
            // It only keeps who the reader is, until the first real one takes its place.
            name_export(&mut tx, request, Some(reader)).await?;
        }
        let details = json!({ "method": identity.method, "reader": identity.reader });
        self.tell(&mut tx, by.into(), "identity_confirmed", request, details)
            .await?;
        if is_export {
            Self::queue_export(&mut tx, request).await?;
        }
        let status = status(&mut tx, request).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Close a request without doing it. `reason` is a code. Repeating it, or refusing one
    /// that is over, changes nothing and returns it as it is.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::Stale`], [`PrivacyError::ReasonMissing`], or a deletion has started.
    pub async fn refuse(
        &self,
        request: Uuid,
        version: i32,
        by: Uuid,
        reason: &str,
    ) -> PrivacyResult<RequestStatus> {
        if reason.trim().is_empty() {
            return Err(PrivacyError::ReasonMissing);
        }
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let locked = Locked::read(&mut tx, request).await?;
        if !locked.is_over() && locked.version != version {
            return Err(PrivacyError::Stale);
        }
        self.close(&mut tx, &locked, RequestState::Refused, reason, by.into())
            .await?;
        let status = status(&mut tx, request).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Close someone's own request. `person` is the account that is signed in. Whatever was
    /// built goes.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::NotFound`] also if it is somebody else's, or a deletion has started.
    pub async fn withdraw(&self, request: Uuid, person: Uuid) -> PrivacyResult<RequestStatus> {
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let locked = Locked::read(&mut tx, request).await?;
        if locked.person_id != Some(person) {
            return Err(PrivacyError::NotFound);
        }
        let to = RequestState::Withdrawn;
        self.close(&mut tx, &locked, to, "by_person", By::Person)
            .await?;
        let status = status(&mut tx, request).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Refuse or withdraw a locked request, and drop what was built for it.
    pub(crate) async fn close(
        &self,
        conn: &mut PgConnection,
        request: &Locked,
        to: RequestState,
        reason: &str,
        by: By,
    ) -> PrivacyResult<()> {
        if request.is_over() {
            return Ok(());
        }
        let started = matches!(request.state, RequestState::Running | RequestState::Held);
        if request.kind == RequestKind::Deletion && started {
            return Err(PrivacyError::Started);
        }
        sqlx::query(
            "UPDATE privacy.request SET state = $2, closed_at = now(), close_reason = $3,
                 version = version + 1 WHERE id = $1",
        )
        .bind(request.id)
        .bind(to)
        .bind(reason)
        .execute(&mut *conn)
        .await?;
        drop_exports(conn, Some(request.id)).await?;
        let action = match to {
            RequestState::Withdrawn => "request_withdrawn",
            _ => "request_refused",
        };
        self.tell(conn, by, action, request.id, json!({ "reason": reason }))
            .await
    }

    /// A request by its reference. It works after the account is gone.
    ///
    /// # Errors
    ///
    /// There is none, or the door is shut.
    pub async fn request_status(&self, request: Uuid) -> PrivacyResult<RequestStatus> {
        let mut conn = self.pool().acquire().await?;
        self.check_open(&mut conn).await?;
        status(&mut conn, request).await
    }

    /// Every request that is not over, soonest due first.
    ///
    /// # Errors
    ///
    /// The database did not answer, or the door is shut.
    pub async fn open_requests(&self) -> PrivacyResult<Vec<RequestStatus>> {
        let mut conn = self.pool().acquire().await?;
        self.check_open(&mut conn).await?;
        let open = status!("", "WHERE r.closed_at IS NULL ORDER BY r.due_at, r.id");
        Ok(sqlx::query_as(open).fetch_all(&mut *conn).await?)
    }

    /// All of a request, for staff. It is audited, because it says whom it is about.
    ///
    /// # Errors
    ///
    /// There is none, or the door is shut.
    pub async fn open_request(&self, request: Uuid, by: Uuid) -> PrivacyResult<RequestDetails> {
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let found = sqlx::query_as(status!(
            ", r.person_id, r.known_as, r.asked_by, r.checked_at, r.check_method, r.close_reason,
             (SELECT f.reader_id FROM privacy.export_file f WHERE f.request_id = r.id
                 ORDER BY f.created_at DESC LIMIT 1) AS reader_id",
            "WHERE r.id = $1"
        ));
        let found: Option<RequestDetails> = found.bind(request).fetch_optional(&mut *tx).await?;
        let found = found.ok_or(PrivacyError::NotFound)?;
        self.tell(&mut tx, by.into(), "request_opened", request, json!({}))
            .await?;
        tx.commit().await?;
        Ok(found)
    }

    /// Spend a proof on one file, write down who opened it, and give a link that lasts at
    /// most 5 minutes. Only the person it is about may, or the reader staff named for
    /// someone with no account.
    ///
    /// # Errors
    ///
    /// [`PrivacyError::NotFound`] if it is not theirs, not ready, or gone.
    /// [`PrivacyError::Proof`] if the proof is for anything else.
    /// [`PrivacyError::StorageFailed`] once the proof is spent.
    pub async fn open_export<P: AccountProduct>(
        &self,
        who: &Proved<'_, P>,
        request: Uuid,
    ) -> PrivacyResult<ExportLink> {
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let target = request.to_string();
        who.claim(&mut tx, &RequestKind::Export.purpose(), Some(&target))
            .await?;
        // Once a request has no person, only a reader named for it counts.
        let found: Option<(String, bool, f64)> = sqlx::query_as(
            "SELECT f.storage_key, r.person_id IS NOT NULL,
                 extract(epoch FROM f.expires_at - clock_timestamp())::float8
             FROM privacy.request r JOIN privacy.export_file f ON f.request_id = r.id
             WHERE r.id = $1 AND r.kind = 'export' AND r.state = 'done'
                 AND f.deleted_at IS NULL AND f.ready_at IS NOT NULL
                 AND f.expires_at > clock_timestamp()
                 AND CASE WHEN r.person_id IS NULL THEN f.reader_id ELSE r.person_id END = $2
             FOR SHARE OF r",
        )
        .bind(request)
        .bind(who.account)
        .fetch_optional(&mut *tx)
        .await?;
        let (key, own, seconds_left) = found.ok_or(PrivacyError::NotFound)?;
        let by = if own { By::Person } else { who.account.into() };
        self.tell(&mut tx, by, "export_opened", request, json!({}))
            .await?;
        tx.commit().await?;

        let failed = |error: &dyn std::fmt::Display| {
            tracing::warn!(%request, %error, "no link to an export was made");
            PrivacyError::StorageFailed
        };
        let left = Duration::from_secs_f64(seconds_left.max(1.0));
        let mut wanted = DownloadRequest::parse_key(&key)
            .map_err(|error| failed(&error))?
            .expires_in(left.min(LINK));
        wanted.filename = Some("your-data.zip".to_owned());
        let link = in_time(self.exports().signed_download_url(wanted)).await;
        let link = link.map_err(|error| failed(&error))?;
        Ok(ExportLink {
            url: link.url,
            expires_at: link.expires_at,
        })
    }

    pub(crate) async fn tell(
        &self,
        conn: &mut PgConnection,
        by: By,
        action: &str,
        request: Uuid,
        details: Value,
    ) -> PrivacyResult<()> {
        self.audit(conn, by, action, ("privacy.request", request), details)
            .await
    }

    /// Close each export whose identity was checked, and drop every file. After a restore,
    /// either may have been refused or withdrawn since the backup. Call it before the hold
    /// lock.
    pub(crate) async fn forget_exports(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> PrivacyResult<Vec<Uuid>> {
        let closed = sqlx::query_scalar(
            "UPDATE privacy.request SET state = 'withdrawn', closed_at = now(),
                 close_reason = 'restored', version = version + 1
             WHERE kind = 'export' AND state IN ('checked', 'running') RETURNING id",
        )
        .fetch_all(&mut **tx)
        .await?;
        lock_named(tx, &[HOLD_LOCK], LockSide::Alone).await?;
        drop_exports(tx, None).await?;
        Ok(closed)
    }
}

/// One open request of each kind for a person whose account is locked.
async fn refuse_second(
    conn: &mut PgConnection,
    kind: RequestKind,
    person: Uuid,
) -> PrivacyResult<()> {
    let open: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM privacy.request WHERE person_id = $1 AND kind = $2 AND closed_at IS NULL",
    )
    .bind(person)
    .bind(kind)
    .fetch_optional(conn)
    .await?;
    open.map_or(Ok(()), |id| Err(PrivacyError::AlreadyAsked(id)))
}

/// Save the row for a new file under a key nobody can guess, before it is sent. The one
/// before it goes. The request is locked.
pub(crate) async fn name_export(
    conn: &mut PgConnection,
    request: Uuid,
    reader: Option<Uuid>,
) -> PrivacyResult<String> {
    drop_exports(conn, Some(request)).await?;
    let key = format!("privacy-exports/{}.zip", Uuid::new_v4());
    name_file(conn, EXPORTS, &key).await?;
    sqlx::query(
        "INSERT INTO privacy.export_file (request_id, storage_key, reader_id) VALUES ($1, $2, $3)",
    )
    .bind(request)
    .bind(&key)
    .bind(reader)
    .execute(conn)
    .await?;
    Ok(key)
}

/// Drop the live file of one request, or of all.
async fn drop_exports(conn: &mut PgConnection, request: Option<Uuid>) -> PrivacyResult<()> {
    let keys: Vec<String> = sqlx::query_scalar(
        "UPDATE privacy.export_file SET deleted_at = now()
         WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR request_id = $1) RETURNING storage_key",
    )
    .bind(request)
    .fetch_all(&mut *conn)
    .await?;
    drop_files(conn, keys.into_iter().map(export_named).collect()).await
}

pub(crate) fn export_named(key: String) -> (String, String) {
    (EXPORTS.to_owned(), key)
}
