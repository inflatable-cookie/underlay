//! Queueing service mail, once for each key.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#queue).

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgConnection;
use underlay_email::MessageKind;
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::delivery::{canonical_all, Build, Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::events::MAX_LOOKS;
use crate::jobs::enqueue;
use crate::keys::LiveKeys;
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::product::{MessageRef, Template};
use crate::purposes::StoredPurposes;
use crate::restore::is_forgotten;
use crate::stops::{erasure_of, lock_erasures, Erasures};
use crate::words::MessageStatus;

/// How long service mail is worth sending, unless the product says.
const SERVICE_END: TimeDelta = TimeDelta::hours(24);
/// Message history is kept for at least this long, so anything older may have been
/// sent and forgotten.
pub(crate) const OLDEST: TimeDelta = TimeDelta::days(30);

/// A service email to queue.
#[derive(Clone)]
pub struct ServiceMessage {
    key: String,
    sent: Sent,
    template: Template,
}

/// What every message has, whichever code sends it.
#[derive(Clone)]
pub(crate) struct Sent {
    pub(crate) purpose: String,
    pub(crate) who: Recipient,
    pub(crate) happened_at: DateTime<Utc>,
    pub(crate) expires_at: DateTime<Utc>,
}

impl Sent {
    pub(crate) fn new(
        purpose: impl Into<String>,
        who: Recipient,
        happened_at: DateTime<Utc>,
    ) -> Self {
        Self {
            purpose: purpose.into(),
            who,
            happened_at,
            expires_at: Utc::now() + SERVICE_END,
        }
    }
}

impl ServiceMessage {
    /// `key` is the product's name for "this message to this person", such as the
    /// event and the person's ID. The same key is sent once. It is stored only as a
    /// hash.
    ///
    /// Give a person's address only if the message must go to that one and no other.
    /// Otherwise the product is asked for it when the message is sent.
    ///
    /// `happened_at` is when the event behind it happened, not when it was handled.
    pub fn new(
        key: impl Into<String>,
        purpose: impl Into<String>,
        who: Recipient,
        happened_at: DateTime<Utc>,
        template: Template,
    ) -> Self {
        Self {
            key: key.into(),
            sent: Sent::new(purpose, who, happened_at),
            template,
        }
    }

    /// When it is no longer worth sending. Without this, 24 hours from now.
    pub fn until(mut self, expires_at: DateTime<Utc>) -> Self {
        self.sent.expires_at = expires_at;
        self
    }
}

impl fmt::Debug for ServiceMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceMessage")
            .field("purpose", &self.sent.purpose)
            .field("template", &self.template)
            .finish_non_exhaustive()
    }
}

/// The message with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Queued {
    /// Our ID. The provider's events carry it.
    pub id: Uuid,
    /// `false` if the key was used before, so nothing was added now.
    pub new: bool,
}

/// A message found by its key.
#[derive(sqlx::FromRow)]
pub(crate) struct Keyed {
    pub(crate) id: Uuid,
    pub(crate) status: String,
    /// Whether it was queued here, and not only copied or claimed by the old code.
    pub(crate) ours: bool,
    pub(crate) erasure_id: Option<Uuid>,
}

impl Delivery {
    /// Queue a service email. It commits or rolls back with the caller's own
    /// change, and is sent once however often the same event is handled.
    ///
    /// # Errors
    ///
    /// Refuses an unknown purpose or template, a person being deleted, and
    /// something that happened over 30 days ago or before a restore. The last two are
    /// `Expired`. After that or `PersonErased`, acknowledge the event and move on.
    pub async fn queue(
        &self,
        conn: &mut PgConnection,
        message: &ServiceMessage,
    ) -> DeliveryResult<Queued> {
        if self.settings.build == Build::Ready {
            return Err(DeliveryError::NotSwitched);
        }
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.queue_in(conn, message).await;
        entered.leave(conn, result).await
    }

