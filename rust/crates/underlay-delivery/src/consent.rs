//! What people agreed to and turned off, and the words they were shown.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#consent-change).

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgConnection};
use underlay_db::stored_words;
use underlay_email::EmailAddress;
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::delivery::{canonical_all, Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::{LiveKeys, Lookup};
use crate::lift::OwnStops;
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::purposes::StoredPurposes;
use crate::stops::{
    erasure_of, latest, lift, lock_erasures, optional_chain, scopes_of, AddressProof, At, Erasures,
    NewStop, Released, AGREED,
};
use crate::words::{Decision, SuppressionReason, SuppressionScope, SuppressionSource};

/// How recently a contact must have proved the address they agree for.
pub(crate) const FRESH_PROOF: TimeDelta = TimeDelta::minutes(15);

/// Puts the current answer first. A withdrawal wins over a yes from the same
/// moment, whichever was written first.
macro_rules! newest_first {
    () => {
        " ORDER BY decided_at DESC, decision = 'withdrawn' DESC, sequence DESC"
    };
}
pub(crate) use newest_first;

stored_words! {
    /// A clear action by the person themselves. Nothing else counts as one.
    AgreedBy {
        /// They ticked a box that was empty.
        Ticked => "ticked",
        /// They turned a switch on.
        SwitchedOn => "switched_on",
    }
}

/// How somebody came to stop a purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WithdrawnBy {
    /// They turned it off themselves.
    SwitchedOff,
    /// Their provider told us of a complaint or an unsubscribe. For mail that is
    /// still sent by the product's own code: Underlay records its own.
    ProviderEvent,
    /// A member of staff did it for them.
    Staff(Uuid),
}

pub(crate) const ONE_CLICK: &str = "one_click";
pub(crate) const PROVIDER_EVENT: &str = "provider_event";

impl WithdrawnBy {
    fn action(self) -> &'static str {
        match self {
            Self::SwitchedOff => "switched_off",
            Self::ProviderEvent => PROVIDER_EVENT,
            Self::Staff(_) => "operator",
        }
    }

    fn source(self) -> SuppressionSource {
        match self {
            Self::SwitchedOff => SuppressionSource::Preferences,
            Self::ProviderEvent => SuppressionSource::Event,
            Self::Staff(_) => SuppressionSource::Staff,
        }
    }
}

/// Names one published wording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WordingRef {
    pub key: String,
    pub version: i32,
    pub locale: String,
}

impl WordingRef {
    pub fn new(key: impl Into<String>, version: i32, locale: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            version,
            locale: locale.into(),
        }
    }
}

/// The exact words somebody is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wording {
    pub name: WordingRef,
    pub text: String,
}

/// One person's answer about one purpose.
#[derive(Clone)]
pub struct ConsentChange {
    who: Recipient,
    purpose: String,
    place: String,
    /// The version and locale they were shown.
    shown: Option<(i32, String)>,
    answer: Answered,
    proof: Option<AddressProof>,
}

#[derive(Clone, Copy)]
enum Answered {
    Agreed(AgreedBy),
    Withdrew(WithdrawnBy),
}

impl ConsentChange {
    /// They agreed. `version` and `locale` name the words on their screen, from
    /// [`Delivery::current_wording`]. `who` needs the address it is for, and `place`
    /// says where they did it, such as `web:sign_up`.
    pub fn agree(
        who: Recipient,
        purpose: impl Into<String>,
        version: i32,
        locale: impl Into<String>,
        by: AgreedBy,
        place: impl Into<String>,
    ) -> Self {
        Self {
            who,
            purpose: purpose.into(),
            place: place.into(),
            shown: Some((version, locale.into())),
            answer: Answered::Agreed(by),
            proof: None,
        }
    }

    /// They turned it off. This works whatever they were shown.
    pub fn withdraw(
        who: Recipient,
        purpose: impl Into<String>,
        by: WithdrawnBy,
        place: impl Into<String>,
    ) -> Self {
        Self {
            who,
            purpose: purpose.into(),
            place: place.into(),
            shown: None,
            answer: Answered::Withdrew(by),
            proof: None,
        }
    }

    /// The words beside the switch they turned off, if the page showed any.
    pub fn showing(mut self, version: i32, locale: impl Into<String>) -> Self {
        self.shown = Some((version, locale.into()));
        self
    }

