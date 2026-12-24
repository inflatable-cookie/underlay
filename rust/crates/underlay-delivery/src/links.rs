//! Unsubscribe links: making them, and what happens when one is used.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#unsubscribe).

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgConnection};
use thiserror::Error;
use underlay_core::secret::HmacSecret;
use underlay_email::{EmailAddress, UnsubscribeUrl};
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::consent::{Withdrawal, ONE_CLICK};
use crate::delivery::{begin, once_more, Delivery, Recipient};
use crate::error::{DeliveryError, DeliveryResult};
use crate::events::MAX_LOOKS;
use crate::keys::{HashKeys, LiveKeys};
use crate::locks::{enter, lock_addresses, lock_people, Isolation};
use crate::stops::{erasure_of, lock_erasures, optional_chain, At, NewStop};
use crate::words::{SuppressionReason, SuppressionScope, SuppressionSource};

const MIN_SECRET_BYTES: usize = 32;
const LIFE: TimeDelta = TimeDelta::days(2 * 365);
const MIN_LIFE: TimeDelta = TimeDelta::days(365);
const PLACE: &str = "email:unsubscribe_link";

/// How this process makes unsubscribe links.
#[derive(Clone)]
pub struct UnsubscribeSettings {
    secret: HmacSecret,
    url: String,
    life: TimeDelta,
}

impl UnsubscribeSettings {
    /// `secret` is at least 32 random bytes, used for nothing else. It may be changed
    /// at any time: links already sent keep working. The token goes on the end of
    /// `url`, which starts with `https://`, such as `https://acme.example/unsubscribe/`.
    ///
    /// # Errors
    ///
    /// Says which is wrong, never the secret.
    pub fn new(
        secret: impl Into<Vec<u8>>,
        url: impl Into<String>,
    ) -> Result<Self, UnsubscribeSettingsError> {
        let (secret, url) = (HmacSecret::new(secret), url.into());
        if secret.byte_len() < MIN_SECRET_BYTES {
            return Err(UnsubscribeSettingsError::SecretTooShort);
        }
        UnsubscribeUrl::new(format!("{url}{}", hex(&[0; 32])))
            .map_err(|_| UnsubscribeSettingsError::BadUrl)?;
        // The token must be in the path or query. It would be part of the host's name
        // without a path, and never sent after a fragment.
        let path = url.trim_start_matches("https://").contains('/');
        if !path || url.contains('#') {
            return Err(UnsubscribeSettingsError::BadUrl);
        }
        Ok(Self {
            secret,
            url,
            life: LIFE,
        })
    }

    /// How long a link works, if not two years.
    ///
    /// # Errors
    ///
    /// Refuses less than a year.
    pub fn lasting(mut self, life: TimeDelta) -> Result<Self, UnsubscribeSettingsError> {
        if life < MIN_LIFE {
            return Err(UnsubscribeSettingsError::LifeTooShort);
        }
        self.life = life;
        Ok(self)
    }

    /// The same message to the same person always gives the same token.
    fn token(&self, message: Uuid, who: &Named<'_>) -> String {
        let (named, person) = match who.person {
            Some(person) => ([1], person),
            None => ([0], Uuid::nil()),
        };
        let parts: [&[u8]; 8] = [
            b"unsubscribe",
            &[0],
            message.as_bytes(),
            &named,
            person.as_bytes(),
            who.purpose.as_bytes(),
            &[0],
            who.canonical.as_bytes(),
        ];
        hex(&self.secret.sign(&parts))
    }

    /// The link in a queued message. It is known before the address is, so that the
    /// message can be rendered first.
    pub(crate) fn of_message(&self, message: Uuid) -> DeliveryResult<UnsubscribeUrl> {
        let parts: [&[u8]; 2] = [b"unsubscribe-message", message.as_bytes()];
        self.url_of(&hex(&self.secret.sign(&parts)))
    }

    /// Write down whom a link is for, and return when it ends. Needs their locks. A
    /// message that is tried again may go to a newer address of the same person.
    pub(crate) async fn store(
        &self,
        conn: &mut PgConnection,
        keys: &LiveKeys<'_>,
        url: &UnsubscribeUrl,
        who: &Named<'_>,
        address: &EmailAddress,
        message: Option<Uuid>,
    ) -> DeliveryResult<DateTime<Utc>> {
        let hashed = keys.address(who.canonical)?;
        Ok(sqlx::query_scalar(
            "INSERT INTO delivery.unsubscribe_token AS t
                 (id, token_hash, person_id, address, address_hash, address_key_id, purpose,
                  message_id, created_at, expires_at)
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, now, now + make_interval(secs => $9)
             FROM clock_timestamp() AS now
             ON CONFLICT (token_hash) DO UPDATE
             -- One that an erasure holds gets no address back.
             SET address = CASE WHEN t.erasure_id IS NULL THEN excluded.address
                     ELSE t.address END,
                 address_hash = excluded.address_hash, address_key_id = excluded.address_key_id
             RETURNING expires_at",
        )
        .bind(Uuid::now_v7())
        .bind(hash(self.token_in(url)).as_slice())
        .bind(who.person)
        .bind(&address.email)
        .bind(hashed.hash().as_slice())
        .bind(hashed.key_id())
        .bind(who.purpose)
        .bind(message)
        .bind(self.life.as_seconds_f64())
        .fetch_one(conn)
        .await?)
    }

