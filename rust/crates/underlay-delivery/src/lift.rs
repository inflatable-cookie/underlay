//! Somebody lifting their own stop on all optional mail.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#lifting-a-stop-on-everything).

use std::fmt;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_email::{EmailAddress, MessageKind};
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::consent::{proved_at, AgreedBy, NewAnswer, Whose, Wording, FRESH_PROOF};
use crate::delivery::{Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::{LiveKeys, Lookup};
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::stops::{blocks, erasure_of, is_own_purpose, AddressProof, Released};
use crate::words::{Decision, SuppressionReason, SuppressionScope};

/// The reason on a stop on everything that its owner lifted.
const LIFTED: &str = "allowed_again";

/// Whether a stop holds back every optional message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OptionalMail {
    /// None does. Each purpose still has its own answer and stops.
    #[default]
    NotStopped,
    /// They turned everything off themselves, at this address or another. Offer them
    /// [`lift_own_stop`](Delivery::lift_own_stop).
    StoppedByThem,
    /// Something else does that they cannot lift: a bounce, a complaint, support, or
    /// somebody else at the address.
    Stopped,
}

/// Someone lifting their own stop on all optional mail, by a clear action.
#[derive(Clone)]
pub struct StopLift {
    who: Recipient,
    version: i32,
    locale: String,
    by: AgreedBy,
    place: String,
    proof: Option<AddressProof>,
}

impl StopLift {
    /// `version` and `locale` name the words on their screen, from
    /// [`Delivery::current_lift_wording`]. `who` is the person signed in, with their
    /// address, or a contact.
    pub fn new(
        who: Recipient,
        version: i32,
        locale: impl Into<String>,
        by: AgreedBy,
        place: impl Into<String>,
    ) -> Self {
        Self {
            who,
            version,
            locale: locale.into(),
            by,
            place: place.into(),
            proof: None,
        }
    }

    /// When they last proved the address. A contact can lift nothing without it.
    pub fn proved(mut self, proof: AddressProof) -> Self {
        self.proof = Some(proof);
        self
    }
}

impl fmt::Debug for StopLift {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StopLift")
            .field("place", &self.place)
            .finish_non_exhaustive()
    }
}

/// A stop to lift, as it was when they asked.
type Seen = (Uuid, DateTime<Utc>, Option<String>);

