//! Delivery's batches for the shared privacy schedule.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Days, Utc};
use sqlx::{AssertSqlSafe, PgConnection};
use underlay_privacy::{parts, Held, OldRows, Period, PrivacySettings, RemoveOld, Tables};
use uuid::Uuid;

use crate::locks::lock_keys_shared;
use crate::totals;
use crate::SendSettings;

impl SendSettings {
    /// Add delivery's rules to the shared privacy schedule and return the part to
    /// add to the privacy register. Both use this app's message history period.
    pub fn privacy_retention(&self, privacy: &mut PrivacySettings) -> Tables {
        privacy.own_code.extend(retention_rules(self.history_days));
        parts::messages(Period::Days(self.history_days))
    }
}

pub(crate) fn retention_rules(history_days: u32) -> BTreeMap<&'static str, Arc<dyn RemoveOld>> {
    [
        ("delivery.messages", &[CLICK, EMAIL, EVENT][..]),
        ("delivery.in_app", &[IN_APP][..]),
        ("delivery.tokens", &[TOKEN][..]),
        ("delivery.consent", &[CONSENT][..]),
    ]
    .into_iter()
    .map(|(class, rules)| {
        let history = if class == "delivery.messages" {
            Days::new(u64::from(history_days))
        } else {
            Days::new(0)
        };
        (
            class,
            Arc::new(Retention { rules, history }) as Arc<dyn RemoveOld>,
        )
    })
    .collect()
}

struct Retention {
    rules: &'static [Rule],
    history: Days,
}

/// Each selection names the row to lock as r and yields the person and whether
/// it is due at the pinned cutoff ($1) or the schedule's date ($2).
#[derive(Clone, Copy)]
struct Rule {
    table: &'static str,
    rows: &'static str,
    join_for_lock: &'static str,
    date: &'static str,
}

const EMAIL: Rule = Rule {
    table: "message",
    rows: "SELECT r.id, r.person_id, r.status_at < $1
               AND r.status IN ('sent', 'delivered', 'bounced', 'complained',
                                'failed', 'skipped', 'cancelled', 'expired')
               AND NOT EXISTS (SELECT FROM delivery.attempt a WHERE a.message_id = r.id
                   AND (a.outcome IS NULL OR a.finished_at >= $1))
               AND NOT EXISTS (SELECT FROM delivery.provider_event e WHERE e.message_id = r.id
                   AND e.received_at >= $1)
               AND NOT EXISTS (SELECT FROM delivery.throttle_claim t WHERE t.message_id = r.id
                   AND t.state = 'reserved')
               AND NOT EXISTS (SELECT FROM delivery.click c WHERE c.message_id = r.id
                   AND coalesce(c.expires_at, r.created_at + interval '8760 hours') >= $2)
               AND (r.erasure_id IS NULL OR r.forgotten_at IS NOT NULL) AS due
           FROM delivery.message r WHERE r.channel = 'email'",
    join_for_lock: "",
    date: "r.status_at",
};
const IN_APP: Rule = Rule {
    table: "message",
    rows: "SELECT r.id, r.person_id, r.status_at < $1
               AND r.status IN ('sent', 'failed', 'skipped', 'cancelled', 'expired')
               AND NOT EXISTS (SELECT FROM delivery.throttle_claim t WHERE t.message_id = r.id
                   AND t.state = 'reserved')
               AND r.erasure_id IS NULL AS due
           FROM delivery.message r WHERE r.channel = 'in_app'",
    join_for_lock: "",
    date: "r.status_at",
};
const EVENT: Rule = Rule {
    table: "provider_event",
    rows: "SELECT r.id, NULL::uuid AS person_id, r.received_at < $1
               AND (r.erasure_id IS NULL OR EXISTS (SELECT FROM delivery.erasure_kind k
                   WHERE k.erasure_id = r.erasure_id AND k.kind = 'messages')) AS due
           FROM delivery.provider_event r WHERE r.message_id IS NULL",
    join_for_lock: "",
    date: "r.received_at",
};
const CLICK: Rule = Rule {
    table: "click",
    rows: "SELECT r.id, m.person_id,
               coalesce(r.expires_at, m.created_at + interval '8760 hours') < $2 AND m.erasure_id IS NULL AS due
           FROM delivery.click r JOIN delivery.message m ON m.id = r.message_id
           WHERE m.channel = 'email'",
    join_for_lock: "JOIN delivery.message m ON m.id = r.message_id",
    date: "coalesce(r.expires_at, m.created_at + interval '8760 hours')",
};
const TOKEN: Rule = Rule {
    table: "unsubscribe_token",
    rows: "SELECT r.id, coalesce(r.person_id, m.person_id) AS person_id, r.expires_at < $1
               AND (r.erasure_id IS NULL OR EXISTS (SELECT FROM delivery.erasure_kind k
                   WHERE k.erasure_id = r.erasure_id AND k.kind = 'tokens')) AS due
           FROM delivery.unsubscribe_token r LEFT JOIN delivery.message m ON m.id = r.message_id",
    join_for_lock: "",
    date: "r.expires_at",
};
const CONSENT: Rule = Rule {
    table: "consent_record",
    rows: "SELECT r.id, NULL::uuid AS person_id,
               (r.forgotten_at IS NOT NULL AND r.keep_until < $1) AS due
           FROM delivery.consent_record r",
    join_for_lock: "",
    date: "r.keep_until",
};

const HELD: &str = "($3 OR coalesce(person_id = ANY($4), cardinality($4) > 0))";

