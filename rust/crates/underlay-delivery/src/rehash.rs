//! Move address-bearing records to the current key without dropping stops.

use std::collections::BTreeMap;

use sqlx::{AssertSqlSafe, PgConnection};
use underlay_email::EmailAddress;

use crate::delivery::{begin, once_more, Delivery};
use crate::erasure::change_consent;
use crate::error::DeliveryResult;
use crate::keys::LiveKeys;
use crate::locks::{enter, lock_addresses, Isolation};
use crate::{CanonicalAddress, KeyUse};

const ADDRESS_TABLES: [&str; 5] = [
    "message",
    "attempt",
    "suppression",
    "consent_record",
    "unsubscribe_token",
];

impl Delivery {
    /// Move rows that still hold an address to the current address key.
    ///
    /// Returns the number of rows still referencing each non-current key, including
    /// zero counts. A key with zero references can be removed if it stays non-current.
    /// Each address commits separately; run again after interruption or rotation.
    ///
    /// # Errors
    ///
    /// A transaction could not finish. Previously committed addresses stay moved.
    pub async fn rehash_addresses(&self) -> DeliveryResult<BTreeMap<String, i64>> {
        let mut after = String::new();
        loop {
            let mut tx = begin(&self.pool).await?;
            let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
            let keys = self.live_keys(&mut tx).await?;
            let scans = ADDRESS_TABLES.map(|table| {
                format!(
                    "SELECT address FROM delivery.{table}
                     WHERE address > $1 COLLATE \"C\" AND address_key_id <> $2"
                )
            });
            let sql = format!(
                "SELECT DISTINCT address COLLATE \"C\" AS address FROM ({}) AS candidates
                 ORDER BY address LIMIT 100",
                scans.join(" UNION ALL ")
            );
            let addresses: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
                .bind(&after)
                .bind(keys.current_id(KeyUse::Address)?)
                .fetch_all(&mut *tx)
                .await?;
            tx.commit().await?;
            if addresses.is_empty() {
                return self.old_key_counts().await;
            }
            for address in addresses {
                once_more!(self.rehash_address(&address))?;
                after = address;
            }
        }
    }

    async fn rehash_address(&self, address: &str) -> DeliveryResult<()> {
        let canonical =
            CanonicalAddress::new(&EmailAddress::new(address).map_err(|_| crate::AddressError)?)?;
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        let keys = self.live_keys(&mut tx).await?;
        lock_addresses(&mut tx, [&canonical]).await?;
        merge_stops(&mut tx, &keys, &canonical).await?;
        let hash = keys.address(&canonical)?;
        change_consent(&mut tx, "rehash").await?;
        for table in ADDRESS_TABLES {
            // Suppressions use the canonical hash lookup in merge_stops, including aliases.
            if table == "suppression" {
                continue;
            }
            let sql = format!(
                "UPDATE delivery.{table} SET address_key_id = $2, address_hash = $3
                 WHERE address = $1 AND address_key_id <> $2"
            );
            sqlx::query(AssertSqlSafe(sql))
                .bind(address)
                .bind(hash.key_id())
                .bind(hash.hash().as_slice())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn old_key_counts(&self) -> DeliveryResult<BTreeMap<String, i64>> {
        let mut tx = begin(&self.pool).await?;
        let _entered = enter(&mut tx, Isolation::ReadCommitted).await?;
        self.live_keys(&mut tx).await?;
        let counts = sqlx::query_as::<_, (String, i64)>(
            "WITH refs AS (
                 SELECT id, unnest(ARRAY[address_key_id, dedupe_key_id]) AS key FROM delivery.message
                 UNION ALL SELECT id, unnest(ARRAY[address_key_id, content_key_id]) FROM delivery.attempt
                 UNION ALL SELECT id, unnest(ARRAY[address_key_id, event_key_id]) FROM delivery.provider_event
                 UNION ALL SELECT id, address_key_id FROM delivery.suppression
                 UNION ALL SELECT id, address_key_id FROM delivery.consent_record
                 UNION ALL SELECT id, address_key_id FROM delivery.unsubscribe_token
                 UNION ALL SELECT id, address_key_id FROM delivery.throttle_claim
                 UNION ALL SELECT erasure_id, address_key_id FROM delivery.erasure_address
             )
             SELECT k.id, count(r.id) FROM delivery.hash_key k
             LEFT JOIN refs r ON r.key = k.id WHERE NOT k.is_current GROUP BY k.id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(counts.into_iter().collect())
    }
}

/// The uniqueness rules for live stops have two identities. Address facts use
/// scope and reason. An unsubscribe also uses the erasure/person/contact owner.
async fn merge_stops(
    conn: &mut PgConnection,
    keys: &LiveKeys<'_>,
    canonical: &CanonicalAddress,
) -> DeliveryResult<()> {
    let lookup = keys.address_lookup([canonical]);
    let current = keys.address(canonical)?;
    sqlx::query(
        "WITH stops AS MATERIALIZED (
             SELECT s.* FROM delivery.suppression s
             JOIN unnest($1::text[], $2::bytea[]) AS h(key, hash)
                 ON (s.address_key_id, s.address_hash) = (h.key, h.hash)
             ORDER BY s.id FOR NO KEY UPDATE OF s
         ), live AS (
             SELECT id, address,
                 first_value(id) OVER ordered AS oldest,
                 max(stopped_at) FILTER (WHERE address IS NOT NULL) OVER identity AS latest,
                 bool_or(address IS NULL AND address_key_id = $3) OVER identity AS fixed
             FROM stops WHERE released_at IS NULL
             WINDOW identity AS (PARTITION BY scope, reason,
                 CASE WHEN reason = 'unsubscribed'
                     THEN coalesce(erasure_id, person_id, '00000000-0000-0000-0000-000000000000'::uuid)
                 END),
                 ordered AS (identity ORDER BY (address IS NULL), created_at, id)
         )
         UPDATE delivery.suppression s
         SET stopped_at = CASE WHEN l.id = l.oldest THEN l.latest ELSE s.stopped_at END,
             released_at = CASE WHEN l.id <> l.oldest THEN clock_timestamp() END,
             release_reason = CASE WHEN l.id <> l.oldest THEN 'merged' END
         FROM live l WHERE s.id = l.id AND l.address IS NOT NULL AND NOT l.fixed
             AND (l.id <> l.oldest OR s.stopped_at <> l.latest)",
    )
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .bind(current.key_id())
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE delivery.suppression s SET address_key_id = $3, address_hash = $4
         FROM unnest($1::text[], $2::bytea[]) AS h(key, hash)
         WHERE (s.address_key_id, s.address_hash) = (h.key, h.hash)
             AND s.address IS NOT NULL AND s.address_key_id <> $3
             AND (s.released_at IS NOT NULL OR NOT EXISTS (
                 SELECT FROM delivery.suppression f
                 WHERE (f.address_key_id, f.address_hash, f.scope, f.reason)
                     = ($3, $4, s.scope, s.reason)
                     AND f.address IS NULL AND f.released_at IS NULL
                     AND (s.reason <> 'unsubscribed' OR
                         coalesce(s.erasure_id, s.person_id, '00000000-0000-0000-0000-000000000000'::uuid) =
                         coalesce(f.erasure_id, f.person_id, '00000000-0000-0000-0000-000000000000'::uuid))
             ))",
    )
    .bind(&lookup.keys)
    .bind(&lookup.hashes)
    .bind(current.key_id())
    .bind(current.hash().as_slice())
    .execute(conn)
    .await?;
    Ok(())
}
