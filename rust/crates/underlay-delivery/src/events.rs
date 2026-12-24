//! Applying what a provider tells us later, once.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#provider-event).

use sqlx::{FromRow, PgConnection};
use underlay_email::{EmailAddress, EventKind, MessageKind, ProviderEvent};
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::consent::{Withdrawal, PROVIDER_EVENT};
use crate::delivery::{begin, once_more, Delivery};
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::LiveKeys;
use crate::limits::settle_claims;
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::product::{DeliveryAlert, MessageChange};
use crate::purposes::StoredPurposes;
use crate::stops::{any_cleared, lock_erasures, At, Erasures, NewStop};
use crate::words::{
    AttemptOutcome, ErasureKind, MessageStatus, SuppressionReason, SuppressionScope,
    SuppressionSource,
};

const PROVIDER_BLOCKED: &str = "provider_blocked";

/// How often to start again when a message changes hands while we wait for it.
pub(crate) const MAX_LOOKS: u32 = 5;

/// What became of an event. Answer 200 to all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventResult {
    /// New, and stored with everything it changed.
    Applied,
    /// Seen before. Nothing changed.
    Repeated,
    /// Seen before with other content. Nothing changed, and staff were alerted.
    Conflict,
}

/// The message an event is about, as stored.
#[derive(FromRow, PartialEq)]
struct Matched {
    id: Uuid,
    kind: String,
    purpose: String,
    person_id: Option<Uuid>,
    address: Option<String>,
    status: String,
    erasure_id: Option<Uuid>,
    forgotten: bool,
}

enum Tried {
    Done(EventResult),
    /// The message changed hands before we had its locks.
    LookAgain,
}

impl Delivery {
    /// Store a genuine event once, with the message and stop it changes.
    ///
    /// # Errors
    ///
    /// Nothing was stored. Answer 503, so the provider sends it again.
    pub async fn record_event(&self, event: &ProviderEvent) -> DeliveryResult<EventResult> {
        for _ in 0..MAX_LOOKS {
            if let Tried::Done(result) = once_more!(self.try_event(event))? {
                return Ok(result);
            }
        }
        Err(DeliveryError::Busy)
    }