    /// When they last proved the address. A contact cannot agree without it. For
    /// someone signed in, pass the latest time known: it lets them come back to an
    /// address that somebody who was deleted had stopped.
    pub fn proved(mut self, proof: AddressProof) -> Self {
        self.proof = Some(proof);
        self
    }
}

impl fmt::Debug for ConsentChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsentChange")
            .field("purpose", &self.purpose)
            .field("place", &self.place)
            .finish_non_exhaustive()
    }
}

/// One recorded answer, for the person's own page and for support.
#[derive(Clone)]
#[non_exhaustive]
pub struct ConsentEntry {
    pub id: Uuid,
    /// `None` if they lifted their own stop on all optional mail. That is a yes to no
    /// purpose.
    pub purpose: Option<String>,
    pub decision: Decision,
    /// It is the answer that counts now for its purpose.
    pub current: bool,
    /// The exact words shown. `None` if none are on record.
    pub wording: Option<Wording>,
    pub address: Option<String>,
    pub address_proved_at: Option<DateTime<Utc>>,
    pub decided_at: DateTime<Utc>,
    pub place: String,
    pub action: String,
    /// The member of staff who did it, if one did. Do not show who to the person.
    pub actor: Option<Uuid>,
    /// Brought over from an older system, and only as good as its record.
    pub imported: bool,
}

impl fmt::Debug for ConsentEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsentEntry")
            .field("id", &self.id)
            .field("purpose", &self.purpose)
            .field("decision", &self.decision)
            .field("current", &self.current)
            .finish_non_exhaustive()
    }
}

/// Whose answer to look for. A contact is known by an address.
#[derive(Clone, Copy)]
pub(crate) enum Whose<'a> {
    Person(Uuid),
    Contact(&'a Lookup),
}

impl<'a> Whose<'a> {
    pub(crate) fn of(person: Option<Uuid>, address: &'a Lookup) -> Self {
        person.map_or(Self::Contact(address), Self::Person)
    }

    pub(crate) fn person(self) -> Option<Uuid> {
        match self {
            Self::Person(person) => Some(person),
            Self::Contact(_) => None,
        }
    }

    /// The hashes that a contact's rows have.
    pub(crate) fn hashes(self) -> (&'a [String], &'a [Vec<u8>]) {
        match self {
            Self::Person(_) => (&[], &[]),
            Self::Contact(lookup) => (&lookup.keys, &lookup.hashes),
        }
    }
}

/// The answer that counts now.
#[derive(FromRow)]
pub(crate) struct Current {
    pub(crate) id: Uuid,
    decision: String,
    pub(crate) decided_at: DateTime<Utc>,
    address_key_id: Option<String>,
    address_hash: Option<Vec<u8>>,
    address_proved_at: Option<DateTime<Utc>>,
    wording_key: Option<String>,
    wording_version: Option<i32>,
    locale: Option<String>,
    action: String,
    actor: Option<Uuid>,
    imported: bool,
}

impl Current {
    /// Anything but a stored `granted` is a no.
    pub(crate) fn is_granted(&self) -> bool {
        self.decision == Decision::Granted.as_str()
    }

    /// They said yes themselves, here, by a clear action.
    fn is_clear_yes(&self) -> bool {
        self.is_granted()
            && !self.imported
            && self.actor.is_none()
            && AgreedBy::parse(&self.action).is_some()
    }

    fn is_for(&self, address: &Lookup) -> bool {
        self.address_key_id
            .as_ref()
            .zip(self.address_hash.as_ref())
            .is_some_and(|(key, hash)| address.holds(key, hash))
    }

    fn showed(&self, wording: &WordingRef) -> bool {
        self.wording_key.as_ref() == Some(&wording.key)
            && self.wording_version == Some(wording.version)
            && self.locale.as_ref() == Some(&wording.locale)
    }

    /// When they proved this address, if their yes lets them come back to it.
    pub(crate) fn came_back(&self, address: &Lookup) -> Option<DateTime<Utc>> {
        self.address_proved_at
            .filter(|_| self.is_clear_yes() && self.is_for(address))
    }
}

