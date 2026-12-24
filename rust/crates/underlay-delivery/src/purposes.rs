//! What messages are for, and the start-up check that nothing was loosened by
//! accident.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#purposes-deliverypurpose).

use std::collections::{BTreeSet, HashSet};

use sqlx::PgConnection;
use thiserror::Error;
use underlay_email::MessageKind;

use crate::error::{DatabaseError, DeliveryError, DeliveryResult};
use crate::words::{Channel, PurposeRule};

const MARKER: &str = "purposes";

/// What a purpose allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurposeShape {
    kind: MessageKind,
    rule: Option<PurposeRule>,
    /// Words, because a newer build may have stored one we do not know.
    channels: BTreeSet<String>,
    retired: bool,
}

impl PurposeShape {
    /// Needed to run the service. Nobody can turn it off.
    pub fn service(channels: &[Channel]) -> Self {
        Self::build(MessageKind::Service, None, channels)
    }

    /// Anything a person can turn off.
    pub fn optional(rule: PurposeRule, channels: &[Channel]) -> Self {
        Self::build(MessageKind::Optional, Some(rule), channels)
    }

    /// No longer used for new messages.
    pub fn retired(mut self) -> Self {
        self.retired = true;
        self
    }

    fn build(kind: MessageKind, rule: Option<PurposeRule>, channels: &[Channel]) -> Self {
        Self {
            kind,
            rule,
            channels: channels
                .iter()
                .map(|channel| channel.as_str().to_owned())
                .collect(),
            retired: false,
        }
    }

    /// Whether going from `before` to this allows mail that was not allowed.
    fn loosens(&self, before: &Self) -> bool {
        (before.kind == MessageKind::Optional && self.kind == MessageKind::Service)
            || (before.rule == Some(PurposeRule::NeedsConsent)
                && self.rule == Some(PurposeRule::AllowedUntilStopped))
            || !self.channels.is_subset(&before.channels)
            || (before.retired && !self.retired)
    }
}

/// One purpose in the product's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Purpose {
    key: String,
    shape: PurposeShape,
    replaces: Option<String>,
    loosened_from: Option<PurposeShape>,
    wording: Option<String>,
}

impl Purpose {
    pub fn new(key: impl Into<String>, shape: PurposeShape) -> Self {
        Self {
            key: key.into(),
            shape,
            replaces: None,
            loosened_from: None,
            wording: None,
        }
    }

    /// The key this one renames. Stops under either count for both. If the
    /// meaning changes it is a new purpose, not a rename.
    pub fn replacing(mut self, key: impl Into<String>) -> Self {
        self.replaces = Some(key.into());
        self
    }

    /// The key of the words people are shown when they are asked to agree. Nobody can
    /// agree to an optional purpose without one. It is not stored, so changing it
    /// needs no new version of the list.
    pub fn asking_with(mut self, wording: impl Into<String>) -> Self {
        self.wording = Some(wording.into());
        self
    }

    /// Say that this allows more than before, and exactly what it was before.
    pub fn loosened_from(mut self, before: PurposeShape) -> Self {
        self.loosened_from = Some(before);
        self
    }
}

/// Every purpose the product has, with a number that goes up at each change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurposeList {
    version: u32,
    purposes: Vec<Purpose>,
    lift_wording: Option<String>,
}

impl PurposeList {
    /// `version` starts at 1.
    pub fn new(version: u32, purposes: Vec<Purpose>) -> Self {
        Self {
            version,
            purposes,
            lift_wording: None,
        }
    }

    /// The key of the words people are shown when they are asked whether to allow optional
    /// mail again, after they turned everything off. Nobody can lift that stop without
    /// one. It is not stored, so changing it needs no new version of the list.
    pub fn lifting_with(mut self, wording: impl Into<String>) -> Self {
        self.lift_wording = Some(wording.into());
        self
    }

    pub(crate) fn lift_wording(&self) -> Option<&str> {
        self.lift_wording.as_deref()
    }

    fn get(&self, key: &str) -> Option<&Purpose> {
        self.purposes.iter().find(|purpose| purpose.key == key)
    }

    /// The kind a purpose has for this process. A build put back may be stricter
    /// or looser than the stored list, or know the purpose by an older name. The
    /// strictest holds.
    pub(crate) fn kind(&self, stored: &StoredPurposes, key: &str) -> DeliveryResult<MessageKind> {
        let unknown = || DeliveryError::PurposeUnknown { key: key.into() };
        let own = self.get(key).ok_or_else(unknown)?;
        let row = stored.get(key).ok_or_else(unknown)?;
        let service = [&own.shape, &row.shape, &stored.newest(row).shape]
            .iter()
            .all(|shape| shape.kind == MessageKind::Service);
        Ok(if service {
            MessageKind::Service
        } else {
            MessageKind::Optional
        })
    }

