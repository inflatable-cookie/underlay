//! Google. The cookie that ties a callback to the browser that started is set here.

use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;

use super::super::{DeviceKind, FlowError, GoogleCallback, GoogleStart};
use super::request::Reply;
use super::*;
use crate::AuthError;

/// 15 minutes for Google and 15 for an emailed code.
const COOKIE_SECONDS: u32 = 30 * 60;

/// A leading `__Host-` or `__Secure-`, if there is one. A browser accepts those only
/// with `Secure`, so a prefix that starts with one keeps neither in the plain name.
fn without_cookie_prefix(rest: &str) -> Option<&str> {
    for known in ["__Host-", "__Secure-"] {
        if rest
            .get(..known.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(known))
        {
            return Some(&rest[known.len()..]);
        }
    }
    None
}

/// The Google cookie's name. When cookies are secure it is a `__Host-` name, which
/// another subdomain cannot set. A prefix that starts with `__Host-` or `__Secure-`
/// is not doubled.
fn google_cookie_name_for(prefix: &str, secure: bool) -> String {
    let mut rest = prefix;
    while let Some(stripped) = without_cookie_prefix(rest) {
        rest = stripped;
    }
    if secure {
        format!("__Host-{rest}google_sign_in")
    } else {
        format!("{rest}google_sign_in")
    }
}

impl<P: SignedInFields> Call<P> {
    fn google_cookie_name(&self) -> String {
        google_cookie_name_for(self.cookies().cookie_prefix(), self.cookies().secure())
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
            let secure = self.cookies().secure();
            // `__Host-` needs `Secure` and `Path=/`. No `Domain` on purpose, even when
            // configured: only the API host sets and reads this cookie, and `__Host-`
            // forbids a `Domain`. Insecure cookies keep the refresh cookie's path.
            // `Lax` whatever the app chose, or it would not come back from Google.
            let path = if secure {
                "/"
            } else {
                self.cookies().refresh_token_path()
            };
            let mut cookie = format!(
                "{}={value}; HttpOnly; SameSite=Lax; Path={path}",
                self.google_cookie_name(),
            );
            if self.caller.device != DeviceKind::Shared {
                cookie.push_str(&format!("; Max-Age={COOKIE_SECONDS}"));
            }
            if secure {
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

#[cfg(test)]
mod tests {
    use super::google_cookie_name_for;

    #[test]
    fn google_cookie_name_by_mode_and_prefix() {
        for (prefix, secure, expected) in [
            ("", true, "__Host-google_sign_in"),
            ("", false, "google_sign_in"),
            ("acme_", true, "__Host-acme_google_sign_in"),
            ("acme_", false, "acme_google_sign_in"),
            ("__Host-acme_", true, "__Host-acme_google_sign_in"),
            ("__Host-acme_", false, "acme_google_sign_in"),
            ("__Secure-acme_", true, "__Host-acme_google_sign_in"),
            ("__Secure-acme_", false, "acme_google_sign_in"),
            ("__host-acme_", true, "__Host-acme_google_sign_in"),
            ("__Host-__Secure-acme_", true, "__Host-acme_google_sign_in"),
            ("__Host-", true, "__Host-google_sign_in"),
            ("__Host-", false, "google_sign_in"),
        ] {
            assert_eq!(
                google_cookie_name_for(prefix, secure),
                expected,
                "{prefix:?} secure={secure}"
            );
        }
    }
}