/// Needs the lock of the person, or of the contact's address.
pub(crate) async fn current(
    conn: &mut PgConnection,
    whose: Whose<'_>,
    purposes: &[String],
) -> DeliveryResult<Option<Current>> {
    let (keys, hashes) = whose.hashes();
    Ok(sqlx::query_as(concat!(
        "SELECT id, decision, decided_at, address_key_id, address_hash, address_proved_at,
                wording_key, wording_version, locale, action, actor, imported
         FROM delivery.consent_record
         WHERE erasure_id IS NULL AND purpose = ANY($1)
             AND (person_id = $2 OR ($2 IS NULL AND person_id IS NULL
                 AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($3::text[], $4::bytea[]))))",
        newest_first!(),
        " LIMIT 1"
    ))
    .bind(purposes)
    .bind(whose.person())
    .bind(keys)
    .bind(hashes)
    .fetch_optional(conn)
    .await?)
}

/// A row about to be stored, after every check.
pub(crate) struct NewAnswer<'a> {
    pub(crate) person: Option<Uuid>,
    pub(crate) address: (&'a EmailAddress, &'a CanonicalAddress),
    pub(crate) proved_at: Option<DateTime<Utc>>,
    /// `None` only for lifting a stop on everything.
    pub(crate) purpose: Option<&'a str>,
    pub(crate) decision: Decision,
    pub(crate) wording: Option<&'a WordingRef>,
    pub(crate) decided_at: DateTime<Utc>,
    pub(crate) place: &'a str,
    pub(crate) action: &'a str,
    pub(crate) actor: Option<Uuid>,
    /// The message behind it.
    pub(crate) evidence: Option<Uuid>,
    /// Set only for an imported one.
    pub(crate) import_key: Option<&'a str>,
}

impl NewAnswer<'_> {
    /// `false` if it was imported before.
    pub(crate) async fn insert(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        id: Uuid,
    ) -> DeliveryResult<bool> {
        let (address, canonical) = self.address;
        let hash = keys.address(canonical)?;
        let stored = sqlx::query(
            "INSERT INTO delivery.consent_record
                 (id, person_id, address, address_hash, address_key_id, address_proved_at,
                  purpose, decision, wording_key, wording_version, locale, decided_at,
                  recorded_at, place, action, actor, evidence, imported, import_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                 greatest(clock_timestamp(), $12), $13, $14, $15, $16, $17, $18)
             ON CONFLICT (import_key) DO NOTHING",
        )
        .bind(id)
        .bind(self.person)
        .bind(&address.email)
        .bind(hash.hash().as_slice())
        .bind(hash.key_id())
        .bind(self.proved_at)
        .bind(self.purpose)
        .bind(self.decision.as_str())
        .bind(self.wording.map(|wording| &wording.key))
        .bind(self.wording.map(|wording| wording.version))
        .bind(self.wording.map(|wording| &wording.locale))
        .bind(self.decided_at)
        .bind(self.place)
        .bind(self.action)
        .bind(self.actor)
        .bind(self.evidence.map(|message| message.to_string()))
        .bind(self.import_key.is_some())
        .bind(self.import_key)
        .execute(conn)
        .await?;
        Ok(stored.rows_affected() == 1)
    }
}

/// Somebody stopping one purpose, however we heard of it.
pub(crate) struct Withdrawal<'a> {
    pub(crate) person: Option<Uuid>,
    pub(crate) address: &'a EmailAddress,
    pub(crate) canonical: &'a CanonicalAddress,
    pub(crate) purpose: &'a str,
    pub(crate) wording: Option<&'a WordingRef>,
    pub(crate) place: &'a str,
    pub(crate) action: &'a str,
    pub(crate) source: SuppressionSource,
    pub(crate) actor: Option<Uuid>,
    pub(crate) evidence: Option<Uuid>,
}

