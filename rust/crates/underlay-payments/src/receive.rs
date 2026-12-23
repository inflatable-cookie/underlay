//! Take one event: check it, store it once, and let the product's handler
//! finish it once.

use std::time::Instant;

use async_trait::async_trait;
use chrono::Utc;
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::alerts::PaymentProblem;
use crate::error::{HookError, PaymentError, PaymentResult};
use crate::event::{self, EventFacts, MAX_EVENT_BYTES};
use crate::settings::AccountName;
use crate::start::BEGIN;
use crate::stripe::Answer;
use crate::words::{EventSource, EventStatus};
use crate::{jobs, locks, signature, LiveAccount, Payments, Stage};

/// Our ID for a stored event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, sqlx::Type)]
#[sqlx(transparent)]
#[serde(transparent)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EventId(pub Uuid);

/// A stored event that nobody has finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    pub id: EventId,
    pub account: AccountName,
    /// Stripe's ID, `evt_…`.
    pub event_id: String,
    pub kind: String,
    /// The object it is about, for the kinds Underlay uses.
    pub object_id: Option<String>,
}

/// What to do with an event that is now stored.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "an event that is New or Unfinished still needs its handler"]
pub enum Received {
    /// First time seen. Run the handler.
    New(StoredEvent),
    /// Stored but not finished: a resend, or a second delivery at the same
    /// moment. Run the handler.
    Unfinished(StoredEvent),
    /// Nothing is left to do, or a job will do it. Answer 200.
    Done,
}

/// The product's own payment handling, until a later step replaces it.
#[async_trait]
pub trait EventHandler: Send + Sync {
    /// Do the work for one event inside the open transaction. Do not commit it.
    ///
    /// It runs for every kind Underlay uses and every one in
    /// [`product_kinds`](crate::PaymentSettings::product_kinds). Return `Ok` for
    /// one that needs nothing. An error undoes the work, and Stripe sends the
    /// event again.
    ///
    /// `body` is the event as Stripe sent it. It holds personal data, so do not
    /// store or log it.
    async fn handle(
        &self,
        conn: &mut PgConnection,
        event: &StoredEvent,
        body: &[u8],
    ) -> Result<(), HookError>;
}

impl Payments {
    /// Store one event and run the product's handler for it, once. `Ok` means
    /// answer 200, and an error says what to answer with
    /// [`PaymentError::http_status`].
    ///
    /// The handler's work, and the event being finished, commit together.
    ///
    /// # Errors
    ///
    /// As [`receive`](Self::receive), and when the handler or its transaction
    /// fails. Stripe then sends the event again.
    pub async fn receive_with(
        &self,
        account: &AccountName,
        signature: &str,
        body: &[u8],
        handler: &dyn EventHandler,
    ) -> PaymentResult<()> {
        let event = match self.receive(account, signature, body).await? {
            Received::New(event) | Received::Unfinished(event) => event,
            Received::Done => return Ok(()),
        };
        self.finish_with(&event, body, handler).await
    }

    /// Run the product's handler for a stored event, unless it is finished.
    pub(crate) async fn finish_with(
        &self,
        event: &StoredEvent,
        body: &[u8],
        handler: &dyn EventHandler,
    ) -> PaymentResult<()> {
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        if !self.claim_event(&mut tx, event.id).await? {
            return Ok(());
        }
        handler
            .handle(&mut tx, event, body)
            .await
            .map_err(PaymentError::Handler)?;
        self.finish_event(&mut tx, event.id).await?;
        // A deferred constraint fails here, and its error can quote the
        // product's own rows.
        tx.commit()
            .await
            .map_err(|error| PaymentError::Handler(error.into()))
    }

