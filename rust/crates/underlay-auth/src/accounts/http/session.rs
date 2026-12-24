//! Refreshing, listing and ending sessions.

use axum::extract::Path;
use axum::response::Response;
use underlay_core::RawUuid;
use underlay_http::{extract_csrf_token, parse_uuid_path, set_csrf_cookie};

use super::super::refusal::refused;
use super::super::{DeviceKind, FlowError};
use super::request::{private, Reply};
use super::*;
use crate::AuthError;

fn missing() -> FlowError {
    refused("auth.missing_refresh_token", "no_refresh_token")
}

impl<P: SignedInFields> Call<P> {
    /// The refresh token, from the body in body mode and otherwise only from the cookie.
    /// The cookie is sent by the browser itself, so the page has to show it is ours.
    fn refresh_token(
        &self,
        body: Option<JsonBody<RefreshRequest>>,
    ) -> Result<Option<String>, FlowError> {
        if self.in_body {
            let token = body.and_then(|JsonBody(ask)| ask.refresh_token);
            return Ok(token.filter(|token| !token.is_empty()));
        }
        let token = self.refresh_cookie();
        if token.is_some() {
            self.check_csrf()?;
        }
        Ok(token)
    }
}

/// The token a page repeats in `x-csrf-token` with a refresh and a sign-out. Sets it as a
/// cookie too. Gives [`CsrfToken`]. Mount it for GET.
pub async fn csrf_token<P: SignedInFields>(call: Call<P>) -> Response {
    let known = extract_csrf_token(&call.headers, call.cookies());
    let token = known.unwrap_or_else(|| RawUuid::new_v4().simple().to_string());
    let mut config = call.cookies().clone();
    if call.caller.device == DeviceKind::Shared {
        config = config.until_browser_closes();
    }
    let mut cookies = axum::http::HeaderMap::new();
    let set = set_csrf_cookie(&mut cookies, &token, &config);
    call.send(
        set.map(|()| Reply {
            data: CsrfToken { csrf_token: token },
            cookies,
        })
        .map_err(|error| {
            FlowError::Unavailable(AuthError::Internal(format!(
                "a cookie was not set: {error}"
            )))
        }),
    )
}

/// New tokens for a refresh token. Gives [`SignedInReply`].
///
/// A refusal leaves the cookie, because another tab may just have been given a new one.
pub async fn refresh<P: SignedInFields>(
    call: Call<P>,
    body: Option<JsonBody<RefreshRequest>>,
) -> Response {
    let token = match call.refresh_token(body) {
        Ok(Some(token)) => token,
        Ok(None) => return call.refuse(missing()),
        Err(error) => return call.refuse(error),
    };
    let renewed = call.accounts().refresh(&call.caller, &token).await;
    call.renewed_reply(renewed).await
}

/// End the session of a refresh token and clear the cookies. Gives 204, also with no token.
///
/// A token that is refused ends nothing, but its cookies are cleared. If storage fails they
/// stay, so that the person can try again.
pub async fn sign_out<P: SignedInFields>(
    call: Call<P>,
    body: Option<JsonBody<RefreshRequest>>,
) -> Response {
    let token = match call.refresh_token(body) {
        Ok(Some(token)) => token,
        Ok(None) if call.in_body => return call.refuse(missing()),
        Ok(None) => return call.forget(call.done(Ok(()))),
        Err(error) => return call.refuse(error),
    };
    let ended = call.accounts().sign_out(&call.caller, &token).await;
    let clears = !call.in_body && !matches!(ended, Err(FlowError::Unavailable(_)));
    let response = call.done(ended.map(|_| ()));
    if clears {
        call.forget(response)
    } else {
        response
    }
}

/// End all of the person's sessions, or all but this one. Gives 204.
pub async fn sign_out_everywhere<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<SignOutEverywhere>,
) -> Response {
    let keep = ask.keep_this.then_some(call.session);
    let ended = call
        .accounts()
        .sign_out_everywhere(&call.caller, call.account, keep)
        .await;
    call.ended_here(ended.map(|_| ()), !ask.keep_this)
}

/// The person's live sessions, newest first. Gives a list of [`SessionReply`]. Mount it for
/// GET.
pub async fn sessions<P: SignedInFields>(call: InSession<P>) -> Response {
    let found = call.accounts().sessions(call.account).await;
    call.answer(found.map(|sessions| {
        let reply = |session: super::super::SessionSummary| {
            let current = session.session == call.session;
            SessionReply::new(session, current)
        };
        sessions.into_iter().map(reply).collect::<Vec<_>>()
    }))
}

/// End one of the person's own sessions, whose ID is the only parameter of the path. Gives
/// 204.
pub async fn end_session<P: SignedInFields>(
    call: InSession<P>,
    Path(session): Path<String>,
) -> Response {
    let session = match parse_uuid_path(&session, "session") {
        Ok(session) => session,
        Err(response) => return private(response),
    };
    let ended = call
        .accounts()
        .end_session(&call.caller, call.account, session)
        .await;
    call.ended_here(ended, session == call.session)
}