impl Delivery {
    /// Store the exact words of a version, for people to be shown from now on.
    ///
    /// Call it at start-up for every version the product knows. The same words again
    /// change nothing. For imported choices whose words are lost, publish a
    /// wording that says so, under a key of its own.
    ///
    /// # Errors
    ///
    /// `WordingDiffers` if the version has other words. Give the new ones a new version.
    pub async fn publish_wording(
        &self,
        conn: &mut PgConnection,
        wording: &Wording,
    ) -> DeliveryResult<()> {
        let name = &wording.name;
        sqlx::query(
            "INSERT INTO delivery.consent_wording AS w (key, version, locale, text, published_at)
             VALUES ($1, $2, $3, $4, clock_timestamp())
             ON CONFLICT (key, version, locale) DO UPDATE
             SET text = excluded.text, published_at = excluded.published_at
             WHERE w.published_at IS NULL",
        )
        .bind(&name.key)
        .bind(name.version)
        .bind(&name.locale)
        .bind(&wording.text)
        .execute(&mut *conn)
        .await?;
        let stored: String = sqlx::query_scalar(
            "SELECT text FROM delivery.consent_wording
             WHERE key = $1 AND version = $2 AND locale = $3",
        )
        .bind(&name.key)
        .bind(name.version)
        .bind(&name.locale)
        .fetch_one(conn)
        .await?;
        if stored == wording.text {
            Ok(())
        } else {
            Err(DeliveryError::WordingDiffers {
                key: name.key.clone(),
                version: name.version,
            })
        }
    }

    /// The words to show now beside a purpose. Send the version and locale with the
    /// form, never the text. `None` if none are published in this locale.
    pub async fn current_wording(
        &self,
        conn: &mut PgConnection,
        purpose: &str,
        locale: &str,
    ) -> DeliveryResult<Option<Wording>> {
        self.newest_wording(conn, self.purposes.wording(purpose)?, locale)
            .await
    }

    pub(crate) async fn newest_wording(
        &self,
        conn: &mut PgConnection,
        key: Option<&str>,
        locale: &str,
    ) -> DeliveryResult<Option<Wording>> {
        let Some(key) = key else {
            return Ok(None);
        };
        if locale.contains('\0') {
            return Ok(None);
        }
        let newest: Option<(i32, String)> = sqlx::query_as(
            "SELECT version, text FROM delivery.consent_wording
             WHERE key = $1 AND locale = $2 AND published_at IS NOT NULL
             ORDER BY version DESC LIMIT 1",
        )
        .bind(key)
        .bind(locale)
        .fetch_optional(conn)
        .await?;
        Ok(newest.map(|(version, text)| Wording {
            name: WordingRef::new(key, version, locale),
            text,
        }))
    }

