//! Reading a request, and what every reply shares.

use std::ops::Deref;

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRef, FromRequest, FromRequestParts, OptionalFromRequest, Request};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::de::DeserializeOwned;
use serde::Serialize;
use underlay_core::Uuid;
use underlay_http::{
    clear_auth_cookies, clear_csrf_cookie, extract_cookie_value, extract_csrf_token,
    extract_refresh_token, set_auth_cookies, AuthCookieConfig, AuthCookieError, RequestContext,
    CACHE_CONTROL_NO_STORE,
};

use super::super::refusal::refused;
use super::super::{
    AccountProduct, Accounts, Caller, DeviceKind, FactorAdded, FlowError, RenewedSession, SignedIn,
};
use super::refusal::{envelope, refuse, Renames};
use super::types::SignedInReply;
use super::{AccountsHttp, SessionOf, SignedInFields};
use crate::extractors::{extract_bearer, AUTHORIZATION_HEADER};
use crate::AuthError;

const TOKEN_MODE: &str = "x-auth-token-mode";
const CSRF_TOKEN: &str = "x-csrf-token";
/// A page's script can leave neither of them out.
const SENT_BY_BROWSERS: [&str; 2] = ["origin", "sec-fetch-site"];

/// Every reply here is about one person.
pub(super) fn private(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    response
}

fn cookies_failed(error: AuthCookieError) -> FlowError {
    FlowError::Unavailable(AuthError::Internal(format!(
        "a cookie was not set: {error}"
    )))
}

/// One request to a handler.
///
/// Reading it refuses a request that asks for its refresh token in the body and could come
/// from a page. So that happens before the handler uses anything.
pub struct Call<P> {
    web: AccountsHttp<P>,
    pub caller: Caller,
    pub(super) headers: HeaderMap,
    renames: Option<Renames>,
    /// The refresh token goes in the body, and not in a cookie.
    pub(super) in_body: bool,
}

impl<S, P> FromRequestParts<S> for Call<P>
where
    S: Send + Sync,
    AccountsHttp<P>: FromRef<S>,
    P: AccountProduct,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        let context = RequestContext::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let headers = parts.headers.clone();
        let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let device = parts.extensions.get::<DeviceKind>();
        let call = Self {
            web: AccountsHttp::from_ref(state),
            caller: Caller {
                request_id: context.request_id().to_string(),
                ip: context.ip_address(),
                user_agent: context.user_agent().map(str::to_string),
                origin: text("origin").map(str::to_string),
                device: device.copied().unwrap_or_default(),
            },
            renames: parts.extensions.get().copied(),
            in_body: text(TOKEN_MODE).is_some_and(|mode| mode.trim().eq_ignore_ascii_case("body")),
            headers,
        };
        if call.in_body {
            call.check_not_a_page()
                .map_err(|error| call.refuse(error))?;
        }
        Ok(call)
    }
}

impl<P: AccountProduct> Call<P> {
    fn check_not_a_page(&self) -> Result<(), FlowError> {
        let from_browser = SENT_BY_BROWSERS
            .iter()
            .any(|name| self.headers.contains_key(*name));
        let refresh_name = self.cookies().refresh_token_name();
        let has_refresh_cookie =
            self.headers
                .get_all(axum::http::header::COOKIE)
                .iter()
                .any(|header| {
                    header.to_str().ok().is_some_and(|value| {
                        value.split(';').any(|cookie| {
                            cookie
                                .trim()
                                .split_once('=')
                                .is_some_and(|(name, _)| name == refresh_name)
                        })
                    })
                });
        if from_browser || has_refresh_cookie {
            Err(refused("auth.bad_request", "body_mode_from_a_browser"))
        } else {
            Ok(())
        }
    }

    /// The flows, for a handler of the app's own around the same methods.
    pub fn accounts(&self) -> &Accounts<P> {
        &self.web.accounts
    }

    pub(super) fn cookies(&self) -> &AuthCookieConfig {
        &self.web.cookies
    }

    pub(super) fn cookie(&self, name: &str) -> Option<String> {
        extract_cookie_value(&self.headers, name)
    }

    pub(super) fn refresh_cookie(&self) -> Option<String> {
        extract_refresh_token(&self.headers, self.cookies())
    }

