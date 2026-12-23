//! Everything held about someone, for the product to pass on.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#exporting-what-is-held).

use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::PgConnection;

use crate::delivery::Delivery;
use crate::erasure::Subject;
use crate::error::DeliveryResult;
use crate::locks::{enter, Isolation};

/// The columns that are returned, by table. A test makes sure every other column
/// of the schema is left out for a stated reason.
pub(crate) const EXPORTED: &[(&str, &[&str])] = &[
    (
        "message",
        &[
            "id",
            "channel",
            "kind",
            "purpose",
            "template_key",
            "template_version",
            "inputs",
            "is_code",
            "person_id",
            "address",
            "group_id",
            "not_before",
            "expires_at",
            "status",
            "reason",
            "status_at",
            "read_at",
            "created_at",
            "erasure_id",
            "forgotten_at",
        ],
    ),
    (
        "attempt",
        &[
            "id",
            "message_id",
            "number",
            "provider",
            "stream",
            "address",
            "started_at",
            "lease_until",
            "finished_at",
            "outcome",
            "provider_message_id",
            "reason",
        ],
    ),
    (
        "provider_event",
        &[
            "id",
            "provider",
            "kind",
            "message_id",
            "provider_message_id",
            "occurred_at",
            "received_at",
            "applied_at",
            "erasure_id",
        ],
    ),
    (
        "suppression",
        &[
            "id",
            "address",
            "scope",
            "reason",
            "source",
            "person_id",
            "message_id",
            "created_at",
            "stopped_at",
            "released_at",
            "release_reason",
            "erasure_id",
        ],
    ),
    (
        "erasure",
        &["id", "person_id", "started_at", "subject_cleared_at"],
    ),
    ("erasure_kind", &["erasure_id", "kind", "cleared_at"]),
];

/// How a row was found. Only `Person` is certainly about them, because an
/// address can change hands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FoundBy {
    Person,
    Address,
    Hash,
}

/// One stored row, by column.
#[derive(Clone, Serialize)]
pub struct ExportedRow {
    pub table: &'static str,
    pub found_by: FoundBy,
    /// Something is also kept as a hash, such as the address.
    pub kept_as_hash: bool,
    pub values: Map<String, Value>,
}

/// Everything held. It cannot be printed. The product chooses what to pass on
/// and in which format, and checks `inputs` for other people's details.
#[derive(Clone, Serialize)]
pub struct SubjectExport {
    pub rows: Vec<ExportedRow>,
    /// Rows at these addresses were left out: they name somebody else, or name
    /// nobody and are not from the time given. For staff, not for the person asking.
    #[serde(skip)]
    pub others: bool,
}

impl fmt::Debug for ExportedRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ExportedRow({}, [REDACTED])", self.table)
    }
}

impl fmt::Debug for SubjectExport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SubjectExport({} rows, [REDACTED])", self.rows.len())
    }
}

/// What was found, for both queries. `$1` is the person, `$2` to `$5` the hashes
/// and their times. A row that names nobody is found only in the time given, or
/// through a message or erasure of theirs.
macro_rules! found {
    () => {
        "
    WITH given AS (
        SELECT * FROM unnest($2::text[], $3::bytea[], $4::timestamptz[], $5::timestamptz[])
            AS g (key, hash, since, until)
    ),
    own_erasure AS (SELECT id FROM delivery.erasure WHERE person_id = $1),
    message AS (
        SELECT m.*, CASE
            WHEN m.person_id = $1 OR m.erasure_id IN (SELECT id FROM own_erasure) THEN 'person'
            WHEN m.address IS NOT NULL THEN 'address' ELSE 'hash' END AS found
        FROM delivery.message m
        WHERE m.person_id = $1 OR m.erasure_id IN (SELECT id FROM own_erasure)
            OR (m.person_id IS NULL AND EXISTS (
                SELECT FROM given WHERE key = m.address_key_id AND hash = m.address_hash
                    AND m.created_at >= since AND m.created_at < until))
    ),
    erasure AS (
        SELECT e.*, CASE WHEN e.person_id = $1 THEN 'person' ELSE 'hash' END AS found
        FROM delivery.erasure e
        WHERE e.person_id = $1 OR (e.person_id IS NULL AND EXISTS (
            SELECT FROM delivery.erasure_address a
            JOIN given ON key = a.address_key_id AND hash = a.address_hash
            WHERE a.erasure_id = e.id AND e.started_at >= since AND e.started_at < until))
    ),
    event AS (
        SELECT v.*, coalesce(m.found, CASE
            WHEN v.erasure_id IN (SELECT id FROM own_erasure) THEN 'person'
            ELSE 'hash' END) AS found
        FROM delivery.provider_event v LEFT JOIN message m ON m.id = v.message_id
        WHERE m.id IS NOT NULL OR (v.message_id IS NULL AND (
            v.erasure_id IN (SELECT id FROM own_erasure) OR EXISTS (
                -- Once cleared it has no hash of its own, but its erasure does.
                SELECT FROM erasure e
                JOIN delivery.erasure_address a ON a.erasure_id = e.id
                JOIN given ON key = a.address_key_id AND hash = a.address_hash
                WHERE e.id = v.erasure_id
                    AND v.received_at >= since AND v.received_at < until
            ) OR EXISTS (
                SELECT FROM given WHERE key = v.address_key_id AND hash = v.address_hash
                    AND v.received_at >= since AND v.received_at < until)))
    ),
    stop AS (
        SELECT s.*, CASE
            WHEN s.person_id = $1 OR s.erasure_id IN (SELECT id FROM own_erasure)
                OR m.found = 'person' THEN 'person'
            WHEN s.address IS NOT NULL THEN 'address' ELSE 'hash' END AS found
        FROM delivery.suppression s LEFT JOIN message m ON m.id = s.message_id
        WHERE s.person_id = $1 OR s.erasure_id IN (SELECT id FROM own_erasure)
            OR (s.person_id IS NULL AND (m.id IS NOT NULL OR EXISTS (
                SELECT FROM given WHERE key = s.address_key_id AND hash = s.address_hash
                    AND s.created_at >= since AND s.created_at < until)))
    )"
    };
}