impl Delivery {
    /// Whether optional mail is stopped for a signed-in person. They can learn about their
    /// own stop at any address, or a stop at the address they use. A contact gets
    /// `NotStopped`: this read takes no proof with which to safely reveal an address stop.
    /// Use it only on a signed-in person's preference page.
    ///
    /// This read takes no person or address locks, so it does not wait behind a send.
    /// Its answer may be out of date; [`lift_own_stop`](Self::lift_own_stop) checks again.
    ///
    /// # Errors
    ///
    /// `NoAddress` if the recipient has no address, or `PersonErased` if their erasure
    /// has started.
    pub async fn optional_mail(
        &self,
        conn: &mut PgConnection,
        who: &Recipient,
    ) -> DeliveryResult<OptionalMail> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.optional_mail_in(conn, who).await;
        entered.leave(conn, result).await
    }

    async fn optional_mail_in(
        &self,
        conn: &mut PgConnection,
        who: &Recipient,
    ) -> DeliveryResult<OptionalMail> {
        let address = who.address.as_ref().ok_or(DeliveryError::NoAddress)?;
        let canonical = CanonicalAddress::new(address)?;
        let keys = self.live_keys(conn).await?;
        let Some(person) = who.person else {
            return Ok(OptionalMail::NotStopped);
        };
        if erasure_of(conn, person).await?.is_some() {
            return Err(DeliveryError::PersonErased);
        }
        self.optional_mail_at(conn, &keys, Some(person), &canonical)
            .await
    }

    /// The words to show beside the button that lifts a stop on everything. `None` if the
    /// purpose list names none, or none are published in this locale.
    pub async fn current_lift_wording(
        &self,
        conn: &mut PgConnection,
        locale: &str,
    ) -> DeliveryResult<Option<Wording>> {
        self.newest_wording(conn, self.purposes.lift_wording(), locale)
            .await
    }

    /// Lift somebody's own stops on all optional mail, wherever they made them.
    ///
    /// Only they may ask. The product calls it for whoever is signed in, or for a contact
    /// who has just proved the address, and never for support. It lifts no bounce,
    /// complaint or operator block, nobody else's stop, and not the provider's own block.
    /// [`Released::optional`] says whether something still stops their optional mail.
    ///
    /// It starts nothing by itself. Each purpose needs a yes from after the stop, even
    /// one that may be sent without asking.
    ///
    /// # Errors
    ///
    /// As agreeing with [`record_consent`](Self::record_consent): `WordingOutOfDate`,
    /// `AddressNotProved` and `PersonErased`.
    pub async fn lift_own_stop(
        &self,
        conn: &mut PgConnection,
        lift: &StopLift,
    ) -> DeliveryResult<Released> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.lift_own_stop_in(conn, lift).await;
        entered.leave(conn, result).await
    }

    async fn lift_own_stop_in(
        &self,
        conn: &mut PgConnection,
        change: &StopLift,
    ) -> DeliveryResult<Released> {
        let person = change.who.person;
        let address = change
            .who
            .address
            .as_ref()
            .ok_or(DeliveryError::NoAddress)?;
        let canonical = CanonicalAddress::new(address)?;
        let keys = self.live_keys(conn).await?;
        let here = keys.address_lookup([&canonical]);
        let whose = Whose::of(person, &here);
        // A stop they make while this waits for a lock is newer than what they asked for,
        // so only what is here now is lifted.
        let seen = own_wide(conn, whose).await?;

        lock_people(conn, person).await?;
        if let Some(person) = person {
            if erasure_of(conn, person).await?.is_some() {
                return Err(DeliveryError::PersonErased);
            }
        }
        let mut addresses = vec![canonical.clone()];
        for (_, _, address) in &seen {
            if let Some(address) = address {
                let address = EmailAddress::new(address).map_err(|_| crate::AddressError)?;
                addresses.push(CanonicalAddress::new(&address)?);
            }
        }
        lock_addresses(conn, &addresses).await?;

        let wording = self
            .current_lift_wording(conn, &change.locale)
            .await?
            .filter(|current| current.name.version == change.version)
            .ok_or(DeliveryError::WordingOutOfDate)?
            .name;
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *conn)
            .await?;
        let proved = proved_at(change.proof.as_ref(), &canonical, now)?;
        if person.is_none() {
            let since = own_wide(conn, whose).await?;
            let since = since.iter().map(|(_, stopped_at, _)| *stopped_at).max();
            let good = proved
                .is_some_and(|at| at >= now - FRESH_PROOF && since.is_none_or(|stop| at > stop));
            if !good {
                return Err(DeliveryError::AddressNotProved);
            }
        }

        let (ids, times): (Vec<_>, Vec<_>) = seen.iter().map(|(id, at, _)| (*id, *at)).unzip();
        let mut stops: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE delivery.suppression s
             SET released_at = clock_timestamp(), release_reason = $3
             FROM unnest($1::uuid[], $2::timestamptz[]) AS seen (id, stopped_at)
             WHERE s.id = seen.id AND s.stopped_at = seen.stopped_at
                 AND s.released_at IS NULL AND s.erasure_id IS NULL
             RETURNING s.id",
        )
        .bind(ids)
        .bind(times)
        .bind(LIFTED)
        .fetch_all(&mut *conn)
        .await?;
        stops.sort_unstable();
        if !stops.is_empty() {
            let record = NewAnswer {
                person,
                address: (address, &canonical),
                proved_at: proved,
                purpose: None,
                decision: Decision::Granted,
                wording: Some(&wording),
                decided_at: now,
                place: &change.place,
                action: change.by.as_str(),
                actor: None,
                evidence: None,
                import_key: None,
            };
            record.insert(conn, &keys, Uuid::now_v7()).await?;
        }
        Ok(Released {
            stops,
            optional: self
                .optional_mail_at(conn, &keys, person, &canonical)
                .await?,
        })
    }

    /// Needs the locks of the person and the address.
    pub(crate) async fn optional_mail_at(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        person: Option<Uuid>,
        canonical: &CanonicalAddress,
    ) -> DeliveryResult<OptionalMail> {
        let here = keys.address_lookup([canonical]);
        if !own_wide(conn, Whose::of(person, &here)).await?.is_empty() {
            return Ok(OptionalMail::StoppedByThem);
        }
        let live: Vec<(String, String)> = sqlx::query_as(
            "SELECT scope, reason FROM delivery.suppression
             WHERE released_at IS NULL AND (address_key_id, address_hash) IN
                 (SELECT * FROM unnest($1::text[], $2::bytea[]))",
        )
        .bind(&here.keys)
        .bind(&here.hashes)
        .fetch_all(conn)
        .await?;
        let stopped = live
            .iter()
            .any(|(scope, reason)| blocks(scope, reason, MessageKind::Optional, &[]));
        Ok(if stopped {
            OptionalMail::Stopped
        } else {
            OptionalMail::NotStopped
        })
    }
}