    /// Whether no answer means no. The strictest rule holds, as for the kind, and a
    /// rule this build does not know is strict.
    pub(crate) fn needs_consent(&self, stored: &StoredPurposes, key: &str) -> bool {
        let row = stored.get(key);
        let newest = row.map(|row| &stored.newest(row).shape);
        let own = self.get(key).map(|own| &own.shape);
        [own, row.map(|row| &row.shape), newest]
            .iter()
            .any(|shape| {
                shape.is_none_or(|shape| {
                    shape.kind == MessageKind::Optional
                        && shape.rule != Some(PurposeRule::AllowedUntilStopped)
                })
            })
    }

    /// The key of the words to ask with.
    pub(crate) fn wording(&self, key: &str) -> DeliveryResult<Option<&str>> {
        match self.get(key) {
            Some(own) => Ok(own.wording.as_deref()),
            None => Err(DeliveryError::PurposeUnknown { key: key.into() }),
        }
    }

    /// The kind of a new message for this purpose. Refuses one that a new message on this
    /// channel may not be for, or that is not of the kind asked for.
    pub(crate) fn for_new(
        &self,
        stored: &StoredPurposes,
        key: &str,
        channel: Channel,
        wanted: Option<MessageKind>,
    ) -> DeliveryResult<MessageKind> {
        let kind = self.kind(stored, key)?;
        match wanted.filter(|wanted| *wanted != kind) {
            None => {}
            Some(MessageKind::Service) => {
                return Err(DeliveryError::NotService { key: key.into() })
            }
            Some(MessageKind::Optional) => {
                return Err(DeliveryError::NotOptional { key: key.into() })
            }
        }
        let own = self.get(key).map(|own| &own.shape);
        let row = stored.get(key).map(|row| &row.shape);
        let usable = own
            .into_iter()
            .chain(row)
            .all(|shape| !shape.retired && shape.channels.contains(channel.as_str()));
        if usable {
            Ok(kind)
        } else {
            Err(DeliveryError::PurposeUnknown { key: key.into() })
        }
    }

    fn check(&self) -> Result<(), PurposeListError> {
        if self.version == 0 {
            return Err(PurposeListError::BadVersion);
        }
        let mut keys = HashSet::new();
        let mut replaced = HashSet::new();
        for purpose in &self.purposes {
            let key = || purpose.key.clone();
            if purpose.key.is_empty()
                || purpose.key.len() > 100
                || !purpose.key.bytes().all(|byte| byte.is_ascii_graphic())
            {
                return Err(PurposeListError::BadKey { key: key() });
            }
            if purpose.shape.channels.is_empty() {
                return Err(PurposeListError::NoChannel { key: key() });
            }
            if !keys.insert(&purpose.key) {
                return Err(PurposeListError::Repeated { key: key() });
            }
            if let Some(old) = &purpose.replaces {
                if !replaced.insert(old) {
                    return Err(PurposeListError::RenamedTwice { key: old.clone() });
                }
            }
        }
        Ok(())
    }
}

/// The purposes in the database.
pub(crate) struct StoredPurposes(Vec<Stored>);

struct Stored {
    key: String,
    shape: PurposeShape,
    replaces: Option<String>,
}

type Row = (
    String,
    String,
    Option<String>,
    Vec<String>,
    Option<String>,
    bool,
);

impl StoredPurposes {
    pub(crate) async fn read(conn: &mut PgConnection) -> DeliveryResult<Self> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT key, kind, rule, channels, replaces, retired_at IS NOT NULL
             FROM delivery.purpose ORDER BY key",
        )
        .fetch_all(conn)
        .await?;
        Ok(Self(
            rows.into_iter()
                .map(|(key, kind, rule, channels, replaces, retired)| Stored {
                    key,
                    shape: PurposeShape {
                        kind: if kind == MessageKind::Service.as_str() {
                            MessageKind::Service
                        } else {
                            MessageKind::Optional
                        },
                        rule: rule.as_deref().and_then(PurposeRule::parse),
                        channels: channels.into_iter().collect(),
                        retired,
                    },
                    replaces,
                })
                .collect(),
        ))
    }

    fn get(&self, key: &str) -> Option<&Stored> {
        self.0.iter().find(|stored| stored.key == key)
    }

    /// The name this purpose has now. Start-up refuses a circle, so this ends.
    fn newest<'a>(&'a self, mut row: &'a Stored) -> &'a Stored {
        while let Some(newer) = self
            .0
            .iter()
            .find(|stored| stored.replaces.as_deref() == Some(&row.key))
        {
            row = newer;
        }
        row
    }

    /// Whether the product still uses a purpose on this channel, under the name it has now.
    pub(crate) fn is_on(&self, key: &str, channel: Channel) -> bool {
        self.get(key).is_some_and(|row| {
            let shape = &self.newest(row).shape;
            !shape.retired && shape.channels.contains(channel.as_str())
        })
    }

    /// Whether the stored purpose can be turned off. `None` if there is none.
    pub(crate) fn is_optional(&self, key: &str) -> Option<bool> {
        self.get(key).map(|stored| {
            stored.shape.kind == MessageKind::Optional
                || self.newest(stored).shape.kind == MessageKind::Optional
        })
    }

    /// Every key this purpose has had or been given since. A stop under any of
    /// them counts for all.
    pub(crate) fn chain(&self, key: &str) -> Vec<&str> {
        let mut chain: Vec<&str> = self.get(key).map(|s| s.key.as_str()).into_iter().collect();
        let mut next = 0;
        while let Some(&key) = chain.get(next) {
            let older = self.get(key).and_then(|stored| stored.replaces.as_deref());
            let newer = self
                .0
                .iter()
                .filter(|stored| stored.replaces.as_deref() == Some(key))
                .map(|stored| stored.key.as_str());
            for linked in older.into_iter().chain(newer) {
                if !chain.contains(&linked) {
                    chain.push(linked);
                }
            }
            next += 1;
        }
        chain
    }
}

