//! A browser, and a client that is not one, in front of the handlers.

use std::net::SocketAddr;

use axum::extract::ConnectInfo;
use axum::http::StatusCode;
use axum::middleware::map_response;
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::{Extension, Router};
use serde_json::{json, Value};
use underlay_http::AuthCookieConfig;
use underlay_testing::{TestResponse, TestServer};

use super::http::*;
use super::passkey_tests::Device;
use super::*;

pub(super) const SHOP: &str = "https://acme.example";

pub(super) fn web<P: SignedInFields>(accounts: &Accounts<P>) -> AccountsHttp<P> {
    AccountsHttp::new(accounts.clone(), AuthCookieConfig::default()).unwrap()
}

pub(super) fn web_with<P: SignedInFields>(
    accounts: &Accounts<P>,
    cookies: AuthCookieConfig,
) -> AccountsHttp<P> {
    AccountsHttp::new(accounts.clone(), cookies).unwrap()
}

/// Requests come from this address, as the server tells it.
pub(super) fn from(router: Router, ip: &str) -> Router {
    let address = SocketAddr::new(ip.parse().unwrap(), 4000);
    router.layer(Extension(ConnectInfo(address)))
}

/// Every handler, at `/v1/auth/` and the name used here.
pub(super) fn every<P: SignedInFields>() -> Router<AccountsHttp<P>> {
    let routes = Router::new()
        .route("/csrf", get(csrf_token::<P>))
        .route("/entry", post(email_entry_start::<P>))
        .route("/entry/finish", post(email_entry_finish::<P>))
        .route("/login", post(password_sign_in::<P>))
        .route("/login/second", post(second_factor::<P>))
        .route("/login/email", post(second_factor_by_email::<P>))
        .route("/first/app", post(first_authenticator_start::<P>))
        .route("/first/app/finish", post(first_authenticator_finish::<P>))
        .route("/first/passkey", post(first_passkey_start::<P>))
        .route("/first/passkey/finish", post(first_passkey_finish::<P>))
        .route("/passkey", post(passkey_start::<P>))
        .route("/passkey/finish", post(passkey_finish::<P>))
        .route("/reset", post(reset_start::<P>))
        .route("/reset/verify", post(reset_verify::<P>))
        .route("/reset/finish", post(reset_finish::<P>))
        .route("/google", post(google_start::<P>))
        .route("/google/finish", post(google_finish::<P>))
        .route("/google/confirm", post(google_confirm::<P>))
        .route("/refresh", post(refresh::<P>))
        .route("/logout", post(sign_out::<P>));
    Router::new().nest("/v1/auth", routes.merge(in_session()))
}

/// Those that need an access token.
pub(super) fn in_session<P: SignedInFields>() -> Router<AccountsHttp<P>> {
    Router::new()
        .route("/logout-all", post(sign_out_everywhere::<P>))
        .route("/sessions", get(sessions::<P>))
        .route("/sessions/{id}", delete(end_session::<P>))
        .route("/methods", get(methods::<P>))
        .route("/verify", post(verify_email_start::<P>))
        .route("/verify/finish", post(verify_email_finish::<P>))
        .route("/code", post(request_code::<P>))
        .route("/prove/code", post(prove_by_code::<P>))
        .route("/prove/app", post(prove_by_authenticator::<P>))
        .route("/prove/password", post(prove_by_password::<P>))
        .route("/prove/passkey", post(prove_by_passkey_start::<P>))
        .route("/prove/passkey/finish", post(prove_by_passkey_finish::<P>))
        .route("/raise/app", post(raise_by_authenticator::<P>))
        .route("/raise/email", post(raise_by_email_start::<P>))
        .route("/raise/email/finish", post(raise_by_email_finish::<P>))
        .route("/raise/passkey", post(raise_by_passkey_start::<P>))
        .route("/raise/passkey/finish", post(raise_by_passkey_finish::<P>))
        .route("/app", post(authenticator_start::<P>))
        .route("/app/finish", post(authenticator_finish::<P>))
        .route("/app/remove", post(authenticator_remove::<P>))
        .route("/passkeys", post(passkey_add_start::<P>))
        .route("/passkeys/finish", post(passkey_add_finish::<P>))
        .route("/passkeys/{id}", put(passkey_rename::<P>))
        .route("/passkeys/{id}", delete(passkey_remove::<P>))
        .route("/password", post(password_set::<P>))
        .route("/password/change", post(password_change::<P>))
        .route("/email", post(email_change_start::<P>))
        .route("/email/finish", post(email_change_finish::<P>))
        .route("/google/add", post(google_add_start::<P>))
        .route("/google/add/finish", post(google_add_finish::<P>))
        .route("/google/remove", post(google_remove::<P>))
}

