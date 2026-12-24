//! Contract 061's records, in a deletion.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_delivery::{Delivery, DeliveryError, EraseKind, Subject, SubjectAddress};
use underlay_email::EmailAddress;
use uuid::Uuid;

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
        let mut addresses = Vec::new();
        for one in &who.known_as {
            if one.kind == KnownAsKind::Address && one.is_proved() {
                let given = SubjectAddress::new(address(&one.value)?);
                addresses.push(match (one.from, one.to) {
                    (Some(from), Some(to)) => given.theirs(from, to),
                    _ => given,
                });
            }
        }
        let mut addresses = addresses.into_iter();
        let subject = match (who.person, addresses.next()) {
            (Some(person), first) => first
                .into_iter()
                .fold(Subject::person(person), Subject::with_address),
            (None, Some(first)) => Subject::contact(first),
            // Known only by an old ID, which no message has.
            (None, None) => return Ok(Vec::new()),
        };
        let subject = addresses.fold(subject, Subject::with_address);
        let _ = { &self.delivery }
            .start_erasure(conn, who.erasure, &subject)
            .await?;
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
        let receipt = match self.delivery.erase(conn, who.erasure, kind).await {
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
