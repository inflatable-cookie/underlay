//! The route handler, as a product would mount it.

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::routing::post;
use axum::Router;
use tower::ServiceExt;

use super::{main_account, Bench};
use crate::{receive_request, MAX_EVENT_BYTES};

fn app(bench: &Bench) -> Router {
    let payments = bench.payments.clone();
    Router::new().route(
        "/webhooks/stripe",
        post(move |request: Request| async move {
            receive_request(&payments, &main_account(), request).await
        }),
    )
}

async fn send(app: Router, signatures: &[&str], body: impl Into<Body>) -> (StatusCode, usize) {
    let mut request = Request::post("/webhooks/stripe");
    for signature in signatures {
        request = request.header("Stripe-Signature", *signature);
    }
    let response = app
        .oneshot(request.body(body.into()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    (status, body.len())
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_route_answers_for_each_result_with_no_body() {
    let bench = Bench::start().await;
    let body = bench.checkout();
    let signature = bench.stripe.signer().sign(&body);
    let works = || app(&bench);
    // Failure to queue a job must undo the event insert and return 503.
    sqlx::query("ALTER TABLE platform.job RENAME TO unavailable_job")
        .execute(bench.pool())
        .await
        .unwrap();
    assert_eq!(
        send(works(), &[&signature], body.clone()).await,
        (StatusCode::SERVICE_UNAVAILABLE, 0)
    );
    assert!(bench.events().await.is_empty());
    sqlx::query("ALTER TABLE platform.unavailable_job RENAME TO job")
        .execute(bench.pool())
        .await
        .unwrap();
    for _ in 0..2 {
        let answer = send(works(), &[&signature], body.clone()).await;
        assert_eq!(answer, (StatusCode::OK, 0));
    }
    assert_eq!(super::count(bench.pool(), "platform.job").await, 1);

    let none: &[&str] = &[];
    for signatures in [none, &["t=1"], &[&signature, &signature]] {
        let answer = send(works(), signatures, body.clone()).await;
        assert_eq!(answer, (StatusCode::UNAUTHORIZED, 0));
    }
    let over = vec![b' '; MAX_EVENT_BYTES + 1];
    let answer = send(works(), &[&signature], over).await;
    assert_eq!(answer, (StatusCode::PAYLOAD_TOO_LARGE, 0));
    assert_eq!(bench.alerts.take(), ["payments.event_too_large"]);
    let full = vec![b' '; MAX_EVENT_BYTES];
    assert_eq!(send(works(), &[&signature], full).await.0, 401);
    bench.db.cleanup().await.unwrap();
}

/// Someone sends without end. We stop reading at the limit, not when they do.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_body_without_end_is_not_read() {
    const CHUNK: usize = 64 * 1024;
    let bench = Bench::start().await;
    let (mut sender, endless) = http_body_util::channel::Channel::<Bytes>::new(1);
    let sending = tokio::spawn(async move {
        let mut sent = 0;
        while sent < 20 * MAX_EVENT_BYTES {
            let chunk = Bytes::from(vec![b' '; CHUNK]);
            if sender.send_data(chunk).await.is_err() {
                break;
            }
            sent += CHUNK;
        }
        sent
    });
    let answer = send(app(&bench), &["t=1"], Body::new(endless)).await;
    assert_eq!(answer, (StatusCode::PAYLOAD_TOO_LARGE, 0));
    let sent = sending.await.unwrap();
    assert!(sent <= MAX_EVENT_BYTES + 4 * CHUNK, "{sent}");
    bench.db.cleanup().await.unwrap();
}