    /// Record that somebody agreed to a purpose or turned it off, and lift or add
    /// their own stop with it.
    ///
    /// Agreeing never lifts a stop on everything. [`Released::optional`] says if one is in
    /// force, so that the page can offer [`lift_own_stop`](Self::lift_own_stop). It tells
    /// something about the address, so show it only to somebody who has proved that. For a
    /// contact who turns something off it is always `NotStopped`.
    ///
    /// A public form must give the same reply whatever comes back, an error
    /// included, except for `WordingOutOfDate`, which says nothing about anyone.
    ///
    /// # Errors
    ///
    /// `WordingOutOfDate`: show the new words and ask again. `AddressNotProved`: a
    /// contact did not prove the address in the last 15 minutes, and since any stop.
    /// `PersonErased`: they are being deleted and cannot agree. Turning a purpose off
    /// is not refused for any of these.
    pub async fn record_consent(
        &self,
        conn: &mut PgConnection,
        change: &ConsentChange,
    ) -> DeliveryResult<Released> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.record_consent_in(conn, change).await;
        entered.leave(conn, result).await
    }

    async fn record_consent_in(
        &self,
        conn: &mut PgConnection,
        change: &ConsentChange,
    ) -> DeliveryResult<Released> {
        let who = &change.who;
        let address = who.address.as_ref().ok_or(DeliveryError::NoAddress)?;
        let canonical = CanonicalAddress::new(address)?;
        let keys = self.live_keys(conn).await?;
        lock_people(conn, who.person).await?;
        let by = match change.answer {
            Answered::Agreed(by) => {
                return self
                    .agree(conn, &keys, change, by, address, &canonical)
                    .await;
            }
            Answered::Withdrew(by) => by,
        };
        lock_addresses(conn, [&canonical]).await?;
        let wording = self.shown(conn, change).await?;
        let withdrawal = Withdrawal {
            person: who.person,
            address,
            canonical: &canonical,
            purpose: &change.purpose,
            wording: wording.as_ref(),
            place: &change.place,
            action: by.action(),
            source: by.source(),
            actor: match by {
                WithdrawnBy::Staff(staff) => Some(staff),
                _ => None,
            },
            evidence: None,
        };
        self.withdraw(conn, &keys, &withdrawal).await?;
        let mut released = Released::default();
        // A contact proves nothing to stop their mail, so an answer about the address could
        // go to anybody.
        if who.person.is_some() {
            released.optional = self
                .optional_mail_at(conn, &keys, who.person, &canonical)
                .await?;
        }
        Ok(released)
    }

    /// Needs the person's lock.
    async fn agree(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        change: &ConsentChange,
        by: AgreedBy,
        address: &EmailAddress,
        canonical: &CanonicalAddress,
    ) -> DeliveryResult<Released> {
        let person = change.who.person;
        let chain = optional_chain(conn, &change.purpose).await?;
        let scopes = scopes_of(&chain);
        let unsubscribed = SuppressionReason::Unsubscribed.as_str();
        let mut addresses = vec![canonical.clone()];
        if let Some(person) = person {
            if erasure_of(conn, person).await?.is_some() {
                return Err(DeliveryError::PersonErased);
            }
            addresses.extend(own_stops(conn, person, &scopes).await?);
        }
        lock_addresses(conn, &addresses).await?;

        let (version, locale) = change
            .shown
            .as_ref()
            .ok_or(DeliveryError::WordingOutOfDate)?;
        let wording = self
            .current_wording(conn, &change.purpose, locale)
            .await?
            .filter(|current| current.name.version == *version)
            .ok_or(DeliveryError::WordingOutOfDate)?
            .name;

        let here = keys.address_lookup([canonical]);
        let before = current(conn, Whose::of(person, &here), &chain).await?;
        let now = next_moment(conn, before.as_ref()).await?;
        let proved_at = proved_at(change.proof.as_ref(), canonical, now)?;
        if person.is_none() {
            let stopped = latest(conn, &here, &scopes, unsubscribed, None).await?;
            let turned_off = before
                .as_ref()
                .filter(|before| !before.is_granted())
                .map(|before| before.decided_at);
            let good = proved_at.is_some_and(|at| {
                at >= now - FRESH_PROOF && stopped.max(turned_off).is_none_or(|stop| at > stop)
            });
            if !good {
                return Err(DeliveryError::AddressNotProved);
            }
        }

        let everywhere = keys.address_lookup(&addresses);
        let all_off_at = OwnStops::read(conn, Whose::of(person, &here))
            .await?
            .all_off_at();
        let mut released = lift(
            conn,
            &everywhere,
            &scopes,
            unsubscribed,
            person,
            None,
            AGREED,
        )
        .await?;
        let repeated = released.stops.is_empty()
            && before.is_some_and(|before| {
                before.is_clear_yes()
                    && all_off_at.is_none_or(|off| before.decided_at > off)
                    && before.is_for(&here)
                    && before.showed(&wording)
                    && proved_at <= before.address_proved_at
            });
        let answer = NewAnswer {
            person,
            address: (address, canonical),
            proved_at,
            purpose: Some(&change.purpose),
            decision: Decision::Granted,
            wording: Some(&wording),
            decided_at: now,
            place: &change.place,
            action: by.as_str(),
            actor: None,
            evidence: None,
            import_key: None,
        };
        if !repeated {
            answer.insert(conn, keys, Uuid::now_v7()).await?;
        }
        released.optional = self.optional_mail_at(conn, keys, person, canonical).await?;
        Ok(released)
    }

    /// The published words beside a switch that was turned off. An answer to
    /// anything else is still recorded, without claiming any.
    async fn shown(
        &self,
        conn: &mut PgConnection,
        change: &ConsentChange,
    ) -> DeliveryResult<Option<WordingRef>> {
        let key = self.purposes.wording(&change.purpose).ok().flatten();
        let Some((key, (version, locale))) = key.zip(change.shown.as_ref()) else {
            return Ok(None);
        };
        let name = WordingRef::new(key, *version, locale);
        Ok(is_published(conn, &name).await?.then_some(name))
    }

    /// Record that somebody stopped a purpose, and add their own stop. Needs the
    /// locks of the person and the address. For someone being deleted it only adds
    /// a stop, kept as a hash.
    pub(crate) async fn withdraw(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        withdrawal: &Withdrawal<'_>,
    ) -> DeliveryResult<()> {
        let chain = optional_chain(conn, withdrawal.purpose).await?;
        let here = keys.address_lookup([withdrawal.canonical]);
        let mut erasure = None;
        let mut hash_only = false;
        if let Some(person) = withdrawal.person {
            erasure = erasure_of(conn, person).await?;
            lock_erasures(conn, erasure).await?;
            hash_only = erasure.is_some();
        } else {
            let erased = Erasures::given(conn, &here).await?;
            lock_erasures(conn, erased.ids()).await?;
            hash_only |= !erased.is_empty();
        }
        if erasure.is_none() {
            self.record_withdrawal(conn, keys, withdrawal, &chain, hash_only)
                .await?;
        }
        let stop = NewStop {
            at: At::Address(withdrawal.canonical),
            address: (!hash_only).then_some(withdrawal.address),
            scope: SuppressionScope::Purpose(withdrawal.purpose.into()),
            reason: SuppressionReason::Unsubscribed,
            source: withdrawal.source,
            person: withdrawal.person.filter(|_| erasure.is_none()),
            erasure,
            message: None,
            stopped_at: None,
        };
        crate::stops::keep(conn, keys, &stop).await.map(drop)
    }

    /// The record alone. A contact at an address that was given to an erasure may be
    /// the person who was deleted, so nothing is written about them unless an answer
    /// of theirs is still here.
    pub(crate) async fn record_withdrawal(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        withdrawal: &Withdrawal<'_>,
        chain: &[String],
        may_be_gone: bool,
    ) -> DeliveryResult<()> {
        let person = withdrawal.person;
        let here = keys.address_lookup([withdrawal.canonical]);
        let before = current(conn, Whose::of(person, &here), chain).await?;
        if before.is_none() && may_be_gone {
            return Ok(());
        }
        // A second no is kept too, so that a yes from between them, imported later,
        // cannot become the answer.
        let answer = NewAnswer {
            person,
            address: (withdrawal.address, withdrawal.canonical),
            proved_at: None,
            purpose: Some(withdrawal.purpose),
            decision: Decision::Withdrawn,
            wording: withdrawal.wording,
            decided_at: next_moment(conn, before.as_ref()).await?,
            place: withdrawal.place,
            action: withdrawal.action,
            actor: withdrawal.actor,
            evidence: withdrawal.evidence,
            import_key: None,
        };
        answer.insert(conn, keys, Uuid::now_v7()).await.map(drop)
    }

    /// Everything somebody answered, newest first, with the words they were shown.
    ///
    /// For their own preferences page, and for support. The product checks who may
    /// look. A purpose with no entry has no answer.
    pub async fn consent_history(
        &self,
        conn: &mut PgConnection,
        who: &Recipient,
    ) -> DeliveryResult<Vec<ConsentEntry>> {
        let address = canonical_all(who.address.as_ref())?;
        if who.person.is_none() && address.is_empty() {
            return Err(DeliveryError::NoAddress);
        }
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = async {
            let here = self.live_keys(conn).await?.address_lookup(&address);
            let whose = Whose::of(who.person, &here);
            let (keys, hashes) = whose.hashes();
            let rows: Vec<HistoryRow> = sqlx::query_as(concat!(
                "SELECT id, purpose, decision, wording_key, wording_version, r.locale, w.text,
                        address, address_proved_at, decided_at, place, action, actor, imported
                 FROM delivery.consent_record r
                 LEFT JOIN delivery.consent_wording w ON (w.key, w.version, w.locale)
                     = (r.wording_key, r.wording_version, r.locale)
                 WHERE erasure_id IS NULL
                     AND (person_id = $1 OR ($1 IS NULL AND person_id IS NULL
                         AND (address_key_id, address_hash) IN
                             (SELECT * FROM unnest($2::text[], $3::bytea[]))))",
                newest_first!()
            ))
            .bind(whose.person())
            .bind(keys)
            .bind(hashes)
            .fetch_all(&mut *conn)
            .await?;
            let purposes = StoredPurposes::read(conn).await?;
            let mut answered: Vec<String> = Vec::new();
            let mut entries = Vec::with_capacity(rows.len());
            for row in rows {
                // The first for a purpose counts, whichever of its names it has.
                let new = |purpose: &&String| !answered.contains(purpose);
                let answers = row.purpose.as_ref().filter(new);
                let current = answers.is_some();
                if let Some(purpose) = answers {
                    let chain = purposes.chain(purpose);
                    answered.extend(chain.into_iter().map(str::to_owned));
                }
                entries.push(row.entry(current));
            }
            Ok(entries)
        }
        .await;
        entered.leave(conn, result).await
    }
}

