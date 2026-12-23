//! A crash at each point between receiving an event and answering for it.

use async_trait::async_trait;
use sqlx::{PgConnection, PgPool};

use super::{main_account, Bench, OldHandler};
use crate::{EventHandler, HookError, Received, StoredEvent};

/// Kill a connection from outside, as a dead process or a lost server would.
async fn kill(pool: &PgPool, backend: i32) {
    let killed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(backend)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(killed);
}

async fn backend(conn: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// How far a delivery got.
#[derive(Debug, Clone, Copy)]
enum Point {
    Stored,
    Claimed,
    Worked,
    Finished,
}

/// Take one delivery as far as `point`, then lose its connection.
async fn crash_at(bench: &Bench, body: &[u8], point: Point) {
    let signature = bench.stripe.signer().sign(body);
    let received = bench
        .payments
        .receive(&main_account(), &signature, body)
        .await
        .unwrap();
    let (Received::New(event) | Received::Unfinished(event)) = received else {
        panic!("{point:?}: already done");
    };
    if matches!(point, Point::Stored) {
        return;
    }
    let mut tx = bench.pool().begin().await.unwrap();
    assert!(bench.payments.claim_event(&mut tx, event.id).await.unwrap());
    if !matches!(point, Point::Claimed) {
        OldHandler::default()
            .handle(&mut tx, &event, body)
            .await
            .unwrap();
    }
    if matches!(point, Point::Finished) {
        bench
            .payments
            .finish_event(&mut tx, event.id)
            .await
            .unwrap();
    }
    let backend = backend(&mut tx).await;
    kill(bench.pool(), backend).await;
    assert!(tx.commit().await.is_err(), "{point:?}");
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_event_survives_a_crash_at_every_point_and_is_handled_once() {
    let bench = Bench::start().await;
    let works = OldHandler::default();
    // Before anything is stored: Stripe got no answer, and sends it again.
    let mut done = 0;
    for point in [
        Point::Stored,
        Point::Claimed,
        Point::Worked,
        Point::Finished,
    ] {
        let body = bench.checkout();
        // Twice, in case the resend dies as well.
        for _ in 0..2 {
            crash_at(&bench, &body, point).await;
            assert_eq!(bench.fulfilled().await, done, "{point:?}");
        }
        assert_eq!(bench.deliver(&body, &works).await, 200, "{point:?}");
        done += 1;
        assert_eq!(bench.fulfilled().await, done, "{point:?}");
        // After the commit but before the answer: the resend finds it done.
        assert_eq!(bench.deliver(&body, &works).await, 200, "{point:?}");
        assert_eq!(bench.fulfilled().await, done, "{point:?}");
    }
    assert!(bench
        .events()
        .await
        .iter()
        .all(|(_, _, status)| status == "applied"));
    bench.db.cleanup().await.unwrap();
}

/// Loses its own connection once the work is done.
struct Dies(PgPool);

#[async_trait]
impl EventHandler for Dies {
    async fn handle(
        &self,
        conn: &mut PgConnection,
        event: &StoredEvent,
        body: &[u8],
    ) -> Result<(), HookError> {
        OldHandler::default().handle(conn, event, body).await?;
        let backend = backend(conn).await;
        kill(&self.0, backend).await;
        Ok(())
    }
}

/// Swallows a database error, which leaves its transaction unusable.
struct Hides;

#[async_trait]
impl EventHandler for Hides {
    async fn handle(
        &self,
        conn: &mut PgConnection,
        event: &StoredEvent,
        body: &[u8],
    ) -> Result<(), HookError> {
        OldHandler::default().handle(conn, event, body).await?;
        let broken = sqlx::query("SELECT 1 / 0").execute(conn).await;
        assert!(broken.is_err());
        Ok(())
    }
}

struct Panics;

#[async_trait]
impl EventHandler for Panics {
    async fn handle(
        &self,
        conn: &mut PgConnection,
        event: &StoredEvent,
        body: &[u8],
    ) -> Result<(), HookError> {
        OldHandler::default().handle(conn, event, body).await?;
        panic!("a fault in the product");
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_handler_that_dies_hides_an_error_or_panics_is_not_answered_with_200() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    assert_eq!(bench.deliver(&body, &Dies(bench.pool().clone())).await, 503);
    assert_eq!(bench.deliver(&body, &Hides).await, 503);

    let payments = bench.payments.clone();
    let (signature, sent) = (bench.stripe.signer().sign(&body), body.clone());
    let panicked = tokio::spawn(async move {
        let _ = payments
            .receive_with(&main_account(), &signature, &sent, &Panics)
            .await;
    })
    .await;
    assert!(panicked.unwrap_err().is_panic());

    // The caller hung up while the work was going on.
    let slow = OldHandler {
        fails: false,
        takes_ms: 5000,
    };
    let gone = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        bench.deliver(&body, &slow),
    )
    .await;
    assert!(gone.is_err());

    assert_eq!(bench.fulfilled().await, 0);
    assert_eq!(bench.events().await[0].2, "received");
    assert_eq!(bench.deliver(&body, &OldHandler::default()).await, 200);
    assert_eq!(bench.fulfilled().await, 1);
    bench.db.cleanup().await.unwrap();
}
