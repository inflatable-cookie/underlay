//! Verify and store one event and queue its job.

use std::time::Instant;

use chrono::Utc;
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::alerts::PaymentProblem;
use crate::error::{PaymentError, PaymentResult};
use crate::event::{self, EventFacts, MAX_EVENT_BYTES};
use crate::settings::AccountName;
use crate::start::BEGIN;
use crate::stripe::Answer;
use crate::words::{EventSource, EventStatus};
use crate::{jobs, locks, signature, LiveAccount, Payments};

/// Our ID for a stored event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, sqlx::Type)]
#[sqlx(transparent)]
#[serde(transparent)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EventId(pub Uuid);

impl Payments {
    /// Check an event, store it once, and queue the work in the same transaction.
    /// Answer 200 after this succeeds, even while the job is still pending.
    ///
    /// `signature` is the `Stripe-Signature` header, blank if there is none, and
    /// `body` the exact bytes received. Read one byte past [`MAX_EVENT_BYTES`]
    /// and no more, so one that is too large is refused here and raises its
    /// alert.
    ///
    /// # Errors
    ///
    /// [`PaymentError::http_status`] says what to answer.
    pub async fn receive(
        &self,
        account: &AccountName,
        signature: &str,
        body: &[u8],
    ) -> PaymentResult<()> {
        let live = self.account(account)?;
        if body.len() > MAX_EVENT_BYTES {
            return Err(self.refuse_too_large(account)?);
        }
        let signers = signature::signed_by(signature, body, &live.secrets, Utc::now().timestamp());
        if signers.is_empty() {
            if live.watch().refused(Instant::now()) {
                self.alert(account, PaymentProblem::SignaturesRefused);
            }
            return Err(PaymentError::SignatureRefused);
        }

        let facts = event::read(body).map_err(|unreadable| {
            let event_id = unreadable.event_id;
            self.alert(account, PaymentProblem::EventUnreadable { event_id });
            PaymentError::Unreadable
        })?;
        let event_id = || facts.id.clone();
        if facts.live != (live.mode == crate::Mode::Live) {
            let event_id = event_id();
            self.alert(account, PaymentProblem::EventWrongMode { event_id });
            return Err(PaymentError::WrongMode);
        }
        if facts
            .account
            .as_ref()
            .is_some_and(|named| *named != live.provider_account_id)
        {
            let event_id = event_id();
            self.alert(account, PaymentProblem::EventWrongAccount { event_id });
            return Err(PaymentError::WrongAccount);
        }
        self.prove(account, live, &signers, &facts).await?;
        self.store(account, live, facts).await
    }

    pub(crate) fn refuse_too_large(&self, account: &AccountName) -> PaymentResult<PaymentError> {
        if self.account(account)?.watch().too_large(Instant::now()) {
            self.alert(account, PaymentProblem::EventTooLarge);
        }
        Ok(PaymentError::TooLarge)
    }

    /// Unless a secret that signed this event is already known to be this
    /// account's, ask Stripe with our own key. Without this, a secret from
    /// someone else's account would be believed.
    async fn prove(
        &self,
        account: &AccountName,
        live: &LiveAccount,
        signers: &[usize],
        facts: &EventFacts,
    ) -> PaymentResult<()> {
        let fingerprints: Vec<Vec<u8>> = signers
            .iter()
            .map(|index| live.secrets[*index].fingerprint().to_vec())
            .collect();
        let proved: bool =
            sqlx::query_scalar("SELECT proved_secrets && $2 FROM payment.account WHERE id = $1")
                .bind(live.id)
                .bind(&fingerprints)
                .fetch_one(&self.inner.pool)
                .await?;
        if proved {
            return Ok(());
        }
        let event_id = facts.id.clone();
        match live.stripe.event(&facts.id).await {
            Answer::Is(found)
                if found.id == facts.id
                    && found.kind == facts.kind
                    && found.object_id == facts.object_id
                    && found.live == facts.live => {}
            Answer::Is(_) | Answer::Missing => {
                self.alert(account, PaymentProblem::EventNotOurs { event_id });
                return Err(PaymentError::NotOurs);
            }
            Answer::Refused => {
                self.alert(account, PaymentProblem::KeyRefused { event_id });
                return Err(PaymentError::SecretUnchecked);
            }
            Answer::Unclear | Answer::Unreadable => return Err(PaymentError::SecretUnchecked),
        }
        // Every one of these signed an event that is ours.
        for fingerprint in fingerprints {
            sqlx::query(
                "UPDATE payment.account
                 SET proved_secrets = array_append(proved_secrets, $2), updated_at = now()
                 WHERE id = $1 AND $2 <> ALL(proved_secrets)",
            )
            .bind(live.id)
            .bind(fingerprint)
            .execute(&self.inner.pool)
            .await?;
        }
        Ok(())
    }

    async fn store(
        &self,
        account: &AccountName,
        live: &LiveAccount,
        facts: EventFacts,
    ) -> PaymentResult<()> {
        let has_job = event::is_ours(&facts.kind)
            && (crate::rows::HAS_SUBSCRIPTIONS || !kind_is_subscription(&facts.kind));
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        locks::enter(&mut tx).await?;
        let is_new = insert(&mut tx, live.id, &facts, EventSource::Webhook, has_job).await?;
        tx.commit().await?;
        if is_new {
            return Ok(());
        }

        let (kind, stored_object, status): (String, Option<String>, String) = sqlx::query_as(
            "SELECT kind, object_id, status FROM payment.provider_event
                 WHERE account_id = $1 AND event_id = $2",
        )
        .bind(live.id)
        .bind(&facts.id)
        .fetch_optional(&self.inner.pool)
        .await?
        .ok_or(PaymentError::EventUnknown)?;
        // A row stored before we read this kind has no object to compare.
        if kind != facts.kind || (stored_object.is_some() && stored_object != facts.object_id) {
            let event_id = facts.id.clone();
            self.alert(account, PaymentProblem::EventDiffers { event_id });
        } else if EventStatus::parse(&status).is_none() {
            return Err(PaymentError::StatusUnknown);
        }
        Ok(())
    }
}

/// Store an event, and queue its job if it has one. False if we have it.
pub(crate) async fn insert(
    conn: &mut PgConnection,
    account: Uuid,
    facts: &EventFacts,
    source: EventSource,
    has_job: bool,
) -> PaymentResult<bool> {
    // It may name a customer, so it is kept only for a kind we read.
    let object_id = facts.object_id.as_deref().filter(|_| has_job);
    let status = if has_job {
        EventStatus::Received
    } else {
        EventStatus::Ignored
    };
    let made: Option<EventId> = sqlx::query_scalar(
        "INSERT INTO payment.provider_event
             (id, account_id, event_id, kind, object_id, source, status, occurred_at,
              next_attempt_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, CASE WHEN $9 THEN now() END)
         ON CONFLICT (account_id, event_id) DO NOTHING
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(account)
    .bind(&facts.id)
    .bind(&facts.kind)
    .bind(object_id)
    .bind(source.as_str())
    .bind(status.as_str())
    .bind(facts.occurred_at)
    .bind(has_job)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(event) = made.filter(|_| has_job) {
        jobs::queue_event(conn, event, None).await?;
    }
    Ok(made.is_some())
}

impl LiveAccount {
    pub(crate) fn watch(&self) -> std::sync::MutexGuard<'_, crate::alerts::RefusalWatch> {
        self.watch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Is it about a subscription itself, and not about money?
pub(crate) fn kind_is_subscription(kind: &str) -> bool {
    kind.starts_with("customer.subscription.")
}