const ROWS: &str = concat!(
    found!(),
    "
    SELECT 1 AS place, 'message' AS source, found,
        address_hash IS NOT NULL OR dedupe_hash IS NOT NULL AS hashed, to_jsonb(message) AS row
    FROM message
    UNION ALL
    SELECT 2, 'attempt', m.found, a.address_hash IS NOT NULL OR a.content_hash IS NOT NULL,
        to_jsonb(a)
    FROM delivery.attempt a JOIN message m ON m.id = a.message_id
    UNION ALL
    SELECT 3, 'provider_event', found, TRUE, to_jsonb(event) FROM event
    UNION ALL
    SELECT 4, 'suppression', found, TRUE, to_jsonb(stop) FROM stop
    UNION ALL
    SELECT 5, 'erasure', found, EXISTS (
        SELECT FROM delivery.erasure_address a WHERE a.erasure_id = erasure.id), to_jsonb(erasure)
    FROM erasure
    UNION ALL
    SELECT 6, 'erasure_kind', e.found, FALSE, to_jsonb(k)
    FROM delivery.erasure_kind k JOIN erasure e ON e.id = k.erasure_id
    ORDER BY 1, 5"
);

/// Whether anything at these addresses was not found, whoever it names.
const OTHERS: &str = concat!(
    found!(),
    ",
    held AS (
        SELECT address_key_id, address_hash FROM delivery.message
        WHERE id NOT IN (SELECT id FROM message)
        UNION ALL
        SELECT address_key_id, address_hash FROM delivery.attempt
        WHERE message_id NOT IN (SELECT id FROM message)
        UNION ALL
        SELECT address_key_id, address_hash FROM delivery.provider_event
        WHERE id NOT IN (SELECT id FROM event)
        UNION ALL
        SELECT address_key_id, address_hash FROM delivery.suppression
        WHERE id NOT IN (SELECT id FROM stop)
        UNION ALL
        SELECT address_key_id, address_hash FROM delivery.erasure_address
        WHERE erasure_id NOT IN (SELECT id FROM erasure)
    )
    SELECT EXISTS (
        SELECT FROM held WHERE (address_key_id, address_hash) IN (SELECT key, hash FROM given))"
);

impl Delivery {
    /// Everything held in the kinds built so far, from one moment. Changes
    /// nothing. The transaction must be repeatable read.
    ///
    /// The product proves who is asking and adds its own tables.
    pub async fn export_subject(
        &self,
        conn: &mut PgConnection,
        subject: &Subject,
    ) -> DeliveryResult<SubjectExport> {
        let entered = enter(conn, Isolation::Snapshot).await?;
        let result = async {
            let given = subject.given(&self.live_keys(conn).await?)?;
            type Row = (i32, String, String, bool, Value);
            let rows: Vec<Row> = sqlx::query_as(ROWS)
                .bind(subject.person)
                .bind(&given.keys)
                .bind(&given.hashes)
                .bind(&given.from)
                .bind(&given.to)
                .fetch_all(&mut *conn)
                .await?;
            let others = sqlx::query_scalar(OTHERS)
                .bind(subject.person)
                .bind(&given.keys)
                .bind(&given.hashes)
                .bind(&given.from)
                .bind(&given.to)
                .fetch_one(&mut *conn)
                .await?;
            Ok(SubjectExport {
                rows: rows
                    .into_iter()
                    .filter_map(|(_, table, found, hashed, row)| {
                        exported(&table, &found, hashed, row)
                    })
                    .collect(),
                others,
            })
        }
        .await;
        entered.leave(conn, result).await
    }
}

fn exported(table: &str, found: &str, kept_as_hash: bool, row: Value) -> Option<ExportedRow> {
    let (table, columns) = EXPORTED.iter().find(|(name, _)| *name == table)?;
    let Value::Object(mut row) = row else {
        return None;
    };
    // Staff did it, and who they are is not for the person asking.
    let by_staff = row.get("released_by").is_some_and(|by| !by.is_null());
    row.retain(|column, _| columns.contains(&column.as_str()));
    if *table == "suppression" {
        let by = if by_staff {
            "support".into()
        } else {
            Value::Null
        };
        row.insert("released_by".into(), by);
    }
    Some(ExportedRow {
        table,
        found_by: match found {
            "person" => FoundBy::Person,
            "address" => FoundBy::Address,
            _ => FoundBy::Hash,
        },
        kept_as_hash,
        values: row,
    })
}

#[cfg(test)]
impl ExportedRow {
    pub(crate) fn id(&self) -> uuid::Uuid {
        self.values["id"].as_str().unwrap().parse().unwrap()
    }
}
