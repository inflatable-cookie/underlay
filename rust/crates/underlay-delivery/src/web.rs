//! The route handlers for unsubscribe and click links.

use std::collections::HashMap;

use axum::extract::{DefaultBodyLimit, Form, FromRequest, Multipart, Request};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, LOCATION, REFERRER_POLICY};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::delivery::Delivery;
use crate::error::{DeliveryError, DeliveryResult};
use crate::links::Unsubscribed;

/// The field that RFC 8058 has a mail provider post.
const FIELD: &str = "List-Unsubscribe";
const VALUE: &str = "One-Click";
/// Plenty for the one field, and for a hidden one the page may add.
const MAX_BODY_BYTES: usize = 8 * 1024;

/// Turn off what a link is for, if the request asks for it.
///
/// Use it for `POST` on the address in the link, both for mail providers and for the
/// button on the product's page. The button's form needs a field `List-Unsubscribe`
/// with the value `One-Click`. For `GET`, which axum also uses for `HEAD`, show that
/// page with [`Delivery::read_unsubscribe_link`]. It must not post by itself.
///
/// The route must be public and need no cookie or CSRF token. Answer 200 with a page
/// that says what was turned off, and never redirect. An error answers its own status
/// with no body, unless the product makes a page for it.
///
/// # Errors
///
/// `NotOneClick` if the body does not ask for it, and otherwise as
/// [`Delivery::unsubscribe`].
pub async fn one_click(
    delivery: &Delivery,
    token: &str,
    request: Request,
) -> DeliveryResult<Unsubscribed> {
    if request.method() != Method::POST || !asks(request).await {
        return Err(DeliveryError::NotOneClick);
    }
    delivery.unsubscribe(token).await
}

/// Send whoever opened a click link on, and count it.
///
/// Use it for `GET`, which axum also uses for `HEAD`, on the address in the link. Only a
/// `GET` counts. The route must be public. A link we did not sign leads nowhere: 404,
/// or 410 once it is too old.
pub async fn follow_click(delivery: &Delivery, method: &Method, token: &str) -> Response {
    let target = if method == Method::GET {
        delivery.click(token).await
    } else {
        delivery.read_click_link(token)
    };
    match target {
        Ok(target) => {
            let headers = [
                (LOCATION, target.as_str()),
                (CACHE_CONTROL, "no-store"),
                (REFERRER_POLICY, "no-referrer"),
            ];
            (StatusCode::FOUND, headers).into_response()
        }
        Err(error) => error.into_response(),
    }
}

/// Whether the body has the one field that counts, in either encoding.
async fn asks(mut request: Request) -> bool {
    DefaultBodyLimit::max(MAX_BODY_BYTES).apply(&mut request);
    let sent = request.headers().get(CONTENT_TYPE);
    let multipart = sent
        .and_then(|sent| sent.to_str().ok())
        .is_some_and(|sent| sent.to_ascii_lowercase().starts_with("multipart/"));
    if !multipart {
        // A media type may be in any case, and `Form` knows only one.
        if let Some(plain) = sent
            .and_then(|sent| HeaderValue::from_bytes(&sent.as_bytes().to_ascii_lowercase()).ok())
        {
            request.headers_mut().insert(CONTENT_TYPE, plain);
        }
        let form = Form::<HashMap<String, String>>::from_request(request, &()).await;
        return form.is_ok_and(|Form(form)| form.get(FIELD).is_some_and(|value| value == VALUE));
    }
    let Ok(mut form) = Multipart::from_request(request, &()).await else {
        return false;
    };
    while let Ok(Some(field)) = form.next_field().await {
        if field.name() == Some(FIELD) {
            return field.text().await.is_ok_and(|value| value.trim() == VALUE);
        }
    }
    false
}

/// For the unsubscribe route. On a public form that asks for consent, give one reply
/// to everything but `WordingOutOfDate`: the status could say who is known.
impl IntoResponse for DeliveryError {
    fn into_response(self) -> Response {
        match self {
            Self::NotOneClick => StatusCode::BAD_REQUEST,
            Self::TokenUnknown => StatusCode::NOT_FOUND,
            // What it was for cannot be turned off any more. A mail provider must not try
            // again, and must not be told that it worked.
            Self::TokenExpired | Self::NotOptional { .. } => StatusCode::GONE,
            Self::WordingOutOfDate => StatusCode::CONFLICT,
            // Nothing was changed, and trying again may help.
            _ => StatusCode::SERVICE_UNAVAILABLE,
        }
        .into_response()
    }
}