/// Compare the product's list with the stored one, and store a newer list.
///
/// Everything happens in the caller's transaction. On an error it must be rolled
/// back.
pub(crate) async fn sync(
    conn: &mut PgConnection,
    list: &PurposeList,
) -> Result<(), PurposeListError> {
    list.check()?;
    sqlx::query(
        "INSERT INTO delivery.marker (name, value, set_at) VALUES ($1, '0', clock_timestamp())
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(MARKER)
    .execute(&mut *conn)
    .await?;
    // Two processes starting together take turns here.
    let seen: String =
        sqlx::query_scalar("SELECT value FROM delivery.marker WHERE name = $1 FOR UPDATE")
            .bind(MARKER)
            .fetch_one(&mut *conn)
            .await?;
    let seen: u32 = seen.parse().map_err(|_| PurposeListError::BadMarker)?;
    let stored = StoredPurposes::read(conn)
        .await
        .map_err(|error| match error {
            DeliveryError::Database(error) => PurposeListError::Database(error),
            _ => PurposeListError::BadMarker,
        })?;
    if list.version < seen {
        return Ok(());
    }
    if list.version == seen {
        return same(list, &stored);
    }
    newer(list, &stored)?;
    store(conn, list, &stored).await?;
    sqlx::query(
        "UPDATE delivery.marker SET value = $2, set_at = clock_timestamp() WHERE name = $1",
    )
    .bind(MARKER)
    .bind(list.version.to_string())
    .execute(conn)
    .await?;
    Ok(())
}

fn same(list: &PurposeList, stored: &StoredPurposes) -> Result<(), PurposeListError> {
    for purpose in &list.purposes {
        let matches = stored
            .get(&purpose.key)
            .is_some_and(|row| row.shape == purpose.shape && row.replaces == purpose.replaces);
        if !matches {
            return Err(PurposeListError::ChangedWithoutVersion {
                key: purpose.key.clone(),
            });
        }
    }
    every_key_accounted_for(list, stored)
}

fn newer(list: &PurposeList, stored: &StoredPurposes) -> Result<(), PurposeListError> {
    every_key_accounted_for(list, stored)?;
    for purpose in &list.purposes {
        let key = || purpose.key.clone();
        let own = stored.get(&purpose.key);
        if let Some(own) = own {
            // Losing the link would lose the stops made under the older key.
            if own.replaces.is_some() && own.replaces != purpose.replaces {
                return Err(PurposeListError::LinkLost { key: key() });
            }
        }
        let mut before: Vec<_> = own.map(|own| own.shape.clone()).into_iter().collect();
        if let Some(old) = &purpose.replaces {
            if goes_round(list, stored, &purpose.key) {
                return Err(PurposeListError::RenamedInACircle { key: key() });
            }
            let replaced = replaced_shape(list, stored, old)
                .ok_or_else(|| PurposeListError::ReplacesUnknown { key: key() })?;
            if own.is_none_or(|own| own.replaces.is_none()) {
                before.push(replaced);
            }
        }
        for before in before {
            if purpose.shape.loosens(&before) && purpose.loosened_from.as_ref() != Some(&before) {
                return Err(PurposeListError::Loosened { key: key() });
            }
        }
    }
    Ok(())
}

/// What a renamed purpose allowed. The list may hold it too, stored or not. It is
/// compared with its own past in its turn, so every link of a chain is looked at.
/// The names must not go round.
fn replaced_shape(list: &PurposeList, stored: &StoredPurposes, key: &str) -> Option<PurposeShape> {
    let Some(listed) = list.get(key) else {
        return stored.get(key).map(|old| old.shape.clone());
    };
    // An old name is often retired in the version that renames it. That takes
    // nothing away from the new one, unless it was retired before.
    let mut oldest = listed;
    let before = loop {
        if let Some(row) = stored.get(&oldest.key) {
            break Some(&row.shape);
        }
        let Some(older) = &oldest.replaces else {
            break None;
        };
        match list.get(older) {
            Some(older) => oldest = older,
            None => break stored.get(older).map(|row| &row.shape),
        }
    };
    let mut shape = listed.shape.clone();
    shape.retired &= before.is_none_or(|before| before.retired);
    Some(shape)
}

/// Every stored key is in the list, or is renamed by one that is.
fn every_key_accounted_for(
    list: &PurposeList,
    stored: &StoredPurposes,
) -> Result<(), PurposeListError> {
    let mut known: HashSet<&str> = HashSet::new();
    for purpose in &list.purposes {
        let mut next = Some(purpose.key.as_str());
        while let Some(key) = next.filter(|key| known.insert(key)) {
            next = list
                .get(key)
                .and_then(|purpose| purpose.replaces.as_deref())
                .or_else(|| stored.get(key).and_then(|row| row.replaces.as_deref()));
        }
    }
    match stored
        .0
        .iter()
        .find(|row| !known.contains(row.key.as_str()))
    {
        Some(row) => Err(PurposeListError::Dropped {
            key: row.key.clone(),
        }),
        None => Ok(()),
    }
}

fn goes_round(list: &PurposeList, stored: &StoredPurposes, start: &str) -> bool {
    let mut seen = HashSet::new();
    let mut next = Some(start);
    while let Some(key) = next {
        if !seen.insert(key) {
            return true;
        }
        next = list
            .get(key)
            .and_then(|purpose| purpose.replaces.as_deref())
            .or_else(|| stored.get(key).and_then(|row| row.replaces.as_deref()));
    }
    false
}

async fn store(
    conn: &mut PgConnection,
    list: &PurposeList,
    stored: &StoredPurposes,
) -> Result<(), sqlx::Error> {
    for purpose in &list.purposes {
        sqlx::query(
            "INSERT INTO delivery.purpose (key, kind, rule, channels, retired_at)
             VALUES ($1, $2, $3, $4, CASE WHEN $5 THEN clock_timestamp() END)
             ON CONFLICT (key) DO UPDATE
             SET kind = excluded.kind, rule = excluded.rule, channels = excluded.channels,
                 retired_at = CASE WHEN $5
                     THEN coalesce(purpose.retired_at, excluded.retired_at) END",
        )
        .bind(&purpose.key)
        .bind(purpose.shape.kind.as_str())
        .bind(purpose.shape.rule.map(PurposeRule::as_str))
        .bind(purpose.shape.channels.iter().collect::<Vec<_>>())
        .bind(purpose.shape.retired)
        .execute(&mut *conn)
        .await?;
    }
    // Afterwards, because one entry may replace another that was only just added.
    for purpose in &list.purposes {
        let linked = stored
            .get(&purpose.key)
            .is_some_and(|row| row.replaces.is_some());
        if purpose.replaces.is_some() && !linked {
            sqlx::query("UPDATE delivery.purpose SET replaces = $2 WHERE key = $1")
                .bind(&purpose.key)
                .bind(&purpose.replaces)
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

/// Why the product's purpose list may not be used.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PurposeListError {
    #[error("the purpose list's version must be at least 1")]
    BadVersion,
    #[error("purpose key {key:?} must be 1 to 100 printable ASCII characters")]
    BadKey { key: String },
    #[error("purpose {key:?} names no channel")]
    NoChannel { key: String },
    #[error("purpose {key:?} is in the list twice")]
    Repeated { key: String },
    #[error("two purposes replace {key:?}")]
    RenamedTwice { key: String },
    #[error("purpose {key:?} replaces one that does not exist")]
    ReplacesUnknown { key: String },
    #[error("purpose {key:?} ends up replacing itself")]
    RenamedInACircle { key: String },
    #[error("purpose {key:?} no longer names the one it replaced")]
    LinkLost { key: String },
    #[error("purpose {key:?} is stored and missing from the list: list, rename or retire it")]
    Dropped { key: String },
    #[error("purpose {key:?} changed and the list's version did not")]
    ChangedWithoutVersion { key: String },
    #[error(
        "purpose {key:?} would allow more than before: say so with `loosened_from`, giving \
         exactly what it was"
    )]
    Loosened { key: String },
    #[error("the stored version of the purpose list could not be read")]
    BadMarker,
    #[error(transparent)]
    Database(DatabaseError),
}

impl From<sqlx::Error> for PurposeListError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(DatabaseError::new(error))
    }
}