#[derive(FromRow)]
struct HistoryRow {
    id: Uuid,
    purpose: Option<String>,
    decision: String,
    wording_key: Option<String>,
    wording_version: Option<i32>,
    locale: Option<String>,
    text: Option<String>,
    address: Option<String>,
    address_proved_at: Option<DateTime<Utc>>,
    decided_at: DateTime<Utc>,
    place: String,
    action: String,
    actor: Option<Uuid>,
    imported: bool,
}

impl HistoryRow {
    fn entry(self, current: bool) -> ConsentEntry {
        let name = self
            .wording_key
            .zip(self.wording_version)
            .zip(self.locale)
            .map(|((key, version), locale)| WordingRef {
                key,
                version,
                locale,
            });
        ConsentEntry {
            id: self.id,
            purpose: self.purpose,
            // The table allows only the two. Anything else is a no.
            decision: Decision::parse(&self.decision).unwrap_or(Decision::Withdrawn),
            current,
            wording: name
                .zip(self.text)
                .map(|(name, text)| Wording { name, text }),
            address: self.address,
            address_proved_at: self.address_proved_at,
            decided_at: self.decided_at,
            place: self.place,
            action: self.action,
            actor: self.actor,
            imported: self.imported,
        }
    }
}

pub(crate) async fn is_published(
    conn: &mut PgConnection,
    name: &WordingRef,
) -> DeliveryResult<bool> {
    // Postgres refuses this character, and a browser may send anything.
    if name.locale.contains('\0') {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM delivery.consent_wording
             WHERE key = $1 AND version = $2 AND locale = $3 AND published_at IS NOT NULL)",
    )
    .bind(&name.key)
    .bind(name.version)
    .bind(&name.locale)
    .fetch_one(conn)
    .await?)
}

