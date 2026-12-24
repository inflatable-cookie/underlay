//! A scripted Google, for tests only. It holds no real account, calls nothing at
//! Google, and points a [`GoogleOAuthService`] at a port on this machine.
//!
//! Use it from an app's tests to try signing in and linking through your own
//! routes. It still checks the client, the secret, the redirect and the PKCE
//! verifier, and each code works once, as Google's does. It does not replace a
//! try with real Google accounts before release.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use underlay_core::Uuid;

use crate::accounts::GoogleCallback;
use crate::oauth::{GoogleOAuthConfig, GoogleOAuthService};

#[cfg(test)]
use crate::accounts::GoogleStart;

/// The app's client ID for the scripted Google.
pub(crate) const CLIENT_ID: &str = "acme";
/// The app's client secret for the scripted Google.
pub(crate) const CLIENT_SECRET: &str = "acme-google-client-secret";

/// Someone at the scripted Google, with the profile Google sends back.
#[derive(Clone)]
pub struct GooglePerson {
    profile: Value,
}

impl GooglePerson {
    #[cfg(test)]
    pub(crate) fn from_profile(profile: Value) -> Self {
        Self { profile }
    }
}

impl fmt::Debug for GooglePerson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GooglePerson").finish_non_exhaustive()
    }
}

/// A person with a Gmail address. Google marks it verified and speaks for it.
pub fn gmail(id: &str, address: &str) -> GooglePerson {
    GooglePerson {
        profile: json!({
            "sub": id,
            "email": address,
            "email_verified": true,
            "name": "Robin Acme",
            "picture": "https://pictures.example/robin-face",
        }),
    }
}

/// A person hosted by a Workspace domain. Google marks the address verified and
/// returns the domain after `@` as their hosted domain, so it speaks for it.
pub fn workspace(id: &str, address: &str) -> GooglePerson {
    let domain = address
        .split_once('@')
        .map_or(address, |(_, domain)| domain);
    GooglePerson {
        profile: json!({
            "sub": id,
            "email": address,
            "email_verified": true,
            "hd": domain,
            "name": "Robin Acme",
            "picture": "https://pictures.example/robin-face",
        }),
    }
}

/// An address Google verified but does not speak for. Signing in or up with it
/// sends an emailed code first, unless the route needs no address.
pub fn elsewhere(id: &str, address: &str) -> GooglePerson {
    GooglePerson {
        profile: json!({
            "sub": id,
            "email": address,
            "email_verified": true,
            "name": "Robin Acme",
        }),
    }
}

/// What the browser brings back from the scripted Google: the state, and either a
/// code or Google's `error`.
#[derive(Clone)]
pub struct GoogleAnswer {
    pub state: String,
    pub code: Option<String>,
    pub error: Option<String>,
}

impl fmt::Debug for GoogleAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAnswer").finish_non_exhaustive()
    }
}

impl GoogleAnswer {
    /// The callback the app passes on, with the cookie from the start that sent the
    /// browser to Google.
    pub fn callback<'a>(&'a self, cookie: Option<&'a str>) -> GoogleCallback<'a> {
        GoogleCallback {
            cookie,
            state: &self.state,
            code: self.code.as_deref(),
            error: self.error.as_deref(),
        }
    }
}

