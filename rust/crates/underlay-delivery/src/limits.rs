//! Limits on optional messages: quiet hours, and how often one may be sent.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#quiet-hours-and-throttles).

use std::time::Duration;

use chrono::{DateTime, NaiveTime, Timelike, Utc};
use jiff::civil;
use jiff::tz::{AmbiguousOffset, TimeZone, TimeZoneDatabase};
use jiff::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::address::CanonicalAddress;
use crate::error::{DeliveryError, DeliveryResult};
use crate::keys::LiveKeys;

/// Over 30 years, and still a time Postgres can hold.
const LONGEST_THROTTLE_SECONDS: f64 = 1e9;

/// The hours of the day in which nobody should be disturbed. A message waits for their
/// end, and expires if that is too late for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuietHours {
    from: civil::Time,
    until: civil::Time,
    zone: TimeZone,
}

impl QuietHours {
    /// `from` is quiet and `until` is not. They may cross midnight, as 21:00 to 08:00
    /// does. Two equal times are no quiet hours at all.
    ///
    /// `theirs` is the recipient's time zone, such as `Europe/Paris`. If it is missing or
    /// is no such name, `home` is used: the product's own. It is an error if that is no
    /// such name either.
    pub fn new(
        from: NaiveTime,
        until: NaiveTime,
        theirs: Option<&str>,
        home: &str,
    ) -> DeliveryResult<Self> {
        let zone = theirs
            .and_then(zone)
            .or_else(|| zone(home))
            .ok_or_else(|| DeliveryError::product("the home time zone has no such name"))?;
        Ok(Self {
            from: civil_time(from)?,
            until: civil_time(until)?,
            zone,
        })
    }

    /// When they end, if it is quiet now.
    pub(crate) fn end_after(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let now = Timestamp::from_microsecond(now.timestamp_micros()).ok()?;
        let local = self.zone.to_datetime(now);
        let (today, time) = (local.date(), local.time());
        let crosses = self.from > self.until;
        let day = if crosses && time >= self.from {
            today.tomorrow().ok()?
        } else if time < self.until && (crosses || time >= self.from) {
            today
        } else {
            return None;
        };
        let end = self
            .zone
            .to_ambiguous_timestamp(day.to_datetime(self.until));
        let end = if let AmbiguousOffset::Gap { .. } = end.offset() {
            // Clocks that go forward skip that time, so it is when they do.
            let before = end.earlier().ok()?;
            self.zone.following(before).next()?.timestamp()
        } else {
            // When they go back it comes twice, and the first may have passed.
            [end.earlier().ok()?, end.later().ok()?]
                .into_iter()
                .find(|end| *end > now)?
        };
        DateTime::from_timestamp_micros(end.as_microsecond())
    }
}

/// The zone data comes with the build, so that every server agrees.
fn zone(name: &str) -> Option<TimeZone> {
    let zone = TimeZoneDatabase::bundled().get(name).ok()?;
    // `Etc/Unknown`, which a browser may report, is a name for not knowing.
    (!zone.is_unknown()).then_some(zone)
}

fn civil_time(time: NaiveTime) -> DeliveryResult<civil::Time> {
    let part = |part: u32| i8::try_from(part).map_err(DeliveryError::product);
    let (hour, minute, second) = (
        part(time.hour())?,
        part(time.minute())?,
        part(time.second())?,
    );
    civil::Time::new(hour, minute, second, 0).map_err(DeliveryError::product)
}

/// How often one person may be sent something. Every message with the same key counts,
/// whatever its purpose or channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Throttle {
    key: String,
    /// `None` is for ever.
    lasts: Option<Duration>,
}

impl Throttle {
    /// Once, and never again until the person is deleted. `key` names what is limited, such
    /// as the automation. Never put an address or a name in it.
    pub fn once_ever(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            lasts: None,
        }
    }

    /// Once in any such time, counted from the attempt that sent it.
    pub fn once_per(key: impl Into<String>, time: Duration) -> Self {
        Self {
            key: key.into(),
            lasts: Some(time),
        }
    }

    fn seconds(&self) -> Option<f64> {
        let lasts = self.lasts?;
        Some(lasts.as_secs_f64().min(LONGEST_THROTTLE_SECONDS))
    }
}