    async fn queue_in(
        &self,
        conn: &mut PgConnection,
        message: &ServiceMessage,
    ) -> DeliveryResult<Queued> {
        let (key, sent, template) = (&message.key, &message.sent, &message.template);
        let (keys, canonical) = self.lock_sent(conn, sent).await?;
        if !self.product.has_template(template) {
            return Err(DeliveryError::TemplateUnknown {
                key: template.key.clone(),
                version: template.version.clone(),
            });
        }
        let erasures = erasures_of(conn, &keys, sent, canonical.as_ref()).await?;
        for _ in 0..MAX_LOOKS {
            let id = match find(conn, &keys, key).await? {
                Some(known) => {
                    if !take_over(
                        conn,
                        &keys,
                        known.id,
                        message,
                        canonical.as_ref(),
                        &erasures,
                    )
                    .await?
                    {
                        return Ok(Queued {
                            id: known.id,
                            new: false,
                        });
                    }
                    known.id
                }
                None => {
                    if !erasures.is_empty() {
                        return Err(DeliveryError::PersonErased);
                    }
                    if self.is_too_late(conn, sent).await? {
                        return Err(DeliveryError::Expired);
                    }
                    let status = MessageStatus::Queued;
                    let new = NewMessage {
                        key: Some(key),
                        sent,
                        canonical: canonical.as_ref(),
                        template: Some(template),
                        status,
                        reason: None,
                        erasure: None,
                    };
                    match new.insert(conn, &keys).await? {
                        Some(id) => id,
                        // Another recipient has the same key, and was first.
                        None => continue,
                    }
                }
            };
            enqueue(conn, id, None).await?;
            let queued = MessageRef {
                id,
                purpose: sent.purpose.clone(),
                person_id: sent.who.person,
                address: sent.who.address.clone(),
                template: Some(template.clone()),
            };
            self.product.queued(conn, key, &queued).await?;
            return Ok(Queued { id, new: true });
        }
        Err(DeliveryError::Busy)
    }

    /// Take the locks for one message to one recipient, and check its purpose.
    pub(crate) async fn lock_sent(
        &self,
        conn: &mut PgConnection,
        sent: &Sent,
    ) -> DeliveryResult<(LiveKeys<'_>, Option<CanonicalAddress>)> {
        let mut canonical = canonical_all(&sent.who.address)?;
        let keys = self.live_keys(conn).await?;
        lock_people(conn, sent.who.person).await?;
        lock_addresses(conn, &canonical).await?;
        let purposes = StoredPurposes::read(conn).await?;
        self.purposes.for_service_email(&purposes, &sent.purpose)?;
        Ok((keys, canonical.pop()))
    }

    /// Whether it may have been sent and forgotten, or has no time left.
    pub(crate) async fn is_too_late(
        &self,
        conn: &mut PgConnection,
        sent: &Sent,
    ) -> DeliveryResult<bool> {
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *conn)
            .await?;
        let kind = MessageKind::Service;
        Ok(sent.expires_at <= now
            || sent.happened_at < now - OLDEST
            || is_forgotten(conn, kind, sent.happened_at).await?)
    }
}

/// The erasures that a message is part of, now locked. A contact who came back is
/// somebody new, so for them only one from after the event counts.
pub(crate) async fn erasures_of(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    sent: &Sent,
    canonical: Option<&CanonicalAddress>,
) -> DeliveryResult<Vec<Uuid>> {
    let erasures = match (sent.who.person, canonical) {
        (Some(person), _) => erasure_of(conn, person).await?.into_iter().collect(),
        (None, Some(address)) => {
            let given = Erasures::given(conn, &keys.address_lookup([address])).await?;
            given.since(sent.happened_at)
        }
        (None, None) => Vec::new(),
    };
    lock_erasures(conn, erasures.iter().copied()).await?;
    Ok(erasures)
}

/// Find and lock the message with this key, stored under any hash key.
pub(crate) async fn find(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    key: &str,
) -> DeliveryResult<Option<Keyed>> {
    let lookup = keys.dedupe_lookup(key);
    Ok(sqlx::query_as(
        "SELECT id, status, template_key IS NOT NULL AS ours, erasure_id FROM delivery.message
         WHERE (dedupe_key_id, dedupe_hash) IN (SELECT * FROM unnest($1::text[], $2::bytea[]))
         ORDER BY id LIMIT 1 FOR NO KEY UPDATE",
    )
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .fetch_optional(conn)
    .await?)
}

