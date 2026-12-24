//! Click links: making them, and counting when one is opened.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#clicks).

use std::fmt;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use thiserror::Error;
use underlay_core::secret::HmacSecret;
use underlay_email::UnsubscribeUrl;
use uuid::Uuid;

use crate::delivery::{begin, Delivery};
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::HashKeys;
use crate::links::{hex, UnsubscribeSettings};

const MIN_SECRET_BYTES: usize = 32;
const LIFE: TimeDelta = TimeDelta::days(90);
const MAX_LIFE: TimeDelta = TimeDelta::days(365);
const MAX_TARGET_BYTES: usize = 1000;
/// Nobody waits longer than this for a count.
const COUNT_TIME: Duration = Duration::from_secs(1);
/// The bytes of a token before its target: the signature, the message and the end.
const FIXED_BYTES: usize = 32 + 16 + 8;

/// How this process makes and reads click links.
#[derive(Clone)]
pub struct ClickSettings {
    secret: HmacSecret,
    older: Vec<HmacSecret>,
    url: String,
    life: TimeDelta,
}

impl ClickSettings {
    /// `secret` is at least 32 random bytes, used for nothing else. The token goes on
    /// the end of `url`, which starts with `https://`, such as
    /// `https://acme.example/c/`.
    ///
    /// # Errors
    ///
    /// Says which is wrong, never the secret.
    pub fn new(
        secret: impl Into<Vec<u8>>,
        url: impl Into<String>,
    ) -> Result<Self, ClickSettingsError> {
        let (secret, url) = (HmacSecret::new(secret), url.into());
        if secret.byte_len() < MIN_SECRET_BYTES {
            return Err(ClickSettingsError::SecretTooShort);
        }
        // The token must be in the path or query.
        let path = url.strip_prefix("https://").is_some_and(|rest| {
            rest.find('/').is_some_and(|slash| slash > 0) && !rest.contains('#')
        });
        if !path || !is_target(&url) {
            return Err(ClickSettingsError::BadUrl);
        }
        Ok(Self {
            secret,
            older: Vec::new(),
            url,
            life: LIFE,
        })
    }

    /// Also accept links signed with this other secret. To change the secret, give every
    /// process the new one here first. Then sign with it, and keep the earlier one here
    /// until its links have ended.
    pub fn also_reading(mut self, older: impl Into<Vec<u8>>) -> Self {
        self.older.push(HmacSecret::new(older));
        self
    }

    /// How long a link works from when its message was queued, if not 90 days.
    ///
    /// # Errors
    ///
    /// Refuses more than a year, and no time at all.
    pub fn lasting(mut self, life: TimeDelta) -> Result<Self, ClickSettingsError> {
        if life <= TimeDelta::zero() || life > MAX_LIFE {
            return Err(ClickSettingsError::BadLife);
        }
        self.life = life;
        Ok(self)
    }

    pub(crate) fn check(
        &self,
        keys: &HashKeys,
        unsubscribe: Option<&UnsubscribeSettings>,
    ) -> Result<(), ClickSettingsError> {
        for secret in std::iter::once(&self.secret).chain(&self.older) {
            if secret.byte_len() < MIN_SECRET_BYTES {
                return Err(ClickSettingsError::SecretTooShort);
            }
            if keys.hold_secret(secret) || unsubscribe.is_some_and(|links| links.is_secret(secret))
            {
                return Err(ClickSettingsError::SecretUsedTwice);
            }
        }
        Ok(())
    }

    fn link(&self, message: Uuid, queued_at: DateTime<Utc>, target: &str) -> String {
        // From when it was queued, so that rendering it again gives the same link.
        let ends = (queued_at + self.life).timestamp().to_be_bytes();
        let signed = [message.as_bytes(), ends.as_slice(), target.as_bytes()].concat();
        let tag = self.secret.sign(&[b"click", &signed]);
        format!("{}{}{}", self.url, hex(&tag), hex(&signed))
    }

    /// The message and target in a token of ours.
    pub(crate) fn read(&self, token: &str) -> DeliveryResult<(Uuid, String, DateTime<Utc>)> {
        let bytes = unhex(token).ok_or(DeliveryError::TokenUnknown)?;
        let (tag, signed) = bytes
            .split_first_chunk::<32>()
            .ok_or(DeliveryError::TokenUnknown)?;
        let ours = std::iter::once(&self.secret)
            .chain(&self.older)
            .any(|secret| secret.verify_any(&[b"click", signed], &[*tag]));
        // Everything after this is as we signed it.
        let parts = signed
            .split_first_chunk::<16>()
            .and_then(|(message, rest)| Some((message, rest.split_first_chunk::<8>()?)));
        let Some((message, (ends, target))) = parts.filter(|_| ours) else {
            return Err(DeliveryError::TokenUnknown);
        };
        let ends = DateTime::from_timestamp(i64::from_be_bytes(*ends), 0)
            .ok_or(DeliveryError::TokenUnknown)?;
        if ends <= Utc::now() {
            return Err(DeliveryError::TokenExpired);
        }
        let target = String::from_utf8(target.to_vec()).map_err(|_| DeliveryError::TokenUnknown)?;
        Ok((Uuid::from_bytes(*message), target, ends))
    }
}

impl fmt::Debug for ClickSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClickSettings")
            .field("url", &self.url)
            .field("life", &self.life)
            .finish_non_exhaustive()
    }
}

