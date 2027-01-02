//! Queueing a message, once for each key.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#queue).

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgConnection;
use underlay_email::MessageKind;
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::delivery::{canonical_all, Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::events::MAX_LOOKS;
use crate::jobs::enqueue;
use crate::keys::LiveKeys;
use crate::locks::{enter, lock_addresses, lock_list, lock_people, Isolation};
use crate::product::Template;
use crate::purposes::StoredPurposes;
use crate::restore::is_forgotten;
use crate::stops::{erasure_of, lock_erasures, Erasures};
use crate::words::{Channel, MessageStatus};

/// How long service mail is worth sending, unless the product says.
const SERVICE_END: TimeDelta = TimeDelta::hours(24);
/// The same for optional mail, and the longest it may be.
const OPTIONAL_END: TimeDelta = TimeDelta::hours(72);
const OPTIONAL_LONGEST: TimeDelta = TimeDelta::days(14);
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
    /// `None` is the usual time from when it is queued, by the database's clock.
    pub(crate) expires_at: Option<DateTime<Utc>>,
    /// The product's ID for what it is sent for. Never about a person.
    pub(crate) source_id: Option<String>,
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
            expires_at: None,
            source_id: None,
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

    /// When it is no longer worth sending. Without this, 24 hours after it is queued.
    pub fn until(mut self, expires_at: DateTime<Utc>) -> Self {
        self.sent.expires_at = Some(expires_at);
        self
    }

    /// The product's own ID for what this is sent for, such as a campaign or an automation.
    /// It is stored as `delivery.message.source_id`, which is indexed. It stays when a
    /// person is deleted, so never put anything about a person in it.
    pub fn from_source(mut self, source: impl Into<String>) -> Self {
        self.sent.source_id = Some(source.into());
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
        let (key, sent, template) = (&message.key, &message.sent, &message.template);
        let kind = Some(MessageKind::Service);
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self
            .queue_in(conn, key, sent, template, Channel::Email, kind)
            .await;
        entered.leave(conn, result).await
    }

    /// [`queue`](Self::queue) for someone whose own mail must not hold the caller up, or the
    /// wait would show the caller that they exist. The key must be a new one.
    ///
    /// It takes the list lock in place of theirs, as a group's list does. Everyone shares
    /// that one, so call this last.
    #[cfg(feature = "accounts")]
    pub(crate) async fn queue_unseen(
        &self,
        conn: &mut PgConnection,
        message: &ServiceMessage,
    ) -> DeliveryResult<()> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.queue_unseen_in(conn, message).await;
        entered.leave(conn, result).await
    }

    #[cfg(feature = "accounts")]
    async fn queue_unseen_in(
        &self,
        conn: &mut PgConnection,
        message: &ServiceMessage,
    ) -> DeliveryResult<()> {
        let (sent, template) = (&message.sent, &message.template);
        let (channel, kind) = (Channel::Email, MessageKind::Service);
        let canonical = canonical_all(&sent.who.address)?.pop();
        let keys = self.live_keys(conn).await?;
        let purposes = StoredPurposes::read(conn).await?;
        self.purposes
            .for_new(&purposes, &sent.purpose, channel, Some(kind))?;
        self.knows(template)?;
        // An erasure holds it shared: one before this is seen here, and one after sees the row.
        lock_list(conn).await?;
        let erasures = erasures_of(conn, &keys, sent, canonical.as_ref()).await?;
        if !erasures.is_empty() {
            return Err(DeliveryError::PersonErased);
        }
        let new = NewMessage {
            key: Some(&message.key),
            channel,
            kind,
            sent,
            expires_at: self
                .end_of(conn, sent.expires_at, sent.happened_at, kind)
                .await?,
            canonical: canonical.as_ref(),
            template: Some(template),
            status: MessageStatus::Queued,
            reason: None,
            erasure: None,
        };
        let id = new.insert(conn, &keys).await?.ok_or(DeliveryError::Busy)?;
        enqueue(conn, id, kind, None).await
    }

    /// `kind` is the one the caller can take. `None` takes whichever the purpose has.
    pub(crate) async fn queue_in(
        &self,
        conn: &mut PgConnection,
        key: &str,
        sent: &Sent,
        template: &Template,
        channel: Channel,
        kind: Option<MessageKind>,
    ) -> DeliveryResult<Queued> {
        let (keys, canonical, kind) = self.lock_sent(conn, sent, channel, kind).await?;
        self.knows(template)?;
        let erasures = erasures_of(conn, &keys, sent, canonical.as_ref()).await?;
        lock_erasures(conn, erasures.iter().copied()).await?;
        for _ in 0..MAX_LOOKS {
            if let Some(id) = find(conn, &keys, key).await? {
                return Ok(Queued { id, new: false });
            }
            if !erasures.is_empty() {
                return Err(DeliveryError::PersonErased);
            }
            let new = NewMessage {
                key: Some(key),
                channel,
                kind,
                sent,
                expires_at: self
                    .end_of(conn, sent.expires_at, sent.happened_at, kind)
                    .await?,
                canonical: canonical.as_ref(),
                template: Some(template),
                status: MessageStatus::Queued,
                reason: None,
                erasure: None,
            };
            // Another recipient may have used the same key first.
            let Some(id) = new.insert(conn, &keys).await? else {
                continue;
            };
            enqueue(conn, id, kind, None).await?;
            return Ok(Queued { id, new: true });
        }
        Err(DeliveryError::Busy)
    }

    /// Take the locks for one message to one recipient, and check its purpose.
    pub(crate) async fn lock_sent(
        &self,
        conn: &mut PgConnection,
        sent: &Sent,
        channel: Channel,
        kind: Option<MessageKind>,
    ) -> DeliveryResult<(LiveKeys<'_>, Option<CanonicalAddress>, MessageKind)> {
        let mut canonical = canonical_all(&sent.who.address)?;
        let keys = self.live_keys(conn).await?;
        lock_people(conn, sent.who.person).await?;
        lock_addresses(conn, &canonical).await?;
        let purposes = StoredPurposes::read(conn).await?;
        let kind = self
            .purposes
            .for_new(&purposes, &sent.purpose, channel, kind)?;
        Ok((keys, canonical.pop(), kind))
    }

    pub(crate) fn knows(&self, template: &Template) -> DeliveryResult<()> {
        if self.product.has_template(template) {
            return Ok(());
        }
        Err(DeliveryError::TemplateUnknown {
            key: template.key.clone(),
            version: template.version.clone(),
        })
    }

    /// When it is no longer worth sending. `Expired` if that has passed, or if it may
    /// have been sent and forgotten.
    pub(crate) async fn end_of(
        &self,
        conn: &mut PgConnection,
        asked: Option<DateTime<Utc>>,
        happened_at: DateTime<Utc>,
        kind: MessageKind,
    ) -> DeliveryResult<DateTime<Utc>> {
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *conn)
            .await?;
        let end = match kind {
            MessageKind::Service => asked.unwrap_or(now + SERVICE_END),
            MessageKind::Optional => asked
                .unwrap_or(now + OPTIONAL_END)
                .min(now + OPTIONAL_LONGEST),
        };
        if end <= now || happened_at < now - OLDEST || is_forgotten(conn, kind, happened_at).await?
        {
            return Err(DeliveryError::Expired);
        }
        Ok(end)
    }
}

