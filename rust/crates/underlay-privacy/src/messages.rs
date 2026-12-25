//! Contract 061's records, in a deletion.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_delivery::{Delivery, DeliveryError, EraseKind, Subject, SubjectAddress};
use underlay_email::EmailAddress;
use uuid::Uuid;

use crate::approve::is_own;
use crate::class::{Limit, Period};
use crate::deletion::{Leaving, OutsideId, Part, PartError};
use crate::requests::KnownAsKind;
use crate::timed::cutoff;

/// Stops a person's mail at the start of their deletion, and clears each kind of record
/// after it. Give the [`Delivery`] this app's `Privacy` as its guard first.
pub struct Messages {
    delivery: Delivery,
    keep_consent: Option<Period>,
}

impl Messages {
    pub fn new(delivery: Delivery) -> Self {
        Self {
            delivery,
            keep_consent: None,
        }
    }

    /// Keep what they agreed to for this long as evidence, without the person or address.
    /// Only if your lawyer says you need it. Then register `delivery.consent` as `Blank`.
    pub fn keep_consent_for(mut self, period: Period) -> Self {
        self.keep_consent = Some(period);
        self
    }

    async fn keep_until(
        &self,
        conn: &mut PgConnection,
    ) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
        let Some(period) = self.keep_consent else {
            return Ok(None);
        };
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *conn)
            .await?;
        let before = cutoff(conn, Limit::After(period)).await?;
        Ok(Some(now + (now - before)))
    }
}

impl From<DeliveryError> for PartError {
    fn from(error: DeliveryError) -> Self {
        match error {
            DeliveryError::NotNow(refused) => Self::Refused(refused),
            other => Self::Failed(other.code()),
        }
    }
}

/// Who the erasure is of, if they have rows here. Without the `person`, that is whoever had
/// the addresses that are not the account's own.
fn subject(who: &Leaving, person: Option<Uuid>) -> Result<Option<Subject>, PartError> {
    let mut addresses = Vec::new();
    for one in &who.known_as {
        let is_theirs = person == who.person || !is_own(one);
        if one.kind == KnownAsKind::Address && one.is_proved() && is_theirs {
            let given = SubjectAddress::new(address(&one.value)?);
            addresses.push(match (one.from, one.to) {
                (Some(from), Some(to)) => given.theirs(from, to),
                _ => given,
            });
        }
    }
    let mut addresses = addresses.into_iter();
    let first = match person {
        Some(person) => Some(Subject::person(person)),
        // None if they are known only by an old ID, which no message has.
        None => addresses.next().map(Subject::contact),
    };
    Ok(first.map(|first| addresses.fold(first, Subject::with_address)))
}

fn address(value: &str) -> Result<EmailAddress, PartError> {
    EmailAddress::new(value).map_err(|_| PartError::Failed("delivery.address_unusable"))
}

#[async_trait]
impl Part for Messages {
    fn classes(&self) -> Vec<&'static str> {
        vec![
            "delivery.messages",
            "delivery.in_app",
            "delivery.stops",
            "delivery.consent",
            "delivery.tokens",
            "delivery.throttles",
        ]
    }

    async fn addresses(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
    ) -> Result<Vec<String>, PartError> {
        let found = self.delivery.subject_addresses(conn, person).await?;
        Ok(found
            .iter()
            .map(|one| one.email.as_str().to_owned())
            .collect())
    }

    async fn stop(
        &self,
        conn: &mut PgConnection,
        who: &Leaving,
    ) -> Result<Vec<OutsideId>, PartError> {
        let Some(whole) = subject(who, who.person)? else {
            return Ok(Vec::new());
        };
        let started = self.delivery.start_erasure(conn, who.erasure, &whole);
        match started.await {
            // Another deletion of theirs finished before this one was found in the log. This
            // one adds only what it knew besides, as if they had no account.
            Err(DeliveryError::ErasureExists { .. }) if who.restoring => {
                if let Some(rest) = subject(who, None)? {
                    let _ = { &self.delivery }
                        .start_erasure(conn, who.erasure, &rest)
                        .await?;
                }
            }
            started => drop(started?),
        }
        Ok(Vec::new())
    }

    async fn clear(
        &self,
        conn: &mut PgConnection,
        class: &str,
        who: &Leaving,
    ) -> Result<BTreeMap<String, i64>, PartError> {
        let kind = match class {
            "delivery.messages" => EraseKind::Messages,
            "delivery.in_app" => EraseKind::InApp,
            "delivery.stops" => EraseKind::Stops,
            "delivery.consent" => EraseKind::Consent {
                keep_until: self.keep_until(conn).await?,
            },
            "delivery.tokens" => EraseKind::Tokens,
            "delivery.throttles" => EraseKind::Throttles,
            _ => return Err(PartError::Failed("cannot_clear")),
        };
        let mut erasure = who.erasure;
        // Something may have written about them after the start.
        if let Some(person) = who.person {
            let delivery = &self.delivery;
            let mut marked = delivery.mark_late(conn, erasure, person).await;
            if matches!(marked, Err(DeliveryError::ErasureNotStarted)) {
                // `stop` left it all to the erasure of another deletion of theirs.
                let whole = Subject::person(person);
                match delivery.start_erasure(conn, erasure, &whole).await {
                    Err(DeliveryError::ErasureExists { first }) => erasure = first,
                    started => drop(started?),
                }
                marked = delivery.mark_late(conn, erasure, person).await;
            }
            marked?;
        }
        let receipt = match self.delivery.erase(conn, erasure, kind).await {
            // There was nothing to stop, so nothing to clear.
            Err(DeliveryError::ErasureNotStarted) => return Ok(BTreeMap::new()),
            receipt => receipt?,
        };
        let mut counts = BTreeMap::new();
        for table in receipt.tables {
            let rows = table.cleared.len() + table.deleted.len();
            let rows = i64::try_from(rows).unwrap_or(i64::MAX);
            *counts
                .entry(format!("delivery.{}", table.table))
                .or_default() += rows;
        }
        Ok(counts)
    }
}