    pub(crate) fn token_in<'a>(&self, url: &'a UnsubscribeUrl) -> &'a str {
        url.as_str().strip_prefix(&self.url).unwrap_or_default()
    }

    fn url_of(&self, token: &str) -> DeliveryResult<UnsubscribeUrl> {
        UnsubscribeUrl::new(format!("{}{token}", self.url)).map_err(DeliveryError::product)
    }

    pub(crate) fn is_secret(&self, secret: &HmacSecret) -> bool {
        self.secret.is_same_key(secret)
    }

    pub(crate) fn check(&self, keys: &HashKeys) -> Result<(), UnsubscribeSettingsError> {
        if keys.hold_secret(&self.secret) {
            Err(UnsubscribeSettingsError::SecretUsedTwice)
        } else {
            Ok(())
        }
    }
}

impl fmt::Debug for UnsubscribeSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnsubscribeSettings")
            .field("url", &self.url)
            .field("life", &self.life)
            .finish_non_exhaustive()
    }
}

/// A setting for unsubscribe links is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum UnsubscribeSettingsError {
    #[error("the secret for unsubscribe links is shorter than 32 bytes")]
    SecretTooShort,
    #[error("the secret for unsubscribe links is also a hash key")]
    SecretUsedTwice,
    #[error("the address of the unsubscribe page must be a plain HTTPS URL")]
    BadUrl,
    #[error("unsubscribe links must last at least a year")]
    LifeTooShort,
}

/// The link for one optional email.
#[derive(Clone)]
#[non_exhaustive]
pub struct UnsubscribeLink {
    /// For [`OutgoingEmail::optional`](underlay_email::OutgoingEmail::optional), and
    /// for the visible link in the footer. It ends with the token.
    pub url: UnsubscribeUrl,
    pub expires_at: DateTime<Utc>,
}

impl fmt::Debug for UnsubscribeLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnsubscribeLink")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// What a link was used for. It says nothing about the person.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Unsubscribed {
    pub purpose: String,
}

/// Whom a new token is for.
pub(crate) struct Named<'a> {
    pub(crate) person: Option<Uuid>,
    pub(crate) purpose: &'a str,
    pub(crate) canonical: &'a CanonicalAddress,
}

/// A link that was found.
#[derive(FromRow, PartialEq)]
struct Found {
    id: Uuid,
    person_id: Option<Uuid>,
    address: Option<String>,
    address_key_id: String,
    address_hash: Vec<u8>,
    purpose: String,
    erasure_id: Option<Uuid>,
    expired: bool,
}

