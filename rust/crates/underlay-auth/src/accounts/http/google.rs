//! Google. The cookie that ties a callback to the browser that started is set here.

use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;

use super::super::{FlowError, GoogleCallback, GoogleStart};
use super::request::Reply;
use super::*;
use crate::AuthError;

/// 15 minutes for Google and 15 for an emailed code.
const COOKIE_SECONDS: u32 = 30 * 60;

impl<P: SignedInFields> Call<P> {
    fn google_cookie_name(&self) -> String {
        format!("{}google_sign_in", self.cookies().cookie_prefix())
    }

    /// The value from the cookie, or in body mode from the body. A page that sends one in
    /// the body is ignored, so script cannot bring its own.
    fn google_cookie(&self, in_body: Option<String>) -> Option<String> {
        if self.in_body {
            in_body
        } else {
            self.cookie(&self.google_cookie_name())
        }
    }

    fn sent_to_google(&self, start: Result<GoogleStart, FlowError>) -> Response {
        self.send(start.and_then(|start| self.google_reply(&start)))
    }

    fn google_reply(&self, start: &GoogleStart) -> Result<Reply<GoogleStarted>, FlowError> {
        let value = start.cookie.expose();
        let mut cookies = HeaderMap::new();
        if !self.in_body {
            // `Lax` whatever the app chose, or it would not come back from Google.
            let mut cookie = format!(
                "{}={value}; HttpOnly; SameSite=Lax; Path={}; Max-Age={COOKIE_SECONDS}",
                self.google_cookie_name(),
                self.cookies().refresh_token_path(),
            );
            if self.cookies().secure() {
                cookie.push_str("; Secure");
            }
            let cookie = HeaderValue::from_str(&cookie).map_err(|_| {
                FlowError::Unavailable(AuthError::Internal("a cookie was not set".into()))
            })?;
            cookies.insert(header::SET_COOKIE, cookie);
        }
        Ok(Reply {
            data: GoogleStarted {
                authorization_url: start.authorization_url.clone(),
                cookie: self.in_body.then(|| value.to_string()),
            },
            cookies,
        })
    }
}

/// Start signing in with Google. Gives [`GoogleStarted`].
pub async fn google_start<P: SignedInFields>(
    call: Call<P>,
    ask: Option<JsonBody<GoogleBegin>>,
) -> Response {
    let cookie = call.google_cookie(ask.and_then(|JsonBody(ask)| ask.cookie));
    let start = call
        .accounts()
        .google_start(&call.caller, cookie.as_deref())
        .await;
    call.sent_to_google(start)
}

/// Sign in with what Google sent back, or create the account. Gives [`SignInReply`].
pub async fn google_finish<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<GoogleFinish<P::SignUp>>,
) -> Response {
    let cookie = call.google_cookie(ask.cookie);
    let callback = GoogleCallback {
        cookie: cookie.as_deref(),
        state: &ask.state,
        code: ask.code.as_deref(),
        error: ask.error.as_deref(),
    };
    let signed_in = call
        .accounts()
        .google_finish(&call.caller, &callback, ask.answers.as_ref())
        .await;
    call.sign_in(signed_in).await
}

/// Finish with the emailed code, where Google does not speak for the address. Gives
/// [`SignedInReply`].
pub async fn google_confirm<P: SignedInFields>(
    call: Call<P>,
    JsonBody(ask): JsonBody<GoogleConfirm<P::SignUp>>,
) -> Response {
    let cookie = call.google_cookie(ask.cookie);
    let finished = call
        .accounts()
        .google_confirm(
            &call.caller,
            cookie.as_deref(),
            ask.attempt_id.into(),
            &ask.code,
            ask.answers.as_ref(),
        )
        .await;
    call.signed_in_reply(finished).await
}

/// Start linking a Google account in a session. Gives [`GoogleStarted`].
pub async fn google_add_start<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<GoogleAddBegin>,
) -> Response {
    let cookie = call.google_cookie(ask.cookie);
    let proof = ask.proof_id.map(Into::into);
    let start = call
        .accounts()
        .add_google_start(call.account, call.session, proof, cookie.as_deref())
        .await;
    call.sent_to_google(start)
}

/// Link it, with what Google sent back. Gives 204.
pub async fn google_add_finish<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<GoogleAddFinish>,
) -> Response {
    let cookie = call.google_cookie(ask.cookie);
    let callback = GoogleCallback {
        cookie: cookie.as_deref(),
        state: &ask.state,
        code: ask.code.as_deref(),
        error: ask.error.as_deref(),
    };
    let linked = call
        .accounts()
        .add_google_finish(&call.caller, call.account, call.session, &callback)
        .await;
    call.done(linked)
}

/// Gives 204. [`methods`] shows the link.
pub async fn google_remove<P: SignedInFields>(
    call: InSession<P>,
    JsonBody(ask): JsonBody<Proved>,
) -> Response {
    let removed = call
        .accounts()
        .remove_google(
            &call.caller,
            call.account,
            call.session,
            ask.proof_id.into(),
        )
        .await;
    call.done(removed)
}
