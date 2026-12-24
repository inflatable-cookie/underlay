//! Stops on an address: adding, checking, listing and lifting them.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#suppression-deliverysuppression).

use std::fmt;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_email::{EmailAddress, MessageKind};
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::consent::{current, Current, Whose};
use crate::delivery::{Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::{LiveKeys, Lookup};
use crate::lift::{covered_by_lift, OptionalMail, OwnStops};
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::purposes::StoredPurposes;
use crate::restore::is_held;
use crate::words::{ErasureKind, SuppressionReason, SuppressionScope, SuppressionSource};

/// Why a message was skipped.
pub(crate) const SUPPRESSED: &str = "suppressed";
const NO_CONSENT: &str = "no_consent";
/// The reason on a stop that another already covers.
pub(crate) const MERGED: &str = "merged";
/// The reason on a stop its owner lifted by agreeing again.
pub(crate) const AGREED: &str = "agreed_again";

/// A stop to add. Each constructor allows only what its reason may cover.
#[derive(Clone)]
pub struct Stop {
    pub(crate) address: EmailAddress,
    pub(crate) scope: SuppressionScope,
    pub(crate) reason: SuppressionReason,
    pub(crate) source: SuppressionSource,
    pub(crate) owner: StopOwner,
}

/// Whose an `unsubscribed` stop is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StopOwner {
    Person(Uuid),
    /// Someone known only by the address.
    Contact,
    /// A person whose records are being deleted. Only a hash is kept.
    Erasure(Uuid),
}

impl Stop {
    /// Mail to the address does not arrive. Stops everything, codes included.
    pub fn hard_bounce(address: EmailAddress) -> Self {
        Self::fact(
            address,
            SuppressionScope::All,
            SuppressionReason::HardBounce,
        )
    }

    /// Somebody marked a message as spam. Never stops service mail.
    pub fn complaint(address: EmailAddress) -> Self {
        let scope = SuppressionScope::Optional;
        Self::fact(address, scope, SuppressionReason::Complaint)
    }

    /// Staff stopped the address. Also right for an old stop with no clear
    /// reason: say whether it stopped codes.
    pub fn operator_block(address: EmailAddress, codes_too: bool) -> Self {
        let scope = if codes_too {
            SuppressionScope::All
        } else {
            SuppressionScope::Optional
        };
        Self {
            source: SuppressionSource::Staff,
            ..Self::fact(address, scope, SuppressionReason::OperatorBlock)
        }
    }

    /// Someone turned one purpose off.
    pub fn unsubscribed(
        address: EmailAddress,
        purpose: impl Into<String>,
        owner: StopOwner,
        source: SuppressionSource,
    ) -> Self {
        Self {
            address,
            scope: SuppressionScope::Purpose(purpose.into()),
            reason: SuppressionReason::Unsubscribed,
            source,
            owner,
        }
    }

    /// Someone turned every optional message off.
    pub fn unsubscribed_from_all(
        address: EmailAddress,
        owner: StopOwner,
        source: SuppressionSource,
    ) -> Self {
        Self {
            scope: SuppressionScope::Optional,
            ..Self::unsubscribed(address, "", owner, source)
        }
    }

    fn fact(address: EmailAddress, scope: SuppressionScope, reason: SuppressionReason) -> Self {
        Self {
            address,
            scope,
            reason,
            source: SuppressionSource::Event,
            owner: StopOwner::Contact,
        }
    }
}

impl fmt::Debug for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stop")
            .field("scope", &self.scope)
            .field("reason", &self.reason)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// Whether mail may go to somebody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a stop must be obeyed"]
pub enum StopCheck {
    Clear,
    /// A stop at the address, or one they made themselves at another, covers this purpose.
    Stopped,
    /// They have not agreed to this purpose, or have turned it off.
    NoConsent,
    /// The person's records are being deleted.
    Erased,
    /// The database came back from a backup, and mail of this kind has not been
    /// released since. Keep the message and try later.
    Held,
}

/// One live stop, for support.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeldStop {
    pub id: Uuid,
    /// As stored. A newer build may have stored one this one does not know.
    pub scope: String,
    pub reason: String,
    pub source: String,
    pub person_id: Option<Uuid>,
    /// Part of an erasure. It still stops mail.
    pub erased: bool,
    pub message_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub stopped_at: DateTime<Utc>,
}