    /// For a request whose cookie acts for the person. Another site can send the cookie,
    /// but cannot read it to repeat it in a header.
    pub(super) fn check_csrf(&self) -> Result<(), FlowError> {
        let sent = self.headers.get(CSRF_TOKEN).map(HeaderValue::as_bytes);
        let cookie = extract_csrf_token(&self.headers, self.cookies());
        if cookie.is_some_and(|cookie| sent == Some(cookie.as_bytes())) {
            Ok(())
        } else {
            Err(refused("auth.csrf.invalid", "csrf_token_does_not_match"))
        }
    }

    /// The reply to a flow that did not finish, with this route's renames.
    pub fn refuse(&self, error: FlowError) -> Response {
        refuse(error, self.renames, &self.caller.request_id)
    }

    /// `data`, or the refusal.
    pub fn answer<T: Serialize>(&self, result: Result<T, FlowError>) -> Response {
        match result {
            Ok(data) => private(underlay_http::ok(data)),
            Err(error) => self.refuse(error),
        }
    }

    /// 204, or the refusal.
    pub fn done(&self, result: Result<(), FlowError>) -> Response {
        match result {
            Ok(()) => private(underlay_http::no_content()),
            Err(error) => self.refuse(error),
        }
    }

    /// Take the session's cookies from this browser.
    pub(super) fn forget(&self, mut response: Response) -> Response {
        let headers = response.headers_mut();
        let cleared = clear_auth_cookies(headers, self.cookies())
            .and_then(|()| clear_csrf_cookie(headers, self.cookies()));
        match cleared {
            Ok(()) => response,
            Err(error) => self.refuse(cookies_failed(error)),
        }
    }
}

/// A reply being made, with the cookies that go with it.
pub(super) struct Reply<T> {
    pub data: T,
    pub cookies: HeaderMap,
}

impl<T> Reply<T> {
    pub(super) fn map<U>(self, with: impl FnOnce(T) -> U) -> Reply<U> {
        Reply {
            data: with(self.data),
            cookies: self.cookies,
        }
    }
}

impl<T: Serialize> Reply<T> {
    pub(super) fn send(self) -> Response {
        let mut response = private(underlay_http::ok(self.data));
        response.headers_mut().extend(self.cookies);
        response
    }
}

impl<P: SignedInFields> Call<P> {
    /// [`answer`](Self::answer), for a reply that may set cookies.
    pub(super) fn send<T: Serialize>(&self, result: Result<Reply<T>, FlowError>) -> Response {
        result.map_or_else(|error| self.refuse(error), Reply::send)
    }

    pub(super) async fn signed_in(
        &self,
        signed_in: SignedIn,
    ) -> Result<Reply<SignedInReply<P::Fields>>, FlowError> {
        let SignedIn {
            auth_outcome,
            first_proof,
            ..
        } = signed_in;
        let session = RenewedSession {
            account: signed_in.account,
            email: signed_in.email,
            session: signed_in.session,
            tokens: signed_in.tokens,
            access_token_expires_at: signed_in.access_token_expires_at,
            refresh_token_expires_at: signed_in.refresh_token_expires_at,
            roles: signed_in.roles,
            device: signed_in.device,
            second_factor: signed_in.second_factor,
        };
        let mut reply = self.session(session, Some(auth_outcome)).await?;
        reply.data.first_proof = first_proof.map(Into::into);
        Ok(reply)
    }

    pub(super) async fn renewed(
        &self,
        session: RenewedSession,
    ) -> Result<Reply<SignedInReply<P::Fields>>, FlowError> {
        self.session(session, None).await
    }

    pub(super) async fn added(
        &self,
        added: FactorAdded,
    ) -> Result<Reply<Option<SignedInReply<P::Fields>>>, FlowError> {
        Ok(match added {
            FactorAdded::Raised(session) => self.renewed(session).await?.map(Some),
            FactorAdded::SignedIn(session) => self.signed_in(session).await?.map(Some),
            FactorAdded::Kept => Reply {
                data: None,
                cookies: HeaderMap::new(),
            },
        })
    }

