//! Asking for an export or a deletion, proving who asks, and fetching the file.
//!
//! `approve`, `begin` and `carry` take a deletion on from here.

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

use crate::approve::OWN;
use crate::error::{PrivacyError, PrivacyResult};
use crate::files::{drop_files, name_file};
use crate::holds::lock_live_account;
use crate::log::in_time;
use crate::parts::EXPORTS;
use crate::start::By;
use crate::Privacy;

/// The longest a link to a file works.
const LINK: Duration = Duration::from_secs(300);
/// The most rows one page of requests or holds returns.
pub(crate) const MAX_PAGE: u32 = 200;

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

/// Whether a staff request page shows open requests, finished ones, or both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RequestGroup {
    /// Not yet finished, soonest due first.
    Open,
    /// Not yet finished and due before the database's `now()`, soonest due first. Always a
    /// subset of `Open`.
    Overdue,
    /// Finished (`done`, `refused`, or `withdrawn`), newest closed first.
    Closed,
    /// Both open and finished, newest received first.
    #[default]
    All,
}

/// Which requests to list on a staff page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestFilter {
    pub group: RequestGroup,
    pub kind: Option<RequestKind>,
}

/// One request in a staff page. It names nobody: call [`Privacy::open_request`] to see
/// whom it is about.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct StaffRequest {
    #[sqlx(flatten)]
    pub status: RequestStatus,
    /// A finished export file is waiting for this staff member as its named reader.
    pub waits_for_me: bool,
}

/// A page of requests for staff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestPage {
    pub requests: Vec<StaffRequest>,
    /// How many requests match the filter in all.
    pub total: u64,
}

/// How an account may open one finished export file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportAccess {
    /// Their own export.
    Own,
    /// An export for someone with no account, which they were named to review.
    NamedReader,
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
    /// The rule about people that asked.
    pub rule: Option<String>,
    pub approved_at: Option<DateTime<Utc>>,
    /// When a deletion starts, once the warning was sent.
    pub start_after: Option<DateTime<Utc>>,
    /// Since then something outside, such as a subscription, may have been cancelled for
    /// it. Tell them if you refuse it after all.
    pub prepared_at: Option<DateTime<Utc>>,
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

    pub(crate) fn is_proved(&self) -> bool {
        let says_how = { self.how.as_deref() }.is_some_and(|how| !how.trim().is_empty());
        self.proved_at.is_some() && says_how
    }

    fn is_sound(&self, now: DateTime<Utc>) -> bool {
        let time = match (self.from, self.to) {
            (None, None) => true,
            (Some(from), Some(to)) => self.is_proved() && from < to && to <= now,
            _ => false,
        };
        // Compared as it is stored, so it must be written as an account's would be.
        let value = match self.kind {
            KnownAsKind::Address => self.value.split_once('@').is_some_and(|(name, host)| {
                let is_plain = |c: char| c.is_ascii() && !c.is_whitespace() && c != '@';
                !name.is_empty()
                    && !name.contains(char::is_whitespace)
                    && !host.is_empty()
                    && host.chars().all(is_plain)
            }),
            KnownAsKind::OldId => !self.value.trim().is_empty(),
        };
        time && value && self.how.as_deref() != Some(OWN)
    }
}

