//! The route handler for Stripe's events.

use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use http_body_util::{BodyExt, Limited};

use crate::error::{PaymentError, PaymentResult};
use crate::event::MAX_EVENT_BYTES;
use crate::receive::EventHandler;
use crate::settings::AccountName;
use crate::Payments;

/// Take one event from a route. Return the result from the route as it is:
/// `Ok(())` answers 200, and an error answers its own status with no body.
///
/// The route must be public, and take the body as Stripe sent it: nothing in
/// front may parse or change it.
///
/// # Errors
///
/// As [`Payments::receive_with`].
pub async fn receive_request(
    payments: &Payments,
    account: &AccountName,
    request: Request,
    handler: &dyn EventHandler,
) -> PaymentResult<()> {
    let (parts, body) = request.into_parts();
    let mut signatures = parts.headers.get_all("stripe-signature").iter();
    // Two headers would leave it open which one counts.
    let signature = match (signatures.next(), signatures.next()) {
        (Some(only), None) => only.to_str().unwrap_or_default(),
        _ => "",
    };
    let body = match Limited::new(body, MAX_EVENT_BYTES).collect().await {
        Ok(body) => body.to_bytes(),
        Err(error) if error.is::<http_body_util::LengthLimitError>() => {
            return Err(payments.refuse_too_large(account)?);
        }
        // The connection failed part-way. Stripe sends it again.
        Err(_) => return Err(PaymentError::Unreadable),
    };
    payments
        .receive_with(account, signature, &body, handler)
        .await
}

impl IntoResponse for PaymentError {
    fn into_response(self) -> Response {
        StatusCode::from_u16(self.http_status())
            .unwrap_or(StatusCode::SERVICE_UNAVAILABLE)
            .into_response()
    }
}