/// Somebody's own live stops on everything. A person's are theirs however they came. A
/// contact's are those that whoever has the address made: one that support added or an
/// import brought names nobody, and is for support.
async fn own_wide(conn: &mut PgConnection, whose: Whose<'_>) -> DeliveryResult<Vec<Seen>> {
    let (keys, hashes) = whose.hashes();
    Ok(sqlx::query_as(
        "SELECT id, stopped_at, address FROM delivery.suppression
         WHERE released_at IS NULL AND erasure_id IS NULL
             AND scope = 'optional' AND reason = 'unsubscribed'
             AND (person_id = $1 OR ($1 IS NULL AND person_id IS NULL
                 AND source IN ('event', 'link', 'preferences')
                 AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($2::text[], $3::bytea[]))))",
    )
    .bind(whose.person())
    .bind(keys)
    .bind(hashes)
    .fetch_all(conn)
    .await?)
}

/// What somebody stopped themselves: what is live, and what they once stopped entirely.
pub(crate) struct OwnStops(Vec<(String, String, DateTime<Utc>, bool)>);

impl OwnStops {
    /// A person's own, whichever address they were made at, or those at a contact's
    /// address. Needs the lock of the person, or of the address.
    pub(crate) async fn read(conn: &mut PgConnection, whose: Whose<'_>) -> DeliveryResult<Self> {
        let (keys, hashes) = whose.hashes();
        Ok(Self(
            sqlx::query_as(
                "SELECT scope, reason, stopped_at, released_at IS NULL
                 FROM delivery.suppression
                 WHERE (released_at IS NULL OR release_reason = $4)
                     AND (person_id = $1 OR ($1 IS NULL AND person_id IS NULL
                         AND erasure_id IS NULL AND (address_key_id, address_hash) IN
                             (SELECT * FROM unnest($2::text[], $3::bytea[]))))",
            )
            .bind(whose.person())
            .bind(keys)
            .bind(hashes)
            .bind(LIFTED)
            .fetch_all(conn)
            .await?,
        ))
    }

    /// When they last turned everything off, lifted since or not. A yes from before then
    /// no longer counts, and neither does a purpose that needs none.
    pub(crate) fn all_off_at(&self) -> Option<DateTime<Utc>> {
        let wide = self.0.iter().filter(|(scope, reason, ..)| {
            *reason == SuppressionReason::Unsubscribed.as_str()
                && SuppressionScope::parse(scope) == Some(SuppressionScope::Optional)
        });
        wide.map(|(_, _, stopped_at, _)| *stopped_at).max()
    }

    /// Whether one of them holds back an optional message. One for just this purpose ends
    /// when they agree again.
    pub(crate) fn block(&self, purposes: &[&str], agreed_at: Option<DateTime<Utc>>) -> bool {
        self.0.iter().any(|(scope, reason, since, live)| {
            let ended = agreed_at.is_some_and(|agreed| agreed > *since)
                && is_own_purpose(scope, reason, purposes);
            *live && !ended && blocks(scope, reason, MessageKind::Optional, purposes)
        })
    }
}

/// Whether they lifted a stop on everything at or after `at`, for one that an import
/// brings now. The lift covers it, and so does the need for a newer yes.
pub(crate) async fn covered_by_lift(
    conn: &mut PgConnection,
    person: Option<Uuid>,
    here: &Lookup,
    at: DateTime<Utc>,
) -> DeliveryResult<bool> {
    let whose = Whose::of(person, here);
    let (keys, hashes) = whose.hashes();
    let covered = sqlx::query(
        "UPDATE delivery.suppression SET stopped_at = greatest(stopped_at, $4)
         WHERE release_reason = $5 AND released_at >= $4 AND erasure_id IS NULL
             AND (person_id = $1 OR ($1 IS NULL AND person_id IS NULL
                 AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($2::text[], $3::bytea[]))))",
    )
    .bind(whose.person())
    .bind(keys)
    .bind(hashes)
    .bind(at)
    .bind(LIFTED)
    .execute(conn)
    .await?;
    Ok(covered.rows_affected() > 0)
}
