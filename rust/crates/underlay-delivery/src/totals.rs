//! A group's totals, kept when its messages are deleted.
//!
//! Whatever deletes a message that belongs to a group calls [`keep_totals`] with the rows the
//! `DELETE` returned, in the same transaction. That is the timed clean-up, which is in
//! `underlay-privacy`, and the erasure of in-app messages. Nothing else deletes a message, so
//! this is done here and not in a trigger. A trigger would also count a row an app
//! deletes by hand, which Underlay cannot tell apart from a mistake.
//!
//! Each call adds rows of its own and nothing updates one, so no call waits for another's
//! totals: a clean-up and an erasure cannot deadlock over them, however many kinds an
//! erasure clears in one transaction. The only lock taken is the foreign key's share lock
//! on the group's row, which conflicts with nothing Underlay does. A reader adds the rows up.

use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

/// One deleted message, as [`GoneMessage::RETURNING`] gives it. For [`keep_totals`].
#[derive(FromRow)]
pub struct GoneMessage {
    group_id: Option<Uuid>,
    status: String,
    reason: String,
    clicked: bool,
    read: bool,
}

impl GoneMessage {
    /// What a `DELETE` from `delivery.message` has to return.
    pub const RETURNING: &'static str = "group_id, status, coalesce(reason, '') AS reason, clicked,
         read_at IS NOT NULL AS read";
}

/// Add deleted messages to their groups' totals. A message with no group is not counted.
/// Call it in the transaction that deleted them.
pub async fn keep_totals(conn: &mut PgConnection, gone: &[GoneMessage]) -> Result<(), sqlx::Error> {
    let gone: Vec<&GoneMessage> = gone.iter().filter(|row| row.group_id.is_some()).collect();
    if gone.is_empty() {
        return Ok(());
    }
    let groups: Vec<Option<Uuid>> = gone.iter().map(|row| row.group_id).collect();
    let statuses: Vec<&str> = gone.iter().map(|row| row.status.as_str()).collect();
    let reasons: Vec<&str> = gone.iter().map(|row| row.reason.as_str()).collect();
    let clicked: Vec<bool> = gone.iter().map(|row| row.clicked).collect();
    let read: Vec<bool> = gone.iter().map(|row| row.read).collect();
    sqlx::query(
        "INSERT INTO delivery.group_total (group_id, status, reason, count, clicked, read)
         SELECT group_id, status, reason, count(*), count(*) FILTER (WHERE clicked),
                count(*) FILTER (WHERE read)
         FROM unnest($1::uuid[], $2::text[], $3::text[], $4::bool[], $5::bool[])
              AS g (group_id, status, reason, clicked, read)
         GROUP BY group_id, status, reason",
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