/// When someone last proved they control an address, by a code used there.
#[derive(Clone)]
pub struct AddressProof {
    pub address: EmailAddress,
    /// By the database's clock, as `underlay-auth` stores it. One from a clock that is
    /// ahead could pass for newer than a stop that came after it.
    pub proved_at: DateTime<Utc>,
}

impl fmt::Debug for AddressProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AddressProof([REDACTED])")
    }
}

/// Why support lifted a stop. Notes go in the product's audit row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseReason {
    /// The person asked for mail again.
    Asked,
    /// Mail to the address arrives again.
    AddressWorks,
    /// It should never have been added.
    Mistake,
}

impl ReleaseReason {
    /// The stored word.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asked => "asked",
            Self::AddressWorks => "address_works",
            Self::Mistake => "mistake",
        }
    }
}

/// What was lifted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Released {
    pub stops: Vec<Uuid>,
    /// Whether a stop on all optional mail is still in force for them. Always `NotStopped`
    /// when a contact turns something off, because that needs no proof of the address.
    pub optional: OptionalMail,
}

/// The address a stop is for.
#[derive(Clone, Copy)]
pub(crate) enum At<'a> {
    Address(&'a CanonicalAddress),
    /// Only a key ID and a hash are left of it.
    Hash(&'a str, &'a [u8]),
}

impl At<'_> {
    fn lookup(self, keys: &LiveKeys<'_>) -> Lookup {
        match self {
            Self::Address(canonical) => keys.address_lookup([canonical]),
            Self::Hash(key, hash) => Lookup {
                keys: vec![key.to_owned()],
                hashes: vec![hash.to_vec()],
            },
        }
    }

    /// The key ID and hash to store.
    fn stored(self, keys: &LiveKeys<'_>) -> DeliveryResult<(String, Vec<u8>)> {
        Ok(match self {
            Self::Address(canonical) => {
                let hash = keys.address(canonical)?;
                (hash.key_id().to_owned(), hash.hash().to_vec())
            }
            Self::Hash(key, hash) => (key.to_owned(), hash.to_vec()),
        })
    }
}

/// A stop about to be stored, after every check.
pub(crate) struct NewStop<'a> {
    pub(crate) at: At<'a>,
    /// `None` keeps only the hash.
    pub(crate) address: Option<&'a EmailAddress>,
    pub(crate) scope: SuppressionScope,
    pub(crate) reason: SuppressionReason,
    pub(crate) source: SuppressionSource,
    pub(crate) person: Option<Uuid>,
    pub(crate) erasure: Option<Uuid>,
    pub(crate) message: Option<Uuid>,
    /// `None` is now. A time in the future counts as now.
    pub(crate) stopped_at: Option<DateTime<Utc>>,
}

/// A stored stop, and whether it was there before.
pub(crate) struct Kept {
    pub(crate) id: Uuid,
    pub(crate) repeated: bool,
}