    async fn try_event(&self, event: &ProviderEvent) -> DeliveryResult<Tried> {
        let mut tx = begin(&self.pool).await?;
        let conn = &mut *tx;
        // Nothing follows in this transaction, so its lock limit can stay.
        let _entered = enter(conn, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(conn).await?;

        let seen = find_message(conn, event).await?;
        let recipient = recipient(conn, event, seen.as_ref()).await?;
        lock_people(conn, seen.as_ref().and_then(|seen| seen.person_id)).await?;
        // The provider may name another address than the one we sent to.
        let used = match &seen {
            Some(seen) => last_used(conn, seen).await?.map(|(_, canonical)| canonical),
            None => None,
        };
        let named = recipient.as_ref().map(|(_, canonical)| canonical);
        lock_addresses(conn, named.into_iter().chain(&used)).await?;
        let erased = match &recipient {
            Some((_, canonical)) => {
                Erasures::given(conn, &keys.address_lookup([canonical])).await?
            }
            None => Erasures::none(),
        };
        let own = seen.as_ref().and_then(|seen| seen.erasure_id);
        lock_erasures(conn, erased.ids().into_iter().chain(own)).await?;
        if let Some(seen) = &seen {
            sqlx::query("SELECT FROM delivery.message WHERE id = $1 FOR NO KEY UPDATE")
                .bind(seen.id)
                .execute(&mut *conn)
                .await?;
        }
        let message = find_message(conn, event).await?;
        let same = match (&seen, &message) {
            (None, None) => true,
            (Some(seen), Some(now)) => {
                (seen.id, seen.person_id, &seen.address, seen.erasure_id)
                    == (now.id, now.person_id, &now.address, now.erasure_id)
            }
            _ => false,
        };
        let address_now = self::recipient(conn, event, message.as_ref()).await?;
        let used_now = match &message {
            Some(message) => last_used(conn, message).await?,
            None => None,
        };
        if !same
            || used_now.map(|(_, canonical)| canonical) != used
            || address_now.map(|(_, canonical)| canonical)
                != recipient.as_ref().map(|(_, canonical)| canonical.clone())
        {
            return Ok(Tried::LookAgain);
        }

        match repeat(conn, &keys, event).await? {
            Some(EventResult::Conflict) => {
                self.product.alert(&DeliveryAlert::EventConflict {
                    provider: event.provider(),
                });
                return Ok(Tried::Done(EventResult::Conflict));
            }
            Some(result) => return Ok(Tried::Done(result)),
            None => {}
        }
        let canonical = recipient.as_ref().map(|(_, canonical)| canonical);
        if !store(conn, &keys, event, canonical, message.as_ref(), &erased).await? {
            // The same event arrived twice at once, and the other one won.
            return Ok(Tried::LookAgain);
        }
        if let Some((address, canonical)) = &recipient {
            if let Some(stop) = stop_for(event, address, canonical, message.as_ref(), &erased) {
                crate::stops::keep(conn, &keys, &stop).await?;
            }
        }
        let mut alert = None;
        if let Some(message) = message {
            if event.kind() == EventKind::ProviderBlocked {
                alert = Some(DeliveryAlert::ProviderBlocked {
                    provider: event.provider().to_owned(),
                    message_id: message.id,
                });
            }
            self.settle(
                conn,
                &keys,
                event.kind(),
                event.provider_message_id(),
                message,
            )
            .await?;
        }
        tx.commit().await?;
        if let Some(alert) = alert {
            self.product.alert(&alert);
        }
        Ok(Tried::Done(EventResult::Applied))
    }

    /// Move the message up, close its open attempt and tell the product.
    async fn settle(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        event: EventKind,
        provider_message_id: Option<&str>,
        message: Matched,
    ) -> DeliveryResult<()> {
        self.answer_from(conn, keys, event, &message).await?;
        let before = MessageStatus::parse(&message.status);
        let after = before.and_then(|status| next(status, event));
        let blocked = event == EventKind::ProviderBlocked;
        let reason = blocked.then_some(PROVIDER_BLOCKED);
        if let Some(status) = after {
            sqlx::query(
                "UPDATE delivery.message
                 SET status = $2, reason = $3, status_at = clock_timestamp(), not_before = NULL
                 WHERE id = $1",
            )
            .bind(message.id)
            .bind(status.as_str())
            .bind(reason)
            .execute(&mut *conn)
            .await?;
            settle_claims(conn, &[message.id]).await?;
        }
        if event != EventKind::ProviderUnblocked {
            let outcome = if blocked {
                AttemptOutcome::Refused
            } else {
                AttemptOutcome::Accepted
            };
            sqlx::query(
                "UPDATE delivery.attempt
                 SET outcome = $2, reason = $3, finished_at = clock_timestamp(),
                     provider_message_id = CASE WHEN $4 THEN NULL
                         ELSE coalesce(provider_message_id, $5) END
                 WHERE message_id = $1 AND outcome IS NULL",
            )
            .bind(message.id)
            .bind(outcome.as_str())
            .bind(reason)
            .bind(message.forgotten)
            .bind(provider_message_id)
            .execute(&mut *conn)
            .await?;
        }
        let erased = message.erasure_id.is_some();
        let change = MessageChange {
            message_id: message.id,
            kind: message_kind(&message.kind),
            purpose: message.purpose,
            person_id: message.person_id.filter(|_| !erased),
            address: message
                .address
                .filter(|_| !erased)
                .and_then(|address| EmailAddress::new(address).ok()),
            status: after.or(before),
            status_changed: after.is_some(),
            event: Some(event),
        };
        self.product.changed(conn, &change).await
    }

    /// A complaint about an optional message, or an unsubscribe from one, is an answer
    /// about its purpose too. The stop is added on its own.
    async fn answer_from(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        event: EventKind,
        message: &Matched,
    ) -> DeliveryResult<()> {
        let place = match event {
            EventKind::Complaint => "email:complaint",
            EventKind::Unsubscribed => "email:provider_unsubscribe",
            _ => return Ok(()),
        };
        let optional = message_kind(&message.kind) == MessageKind::Optional;
        if !optional || message.erasure_id.is_some() {
            return Ok(());
        }
        // The one we sent it to, whose lock the caller holds.
        let Some((address, canonical)) = last_used(conn, message).await? else {
            return Ok(());
        };
        let purposes = StoredPurposes::read(conn).await?;
        let chain: Vec<_> = purposes
            .chain(&message.purpose)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let erased = Erasures::given(conn, &keys.address_lookup([&canonical])).await?;
        let withdrawal = Withdrawal {
            person: message.person_id,
            address: &address,
            canonical: &canonical,
            purpose: &message.purpose,
            wording: None,
            place,
            action: PROVIDER_EVENT,
            source: SuppressionSource::Event,
            actor: None,
            evidence: Some(message.id),
        };
        // A person has an account. Only a contact may be whoever was deleted.
        let may_be_gone = message.person_id.is_none() && !erased.is_empty();
        self.record_withdrawal(conn, keys, &withdrawal, &chain, may_be_gone)
            .await
    }

    /// Apply the events that came before we knew this provider message ID. Their
    /// stops were added when they came.
    pub(crate) async fn apply_waiting(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        provider: &str,
        provider_message_id: &str,
        message: Uuid,
    ) -> DeliveryResult<Vec<DeliveryAlert>> {
        let waiting: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, kind FROM delivery.provider_event
             WHERE message_id IS NULL AND provider = $1 AND provider_message_id = $2
             ORDER BY received_at, id FOR NO KEY UPDATE",
        )
        .bind(provider)
        .bind(provider_message_id)
        .fetch_all(&mut *conn)
        .await?;
        let mut alerts = Vec::new();
        for (id, kind) in waiting {
            sqlx::query(
                "UPDATE delivery.provider_event v
                 SET message_id = m.id, applied_at = clock_timestamp(),
                     erasure_id = coalesce(v.erasure_id, m.erasure_id)
                 FROM delivery.message m WHERE v.id = $1 AND m.id = $2",
            )
            .bind(id)
            .bind(message)
            .execute(&mut *conn)
            .await?;
            let Some(kind) = EventKind::parse(&kind) else {
                continue;
            };
            if kind == EventKind::ProviderBlocked {
                alerts.push(DeliveryAlert::ProviderBlocked {
                    provider: provider.to_owned(),
                    message_id: message,
                });
            }
            let matched = sqlx::query_as(
                "SELECT id, kind, purpose, person_id, address, status, erasure_id,
                        forgotten_at IS NOT NULL AS forgotten
                 FROM delivery.message WHERE id = $1",
            )
            .bind(message)
            .fetch_one(&mut *conn)
            .await?;
            self.settle(conn, keys, kind, Some(provider_message_id), matched)
                .await?;
        }
        Ok(alerts)
    }
}