/// What the connection tasks hold. It has no server handle, so dropping the
/// last [`ScriptedGoogle`] stops the listener.
#[derive(Clone)]
struct Answerer {
    redirect: String,
    codes: Arc<Mutex<HashMap<String, (String, Value)>>>,
    says: Arc<Mutex<HashMap<&'static str, (u16, String)>>>,
    held: Arc<Mutex<Option<&'static str>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

/// A loopback server that answers like Google's token and userinfo endpoints.
///
/// Stops when dropped.
#[derive(Clone)]
pub struct ScriptedGoogle {
    pub(crate) url: String,
    /// Where it sends people back to.
    pub(crate) redirect: String,
    /// By code: the challenge it was given for, and who agreed.
    codes: Arc<Mutex<HashMap<String, (String, Value)>>>,
    /// What it says instead, by path.
    pub(crate) says: Arc<Mutex<HashMap<&'static str, (u16, String)>>>,
    /// It does not answer here until this is cleared.
    pub(crate) held: Arc<Mutex<Option<&'static str>>>,
    /// The paths asked for.
    pub(crate) asked: Arc<Mutex<Vec<String>>>,
    server: Arc<Server>,
}

struct Server(Mutex<Option<JoinHandle<()>>>);

impl Server {
    fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn keep(&self, handle: JoinHandle<()>) {
        *self.0.lock().unwrap() = Some(handle);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(handle) = self.0.lock().unwrap().take() {
            handle.abort();
        }
    }
}

impl ScriptedGoogle {
    /// Start one on a loopback port. `redirect` is the address the app sends people
    /// back to; it must be the one configured in the app's Google client.
    ///
    /// # Panics
    ///
    /// Panics if no loopback port can be opened.
    pub async fn start(redirect: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("open a local port");
        let google = Self {
            url: format!("http://{}", listener.local_addr().expect("a bound port")),
            redirect: redirect.to_string(),
            codes: Arc::default(),
            says: Arc::default(),
            held: Arc::default(),
            asked: Arc::default(),
            server: Arc::new(Server::new()),
        };
        let answering = Answerer {
            redirect: google.redirect.clone(),
            codes: Arc::clone(&google.codes),
            says: Arc::clone(&google.says),
            held: Arc::clone(&google.held),
            asked: Arc::clone(&google.asked),
        };
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let answering = answering.clone();
                tokio::spawn(async move { answering.answer(stream).await });
            }
        });
        google.server.keep(handle);
        google
    }

    /// A Google client that asks this scripted Google instead of Google.
    pub fn service(&self) -> GoogleOAuthService {
        let config = GoogleOAuthConfig::new(CLIENT_ID, CLIENT_SECRET, &self.redirect);
        GoogleOAuthService::new(config)
            .expect("the scripted Google's configuration is valid")
            .asking(&self.url, Duration::from_millis(900))
    }

    /// The person agrees, and Google sends their browser back with a code for this
    /// authorization URL. Give it the URL text from a start or a route's reply.
    ///
    /// # Panics
    ///
    /// Panics if the URL is not one this scripted Google would have accepted.
    pub fn agree(&self, authorization_url: &str, person: &GooglePerson) -> GoogleAnswer {
        let asked = self.authorization_params(authorization_url);
        let code = format!("code/{}", Uuid::new_v7());
        let agreed = (asked["code_challenge"].clone(), person.profile.clone());
        self.codes.lock().unwrap().insert(code.clone(), agreed);
        GoogleAnswer {
            state: asked["state"].clone(),
            code: Some(code),
            error: None,
        }
    }

    /// The person says no, and Google sends their browser back with `access_denied`.
    ///
    /// # Panics
    ///
    /// Panics if the URL is not one this scripted Google would have accepted.
    pub fn deny(&self, authorization_url: &str) -> GoogleAnswer {
        let asked = self.authorization_params(authorization_url);
        GoogleAnswer {
            state: asked["state"].clone(),
            code: None,
            error: Some("access_denied".to_string()),
        }
    }

    fn authorization_params(&self, authorization_url: &str) -> HashMap<String, String> {
        let url = url::Url::parse(authorization_url).expect("an authorization URL");
        let asked: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(url.host_str(), Some("accounts.google.com"));
        assert_eq!(asked["code_challenge_method"], "S256");
        assert_eq!(asked["redirect_uri"], self.redirect);
        assert!(!asked.contains_key("access_type"));
        asked
    }

    /// Make the token call fail.
    pub fn fail_tokens(&self) {
        self.says
            .lock()
            .unwrap()
            .insert("/token", (400, r#"{"error":"invalid_grant"}"#.to_string()));
    }

    /// Make the profile call fail.
    pub fn fail_profile(&self) {
        self.says
            .lock()
            .unwrap()
            .insert("/userinfo", (500, "{}".to_string()));
    }

    /// Answer normally again after [`fail_tokens`](Self::fail_tokens) or
    /// [`fail_profile`](Self::fail_profile).
    pub fn stop_failing(&self) {
        self.says.lock().unwrap().clear();
    }

    #[cfg(test)]
    pub(crate) fn hold(&self, path: &'static str) {
        self.asked.lock().unwrap().clear();
        *self.held.lock().unwrap() = Some(path);
    }

    #[cfg(test)]
    pub(crate) fn let_go(&self) {
        *self.held.lock().unwrap() = None;
    }

    #[cfg(test)]
    pub(crate) async fn asked_for(&self, path: &'static str) {
        while !self.asked.lock().unwrap().iter().any(|asked| asked == path) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Agree with a start's whole reply, for our own tests.
    #[cfg(test)]
    pub(crate) fn agree_start(&self, start: &GoogleStart, person: &GooglePerson) -> Back {
        let answer = self.agree(&start.authorization_url, person);
        Back {
            cookie: Some(start.cookie.expose().to_string()),
            state: answer.state,
            code: answer.code,
            error: answer.error,
        }
    }
}

impl Answerer {
    async fn answer(&self, mut stream: TcpStream) {
        let mut request = Vec::new();
        let (head, body) = loop {
            let mut chunk = [0; 4096];
            let read = stream.read(&mut chunk).await.unwrap_or_default();
            if read == 0 {
                return;
            }
            request.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&request).to_string();
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                let named = name.eq_ignore_ascii_case("content-length");
                named.then(|| value.trim().parse::<usize>().unwrap())
            });
            if body.len() >= length.unwrap_or_default() {
                break (head.to_string(), body.to_string());
            }
        };
        let path = head.split(' ').nth(1).unwrap().to_string();
        self.asked.lock().unwrap().push(path.clone());
        while self.held.lock().unwrap().is_some_and(|held| held == path) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let said = self.says.lock().unwrap().get(path.as_str()).cloned();
        let (status, reply) = said.unwrap_or_else(|| match path.as_str() {
            "/token" => self.token(&body),
            _ => self.profile(&head),
        });
        let reply = format!(
            "HTTP/1.1 {status} Said\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len()
        );
        // The one who asked may have given up.
        let _ = stream.write_all(reply.as_bytes()).await;
    }

    fn token(&self, body: &str) -> (u16, String) {
        let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let refused = (400, r#"{"error":"invalid_grant"}"#.to_string());
        if form.get("client_id").map(String::as_str) != Some(CLIENT_ID)
            || form.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET)
        {
            return refused;
        }
        if form.get("redirect_uri").map(String::as_str) != Some(self.redirect.as_str())
            || form.get("grant_type").map(String::as_str) != Some("authorization_code")
        {
            return refused;
        }
        let code = form.get("code").map_or("", String::as_str);
        let mut codes = self.codes.lock().unwrap();
        let Some((challenge, profile)) = codes.remove(code) else {
            return refused;
        };
        let verifier = form.get("code_verifier").map_or("", String::as_str);
        let hashed = Sha256::digest(verifier.as_bytes());
        if URL_SAFE_NO_PAD.encode(hashed) != challenge {
            return refused;
        }
        let token = format!("token-of-{code}");
        codes.insert(token.clone(), (String::new(), profile));
        let reply = json!({ "access_token": token, "expires_in": 3599, "token_type": "Bearer",
                            "id_token": "id-token-of-google", "refresh_token": "refresh-of-google" });
        (200, reply.to_string())
    }

    fn profile(&self, head: &str) -> (u16, String) {
        let token = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("authorization")
                    .then(|| value.trim().strip_prefix("Bearer "))
                    .flatten()
            })
            .unwrap_or_default();
        match self.codes.lock().unwrap().remove(token) {
            Some((_, profile)) => (200, profile.to_string()),
            None => (401, "{}".to_string()),
        }
    }
}

/// What the browser brings back, with the cookie from the start, for our own tests.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct Back {
    pub cookie: Option<String>,
    pub state: String,
    pub code: Option<String>,
    pub error: Option<String>,
}

#[cfg(test)]
impl Back {
    pub(crate) fn callback(&self) -> GoogleCallback<'_> {
        GoogleCallback {
            cookie: self.cookie.as_deref(),
            state: &self.state,
            code: self.code.as_deref(),
            error: self.error.as_deref(),
        }
    }
}