impl Delivery {
    /// Add a stop, or move an existing one of the same owner forward.
    ///
    /// A stop for a person whose records are being deleted is kept as a hash.
    pub async fn suppress(&self, conn: &mut PgConnection, stop: &Stop) -> DeliveryResult<()> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.suppress_in(conn, stop, None).await;
        entered.leave(conn, result).await
    }

    /// Record a historical stop in the caller's transaction with source
    /// `import`. A later lift takes precedence. Future times count as now.
    ///
    /// Uses the same key, person, address and erasure locks as [`suppress`](Self::suppress).
    pub async fn import_stop(
        &self,
        conn: &mut PgConnection,
        stop: &Stop,
        stopped_at: DateTime<Utc>,
    ) -> DeliveryResult<()> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.suppress_in(conn, stop, Some(stopped_at)).await;
        entered.leave(conn, result).await
    }

    async fn suppress_in(
        &self,
        conn: &mut PgConnection,
        stop: &Stop,
        stopped_at: Option<DateTime<Utc>>,
    ) -> DeliveryResult<()> {
        let canonical = CanonicalAddress::new(&stop.address)?;
        let keys = self.live_keys(conn).await?;
        let (person, mut erasure) = match stop.owner {
            StopOwner::Person(person) => (Some(person), None),
            StopOwner::Contact => (None, None),
            StopOwner::Erasure(erasure) => (None, Some(erasure)),
        };
        lock_people(conn, person).await?;
        lock_addresses(conn, [&canonical]).await?;
        if let Some(erasure) = erasure {
            sqlx::query("SELECT FROM delivery.erasure WHERE id = $1 FOR NO KEY UPDATE")
                .bind(erasure)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or(DeliveryError::ErasureNotStarted)?;
        } else if let Some(person) = person {
            erasure = erasure_of(conn, person).await?;
            lock_erasures(conn, erasure).await?;
        }
        let scopes = optional_purpose(conn, &stop.scope).await?;
        let lookup = keys.address_lookup([&canonical]);
        // Late news about someone deleted names only the address. It cannot be told
        // from news about a contact who came back, and a hash stops both.
        let mut hash_only = erasure.is_some();
        let mut erased = Erasures::none();
        if person.is_none() && erasure.is_none() {
            erased = Erasures::given(conn, &lookup).await?;
            lock_erasures(conn, erased.ids()).await?;
            hash_only = !erased.is_empty();
            let late = stop.source == SuppressionSource::Event;
            erasure = erased.owner(stop.reason).filter(|_| late);
        }
        if let Some(at) = stopped_at {
            let owners = erased.ids();
            let whose = match (stop.reason, erasure.or(person)) {
                (SuppressionReason::Unsubscribed, Some(owner)) => LiftOf::Owner(owner),
                (SuppressionReason::Unsubscribed, None) => LiftOf::Nobody(&owners),
                _ => LiftOf::Anyone,
            };
            // They lift a stop on everything at every address at once.
            let wide = stop.reason == SuppressionReason::Unsubscribed
                && stop.scope == SuppressionScope::Optional
                && erasure.is_none();
            if (wide && covered_by_lift(conn, person, &lookup, at).await?)
                || lifted_since(conn, &lookup, &scopes, stop.reason, whose, at).await?
            {
                return Ok(());
            }
        }
        let new = NewStop {
            at: At::Address(&canonical),
            address: (!hash_only).then_some(&stop.address),
            scope: stop.scope.clone(),
            reason: stop.reason,
            source: stopped_at.map_or(stop.source, |_| SuppressionSource::Import),
            person: person.filter(|_| erasure.is_none()),
            erasure,
            message: None,
            stopped_at,
        };
        keep(conn, &keys, &new).await.map(drop)
    }

    /// Whether anything here stops mail for this purpose: a stop at the address, one the
    /// person made themselves at any address, their own
    /// answer, or no answer where one is needed.
    ///
    /// Call it in the transaction that claims the message.
    ///
    /// It does not know whether a person ever proved the address. Send optional mail
    /// only to one they have, or anyone could sign up somebody else's.
    ///
    /// # Errors
    ///
    /// Do not send after any error.
    pub async fn check_stops(
        &self,
        conn: &mut PgConnection,
        who: &Recipient,
        purpose: &str,
    ) -> DeliveryResult<StopCheck> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.check_stops_in(conn, who, purpose).await;
        entered.leave(conn, result).await
    }

    async fn check_stops_in(
        &self,
        conn: &mut PgConnection,
        who: &Recipient,
        purpose: &str,
    ) -> DeliveryResult<StopCheck> {
        let address = who.address.as_ref().ok_or(DeliveryError::NoAddress)?;
        let canonical = CanonicalAddress::new(address)?;
        let keys = self.live_keys(conn).await?;
        lock_people(conn, who.person).await?;
        lock_addresses(conn, [&canonical]).await?;
        if let Some(person) = who.person {
            if erasure_of(conn, person).await?.is_some() {
                return Ok(StopCheck::Erased);
            }
        }
        let purposes = StoredPurposes::read(conn).await?;
        let kind = self.purposes.kind(&purposes, purpose)?;
        let refused = self
            .refused(conn, &keys, &purposes, who.person, &canonical, purpose)
            .await?;
        if let Some(reason) = refused {
            Ok(if reason == SUPPRESSED {
                StopCheck::Stopped
            } else {
                StopCheck::NoConsent
            })
        } else if is_held(conn, kind, self.settings.restore).await? {
            Ok(StopCheck::Held)
        } else {
            Ok(StopCheck::Clear)
        }
    }

    /// Why a stop, or their own answer, holds back mail for this purpose. Needs the
    /// locks of the person and the address.
    pub(crate) async fn refused(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        purposes: &StoredPurposes,
        person: Option<Uuid>,
        canonical: &CanonicalAddress,
        purpose: &str,
    ) -> DeliveryResult<Option<&'static str>> {
        let kind = self.purposes.kind(purposes, purpose)?;
        let chain = purposes.chain(purpose);
        let mut no = None;
        let mut came_back = None;
        if kind == MessageKind::Optional {
            let here = keys.address_lookup([canonical]);
            let whose = Whose::of(person, &here);
            let (refusal, answer) = self
                .own_refusal(conn, purposes, whose, purpose, &chain)
                .await?;
            no = refusal;
            // A contact cannot be told from whoever had the address before.
            came_back = person
                .and(answer)
                .and_then(|answer| answer.came_back(&here));
        }
        let stopped = stopped(conn, keys, canonical, kind, &chain, came_back).await?;
        Ok(if stopped { Some(SUPPRESSED) } else { no })
    }

    /// Why their own answer, or a stop they made themselves at any address, holds back an
    /// optional message. In the app and by email alike. Gives the answer too.
    async fn own_refusal(
        &self,
        conn: &mut PgConnection,
        purposes: &StoredPurposes,
        whose: Whose<'_>,
        purpose: &str,
        chain: &[&str],
    ) -> DeliveryResult<(Option<&'static str>, Option<Current>)> {
        let names: Vec<_> = chain.iter().map(|&key| key.to_owned()).collect();
        let answer = current(conn, whose, &names).await?;
        let own = OwnStops::read(conn, whose).await?;
        let off = own.all_off_at();
        let agreed_at = answer
            .as_ref()
            .filter(|answer| answer.is_granted())
            .map(|answer| answer.decided_at);
        let no = if answer.is_some() && agreed_at.is_none() {
            Some(SuppressionReason::Unsubscribed.as_str())
        } else if answer.is_none() && self.purposes.needs_consent(purposes, purpose) {
            Some(NO_CONSENT)
        } else if own.block(chain, agreed_at) {
            Some(SUPPRESSED)
        } else if off.is_some_and(|off| agreed_at.is_none_or(|agreed| agreed <= off)) {
            // They turned everything off once, and nothing starts again without a yes from
            // after that.
            Some(NO_CONSENT)
        } else {
            None
        };
        Ok((no, answer))
    }

    /// The same for a message in the app. It goes to no address, so only the person's own
    /// stops count. Needs the person's lock.
    pub(crate) async fn refused_in_app(
        &self,
        conn: &mut PgConnection,
        purposes: &StoredPurposes,
        person: Uuid,
        purpose: &str,
    ) -> DeliveryResult<Option<&'static str>> {
        if self.purposes.kind(purposes, purpose)? == MessageKind::Service {
            return Ok(None);
        }
        let chain = purposes.chain(purpose);
        let (no, _) = self
            .own_refusal(conn, purposes, Whose::Person(person), purpose, &chain)
            .await?;
        Ok(no)
    }

    /// Every live stop at an address, for support.
    pub async fn stops_at(
        &self,
        conn: &mut PgConnection,
        address: &EmailAddress,
    ) -> DeliveryResult<Vec<HeldStop>> {
        let canonical = CanonicalAddress::new(address)?;
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = async {
            let lookup = self.live_keys(conn).await?.address_lookup([&canonical]);
            type Row = (
                Uuid,
                String,
                String,
                String,
                Option<Uuid>,
                bool,
                Option<Uuid>,
                DateTime<Utc>,
                DateTime<Utc>,
            );
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT id, scope, reason, source, person_id, erasure_id IS NOT NULL, message_id,
                        created_at, stopped_at
                 FROM delivery.suppression
                 WHERE released_at IS NULL AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($1::text[], $2::bytea[]))
                 ORDER BY stopped_at, id",
            )
            .bind(&lookup.keys)
            .bind(&lookup.hashes)
            .fetch_all(&mut *conn)
            .await?;
            Ok(rows
                .into_iter()
                .map(
                    |(
                        id,
                        scope,
                        reason,
                        source,
                        person_id,
                        erased,
                        message_id,
                        created_at,
                        stopped_at,
                    )| HeldStop {
                        id,
                        scope,
                        reason,
                        source,
                        person_id,
                        erased,
                        message_id,
                        created_at,
                        stopped_at,
                    },
                )
                .collect())
        }
        .await;
        entered.leave(conn, result).await
    }

    /// Lift one stop for support, and its copies under other keys.
    ///
    /// `by` is the staff member. The product checks they may do it and writes the
    /// audit row. A stop someone made for themselves can only be lifted by them:
    /// for one purpose with [`record_consent`](Self::record_consent), and on everything
    /// with [`lift_own_stop`](Self::lift_own_stop). One that names nobody needs a
    /// proof of the address newer than the stop. This does not lift the
    /// provider's own block.
    pub async fn release(
        &self,
        conn: &mut PgConnection,
        address: &EmailAddress,
        stop: Uuid,
        by: Uuid,
        reason: ReleaseReason,
        proof: Option<&AddressProof>,
    ) -> DeliveryResult<Released> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self
            .release_in(conn, address, stop, by, reason, proof)
            .await;
        entered.leave(conn, result).await
    }

    async fn release_in(
        &self,
        conn: &mut PgConnection,
        address: &EmailAddress,
        stop: Uuid,
        by: Uuid,
        reason: ReleaseReason,
        proof: Option<&AddressProof>,
    ) -> DeliveryResult<Released> {
        let canonical = CanonicalAddress::new(address)?;
        let keys = self.live_keys(conn).await?;
        lock_addresses(conn, [&canonical]).await?;
        let lookup = keys.address_lookup([&canonical]);
        // The erasure comes before its rows in the lock order.
        let erasure: Option<Uuid> =
            sqlx::query_scalar("SELECT erasure_id FROM delivery.suppression WHERE id = $1")
                .bind(stop)
                .fetch_optional(&mut *conn)
                .await?
                .flatten();
        lock_erasures(conn, erasure).await?;
        type Row = (String, String, Option<Uuid>, Option<Uuid>, DateTime<Utc>);
        let (scope, stored_reason, person, erasure, since): Row = sqlx::query_as(
            "SELECT s.scope, s.reason, s.person_id, s.erasure_id,
                    greatest(s.stopped_at, e.started_at)
             FROM delivery.suppression s LEFT JOIN delivery.erasure e ON e.id = s.erasure_id
             WHERE s.id = $1 AND s.released_at IS NULL AND s.erasure_id IS NOT DISTINCT FROM $4
                 AND (s.address_key_id, s.address_hash) IN
                     (SELECT * FROM unnest($2::text[], $3::bytea[]))",
        )
        .bind(stop)
        .bind(&lookup.keys)
        .bind(&lookup.hashes)
        .bind(erasure)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DeliveryError::StopNotFound)?;
        let unsubscribed = stored_reason == SuppressionReason::Unsubscribed.as_str();
        if unsubscribed && person.is_some() {
            return Err(DeliveryError::StopHasOwner);
        }
        // A purpose may have been renamed since, and its stops are then one.
        let scopes = match SuppressionScope::parse(&scope) {
            Some(known) => match optional_purpose(conn, &known).await {
                Err(DeliveryError::PurposeUnknown { .. } | DeliveryError::NotOptional { .. }) => {
                    vec![scope]
                }
                scopes => scopes?,
            },
            None => vec![scope],
        };
        if unsubscribed {
            let latest = latest(conn, &lookup, &scopes, &stored_reason, erasure).await?;
            let since = latest.max(Some(since)).unwrap_or(since);
            proved_since(conn, proof, &canonical, since).await?;
        }
        let mut released = lift(
            conn,
            &lookup,
            &scopes,
            &stored_reason,
            erasure.or(person),
            Some(by),
            reason.as_str(),
        )
        .await?;
        released.optional = self.optional_mail_at(conn, &keys, None, &canonical).await?;
        Ok(released)
    }
}