/// Queue a message that the old code gave up between tries. Its own retry makes the
/// opposite change to the same row, so only one of them sends.
async fn take_over(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    id: Uuid,
    message: &ServiceMessage,
    canonical: Option<&CanonicalAddress>,
    erasures: &[Uuid],
) -> DeliveryResult<bool> {
    let ServiceMessage { sent, template, .. } = message;
    let address = canonical.map(|address| keys.address(address)).transpose()?;
    let taken = sqlx::query(
        "UPDATE delivery.message
         SET status = 'queued', reason = NULL, status_at = clock_timestamp(), not_before = NULL,
             template_key = $2, template_version = $3, inputs = $4, address = $6,
             address_hash = $7, address_key_id = $8, expires_at = least(expires_at, $9)
         WHERE id = $1 AND status = 'takeover' AND erasure_id IS NULL
             AND person_id IS NOT DISTINCT FROM $5 AND expires_at > clock_timestamp()
             AND ($10 OR address IS NOT DISTINCT FROM $6)",
    )
    .bind(id)
    .bind(&template.key)
    .bind(&template.version)
    .bind(&template.inputs)
    .bind(sent.who.person)
    .bind(sent.who.address.as_ref().map(|address| &address.email))
    .bind(address.as_ref().map(|address| address.hash().as_slice()))
    .bind(address.as_ref().map(|address| address.key_id()))
    .bind(sent.expires_at)
    // An address that was erased since may not come back in another's row.
    .bind(erasures.is_empty())
    .execute(conn)
    .await?;
    Ok(taken.rows_affected() == 1)
}

/// A row about to be added.
pub(crate) struct NewMessage<'a> {
    /// A code has none, because nothing may ever find and repeat it.
    pub(crate) key: Option<&'a str>,
    pub(crate) sent: &'a Sent,
    pub(crate) canonical: Option<&'a CanonicalAddress>,
    pub(crate) template: Option<&'a Template>,
    pub(crate) status: MessageStatus,
    pub(crate) reason: Option<&'static str>,
    pub(crate) erasure: Option<Uuid>,
}

impl NewMessage<'_> {
    /// `None` if the key is taken.
    pub(crate) async fn insert(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
    ) -> DeliveryResult<Option<Uuid>> {
        let sent = self.sent;
        let dedupe = self.key.map(|key| keys.dedupe(key)).transpose()?;
        let address = self.canonical.map(|address| keys.address(address));
        let address = address.transpose()?;
        Ok(sqlx::query_scalar(
            "INSERT INTO delivery.message
                 (id, dedupe_hash, dedupe_key_id, channel, kind, purpose, template_key,
                  template_version, inputs, is_code, person_id, address, address_hash,
                  address_key_id, expires_at, status, reason, status_at, erasure_id)
             VALUES ($1, $2, $3, 'email', 'service', $4, $5, $6, $7, $2 IS NULL, $8, $9, $10, $11,
                 $12, $13, $14, clock_timestamp(), $15)
             ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(dedupe.as_ref().map(|dedupe| dedupe.hash().as_slice()))
        .bind(dedupe.as_ref().map(|dedupe| dedupe.key_id()))
        .bind(&sent.purpose)
        .bind(self.template.map(|template| &template.key))
        .bind(self.template.map(|template| &template.version))
        .bind(self.template.map(|template| &template.inputs))
        .bind(sent.who.person)
        .bind(sent.who.address.as_ref().map(|address| &address.email))
        .bind(address.as_ref().map(|address| address.hash().as_slice()))
        .bind(address.as_ref().map(|address| address.key_id()))
        .bind(sent.expires_at)
        .bind(self.status.as_str())
        .bind(self.reason)
        .bind(self.erasure)
        .fetch_optional(conn)
        .await?)
    }
}