impl Delivery {
    /// The unsubscribe link for one optional email.
    ///
    /// Call it in the transaction that claims the message, after
    /// [`check_stops`](Self::check_stops) said `Clear`. `message` is the ID the email
    /// is sent with, and `who` needs the address it goes to. Asking again for the same
    /// email gives the same link.
    pub async fn unsubscribe_link(
        &self,
        conn: &mut PgConnection,
        message: Uuid,
        who: &Recipient,
        purpose: &str,
    ) -> DeliveryResult<UnsubscribeLink> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self.unsubscribe_link_in(conn, message, who, purpose).await;
        entered.leave(conn, result).await
    }

    async fn unsubscribe_link_in(
        &self,
        conn: &mut PgConnection,
        message: Uuid,
        who: &Recipient,
        purpose: &str,
    ) -> DeliveryResult<UnsubscribeLink> {
        let settings = self.settings.unsubscribe.as_ref();
        let settings = settings.ok_or(DeliveryError::NoUnsubscribeSettings)?;
        let address = who.address.as_ref().ok_or(DeliveryError::NoAddress)?;
        let canonical = CanonicalAddress::new(address)?;
        let keys = self.live_keys(conn).await?;
        lock_people(conn, who.person).await?;
        lock_addresses(conn, [&canonical]).await?;
        if let Some(person) = who.person {
            if erasure_of(conn, person).await?.is_some() {
                return Err(DeliveryError::PersonErased);
            }
        }
        optional_chain(conn, purpose).await?;
        let named = Named {
            person: who.person,
            purpose,
            canonical: &canonical,
        };
        let url = settings.url_of(&settings.token(message, &named))?;
        let expires_at = settings
            .store(conn, &keys, &url, &named, address, None)
            .await?;
        Ok(UnsubscribeLink { url, expires_at })
    }

    /// What a link would stop, for the page that asks. Changes nothing, so a mail
    /// scanner may open it.
    ///
    /// # Errors
    ///
    /// As [`unsubscribe`](Self::unsubscribe).
    pub async fn read_unsubscribe_link(&self, token: &str) -> DeliveryResult<Unsubscribed> {
        let mut conn = self.pool.acquire().await?;
        let found = self.find_link(&mut conn, token).await?;
        Ok(Unsubscribed {
            purpose: found.purpose,
        })
    }

    /// Turn off the one purpose this link is for. Safe to repeat.
    ///
    /// Call it only for a `POST` that asks for it: `one_click` checks that. Nobody
    /// has to be signed in.
    ///
    /// # Errors
    ///
    /// `TokenUnknown`, or `TokenExpired`: show another way to turn mail off.
    /// `NotOptional`: these are service messages now and cannot be stopped here. Say so, and
    /// not that anything was turned off. After any other error nothing was changed, and they can press again.
    pub async fn unsubscribe(&self, token: &str) -> DeliveryResult<Unsubscribed> {
        for _ in 0..MAX_LOOKS {
            if let Some(done) = once_more!(self.try_unsubscribe(token))? {
                return Ok(done);
            }
        }
        Err(DeliveryError::Busy)
    }

    /// `None` if the row changed before we had its locks.
    async fn try_unsubscribe(&self, token: &str) -> DeliveryResult<Option<Unsubscribed>> {
        let mut tx = begin(&self.pool).await?;
        let conn = &mut *tx;
        // Nothing follows in this transaction, so its lock limit can stay.
        let _entered = enter(conn, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(conn).await?;
        let link = self.find_link(conn, token).await?;
        let address = link
            .address
            .as_ref()
            .map(EmailAddress::new)
            .transpose()
            .map_err(|_| crate::AddressError)?;
        let canonical = address.as_ref().map(CanonicalAddress::new).transpose()?;
        lock_people(conn, link.person_id).await?;
        lock_addresses(conn, &canonical).await?;
        if self.find_link(conn, token).await? != link {
            return Ok(None);
        }

        if let Some(erasure) = link.erasure_id {
            lock_erasures(conn, [erasure]).await?;
            let stop = NewStop {
                at: At::Hash(&link.address_key_id, &link.address_hash),
                address: None,
                scope: SuppressionScope::Purpose(link.purpose.clone()),
                reason: SuppressionReason::Unsubscribed,
                source: SuppressionSource::Link,
                person: None,
                erasure: Some(erasure),
                message: None,
                stopped_at: None,
            };
            crate::stops::keep(conn, &keys, &stop).await?;
        } else {
            let both = address.as_ref().zip(canonical.as_ref());
            let (address, canonical) = both.ok_or(DeliveryError::NoAddress)?;
            let withdrawal = Withdrawal {
                person: link.person_id,
                address,
                canonical,
                purpose: &link.purpose,
                wording: None,
                place: PLACE,
                action: ONE_CLICK,
                source: SuppressionSource::Link,
                actor: None,
                evidence: None,
            };
            self.withdraw(conn, &keys, &withdrawal).await?;
        }
        sqlx::query(
            "UPDATE delivery.unsubscribe_token SET first_used_at = clock_timestamp()
             WHERE id = $1 AND first_used_at IS NULL",
        )
        .bind(link.id)
        .execute(&mut *conn)
        .await?;
        tx.commit().await?;
        Ok(Some(Unsubscribed {
            purpose: link.purpose,
        }))
    }

    async fn find_link(&self, conn: &mut PgConnection, token: &str) -> DeliveryResult<Found> {
        let stored: Option<Found> = sqlx::query_as(
            "SELECT id, person_id, address, address_key_id, address_hash, purpose, erasure_id,
                    expires_at <= clock_timestamp() AS expired
             FROM delivery.unsubscribe_token WHERE token_hash = $1",
        )
        .bind(hash(token).as_slice())
        .fetch_optional(&mut *conn)
        .await?;
        let found = stored.ok_or(DeliveryError::TokenUnknown)?;
        if found.expired {
            return Err(DeliveryError::TokenExpired);
        }
        // The purpose may have become service mail since the link was sent.
        optional_chain(conn, &found.purpose).await?;
        Ok(found)
    }
}

/// Tokens are long and random, so a plain hash cannot be guessed back. Nothing but
/// this is stored.
fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token).into()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