/// Whether a live stop at this address holds back such a message. Needs the
/// address lock.
///
/// `came_back` is when the person proved this address, if they have agreed to the
/// purpose themselves. It passes over an unsubscribe from before then that is nobody's
/// or a deleted person's.
async fn stopped(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    canonical: &CanonicalAddress,
    kind: MessageKind,
    purposes: &[&str],
    came_back: Option<DateTime<Utc>>,
) -> DeliveryResult<bool> {
    let lookup = keys.address_lookup([canonical]);
    let live: Vec<(String, String, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT s.scope, s.reason,
                CASE WHEN s.person_id IS NULL OR s.erasure_id IS NOT NULL
                    THEN greatest(s.stopped_at, e.started_at) END
         FROM delivery.suppression s LEFT JOIN delivery.erasure e ON e.id = s.erasure_id
         WHERE s.released_at IS NULL AND (s.address_key_id, s.address_hash) IN
             (SELECT * FROM unnest($1::text[], $2::bytea[]))",
    )
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .fetch_all(conn)
    .await?;
    Ok(live.iter().any(|(scope, reason, nobodys_since)| {
        let passed_over = came_back
            .zip(*nobodys_since)
            .is_some_and(|(proved, since)| proved > since)
            && is_own_purpose(scope, reason, purposes);
        !passed_over && blocks(scope, reason, kind, purposes)
    }))
}

