//! A group's totals, kept when its messages are deleted.
//!
//! Whatever deletes a message that belongs to a group calls [`keep`] with the rows the
//! `DELETE` returned, in the same transaction. That is the timed clean-up in
//! `retention.rs` and the erasure of in-app messages. Nothing else deletes a message, so
//! this is done here and not in a trigger. A trigger would also count a row an app
//! deletes by hand, which Underlay cannot tell apart from a mistake.
//!
//! The row of `delivery.group_total` is locked after the message rows, and last in its
//! transaction, as one of the "rows that belong to those" in the lock order. Its rows
//! are taken in one fixed order, so two transactions that add to the same group never
//! wait on each other in a circle.

use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

/// The columns of a deleted message that the totals need. Select them with
/// [`RETURNING`].
pub(crate) const RETURNING: &str = "group_id, status, coalesce(reason, '') AS reason, clicked,
     read_at IS NOT NULL AS read";

/// One deleted message, as [`RETURNING`] gives it.
#[derive(FromRow)]
pub(crate) struct Gone {
    group_id: Option<Uuid>,
    status: String,
    reason: String,
    clicked: bool,
    read: bool,
}

/// Add deleted messages to their groups' totals. A message with no group is not counted.
/// Call it in the transaction that deleted them.
pub(crate) async fn keep(conn: &mut PgConnection, gone: &[Gone]) -> Result<(), sqlx::Error> {
    let gone: Vec<&Gone> = gone.iter().filter(|row| row.group_id.is_some()).collect();
    if gone.is_empty() {
        return Ok(());
    }
    let groups: Vec<Option<Uuid>> = gone.iter().map(|row| row.group_id).collect();
    let statuses: Vec<&str> = gone.iter().map(|row| row.status.as_str()).collect();
    let reasons: Vec<&str> = gone.iter().map(|row| row.reason.as_str()).collect();
    let clicked: Vec<bool> = gone.iter().map(|row| row.clicked).collect();
    let read: Vec<bool> = gone.iter().map(|row| row.read).collect();
    // Sorted, so that two batches take the same rows in the same order.
    sqlx::query(
        "INSERT INTO delivery.group_total AS t (group_id, status, reason, count, clicked, read)
         SELECT group_id, status, reason, count(*), count(*) FILTER (WHERE clicked),
                count(*) FILTER (WHERE read)
         FROM unnest($1::uuid[], $2::text[], $3::text[], $4::bool[], $5::bool[])
              AS g (group_id, status, reason, clicked, read)
         GROUP BY group_id, status, reason
         ORDER BY group_id, status, reason
         ON CONFLICT (group_id, status, reason) DO UPDATE
         SET count = t.count + excluded.count,
             clicked = t.clicked + excluded.clicked,
             read = t.read + excluded.read",
    )
    .bind(groups)
    .bind(statuses)
    .bind(reasons)
    .bind(clicked)
    .bind(read)
    .execute(conn)
    .await?;
    Ok(())
}