pub(super) struct Answer {
    pub status: StatusCode,
    /// `data` of a good reply, or `error` of a refusal.
    pub body: Value,
    pub text: String,
    pub response: TestResponse,
}

impl Answer {
    /// The status, and the refusal's code or `ok`.
    pub fn told(&self) -> (u16, &str) {
        (
            self.status.as_u16(),
            self.body["code"].as_str().unwrap_or("ok"),
        )
    }

    #[track_caller]
    pub fn ok(self) -> Value {
        assert!(self.status.is_success(), "{} {}", self.status, self.text);
        self.body
    }

    pub fn set_cookies(&self) -> Vec<&str> {
        self.response.header_values("set-cookie")
    }

    /// What it sets one cookie to, with its attributes.
    pub fn cookie(&self, name: &str) -> Option<&str> {
        let named = format!("{name}=");
        let mut set = self.set_cookies().into_iter();
        set.find(|cookie| cookie.starts_with(&named))
    }

    /// Every header, without the values of cookies.
    pub fn headers(&self) -> &str {
        self.response.header(ALL_HEADERS).unwrap()
    }
}

const ALL_HEADERS: &str = "x-all-headers";

/// The test server gives a header only by its name, so this lists them all in one more.
async fn list_headers(mut response: Response) -> Response {
    let headers = response.headers().iter();
    let mut all: Vec<_> = headers
        // The IDs of passkeys, real and made up, differ in length.
        .filter(|(name, _)| *name != "content-length")
        .map(|(name, value)| {
            let value = value.to_str().unwrap();
            if name != "set-cookie" {
                return format!("{name}: {value}");
            }
            let (cookie, rest) = value.split_once('=').unwrap();
            let attributes = rest.split_once(';').map(|(_, attributes)| attributes);
            format!("{name}: {cookie} {attributes:?}")
        })
        .collect();
    all.sort_unstable();
    let all = all.join(" | ").parse().unwrap();
    response.headers_mut().insert(ALL_HEADERS, all);
    response
}

/// Keeps cookies and an access token as a browser and its page do. As a client that is no
/// browser it asks for the refresh token in the body.
pub(super) struct Client {
    server: TestServer,
    pub cookies: Vec<(String, String)>,
    pub access: Option<String>,
    /// Sent with every request.
    pub headers: Vec<(&'static str, String)>,
}

impl Client {
    pub fn browser(router: Router) -> Self {
        Self {
            server: TestServer::new(router.layer(map_response(list_headers))),
            cookies: Vec::new(),
            access: None,
            headers: vec![
                ("origin", SHOP.to_string()),
                ("sec-fetch-site", "same-site".to_string()),
                ("user-agent", "Acme/1".to_string()),
            ],
        }
    }