/// The erasure this person's records are in. Needs their lock.
pub(crate) async fn erasure_of(
    conn: &mut PgConnection,
    person: Uuid,
) -> DeliveryResult<Option<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM delivery.erasure WHERE person_id = $1")
            .bind(person)
            .fetch_optional(conn)
            .await?,
    )
}

/// An unsubscribe from just this purpose, under any of its names.
pub(crate) fn is_own_purpose(scope: &str, reason: &str, purposes: &[&str]) -> bool {
    reason == SuppressionReason::Unsubscribed.as_str()
        && matches!(SuppressionScope::parse(scope),
            Some(SuppressionScope::Purpose(key)) if purposes.contains(&key.as_str()))
}

/// Every stored scope that means the same as this one. Refuses a purpose that is
/// unknown or cannot be turned off.
pub(crate) async fn optional_purpose(
    conn: &mut PgConnection,
    scope: &SuppressionScope,
) -> DeliveryResult<Vec<String>> {
    let SuppressionScope::Purpose(key) = scope else {
        return Ok(vec![scope.to_string()]);
    };
    Ok(scopes_of(&optional_chain(conn, key).await?))
}

/// Every name an optional purpose has had. Refuses one that is unknown or cannot be
/// turned off.
pub(crate) async fn optional_chain(
    conn: &mut PgConnection,
    key: &str,
) -> DeliveryResult<Vec<String>> {
    let purposes = StoredPurposes::read(conn).await?;
    match purposes.is_optional(key) {
        None => Err(DeliveryError::PurposeUnknown { key: key.into() }),
        Some(false) => Err(DeliveryError::NotOptional { key: key.into() }),
        Some(true) => Ok(purposes.chain(key).into_iter().map(str::to_owned).collect()),
    }
}