/// The time to record for a proof of this address.
pub(crate) fn proved_at(
    proof: Option<&AddressProof>,
    canonical: &CanonicalAddress,
    now: DateTime<Utc>,
) -> DeliveryResult<Option<DateTime<Utc>>> {
    let Some(proof) = proof else {
        return Ok(None);
    };
    let this = CanonicalAddress::new(&proof.address)? == *canonical;
    if !this || proof.proved_at > now.max(Utc::now()) {
        return Err(DeliveryError::AddressNotProved);
    }
    // Stops are dated by the database, so a clock that is ahead of it must not make a
    // proof newer than a stop that comes later.
    Ok(Some(proof.proved_at.min(now)))
}

/// The database's time, and later than the answer before even if that clock was
/// set back.
async fn next_moment(
    conn: &mut PgConnection,
    before: Option<&Current>,
) -> DeliveryResult<DateTime<Utc>> {
    Ok(
        sqlx::query_scalar("SELECT greatest(clock_timestamp(), $1 + interval '1 microsecond')")
            .bind(before.map(|before| before.decided_at))
            .fetch_one(conn)
            .await?,
    )
}

/// Where a person's own live stops for a purpose are. Their lock keeps these as
/// they are.
async fn own_stops(
    conn: &mut PgConnection,
    person: Uuid,
    scopes: &[String],
) -> DeliveryResult<Vec<CanonicalAddress>> {
    let addresses: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT address FROM delivery.suppression
         WHERE person_id = $1 AND reason = 'unsubscribed' AND scope = ANY($2)
             AND (released_at IS NULL OR release_reason = 'merged')",
    )
    .bind(person)
    .bind(scopes)
    .fetch_all(conn)
    .await?;
    let addresses = addresses.iter().map(|address| {
        let address = EmailAddress::new(address).map_err(|_| crate::AddressError)?;
        Ok(CanonicalAddress::new(&address)?)
    });
    addresses.collect()
}