/// The erasures that a message is part of. The person's and the address's locks keep
/// new ones out. A contact who came back is
/// somebody new, so for them only one from after the event counts.
pub(crate) async fn erasures_of(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    sent: &Sent,
    canonical: Option<&CanonicalAddress>,
) -> DeliveryResult<Vec<Uuid>> {
    Ok(match (sent.who.person, canonical) {
        (Some(person), _) => erasure_of(conn, person).await?.into_iter().collect(),
        (None, Some(address)) => {
            let given = Erasures::given(conn, &keys.address_lookup([address])).await?;
            given.since(sent.happened_at)
        }
        (None, None) => Vec::new(),
    })
}

/// Find the message with this key, stored under any hash key.
pub(crate) async fn find(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    key: &str,
) -> DeliveryResult<Option<Uuid>> {
    let lookup = keys.dedupe_lookup(key);
    Ok(sqlx::query_scalar(
        "SELECT id FROM delivery.message
         WHERE (dedupe_key_id, dedupe_hash) IN (SELECT * FROM unnest($1::text[], $2::bytea[]))
         ORDER BY id LIMIT 1",
    )
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .fetch_optional(conn)
    .await?)
}

/// A row about to be added.
pub(crate) struct NewMessage<'a> {
    /// A code has none, because nothing may ever find and repeat it.
    pub(crate) key: Option<&'a str>,
    pub(crate) channel: Channel,
    pub(crate) kind: MessageKind,
    pub(crate) sent: &'a Sent,
    pub(crate) expires_at: DateTime<Utc>,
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
                  address_key_id, expires_at, status, reason, status_at, erasure_id,
                  source_id)
             VALUES ($1, $2, $3, $17, $16, $4, $5, $6, $7, $2 IS NULL, $8, $9, $10, $11,
                 $12, $13, $14, clock_timestamp(), $15, $18)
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
        .bind(self.expires_at)
        .bind(self.status.as_str())
        .bind(self.reason)
        .bind(self.erasure)
        .bind(self.kind.as_str())
        .bind(self.channel.as_str())
        .bind(&sent.source_id)
        .fetch_optional(conn)
        .await?)
    }
}