pub(crate) fn scopes_of(purposes: &[String]) -> Vec<String> {
    let scope = |key: &String| SuppressionScope::Purpose(key.clone()).to_string();
    purposes.iter().map(scope).collect()
}

/// The erasures that were given an address, oldest first. The address lock keeps
/// new ones out.
pub(crate) struct Erasures(Vec<(Uuid, DateTime<Utc>)>);

impl Erasures {
    pub(crate) async fn given(conn: &mut PgConnection, lookup: &Lookup) -> DeliveryResult<Self> {
        Ok(Self(
            sqlx::query_as(
                "SELECT id, started_at FROM delivery.erasure WHERE id IN (
                     SELECT erasure_id FROM delivery.erasure_address
                     WHERE (address_key_id, address_hash) IN
                         (SELECT * FROM unnest($1::text[], $2::bytea[])))
                 ORDER BY started_at, id",
            )
            .bind(&lookup.keys)
            .bind(&lookup.hashes)
            .fetch_all(conn)
            .await?,
        ))
    }

    pub(crate) fn none() -> Self {
        Self(Vec::new())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn ids(&self) -> Vec<Uuid> {
        self.0.iter().map(|(id, _)| *id).collect()
    }

    /// Those that started at this time or later.
    pub(crate) fn since(&self, at: DateTime<Utc>) -> Vec<Uuid> {
        let later = self.0.iter().filter(|(_, started_at)| *started_at >= at);
        later.map(|(id, _)| *id).collect()
    }

    pub(crate) fn latest(&self) -> Option<Uuid> {
        self.0.last().map(|(id, _)| *id)
    }

    /// Whose a late stop is. Only an unsubscribe has an owner.
    pub(crate) fn owner(&self, reason: SuppressionReason) -> Option<Uuid> {
        self.latest()
            .filter(|_| reason == SuppressionReason::Unsubscribed)
    }
}

/// Whether any of these erasures has cleared a kind. Ask once they are locked, so
/// that clearing cannot slip in between.
pub(crate) async fn any_cleared(
    conn: &mut PgConnection,
    erasures: &[Uuid],
    kind: ErasureKind,
) -> DeliveryResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM delivery.erasure_kind WHERE erasure_id = ANY($1) AND kind = $2)",
    )
    .bind(erasures)
    .bind(kind.as_str())
    .fetch_one(conn)
    .await?)
}