/// Who a claim is for. A contact is known by an address.
#[derive(Clone, Copy)]
pub(crate) enum Claimant<'a> {
    Person(Uuid),
    Contact(&'a CanonicalAddress),
}

/// Reserve it for this message. `false` if another message has used it up. Needs the lock
/// of the person, or of the contact's address.
///
/// The longer of the time asked for now and the time asked for then counts.
pub(crate) async fn take(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    who: Claimant<'_>,
    throttle: &Throttle,
    message: Uuid,
) -> DeliveryResult<bool> {
    let (person, address) = match who {
        Claimant::Person(person) => (Some(person), None),
        Claimant::Contact(address) => (None, Some(address)),
    };
    let lookup = keys.address_lookup(address);
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM delivery.throttle_claim
             WHERE throttle_key = $1 AND message_id IS DISTINCT FROM $2
                 AND state <> 'released' AND erasure_id IS NULL
                 AND (person_id = $3 OR ($3 IS NULL AND (address_key_id, address_hash) IN
                     (SELECT * FROM unnest($4::text[], $5::bytea[]))))
                 AND (ends_at IS NULL OR ends_at > clock_timestamp()
                     OR coalesce(reserved_at + make_interval(secs => $6) > clock_timestamp(),
                         TRUE)))",
    )
    .bind(&throttle.key)
    .bind(message)
    .bind(person)
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .bind(throttle.seconds())
    .fetch_one(&mut *conn)
    .await?;
    if !used {
        reserve(conn, keys, who, throttle, message).await?;
    }
    Ok(!used)
}

/// Reserve it for this message, or start the time of its own reservation again. That never
/// makes it shorter.
pub(crate) async fn reserve(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    who: Claimant<'_>,
    throttle: &Throttle,
    message: Uuid,
) -> DeliveryResult<()> {
    let own = sqlx::query(
        "UPDATE delivery.throttle_claim
         SET reserved_at = clock_timestamp(),
             ends_at = CASE WHEN ends_at IS NULL OR $3 IS NULL THEN NULL
                 ELSE greatest(ends_at, clock_timestamp() + make_interval(secs => $3)) END
         WHERE message_id = $1 AND throttle_key = $2 AND state = 'reserved'",
    )
    .bind(message)
    .bind(&throttle.key)
    .bind(throttle.seconds())
    .execute(&mut *conn)
    .await?;
    if own.rows_affected() > 0 {
        return Ok(());
    }
    let (person, address) = match who {
        Claimant::Person(person) => (Some(person), None),
        Claimant::Contact(address) => (None, Some(keys.address(address)?)),
    };
    sqlx::query(
        "INSERT INTO delivery.throttle_claim
             (id, person_id, address_hash, address_key_id, throttle_key, message_id, state,
              reserved_at, ends_at)
         VALUES ($1, $2, $3, $4, $5, $6, 'reserved', clock_timestamp(),
             clock_timestamp() + make_interval(secs => $7))",
    )
    .bind(Uuid::now_v7())
    .bind(person)
    .bind(address.as_ref().map(|address| address.hash().as_slice()))
    .bind(address.as_ref().map(|address| address.key_id()))
    .bind(&throttle.key)
    .bind(message)
    .bind(throttle.seconds())
    .execute(conn)
    .await?;
    Ok(())
}

/// Bring the claims of these messages into line with how the messages ended. Call it
/// wherever a message gets its last status.
///
/// One that may have been sent keeps its reservation. So does one with a status that only
/// a newer build knows.
pub(crate) async fn settle_claims(
    conn: &mut PgConnection,
    messages: &[Uuid],
) -> DeliveryResult<()> {
    sqlx::query(
        "UPDATE delivery.throttle_claim c
         SET state = CASE WHEN m.status IN ('sent', 'delivered', 'bounced', 'complained')
             THEN 'used' ELSE 'released' END
         FROM delivery.message m
         WHERE c.message_id = m.id AND m.id = ANY($1)
             AND m.status IN ('sent', 'delivered', 'bounced', 'complained',
                 'failed', 'skipped', 'cancelled', 'expired')",
    )
    .bind(messages)
    .execute(conn)
    .await?;
    Ok(())
}
