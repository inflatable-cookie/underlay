//! The order in which rows are locked. See
//! [contract 062](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#locks).

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::{PaymentError, PaymentResult};
use crate::view::RecordRef;

/// Limit each wait in this transaction, and give back the limit it had.
///
/// Refuses anything but an open transaction that is read committed. A lock
/// taken outside one is gone before the next statement.
pub(crate) async fn enter(conn: &mut PgConnection) -> PaymentResult<String> {
    let (isolation, wait): (String, String) = sqlx::query_as(
        "SELECT current_setting('transaction_isolation'), current_setting('lock_timeout')
         FROM set_config('payment.open', 'yes', TRUE)",
    )
    .fetch_one(&mut *conn)
    .await?;
    // The marker lasts only as long as the transaction it was set in.
    let open: Option<String> = sqlx::query_scalar(
        "SELECT current_setting('payment.open', TRUE) FROM set_config('lock_timeout', '5s', TRUE)",
    )
    .fetch_one(conn)
    .await?;
    if isolation != "read committed" || open.as_deref() != Some("yes") {
        return Err(PaymentError::WrongIsolation);
    }
    Ok(wait)
}

/// Put the caller's own limit back, unless the transaction is already lost.
pub(crate) async fn leave<T>(
    conn: &mut PgConnection,
    wait: &str,
    result: PaymentResult<T>,
) -> PaymentResult<T> {
    let lost = matches!(
        result,
        Err(PaymentError::Database(_) | PaymentError::Busy | PaymentError::Hook(_))
    );
    if !lost {
        sqlx::query("SELECT set_config('lock_timeout', $1, TRUE)")
            .bind(wait)
            .execute(conn)
            .await?;
    }
    result
}

/// Held by everything that puts a person on a row or clears one.
pub(crate) async fn person(conn: &mut PgConnection, person: Uuid) -> PaymentResult<()> {
    advisory(conn, vec![format!("payment.person:{person}")]).await
}

/// Held by everything that decides about a record's payments, whatever their
/// purpose.
pub(crate) async fn records<'a>(
    conn: &mut PgConnection,
    records: impl IntoIterator<Item = &'a RecordRef>,
) -> PaymentResult<()> {
    let names = records
        .into_iter()
        .map(|record| format!("payment.record:{}:{}", record.kind, record.id))
        .collect();
    advisory(conn, names).await
}

async fn advisory(conn: &mut PgConnection, names: Vec<String>) -> PaymentResult<()> {
    if names.is_empty() {
        return Ok(());
    }
    // Sorted by lock number, so two calls never take the same pair in turn.
    sqlx::query(
        "SELECT pg_advisory_xact_lock(number) FROM (
             SELECT DISTINCT hashtextextended(name, 0) AS number
             FROM unnest($1::text[]) AS name ORDER BY number OFFSET 0
         ) AS sorted",
    )
    .bind(names)
    .execute(conn)
    .await?;
    Ok(())
}