/// The latest time one owner asked for any of these stops, merged ones included.
pub(crate) async fn latest(
    conn: &mut PgConnection,
    lookup: &Lookup,
    scopes: &[String],
    reason: &str,
    owner: Option<Uuid>,
) -> DeliveryResult<Option<DateTime<Utc>>> {
    Ok(sqlx::query_scalar(
        "SELECT max(stopped_at) FROM delivery.suppression
         WHERE (released_at IS NULL OR release_reason = 'merged')
             AND scope = ANY($1) AND reason = $2
             AND coalesce(erasure_id, person_id) IS NOT DISTINCT FROM $3
             AND (address_key_id, address_hash) IN
                 (SELECT * FROM unnest($4::text[], $5::bytea[]))",
    )
    .bind(scopes)
    .bind(reason)
    .bind(owner)
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .fetch_one(conn)
    .await?)
}

/// Lock erasures, before any of their rows.
pub(crate) async fn lock_erasures(
    conn: &mut PgConnection,
    erasures: impl IntoIterator<Item = Uuid>,
) -> DeliveryResult<()> {
    let erasures: Vec<_> = erasures.into_iter().collect();
    if !erasures.is_empty() {
        sqlx::query(
            "SELECT FROM delivery.erasure WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE",
        )
        .bind(erasures)
        .execute(conn)
        .await?;
    }
    Ok(())
}

/// Whose lift counts, for [`lifted_since`].
#[derive(Clone, Copy)]
pub(crate) enum LiftOf<'a> {
    Anyone,
    Owner(Uuid),
    /// A stop that names nobody, also if one of these erasures took it.
    Nobody(&'a [Uuid]),
}

/// Whether a stop like this was lifted at or after `at`. Merging live stops
/// during erasure does not count as lifting them.
pub(crate) async fn lifted_since(
    conn: &mut PgConnection,
    lookup: &Lookup,
    scopes: &[String],
    reason: SuppressionReason,
    whose: LiftOf<'_>,
    at: DateTime<Utc>,
) -> DeliveryResult<bool> {
    let (anyone, nobody, owners) = match &whose {
        LiftOf::Anyone => (true, false, &[][..]),
        LiftOf::Owner(owner) => (false, false, std::slice::from_ref(owner)),
        LiftOf::Nobody(erasures) => (false, true, *erasures),
    };
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM delivery.suppression
             WHERE scope = ANY($1) AND reason = $2 AND released_at >= $3
                 AND release_reason <> $9
                 AND ($4 OR CASE
                     WHEN $5 THEN person_id IS NULL
                         AND (erasure_id IS NULL OR erasure_id = ANY($6))
                     ELSE coalesce(erasure_id, person_id) = ANY($6) END)
                 AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($7::text[], $8::bytea[])))",
    )
    .bind(scopes)
    .bind(reason.as_str())
    .bind(at)
    .bind(anyone)
    .bind(nobody)
    .bind(owners)
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .bind(MERGED)
    .fetch_one(conn)
    .await?)
}

async fn proved_since(
    conn: &mut PgConnection,
    proof: Option<&AddressProof>,
    canonical: &CanonicalAddress,
    since: DateTime<Utc>,
) -> DeliveryResult<()> {
    // Stops are dated by the database, so its clock says what is still to come.
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(conn)
        .await?;
    match proof {
        Some(proof)
            if CanonicalAddress::new(&proof.address)? == *canonical
                && proof.proved_at > since
                && proof.proved_at <= now =>
        {
            Ok(())
        }
        _ => Err(DeliveryError::AddressNotProved),
    }
}

/// Whether a stored stop holds back a message. What this build does not know
/// stops more, never less.
pub(crate) fn blocks(scope: &str, reason: &str, kind: MessageKind, purposes: &[&str]) -> bool {
    let optional = kind == MessageKind::Optional;
    let reason = SuppressionReason::parse(reason);
    match SuppressionScope::parse(scope) {
        None => true,
        // Nobody can unsubscribe from service mail.
        Some(SuppressionScope::All) => optional || reason != Some(SuppressionReason::Unsubscribed),
        Some(_) if !optional => false,
        Some(_) if reason.is_none() => true,
        Some(SuppressionScope::Optional) => true,
        Some(SuppressionScope::Purpose(key)) => purposes.contains(&key.as_str()),
    }
}

