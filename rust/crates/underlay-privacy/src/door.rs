//! The door in front of the app's routes.

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::Privacy;

/// Answers 503 with `privacy.restoring` while the door is shut. Use it with
/// `axum::middleware::from_fn_with_state`.
///
/// Put it on the router with every ordinary route. Then merge in the ones that must
/// go on: unsubscribes, provider events, health checks and the way to run
/// [`Privacy::restore`].
pub async fn door(State(privacy): State<Privacy>, request: Request, next: Next) -> Response {
    if privacy.is_open().await {
        return next.run(request).await;
    }
    let error = json!({
        "code": "privacy.restoring",
        "message": "We are restoring our records. Please try again later.",
    });
    let body = Json(json!({ "error": error }));
    (StatusCode::SERVICE_UNAVAILABLE, body).into_response()
}