/// What staff say someone was known as, ready to save.
pub(crate) fn tidy(mut known_as: Vec<KnownAs>, now: DateTime<Utc>) -> PrivacyResult<Vec<KnownAs>> {
    for one in &mut known_as {
        if one.kind == KnownAsKind::Address {
            one.value = one.value.trim().to_owned();
        }
    }
    match known_as.iter().all(|one| one.is_sound(now)) {
        true => Ok(known_as),
        false => Err(PrivacyError::Invalid("a time or an address is wrong")),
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

pub(crate) async fn status(conn: &mut PgConnection, id: Uuid) -> PrivacyResult<RequestStatus> {
    let found = sqlx::query_as(status!("", "WHERE r.id = $1"));
    let found = found.bind(id).fetch_optional(conn).await?;
    found.ok_or(PrivacyError::NotFound)
}

#[derive(FromRow)]
struct OpenableExport {
    storage_key: String,
    is_own: bool,
    seconds_left: f64,
}

/// The one check for whether `account` may open `request`'s finished export file.
/// Shared by [`Privacy::export_access`] and [`Privacy::open_export`] so they cannot disagree.
async fn openable_export(
    conn: &mut PgConnection,
    request: Uuid,
    account: Uuid,
    lock: bool,
) -> Result<Option<OpenableExport>, sqlx::Error> {
    // Once a request has no person, only a reader named for it counts.
    const QUERY: &str = "SELECT f.storage_key, r.person_id IS NOT NULL AS is_own,
             extract(epoch FROM f.expires_at - clock_timestamp())::float8 AS seconds_left
         FROM privacy.request r JOIN privacy.export_file f ON f.request_id = r.id
         WHERE r.id = $1 AND r.kind = 'export' AND r.state = 'done'
             AND f.deleted_at IS NULL AND f.ready_at IS NOT NULL
             AND f.expires_at > clock_timestamp()
             AND CASE WHEN r.person_id IS NULL THEN f.reader_id ELSE r.person_id END = $2";
    let sql = if lock {
        format!("{QUERY} FOR SHARE OF r")
    } else {
        QUERY.to_owned()
    };
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(request)
        .bind(account)
        .fetch_optional(conn)
        .await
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

    /// Is it an export that is still to be built?
    pub(crate) fn is_to_build(&self) -> bool {
        let open = matches!(self.state, RequestState::Checked | RequestState::Running);
        self.kind == RequestKind::Export && open
    }
}

impl Privacy {
    /// Save a request from someone signed in, in your transaction, and spend their proof.
    /// Give them the ID as a reference. A job builds an export and says when it is ready, or
    /// has a deletion approved.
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
        self.refuse_second(conn, kind, who.account).await?;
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
        self.queue_request(conn, kind, id).await?;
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
            self.refuse_second(&mut tx, new.kind, person).await?;
        } else if new.known_as.is_empty() {
            return Err(PrivacyError::Invalid("say who it is about"));
        }
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *tx)
            .await?;
        if new.received_at > now {
            return Err(PrivacyError::Invalid("it cannot have come later than now"));
        }
        let known_as = tidy(new.known_as, now)?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO privacy.request (kind, person_id, known_as, asked_by, received_at, due_at)
             VALUES ($1, $2, $3, 'staff', $4, $4 + make_interval(days => $5)) RETURNING id",
        )
        .bind(new.kind)
        .bind(new.person)
        .bind((!known_as.is_empty()).then_some(Json(&known_as)))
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
            tidy(identity.known_as, locked.now)?
        };
        if identity.method.trim().is_empty() {
            return Err(PrivacyError::Invalid("say how they were checked"));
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
        self.queue_request(&mut tx, locked.kind, request).await?;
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

    /// One open request of each kind for a person, whose account is locked. Their own wish
    /// takes the place of a rule's, which ends when they sign in.
    async fn refuse_second(
        &self,
        conn: &mut PgConnection,
        kind: RequestKind,
        person: Uuid,
    ) -> PrivacyResult<()> {
        let open: Option<(Uuid, bool)> = sqlx::query_as(
            "SELECT id, asked_by = 'schedule' AND started_at IS NULL FROM privacy.request
             WHERE person_id = $1 AND kind = $2 AND closed_at IS NULL FOR UPDATE",
        )
        .bind(person)
        .bind(kind)
        .fetch_optional(&mut *conn)
        .await?;
        match open {
            None => Ok(()),
            Some((id, false)) => Err(PrivacyError::AlreadyAsked(id)),
            Some((id, true)) => {
                let locked = Locked::read(conn, id).await?;
                self.close(conn, &locked, RequestState::Withdrawn, "replaced", By::App)
                    .await
            }
        }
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
    /// This does not check who is asking; the product decides who may see staff pages.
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

    /// A page of requests for staff, open or over, by kind, with a total. Open requests
    /// come soonest due first; overdue ones (open and due before the database's `now()`)
    /// too; closed ones come newest closed first; all come newest received first. A page
    /// holds at most 200.
    ///
    /// `limit: 0` gives an empty page with the true `total`, so a count can skip reading
    /// rows.
    ///
    /// Each entry says whether a finished export file waits for `staff` as its named
    /// reader, and until when. It names nobody: call [`open_request`](Self::open_request)
    /// to see whom a request is about.
    ///
    /// This does not check whether `staff` is allowed to see requests; the product decides
    /// who may see staff pages.
    ///
    /// # Errors
    ///
    /// The database did not answer, or the door is shut.
    pub async fn list_requests(
        &self,
        staff: Uuid,
        filter: &RequestFilter,
        limit: u32,
        offset: u64,
    ) -> PrivacyResult<RequestPage> {
        let mut conn = self.pool().acquire().await?;
        self.check_open(&mut conn).await?;
        let (group_where, order) = match filter.group {
            RequestGroup::Open => ("r.closed_at IS NULL", "r.due_at ASC, r.id ASC"),
            RequestGroup::Overdue => (
                "r.closed_at IS NULL AND r.due_at < now()",
                "r.due_at ASC, r.id ASC",
            ),
            RequestGroup::Closed => ("r.closed_at IS NOT NULL", "r.closed_at DESC, r.id DESC"),
            RequestGroup::All => ("TRUE", "r.received_at DESC, r.id DESC"),
        };
        let count_sql = format!(
            "SELECT count(*) FROM privacy.request r
             WHERE {group_where} AND ($1::text IS NULL OR r.kind = $1)"
        );
        let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count_sql))
            .bind(filter.kind.map(RequestKind::as_str))
            .fetch_one(&mut *conn)
            .await?;
        let page_sql = format!(
            "{} WHERE {group_where} AND ($2::text IS NULL OR r.kind = $2)
             ORDER BY {order} LIMIT $3 OFFSET $4",
            status!(
                ", EXISTS (SELECT FROM privacy.export_file f
                     WHERE f.request_id = r.id AND r.kind = 'export' AND r.state = 'done'
                         AND r.person_id IS NULL AND f.deleted_at IS NULL
                         AND f.ready_at IS NOT NULL AND f.expires_at > now()
                         AND f.reader_id = $1) AS waits_for_me",
                ""
            ),
        );
        let requests = sqlx::query_as(sqlx::AssertSqlSafe(page_sql))
            .bind(staff)
            .bind(filter.kind.map(RequestKind::as_str))
            .bind(i64::from(limit.min(MAX_PAGE)))
            .bind(i64::try_from(offset).unwrap_or(i64::MAX))
            .fetch_all(&mut *conn)
            .await?;
        Ok(RequestPage {
            requests,
            total: u64::try_from(total).unwrap_or_default(),
        })
    }

    /// One person's own requests, newest first, up to `limit` (at most 200), with when each
    /// live export file expires.
    ///
    /// This does not check who is signed in: pass the signed-in account's ID, never one
    /// from a request parameter.
    ///
    /// # Errors
    ///
    /// The database did not answer, or the door is shut.
    pub async fn person_requests(
        &self,
        person: Uuid,
        limit: u32,
    ) -> PrivacyResult<Vec<RequestStatus>> {
        let mut conn = self.pool().acquire().await?;
        self.check_open(&mut conn).await?;
        let own = status!(
            "",
            "WHERE r.person_id = $1 ORDER BY r.received_at DESC, r.id DESC LIMIT $2"
        );
        Ok(sqlx::query_as(own)
            .bind(person)
            .bind(i64::from(limit.min(MAX_PAGE)))
            .fetch_all(&mut *conn)
            .await?)
    }

    /// Whether `account` may open the finished export file of `request`, and whether it is
    /// their own or one they were named to review.
    ///
    /// Returns `Ok(None)` when the request does not exist, is not a finished export, has
    /// no live file, or belongs to someone else. This does not check who is signed in,
    /// spend a proof, or audit anything: [`open_export`](Self::open_export) shares the
    /// same test and makes the real check again.
    ///
    /// # Errors
    ///
    /// The database did not answer, or the door is shut.
    pub async fn export_access(
        &self,
        request: Uuid,
        account: Uuid,
    ) -> PrivacyResult<Option<ExportAccess>> {
        let mut conn = self.pool().acquire().await?;
        self.check_open(&mut conn).await?;
        let found = openable_export(&mut conn, request, account, false).await?;
        Ok(found.map(|export| {
            if export.is_own {
                ExportAccess::Own
            } else {
                ExportAccess::NamedReader
            }
        }))
    }

    /// All of a request, for staff. It is audited, because it says whom it is about.
    ///
    /// This does not check whether `by` is allowed to view requests; the product decides
    /// who may see staff pages.
    ///
    /// # Errors
    ///
    /// There is none, or the door is shut.
    pub async fn open_request(&self, request: Uuid, by: Uuid) -> PrivacyResult<RequestDetails> {
        let mut tx = self.begin_quick().await?;
        self.check_open(&mut tx).await?;
        let found = sqlx::query_as(status!(
            ", r.person_id, r.known_as, r.asked_by, r.rule, r.approved_at, r.start_after,
             r.prepared_at, r.checked_at, r.check_method, r.close_reason,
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
        let found = openable_export(&mut tx, request, who.account, true)
            .await?
            .ok_or(PrivacyError::NotFound)?;
        let by = if found.is_own {
            By::Person
        } else {
            who.account.into()
        };
        self.tell(&mut tx, by, "export_opened", request, json!({}))
            .await?;
        tx.commit().await?;

        let failed = |error: &dyn std::fmt::Display| {
            tracing::warn!(%request, %error, "no link to an export was made");
            PrivacyError::StorageFailed
        };
        let left = Duration::from_secs_f64(found.seconds_left.max(1.0));
        let mut wanted = DownloadRequest::parse_key(&found.storage_key)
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
pub(crate) async fn drop_exports(
    conn: &mut PgConnection,
    request: Option<Uuid>,
) -> PrivacyResult<()> {
    let keys: Vec<String> = sqlx::query_scalar(
        "UPDATE privacy.export_file SET deleted_at = now()
         WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR request_id = $1) RETURNING storage_key",
    )
    .bind(request)
    .fetch_all(&mut *conn)
    .await?;
    drop_files(conn, keys.into_iter().map(export_named).collect(), None).await
}

pub(crate) fn export_named(key: String) -> (String, String) {
    (EXPORTS.to_owned(), key)
}
