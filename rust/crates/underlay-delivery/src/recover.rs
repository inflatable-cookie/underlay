//! Getting stops back from the providers after a restore.

use chrono::{DateTime, TimeDelta, Utc};
use underlay_email::{ProviderStop, ProviderStopReason, ProviderStops};

use crate::address::CanonicalAddress;
use crate::delivery::{begin, once_more, Delivery};
use crate::error::DeliveryResult;
use crate::locks::{enter, lock_addresses, Isolation};
use crate::stops::{keep, NewStop};
use crate::words::{SuppressionReason, SuppressionScope, SuppressionSource};

/// How far before the backup to look, in case a stop was on its way.
const BEFORE_BACKUP: TimeDelta = TimeDelta::hours(1);

/// What the providers gave back after a restore.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[must_use = "look at what could not be read before releasing mail"]
#[non_exhaustive]
pub struct RecoveredStops {
    pub added: u64,
    /// Already here, or lifted since by support.
    pub already: u64,
    /// Addresses that cannot be used, so nothing is sent to them either.
    pub unusable: u64,
    /// The streams whose stops are not all here. Any others may be lost.
    pub unread: Vec<UnreadStops>,
}

/// A stream whose provider gave no list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadStops {
    pub provider: &'static str,
    pub stream: String,
    /// It did not answer, so try again. Otherwise it keeps no list.
    pub try_again: bool,
}

impl Delivery {
    /// Ask each provider for the stops it has added since an hour before the
    /// backup, and add those that are missing, as hashes.
    ///
    /// Run the erasures made since the backup first. It may be run again.
    pub async fn recover_stops(&self, backup_at: DateTime<Utc>) -> DeliveryResult<RecoveredStops> {
        let since = backup_at
            .checked_sub_signed(BEFORE_BACKUP)
            .unwrap_or(backup_at);
        let mut recovered = RecoveredStops::default();
        for (provider, stream, stops) in self.streams.stops_since(since).await {
            let unread = |try_again| UnreadStops {
                provider,
                stream: stream.clone(),
                try_again,
            };
            match stops {
                ProviderStops::Listed(stops) => {
                    // A provider may list more than it was asked for. Support may
                    // have lifted ours for an older one.
                    for stop in stops.iter().filter(|stop| stop.at >= since) {
                        let Ok(address) = CanonicalAddress::new(&stop.address) else {
                            recovered.unusable += 1;
                            continue;
                        };
                        if once_more!(self.recover_stop(stop, &address))? {
                            recovered.added += 1;
                        } else {
                            recovered.already += 1;
                        }
                    }
                }
                ProviderStops::NotSupported => recovered.unread.push(unread(false)),
                ProviderStops::Unavailable => recovered.unread.push(unread(true)),
            }
        }
        Ok(recovered)
    }

    async fn recover_stop(
        &self,
        stop: &ProviderStop,
        address: &CanonicalAddress,
    ) -> DeliveryResult<bool> {
        let (scope, reason) = match stop.reason {
            ProviderStopReason::HardBounce => (SuppressionScope::All, SuppressionReason::HardBounce),
            ProviderStopReason::Complaint => {
                (SuppressionScope::Optional, SuppressionReason::Complaint)
            }
            ProviderStopReason::Unsubscribed => {
                (SuppressionScope::Optional, SuppressionReason::Unsubscribed)
            }
        };
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(&mut tx).await?;
        lock_addresses(&mut *tx, [address]).await?;
        let lookup = keys.address_lookup([address]);
        let lifted_since: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT FROM delivery.suppression
                 WHERE scope = $1 AND reason = $2 AND released_at >= $3
                     AND release_reason <> 'merged'
                     AND (address_key_id, address_hash) IN
                         (SELECT * FROM unnest($4::text[], $5::bytea[])))",
        )
        .bind(scope.to_string())
        .bind(reason.as_str())
        .bind(stop.at)
        .bind(&lookup.keys)
        .bind(&lookup.hashes)
        .fetch_one(&mut *tx)
        .await?;
        if lifted_since {
            return Ok(false);
        }
        let kept = keep(
            &mut tx,
            &keys,
            &NewStop {
                canonical: address,
                address: None,
                scope,
                reason,
                source: SuppressionSource::Restore,
                person: None,
                erasure: None,
                message: None,
                stopped_at: Some(stop.at),
                import_key: None,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(!kept.repeated)
    }
}