/// The live stop this one would repeat, moved forward. `None` if there is none.
async fn move_forward(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    new: &NewStop<'_>,
) -> DeliveryResult<Option<Kept>> {
    let lookup = new.at.lookup(keys);
    // The purpose was checked before, except for an event about a message whose
    // purpose is stored with it.
    let scopes = match optional_purpose(conn, &new.scope).await {
        Err(DeliveryError::PurposeUnknown { .. } | DeliveryError::NotOptional { .. }) => {
            vec![new.scope.to_string()]
        }
        scopes => scopes?,
    };
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "WITH live AS (
             SELECT id FROM delivery.suppression
             WHERE released_at IS NULL AND scope = ANY($1) AND reason = $2
                 AND ($2 <> 'unsubscribed'
                     OR coalesce(erasure_id, person_id) IS NOT DISTINCT FROM $3)
                 AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($4::text[], $5::bytea[]))
             ORDER BY id FOR NO KEY UPDATE
         )
         UPDATE delivery.suppression s
         SET stopped_at = greatest(
             stopped_at, least(coalesce($6, clock_timestamp()), clock_timestamp()))
         FROM live WHERE s.id = live.id
         RETURNING s.id",
    )
    .bind(&scopes)
    .bind(new.reason.as_str())
    .bind(new.erasure.or(new.person))
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .bind(new.stopped_at)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().min().map(|id| Kept { id, repeated: true }))
}

/// Move the same owner's stop forward, or add one.
pub(crate) async fn keep(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    new: &NewStop<'_>,
) -> DeliveryResult<Kept> {
    for _ in 0..5 {
        if let Some(kept) = move_forward(conn, keys, new).await? {
            return Ok(kept);
        }
        // Another call can add the same row first. Then it is there to move.
        if let Some(id) = insert(conn, keys, new).await? {
            return Ok(Kept {
                id,
                repeated: false,
            });
        }
    }
    Err(DeliveryError::Busy)
}

/// Add a row. `None` if the same live stop is already there.
async fn insert(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    new: &NewStop<'_>,
) -> DeliveryResult<Option<Uuid>> {
    let (key, hash) = new.at.stored(keys)?;
    Ok(sqlx::query_scalar(
        "INSERT INTO delivery.suppression
             (id, address, address_hash, address_key_id, scope, reason, source, person_id,
              message_id, created_at, stopped_at, erasure_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9,
             least(coalesce($10, clock_timestamp()), clock_timestamp()),
             least(coalesce($10, clock_timestamp()), clock_timestamp()), $11)
         ON CONFLICT DO NOTHING
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(new.address.map(|address| &address.email))
    .bind(hash)
    .bind(key)
    .bind(new.scope.to_string())
    .bind(new.reason.as_str())
    .bind(new.source.as_str())
    .bind(new.person)
    .bind(new.message)
    .bind(new.stopped_at)
    .bind(new.erasure)
    .fetch_optional(conn)
    .await?)
}

/// Lift every live stop of one owner that matches, under every key. Rows merged
/// into them get the same release time.
pub(crate) async fn lift(
    conn: &mut PgConnection,
    lookup: &Lookup,
    scopes: &[String],
    reason: &str,
    owner: Option<Uuid>,
    by: Option<Uuid>,
    why: &str,
) -> DeliveryResult<Released> {
    let mut rows: Vec<(bool, Uuid)> = sqlx::query_as(
        "WITH found AS (
             SELECT id, released_at IS NOT NULL AS merged FROM delivery.suppression
             WHERE (released_at IS NULL OR release_reason = $8)
                 AND scope = ANY($1) AND reason = $2
                 AND ($2 <> 'unsubscribed'
                     OR coalesce(erasure_id, person_id) IS NOT DISTINCT FROM $3)
                 AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($4::text[], $5::bytea[]))
             ORDER BY id FOR NO KEY UPDATE
         )
         UPDATE delivery.suppression s
         SET released_at = clock_timestamp(), released_by = $6, release_reason = $7
         FROM found WHERE s.id = found.id
         RETURNING found.merged, s.id",
    )
    .bind(scopes)
    .bind(reason)
    .bind(owner)
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .bind(by)
    .bind(why)
    .bind(MERGED)
    .fetch_all(conn)
    .await?;
    rows.sort_unstable();
    let mut released = Released::default();
    for (merged, id) in rows {
        if !merged {
            released.stops.push(id);
        }
    }
    Ok(released)
}