/// A stored kind. The table allows only the two.
pub(crate) fn message_kind(word: &str) -> MessageKind {
    if word == MessageKind::Service.as_str() {
        MessageKind::Service
    } else {
        MessageKind::Optional
    }
}

/// By our own ID, then by the provider's. Never by address and time.
async fn find_message(
    conn: &mut PgConnection,
    event: &ProviderEvent,
) -> DeliveryResult<Option<Matched>> {
    Ok(sqlx::query_as(
        "SELECT id, kind, purpose, person_id, address, status, erasure_id,
                forgotten_at IS NOT NULL AS forgotten
         FROM delivery.message
         WHERE channel = 'email' AND id = coalesce(
             (SELECT id FROM delivery.message WHERE id = $1),
             (SELECT message_id FROM delivery.attempt
              WHERE provider = $2 AND provider_message_id = $3
              ORDER BY started_at DESC, id LIMIT 1))",
    )
    .bind(event.message_id())
    .bind(event.provider())
    .bind(event.provider_message_id())
    .fetch_optional(conn)
    .await?)
}

/// The address the event names, or else the one the message last went to.
async fn recipient(
    conn: &mut PgConnection,
    event: &ProviderEvent,
    message: Option<&Matched>,
) -> DeliveryResult<Option<(EmailAddress, CanonicalAddress)>> {
    if let Some(named) = event.recipient().cloned().and_then(usable) {
        return Ok(Some(named));
    }
    match message {
        Some(message) => last_used(conn, message).await,
        None => Ok(None),
    }
}

fn usable(address: EmailAddress) -> Option<(EmailAddress, CanonicalAddress)> {
    let canonical = CanonicalAddress::new(&address).ok()?;
    Some((address, canonical))
}

/// The address a message last went to.
async fn last_used(
    conn: &mut PgConnection,
    message: &Matched,
) -> DeliveryResult<Option<(EmailAddress, CanonicalAddress)>> {
    let used: Option<String> = sqlx::query_scalar(
        "SELECT address FROM delivery.attempt WHERE message_id = $1 AND address IS NOT NULL
         ORDER BY number DESC LIMIT 1",
    )
    .bind(message.id)
    .fetch_optional(conn)
    .await?;
    Ok(used
        .or_else(|| message.address.clone())
        .and_then(|address| EmailAddress::new(address).ok())
        .and_then(usable))
}

/// Whether this event is stored already, under any key.
async fn repeat(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    event: &ProviderEvent,
) -> DeliveryResult<Option<EventResult>> {
    let (by_key, by_content) = keys.event_lookup(event.key().as_bytes(), event.content());
    let stored: Option<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT event_key_id, content_hash FROM delivery.provider_event
         WHERE provider = $1 AND (event_key_id, event_hash) IN
             (SELECT * FROM unnest($2::text[], $3::bytea[]))",
    )
    .bind(event.provider())
    .bind(&by_key.keys)
    .bind(&by_key.hashes)
    .fetch_optional(conn)
    .await?;
    Ok(stored.map(|(key, content)| {
        if by_content.holds(&key, &content) {
            EventResult::Repeated
        } else {
            EventResult::Conflict
        }
    }))
}