    /// Check an event and store it. Prefer [`receive_with`](Self::receive_with),
    /// which also runs the handler safely.
    ///
    /// Answer 200 only for [`Received::Done`], or once your handler has
    /// committed [`finish_event`](Self::finish_event). Answer 503 otherwise.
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
    ) -> PaymentResult<Received> {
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
    ) -> PaymentResult<Received> {
        let ours = event::is_ours(&facts.kind);
        let used = ours || self.inner.product_kinds.contains(&facts.kind);
        // It may name a customer, so it is kept only for a kind we read.
        let object_id = facts.object_id.filter(|_| ours);
        let status = if used {
            EventStatus::Received
        } else {
            EventStatus::Ignored
        };
        // From Ready on, a job reads the payment. It is queued with the event, so
        // one is never stored without the other.
        let moved = !matches!(self.inner.stage, Stage::Receive);
        let is_subscriptions = kind_is_subscription(&facts.kind);
        let has_job = ours && moved && (!is_subscriptions || self.takes_subscriptions());
        let mut tx = self.inner.pool.begin_with(BEGIN).await?;
        let made: Option<EventId> = sqlx::query_scalar(
            "INSERT INTO payment.provider_event
                 (id, account_id, event_id, kind, object_id, source, status, occurred_at,
                  next_attempt_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, CASE WHEN $9 THEN now() END)
             ON CONFLICT (account_id, event_id) DO NOTHING
             RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(live.id)
        .bind(&facts.id)
        .bind(&facts.kind)
        .bind(&object_id)
        .bind(EventSource::Webhook.as_str())
        .bind(status.as_str())
        .bind(facts.occurred_at)
        .bind(has_job)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(event) = made.filter(|_| has_job) {
            jobs::queue_event(&mut tx, event, None).await?;
        }
        tx.commit().await?;
        // In Switch the job finishes it, so there is nothing for old code to do.
        let finished_by_job = has_job
            && self.switched().is_some()
            && !(is_subscriptions && self.has_old_subscriptions());
        let event = |id| StoredEvent {
            id,
            account: account.clone(),
            event_id: facts.id.clone(),
            kind: facts.kind.clone(),
            object_id: object_id.clone(),
        };
        if let Some(id) = made {
            return Ok(if used && !finished_by_job {
                Received::New(event(id))
            } else {
                Received::Done
            });
        }

        let (id, kind, stored_object, status): (EventId, String, Option<String>, String) =
            sqlx::query_as(
                "SELECT id, kind, object_id, status FROM payment.provider_event
                 WHERE account_id = $1 AND event_id = $2",
            )
            .bind(live.id)
            .bind(&facts.id)
            .fetch_optional(&self.inner.pool)
            .await?
            .ok_or(PaymentError::EventUnknown)?;
        // A row stored before we read this kind has no object to compare.
        if kind != facts.kind || (stored_object.is_some() && stored_object != object_id) {
            let event_id = facts.id.clone();
            self.alert(account, PaymentProblem::EventDiffers { event_id });
            return Ok(Received::Done);
        }
        Ok(if finished_by_job || is_finished(&status)? {
            Received::Done
        } else {
            Received::Unfinished(event(id))
        })
    }

    /// Lock a stored event for the handler. False means someone else finished
    /// it, so do nothing and answer 200.
    ///
    /// Call it first in the transaction that does the work, and
    /// [`finish_event`](Self::finish_event) last. A second delivery waits here,
    /// for at most 5 seconds.
    ///
    /// # Errors
    ///
    /// Refuses a transaction that is not read committed. [`PaymentError::Busy`]
    /// means the wait was too long: answer 503.
    pub async fn claim_event(
        &self,
        conn: &mut PgConnection,
        event: EventId,
    ) -> PaymentResult<bool> {
        let wait = locks::enter(conn).await?;
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM payment.provider_event WHERE id = $1 FOR NO KEY UPDATE",
        )
        .bind(event)
        .fetch_optional(&mut *conn)
        .await?;
        locks::leave(conn, &wait, Ok(())).await?;
        if is_finished(&status.ok_or(PaymentError::EventUnknown)?)? {
            return Ok(false);
        }
        // Lasts as long as the lock does, so `finish_event` can tell that the
        // lock is held. Outside a transaction it is gone at once.
        sqlx::query(
            "SELECT set_config('payment.claimed_events',
                 coalesce(current_setting('payment.claimed_events', TRUE), '') || $1::text || ',',
                 TRUE)",
        )
        .bind(event)
        .execute(&mut *conn)
        .await?;
        Ok(true)
    }

    /// Mark an event finished by the product's handler. Call it last, in the
    /// transaction that claimed the event, then commit and answer 200.
    ///
    /// # Errors
    ///
    /// [`PaymentError::NotClaimed`] unless this transaction claimed the event.
    pub async fn finish_event(&self, conn: &mut PgConnection, event: EventId) -> PaymentResult<()> {
        // `settled_at` is left alone: only our own read may set it. So is the time
        // of that read, unless it already found that the event is old code's.
        let finished = sqlx::query(
            "UPDATE payment.provider_event
             SET status = 'applied',
                 reason = CASE WHEN settled_at IS NULL THEN reason END,
                 next_attempt_at = CASE
                     WHEN settled_at IS NULL AND reason IS DISTINCT FROM 'old_code'
                     THEN next_attempt_at END,
                 updated_at = now()
             WHERE id = $1 AND status IN ('received', 'stuck')
                 AND strpos(coalesce(current_setting('payment.claimed_events', TRUE), ''),
                     $1::text) > 0",
        )
        .bind(event)
        .execute(conn)
        .await?
        .rows_affected();
        if finished == 1 {
            Ok(())
        } else {
            Err(PaymentError::NotClaimed)
        }
    }
}

impl LiveAccount {
    pub(crate) fn watch(&self) -> std::sync::MutexGuard<'_, crate::alerts::RefusalWatch> {
        self.watch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn is_finished(status: &str) -> PaymentResult<bool> {
    match EventStatus::parse(status) {
        Some(EventStatus::Applied | EventStatus::Ignored) => Ok(true),
        Some(EventStatus::Received | EventStatus::Stuck) => Ok(false),
        None => Err(PaymentError::StatusUnknown),
    }
}

/// Is it about a subscription itself, and not about money?
pub(crate) fn kind_is_subscription(kind: &str) -> bool {
    kind.starts_with("customer.subscription.")
}
