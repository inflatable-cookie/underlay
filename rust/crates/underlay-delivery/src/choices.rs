//! Choices brought over from an older system.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#consent-change).

use std::fmt;

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::consent::{current, is_published, NewAnswer, Whose, WordingRef};
use crate::delivery::{Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::Lookup;
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::stops::{erasure_of, lock_erasures, optional_chain, At, Erasures, NewStop};
use crate::words::{Decision, SuppressionReason, SuppressionScope, SuppressionSource};

/// One choice that somebody made in an older system.
#[derive(Clone)]
pub struct OldChoice {
    key: String,
    who: Recipient,
    purpose: String,
    decision: Decision,
    decided_at: DateTime<Utc>,
    place: String,
    action: String,
    wording: Option<WordingRef>,
    proved_at: Option<DateTime<Utc>>,
    actor: Option<Uuid>,
}

impl OldChoice {
    /// Everything is as it was recorded then. Where the older system does not say, say
    /// that it is not known: an old opt-out has the place `old_opt_out`, for example.
    ///
    /// `who` needs the address it was about. `key` names this one choice, is the same
    /// each time and holds no address, so importing it twice adds nothing. A row that held
    /// choices for several purposes needs a key for each.
    pub fn new(
        key: impl Into<String>,
        who: Recipient,
        purpose: impl Into<String>,
        decision: Decision,
        decided_at: DateTime<Utc>,
        place: impl Into<String>,
        action: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            who,
            purpose: purpose.into(),
            decision,
            decided_at,
            place: place.into(),
            action: action.into(),
            wording: None,
            proved_at: None,
            actor: None,
        }
    }

    /// The words they were shown, which must be published first. Leave it out if they
    /// are not known.
    pub fn with_wording(mut self, wording: WordingRef) -> Self {
        self.wording = Some(wording);
        self
    }

    /// When they had proved the address, if that is known.
    pub fn proved_at(mut self, at: DateTime<Utc>) -> Self {
        self.proved_at = Some(at);
        self
    }

    /// The member of staff who did it for them.
    pub fn by(mut self, staff: Uuid) -> Self {
        self.actor = Some(staff);
        self
    }
}

impl fmt::Debug for OldChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OldChoice")
            .field("purpose", &self.purpose)
            .field("decision", &self.decision)
            .field("decided_at", &self.decided_at)
            .finish_non_exhaustive()
    }
}

impl Delivery {
    /// Record a choice from an older system with its own time, marked as imported. A
    /// withdrawal adds the person's own stop too, if nothing newer is here. Returns
    /// whether it was new.
    ///
    /// It never lifts a stop, so import each person's newest choice first. Otherwise an
    /// old withdrawal stops someone who has agreed since. For an old unsubscribe from
    /// everything, call [`suppress`](Self::suppress) with
    /// [`Stop::unsubscribed_from_all`](crate::Stop::unsubscribed_from_all).
    ///
    /// # Errors
    ///
    /// `ChoiceDiffers`: the key was used for another choice. `ChoiceInFuture`: its time is later than now, so a clock was wrong. Settle it by
    /// hand, and a withdrawal at once. `PersonErased`: a yes from somebody who was
    /// deleted, or may have been. Their withdrawal still adds a stop, as a hash.
    pub async fn import_choice(
        &self,
        conn: &mut PgConnection,
        old: &OldChoice,
    ) -> DeliveryResult<bool> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.import_choice_in(conn, old).await;
        entered.leave(conn, result).await
    }

    async fn import_choice_in(
        &self,
        conn: &mut PgConnection,
        old: &OldChoice,
    ) -> DeliveryResult<bool> {
        let person = old.who.person;
        let address = old.who.address.as_ref().ok_or(DeliveryError::NoAddress)?;
        let canonical = CanonicalAddress::new(address)?;
        let keys = self.live_keys(conn).await?;
        lock_people(conn, person).await?;
        lock_addresses(conn, [&canonical]).await?;
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *conn)
            .await?;
        if old.decided_at > now {
            return Err(DeliveryError::ChoiceInFuture);
        }
        let chain = optional_chain(conn, &old.purpose).await?;
        if let Some(wording) = &old.wording {
            if !is_published(conn, wording).await? {
                return Err(DeliveryError::WordingUnknown {
                    key: wording.key.clone(),
                    version: wording.version,
                });
            }
        }

        let here = keys.address_lookup([&canonical]);
        let mut erasure = None;
        let mut erased = Erasures::none();
        match person {
            Some(person) => erasure = erasure_of(conn, person).await?,
            None => erased = Erasures::given(conn, &here).await?,
        }
        lock_erasures(conn, erased.ids().into_iter().chain(erasure)).await?;
        // A contact from before an erasure at that address may be whoever was deleted.
        let gone = erasure.is_some() || !erased.since(old.decided_at).is_empty();
        let withdrawn = old.decision == Decision::Withdrawn;
        if gone && !withdrawn {
            return Err(DeliveryError::PersonErased);
        }
        let whose = Whose::of(person, &here);
        if gone && person.is_none() {
            // They came back and answered since.
            let answer = current(conn, whose, &chain).await?;
            if answer.is_some_and(|answer| answer.decided_at > old.decided_at) {
                return Ok(false);
            }
        }
        if !gone {
            let id = Uuid::now_v7();
            let answer = NewAnswer {
                person,
                address: (address, &canonical),
                proved_at: old.proved_at,
                purpose: &old.purpose,
                decision: old.decision,
                wording: old.wording.as_ref(),
                decided_at: old.decided_at,
                place: &old.place,
                action: &old.action,
                actor: old.actor,
                evidence: None,
                import_key: Some(&old.key),
            };
            if !answer.insert(conn, &keys, id).await? {
                return if is_same(conn, old, &chain, &here).await? {
                    Ok(false)
                } else {
                    Err(DeliveryError::ChoiceDiffers)
                };
            }
            let answer = current(conn, whose, &chain).await?;
            if !withdrawn || answer.is_none_or(|answer| answer.id != id) {
                return Ok(true);
            }
        }
        let hash_only = gone || !erased.is_empty();
        let stop = NewStop {
            at: At::Address(&canonical),
            address: (!hash_only).then_some(address),
            scope: SuppressionScope::Purpose(old.purpose.clone()),
            reason: SuppressionReason::Unsubscribed,
            source: SuppressionSource::Import,
            person: person.filter(|_| erasure.is_none()),
            erasure,
            message: None,
            stopped_at: Some(old.decided_at),
            import_key: None,
        };
        let kept = self.add_stop(conn, &keys, &stop).await?;
        Ok(!gone || !kept.repeated)
    }
}

/// Whether the choice imported under this key is this one.
async fn is_same(
    conn: &mut PgConnection,
    old: &OldChoice,
    chain: &[String],
    here: &Lookup,
) -> DeliveryResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM delivery.consent_record
             WHERE import_key = $1 AND person_id IS NOT DISTINCT FROM $2 AND purpose = ANY($3)
                 AND decision = $4 AND decided_at = $5 AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($6::text[], $7::bytea[])))",
    )
    .bind(&old.key)
    .bind(old.who.person)
    .bind(chain)
    .bind(old.decision.as_str())
    .bind(old.decided_at)
    .bind(&here.keys)
    .bind(&here.hashes)
    .fetch_one(conn)
    .await?)
}