    pub fn native(router: Router) -> Self {
        Self {
            headers: vec![
                ("x-auth-token-mode", "body".to_string()),
                ("user-agent", "Acme/1".to_string()),
            ],
            ..Self::browser(router)
        }
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        let mut cookies = self.cookies.iter();
        cookies.find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub async fn post(&mut self, path: &str, body: Value) -> Answer {
        self.send("POST", path, Some(body)).await
    }

    pub async fn get(&mut self, path: &str) -> Answer {
        self.send("GET", path, None).await
    }

    pub async fn send(&mut self, method: &str, path: &str, body: Option<Value>) -> Answer {
        let path = format!("/v1/auth{path}");
        let mut request = match method {
            "GET" => self.server.get(&path),
            "PUT" => self.server.put(&path),
            "DELETE" => self.server.delete(&path),
            _ => self.server.post(&path),
        };
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        if let Some(access) = &self.access {
            request = request.bearer_token(access);
        }
        if !self.cookies.is_empty() {
            let pairs = self.cookies.iter().map(|(n, v)| format!("{n}={v}"));
            request = request.header("cookie", &pairs.collect::<Vec<_>>().join("; "));
        }
        if let Some(csrf) = self.cookie("csrf_token") {
            request = request.header("x-csrf-token", csrf);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await;
        let text = response.text();
        let whole: Value = serde_json::from_str(&text).unwrap_or_default();
        let answer = Answer {
            status: response.status(),
            body: whole
                .get("data")
                .or(whole.get("error"))
                .cloned()
                .unwrap_or_default(),
            text,
            response,
        };
        if answer.status != StatusCode::NOT_FOUND && answer.status != StatusCode::METHOD_NOT_ALLOWED
        {
            let private = answer.response.header("cache-control");
            assert_eq!(private, Some("no-store"), "{path}");
        }
        self.keep(&answer);
        answer
    }

    fn keep(&mut self, answer: &Answer) {
        for cookie in answer.set_cookies() {
            let (name, rest) = cookie.split_once('=').unwrap();
            let value = rest.split(';').next().unwrap();
            self.cookies.retain(|(known, _)| known != name);
            if !cookie.contains("Max-Age=0") {
                self.cookies.push((name.to_string(), value.to_string()));
            }
        }
        let session = answer.body.get("session").unwrap_or(&answer.body);
        if let Some(access) = session["access_token"].as_str() {
            self.access = Some(access.to_string());
        }
    }

    /// Ask for a code at an address, type it in and answer Acme's questions.
    pub async fn enter(
        &mut self,
        accounts: &Accounts<impl AccountProduct>,
        mail: &super::code_tests::Mailbox,
        address: &str,
    ) -> Answer {
        let started = self.post("/entry", json!({ "email": address })).await.ok();
        accounts.finish_sending().await;
        let finish = json!({ "attempt_id": started["attempt_id"], "code": mail.code(address),
                             "answers": {} });
        self.post("/entry/finish", finish).await
    }

    /// A device answers a challenge from `path`, and `more` is sent with it.
    pub async fn use_passkey(
        &mut self,
        device: &mut Device,
        path: &str,
        more: Value,
        ask: Value,
    ) -> Answer {
        let asked = self.post(path, ask).await.ok();
        let challenge = PasskeyChallenge {
            challenge_id: id(&asked["challenge_id"]),
            options: serde_json::from_value(asked["options"].clone()).unwrap(),
            expires_at: chrono::Utc::now(),
        };
        let credential = device.answer(&challenge, SHOP);
        let mut finish = json!({ "challenge_id": asked["challenge_id"], "credential": credential });
        for (name, value) in more.as_object().unwrap() {
            finish[name] = value.clone();
        }
        self.post(&format!("{path}/finish"), finish).await
    }

    /// A device makes a passkey for a creation from `path`.
    pub async fn make_passkey(&mut self, device: &mut Device, path: &str, ask: Value) -> Answer {
        let asked = self.post(path, ask).await.ok();
        let creation = PasskeyCreation {
            challenge_id: id(&asked["challenge_id"]),
            options: serde_json::from_value(asked["options"].clone()).unwrap(),
            expires_at: chrono::Utc::now(),
        };
        let credential = device.create(&creation, SHOP);
        let finish = json!({ "challenge_id": asked["challenge_id"], "credential": credential,
                             "name": "Blue key" });
        self.post(&format!("{path}/finish"), finish).await
    }
}

pub(super) fn id(value: &Value) -> underlay_core::Uuid {
    value.as_str().expect("an ID").parse().unwrap()
}