impl Retention {
    fn dates(&self, cutoff: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
        (
            cutoff,
            cutoff
                .checked_add_days(self.history)
                .unwrap_or(DateTime::<Utc>::MAX_UTC),
        )
    }
}

fn holds(held: &Held) -> (bool, &[Uuid]) {
    match held {
        Held::Everyone => (true, &[]),
        Held::People(people) => (false, people),
    }
}

#[async_trait]
impl RemoveOld for Retention {
    async fn count(
        &self,
        conn: &mut PgConnection,
        cutoff: DateTime<Utc>,
        held: &Held,
    ) -> Result<OldRows, sqlx::Error> {
        let (cutoff, date) = self.dates(cutoff);
        let (everyone, people) = holds(held);
        let mut counts = OldRows::default();
        for rule in self.rules {
            let sql = format!(
                "SELECT count(*), count(*) FILTER (WHERE due),
                        count(*) FILTER (WHERE due AND {HELD})
                 FROM ({}) AS rows WHERE $1::timestamptz IS NOT NULL AND $2::timestamptz IS NOT NULL",
                rule.rows
            );
            let (total, found, held): (i64, i64, i64) = sqlx::query_as(AssertSqlSafe(sql))
                .bind(cutoff)
                .bind(date)
                .bind(everyone)
                .bind(people)
                .fetch_one(&mut *conn)
                .await?;
            counts.total += total;
            counts.found += found;
            counts.held += held;
        }
        Ok(counts)
    }

    async fn remove(
        &self,
        conn: &mut PgConnection,
        cutoff: DateTime<Utc>,
        held: &Held,
        at_most: i64,
    ) -> Result<i64, sqlx::Error> {
        let (cutoff, date) = self.dates(cutoff);
        let (everyone, people) = holds(held);
        if everyone {
            return Ok(0);
        }
        lock_keys_shared(conn)
            .await
            .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
        let mut removed = 0;
        for rule in self.rules {
            if removed >= at_most {
                break;
            }
            if rule.table == "consent_record" {
                sqlx::query("SELECT set_config('delivery.consent_change', 'clean_up', TRUE)")
                    .execute(&mut *conn)
                    .await?;
            }

            // Lock first and check eligibility again with a fresh snapshot. A child
            // can have changed while the first statement was taking the parent lock.
            let lock = format!(
                "SELECT r.id FROM delivery.{} r {}
                 WHERE r.id IN (
                     SELECT id FROM ({}) AS rows
                     WHERE $1::timestamptz IS NOT NULL AND $2::timestamptz IS NOT NULL
                       AND due AND NOT {HELD}
                 ) ORDER BY {} DESC, r.id LIMIT $5 FOR UPDATE SKIP LOCKED",
                rule.table, rule.join_for_lock, rule.rows, rule.date
            );
            let mut ids: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(lock))
                .bind(cutoff)
                .bind(date)
                .bind(everyone)
                .bind(people)
                .bind(at_most - removed)
                .fetch_all(&mut *conn)
                .await?;
            if rule.table == "message" {
                skip_locked_children(conn, &mut ids).await?;
            }
            let sql = format!(
                "DELETE FROM delivery.{} WHERE id IN (
                     SELECT id FROM ({}) AS rows
                     WHERE $1::timestamptz IS NOT NULL AND $2::timestamptz IS NOT NULL
                       AND due AND NOT {HELD} AND id = ANY($5)
                 ){}",
                rule.table,
                rule.rows,
                if rule.table == "message" {
                    format!(" RETURNING {}", totals::RETURNING)
                } else {
                    String::new()
                }
            );
            if rule.table == "message" {
                // A message that belongs to a group goes into the group's totals in this
                // transaction, so the totals never lose it or count it twice.
                let gone: Vec<totals::Gone> = sqlx::query_as(AssertSqlSafe(sql))
                    .bind(cutoff)
                    .bind(date)
                    .bind(everyone)
                    .bind(people)
                    .bind(&ids)
                    .fetch_all(&mut *conn)
                    .await?;
                totals::keep(conn, &gone).await?;
                removed += i64::try_from(gone.len()).expect("limited to one batch");
            } else {
                let result = sqlx::query(AssertSqlSafe(sql))
                    .bind(cutoff)
                    .bind(date)
                    .bind(everyone)
                    .bind(people)
                    .bind(&ids)
                    .execute(&mut *conn)
                    .await?;
                removed += i64::try_from(result.rows_affected()).expect("limited to one batch");
            }
        }
        Ok(removed)
    }
}

/// A message delete cascades or detaches only after locking every affected row.
async fn skip_locked_children(
    conn: &mut PgConnection,
    ids: &mut Vec<Uuid>,
) -> Result<(), sqlx::Error> {
    for table in [
        "attempt",
        "provider_event",
        "click",
        "suppression",
        "unsubscribe_token",
        "throttle_claim",
    ] {
        if ids.is_empty() {
            break;
        }
        let sql = format!(
            "WITH locked AS MATERIALIZED (
                 SELECT id FROM delivery.{table} WHERE message_id = ANY($1)
                 ORDER BY id FOR UPDATE SKIP LOCKED
             )
             SELECT DISTINCT message_id FROM delivery.{table}
             WHERE message_id = ANY($1) AND id NOT IN (SELECT id FROM locked)"
        );
        let busy: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(&*ids)
            .fetch_all(&mut *conn)
            .await?;
        ids.retain(|id| !busy.contains(id));
    }
    Ok(())
}