    /// A new session, with its cookies. Gives [`SignedInReply`].
    pub async fn signed_in_reply(&self, result: Result<SignedIn, FlowError>) -> Response {
        match result {
            Ok(session) => self.send(self.signed_in(session).await),
            Err(error) => self.refuse(error),
        }
    }

    /// The same after a refresh or a raise.
    pub async fn renewed_reply(&self, result: Result<RenewedSession, FlowError>) -> Response {
        match result {
            Ok(session) => self.send(self.renewed(session).await),
            Err(error) => self.refuse(error),
        }
    }

    /// The one place a refresh token leaves the server.
    async fn session(
        &self,
        session: RenewedSession,
        auth_outcome: Option<super::super::AuthOutcome>,
    ) -> Result<Reply<SignedInReply<P::Fields>>, FlowError> {
        let of = SessionOf {
            account: session.account,
            session: session.session,
            roles: &session.roles,
            auth_outcome,
        };
        let fields = self.accounts().product().fields(&of).await;
        let fields = fields.map_err(FlowError::Unavailable)?;
        let mut cookies = HeaderMap::new();
        let mut refresh_token = None;
        if self.in_body {
            refresh_token = Some(session.tokens.refresh_token);
        } else {
            let left = session.refresh_token_expires_at - chrono::Utc::now();
            let seconds = u64::try_from(left.num_seconds()).unwrap_or_default();
            let mut config = self.cookies().clone().with_refresh_token_max_age(seconds);
            if session.device == DeviceKind::Shared {
                config = config.until_browser_closes();
            }
            set_auth_cookies(&mut cookies, &session.tokens.refresh_token, &config)
                .map_err(cookies_failed)?;
        }
        Ok(Reply {
            data: SignedInReply {
                access_token: session.tokens.access_token,
                access_token_expires_at: session.access_token_expires_at,
                refresh_token,
                refresh_token_expires_at: session.refresh_token_expires_at,
                session_id: session.session.into_inner(),
                user: super::AccountUser {
                    id: session.account.into_inner(),
                    email: session.email.address,
                    email_verified: session.email.verified,
                },
                roles: session.roles,
                auth_outcome,
                second_factor: session.second_factor.into(),
                first_proof: None,
                fields,
            },
            cookies,
        })
    }
}

/// A request with a live session's access token.
pub struct InSession<P> {
    pub(super) call: Call<P>,
    pub account: Uuid,
    pub session: Uuid,
}

impl<P> Deref for InSession<P> {
    type Target = Call<P>;

    fn deref(&self) -> &Call<P> {
        &self.call
    }
}

impl<S, P> FromRequestParts<S> for InSession<P>
where
    S: Send + Sync,
    AccountsHttp<P>: FromRef<S>,
    P: AccountProduct,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        let call = Call::<P>::from_request_parts(parts, state).await?;
        let token = extract_bearer(call.headers.get(AUTHORIZATION_HEADER))
            .ok()
            .flatten()
            .ok_or_else(|| call.refuse(refused("auth.unauthorized", "no_access_token")))?;
        let found = call.accounts().authenticate(&token).await;
        let found = found.map_err(|error| call.refuse(error))?;
        Ok(Self {
            account: found.account,
            session: found.session,
            call,
        })
    }
}

/// A JSON body. What is wrong with it is not said, because that could quote a secret.
pub struct JsonBody<T>(pub T);

fn unreadable(rejection: &JsonRejection) -> Response {
    let status = match rejection.status() {
        status @ (StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNSUPPORTED_MEDIA_TYPE) => status,
        _ => StatusCode::BAD_REQUEST,
    };
    let message = "The request could not be read.".to_string();
    envelope(status, "auth.validation_failed", message, "body_not_read")
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for JsonBody<T> {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Response> {
        let body = <Json<T> as FromRequest<S>>::from_request(request, state).await;
        body.map(|Json(body)| Self(body))
            .map_err(|rejection| unreadable(&rejection))
    }
}

/// `None` without a `Content-Type`.
impl<S: Send + Sync, T: DeserializeOwned> OptionalFromRequest<S> for JsonBody<T> {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Option<Self>, Response> {
        let body = <Json<T> as OptionalFromRequest<S>>::from_request(request, state).await;
        body.map(|body| body.map(|Json(body)| Self(body)))
            .map_err(|rejection| unreadable(&rejection))
    }
}