/// `false` if another call stored it first.
async fn store(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    event: &ProviderEvent,
    recipient: Option<&CanonicalAddress>,
    message: Option<&Matched>,
    erased: &Erasures,
) -> DeliveryResult<bool> {
    let (event_hash, content_hash) = keys.event(event.key().as_bytes(), event.content())?;
    // Once their messages are cleared, nothing may put a way to find the person
    // back. An event with no message may be about any erasure given its address, so
    // it joins the latest and is cleared with it.
    let (erasure, forgotten) = match message {
        Some(message) => (message.erasure_id, message.forgotten),
        None => (
            erased.latest(),
            any_cleared(conn, &erased.ids(), ErasureKind::Messages).await?,
        ),
    };
    let address = match recipient.filter(|_| !forgotten) {
        Some(recipient) => Some(keys.address(recipient)?),
        None => None,
    };
    let stored = sqlx::query(
        "INSERT INTO delivery.provider_event
             (id, provider, kind, event_hash, content_hash, event_key_id, message_id,
              provider_message_id, address_hash, address_key_id, occurred_at, received_at,
              applied_at, erasure_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, clock_timestamp(),
             CASE WHEN $7 IS NOT NULL THEN clock_timestamp() END, $12)
         ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(event.provider())
    .bind(event.kind().as_str())
    .bind(event_hash.hash().as_slice())
    .bind(content_hash.hash().as_slice())
    .bind(event_hash.key_id())
    .bind(message.map(|message| message.id))
    .bind(event.provider_message_id().filter(|_| !forgotten))
    .bind(address.as_ref().map(|address| address.hash().as_slice()))
    .bind(address.as_ref().map(|address| address.key_id()))
    .bind(event.occurred_at())
    .bind(erasure)
    .execute(conn)
    .await?;
    Ok(stored.rows_affected() == 1)
}

/// The stop an event adds. With no message, or one being erased, the person may
/// be gone, so only a hash is kept. So is one that names nobody, at an address
/// that was given to an erasure.
fn stop_for<'a>(
    event: &ProviderEvent,
    address: &'a EmailAddress,
    canonical: &'a CanonicalAddress,
    message: Option<&Matched>,
    erased: &Erasures,
) -> Option<NewStop<'a>> {
    let (scope, reason) = match event.kind() {
        EventKind::HardBounce => (SuppressionScope::All, SuppressionReason::HardBounce),
        EventKind::Complaint => (SuppressionScope::Optional, SuppressionReason::Complaint),
        EventKind::Unsubscribed => (
            match message {
                Some(message) if message_kind(&message.kind) == MessageKind::Optional => {
                    SuppressionScope::Purpose(message.purpose.clone())
                }
                _ => SuppressionScope::Optional,
            },
            SuppressionReason::Unsubscribed,
        ),
        _ => return None,
    };
    let owned = reason == SuppressionReason::Unsubscribed;
    let live = message.filter(|message| message.erasure_id.is_none());
    let person = live.filter(|_| owned).and_then(|live| live.person_id);
    let erasure = match message {
        Some(message) => message.erasure_id.filter(|_| owned),
        None => erased.owner(reason),
    };
    Some(NewStop {
        at: At::Address(canonical),
        address: live
            .filter(|_| person.is_some() || erased.is_empty())
            .map(|_| address),
        scope,
        reason,
        source: SuppressionSource::Event,
        person,
        erasure,
        message: live.map(|live| live.id),
        stopped_at: None,
    })
}

/// Where an event moves a message. `None` leaves it.
fn next(from: MessageStatus, event: EventKind) -> Option<MessageStatus> {
    use MessageStatus as S;
    // An event before the send is recorded settles the message, and cancels a
    // retry that was waiting.
    let place = match from {
        // A restore can put one that was sent back on its group's list.
        S::Listed | S::Queued | S::Sending | S::Unknown | S::Failed => 0,
        S::Sent => 1,
        S::Delivered => 2,
        S::Bounced => 3,
        S::Complained => 4,
        S::Skipped | S::Cancelled | S::Expired => return None,
    };
    let (to, up_to) = match event {
        // These prove the provider took it, and no more. One we know was not
        // delivered stays that way, whichever event comes first.
        EventKind::SoftBounce | EventKind::Unsubscribed if from != S::Failed => (S::Sent, 1),
        EventKind::Delivered => (S::Delivered, 2),
        EventKind::HardBounce => (S::Bounced, 3),
        EventKind::Complaint => (S::Complained, 4),
        EventKind::ProviderBlocked if from != S::Failed => (S::Failed, 2),
        _ => return None,
    };
    (place < up_to).then_some(to)
}