/// A setting for click links is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ClickSettingsError {
    #[error("a secret for click links is shorter than 32 bytes")]
    SecretTooShort,
    #[error("a secret for click links is also used for something else")]
    SecretUsedTwice,
    #[error("the address for click links must be a plain HTTPS URL with a path")]
    BadUrl,
    #[error("click links must last at most a year")]
    BadLife,
}

/// The links of one message, for its template.
pub struct MessageLinks<'a> {
    pub(crate) message: Uuid,
    pub(crate) queued_at: DateTime<Utc>,
    pub(crate) unsubscribe: Option<UnsubscribeUrl>,
    pub(crate) clicks: Option<&'a ClickSettings>,
}

impl MessageLinks<'_> {
    /// The link that turns this message's purpose off. Put it in every body of an
    /// optional message. `None` for service mail, which nobody can turn off.
    pub fn unsubscribe(&self) -> Option<&str> {
        self.unsubscribe.as_ref().map(UnsubscribeUrl::as_str)
    }

    /// A link that counts and then leads to `target`, an `https://` URL.
    ///
    /// The target is readable in the link, stored when it is opened and part of the
    /// person's export. Never give one that signs someone in.
    ///
    /// # Errors
    ///
    /// `NoClickSettings`, or `BadClickTarget`.
    pub fn click(&self, target: &str) -> DeliveryResult<String> {
        let settings = self.clicks.ok_or(DeliveryError::NoClickSettings)?;
        if !is_target(target) {
            return Err(DeliveryError::BadClickTarget);
        }
        Ok(settings.link(self.message, self.queued_at, target))
    }
}

impl fmt::Debug for MessageLinks<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MessageLinks([REDACTED])")
    }
}

impl Delivery {
    /// Where a click link leads, counted once more. For `GET`.
    ///
    /// The person goes on even if counting fails. Nothing is counted for someone whose
    /// records are being deleted.
    ///
    /// # Errors
    ///
    /// `TokenUnknown` or `TokenExpired`. Send them nowhere.
    pub async fn click(&self, token: &str) -> DeliveryResult<String> {
        self.click_with_time(token, COUNT_TIME).await
    }

    /// Let one concurrency test hold a count longer while it arranges an erasure.
    #[cfg(test)]
    pub(crate) async fn click_with_test_time(&self, token: &str) -> DeliveryResult<String> {
        self.click_with_time(token, Duration::from_secs(30)).await
    }

    async fn click_with_time(&self, token: &str, count_time: Duration) -> DeliveryResult<String> {
        let (message, target, ends) = self.click_settings()?.read(token)?;
        match tokio::time::timeout(count_time, self.count(message, &target, ends, count_time)).await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(message_id = %message, %error, "a click was not counted")
            }
            Err(_) => tracing::warn!(message_id = %message, "a click was not counted in time"),
        }
        Ok(target)
    }

    /// Where a click link leads. For `HEAD`: counts nothing.
    ///
    /// # Errors
    ///
    /// As [`click`](Self::click).
    pub fn read_click_link(&self, token: &str) -> DeliveryResult<String> {
        Ok(self.click_settings()?.read(token)?.1)
    }

    fn click_settings(&self) -> DeliveryResult<&ClickSettings> {
        let settings = self.settings.clicks.as_ref();
        settings.ok_or(DeliveryError::NoClickSettings)
    }

    async fn count(
        &self,
        message: Uuid,
        link: &str,
        ends: DateTime<Utc>,
        count_time: Duration,
    ) -> DeliveryResult<()> {
        let mut tx = begin(&self.pool).await?;
        // Postgres must stop too, or the connection stays busy.
        sqlx::query("SELECT set_config('statement_timeout', $1, TRUE)")
            .bind(format!("{}ms", count_time.as_millis()))
            .execute(&mut *tx)
            .await?;
        // The lock lets an erasure go first or last, never in between.
        let counted = sqlx::query(
            "INSERT INTO delivery.click AS c (id, message_id, link, first_at, last_at, count, expires_at)
             SELECT $1, m.id, $3, clock_timestamp(), clock_timestamp(), 1, $4
             FROM delivery.message m
             WHERE m.id = $2 AND m.erasure_id IS NULL AND m.forgotten_at IS NULL
                 AND $4 > clock_timestamp()
             FOR NO KEY UPDATE
             ON CONFLICT (message_id, link) DO UPDATE
             SET last_at = greatest(c.last_at, excluded.last_at),
                 count = least(c.count, 2147483646) + 1,
                 expires_at = CASE WHEN c.expires_at IS NOT NULL
                     THEN greatest(c.expires_at, excluded.expires_at) END",
        )
        .bind(Uuid::now_v7())
        .bind(message)
        .bind(link)
        .bind(ends)
        .execute(&mut *tx)
        .await?;
        if counted.rows_affected() > 0 {
            // The message keeps this after the click record has expired, so a group's
            // `clicked` total does not fall with it. The insert holds the message's lock.
            sqlx::query("UPDATE delivery.message SET clicked = TRUE WHERE id = $1 AND NOT clicked")
                .bind(message)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

/// An `https://` URL that is safe in a header and names a host.
fn is_target(url: &str) -> bool {
    url.len() <= MAX_TARGET_BYTES
        && url
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'\\')
        && url
            .strip_prefix("https://")
            .is_some_and(|rest| rest.starts_with(|first: char| first.is_ascii_alphanumeric()))
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii()
        || text.len() > 2 * (FIXED_BYTES + MAX_TARGET_BYTES)
        || !text.len().is_multiple_of(2)
    {
        return None;
    }
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    pairs
        .iter()
        .map(|[high, low]| u8::try_from(digit(*high)? * 16 + digit(*low)?).ok())
        .collect()
}
