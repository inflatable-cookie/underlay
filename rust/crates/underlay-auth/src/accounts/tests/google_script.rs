//! A scripted Google. It gives a code for one authorization URL, and checks what comes
//! back for it as the real one does: the client, the redirect and the PKCE verifier, once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use underlay_core::Uuid;

use super::code_tests::{me, Mailbox};
use super::email_entry_tests::{whole, KEY};
use super::session_tests::*;
use super::*;
use crate::oauth::{GoogleOAuthConfig, GoogleOAuthService};
use crate::SecretCipher;

pub(super) const CLIENT_SECRET: &str = "acme-google-client-secret";
const REDIRECT: &str = "https://acme.example/google";

#[derive(Clone)]
pub(super) struct Google {
    pub url: String,
    /// Where it sends people back to.
    pub redirect: String,
    /// By code: the challenge it was given for, and who agreed.
    codes: Arc<Mutex<HashMap<String, (String, Value)>>>,
    /// What it says instead, by path.
    pub says: Arc<Mutex<HashMap<&'static str, (u16, String)>>>,
    /// It does not answer here until this is cleared.
    pub held: Arc<Mutex<Option<&'static str>>>,
    /// The paths asked for.
    pub asked: Arc<Mutex<Vec<String>>>,
}

/// What the browser brings back.
#[derive(Clone)]
pub(super) struct Back {
    pub cookie: Option<String>,
    pub state: String,
    pub code: Option<String>,
    pub error: Option<String>,
}

impl Back {
    pub fn callback(&self) -> GoogleCallback<'_> {
        GoogleCallback {
            cookie: self.cookie.as_deref(),
            state: &self.state,
            code: self.code.as_deref(),
            error: self.error.as_deref(),
        }
    }
}

/// Someone at Google, whose address it hosts.
pub(super) fn gmail(id: &str, address: &str) -> Value {
    json!({ "sub": id, "email": address, "email_verified": true, "hd": "acme.example",
            "name": "Robin Acme", "picture": "https://pictures.example/robin-face" })
}

/// Someone whose address Google verified once and does not host.
pub(super) fn elsewhere(id: &str, address: &str) -> Value {
    json!({ "sub": id, "email": address, "email_verified": true, "name": "Robin Acme" })
}

impl Google {
    pub async fn new() -> Self {
        Self::sending_back_to(REDIRECT).await
    }

    pub async fn sending_back_to(redirect: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let google = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            redirect: redirect.to_string(),
            codes: Arc::default(),
            says: Arc::default(),
            held: Arc::default(),
            asked: Arc::default(),
        };
        let serving = google.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let google = serving.clone();
                tokio::spawn(async move { google.answer(stream).await });
            }
        });
        google
    }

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
        if form["client_id"] != "acme" || form["client_secret"] != CLIENT_SECRET {
            return refused;
        }
        if form["redirect_uri"] != self.redirect || form["grant_type"] != "authorization_code" {
            return refused;
        }
        let mut codes = self.codes.lock().unwrap();
        let Some((challenge, profile)) = codes.remove(&form["code"]) else {
            return refused;
        };
        let hashed = Sha256::digest(form["code_verifier"].as_bytes());
        if URL_SAFE_NO_PAD.encode(hashed) != challenge {
            return refused;
        }
        let token = format!("token-of-{}", form["code"]);
        codes.insert(token.clone(), (String::new(), profile));
        let reply = json!({ "access_token": token, "expires_in": 3599, "token_type": "Bearer",
                            "id_token": "id-token-of-google", "refresh_token": "refresh-of-google" });
        (200, reply.to_string())
    }

    fn profile(&self, head: &str) -> (u16, String) {
        let token = head
            .lines()
            .find_map(|line| line.strip_prefix("authorization: Bearer "))
            .unwrap_or_default();
        match self.codes.lock().unwrap().remove(token) {
            Some((_, profile)) => (200, profile.to_string()),
            None => (401, "{}".to_string()),
        }
    }

    /// Wait until this has been asked for.
    pub async fn asked_for(&self, path: &'static str) {
        while !self.asked.lock().unwrap().iter().any(|asked| asked == path) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Stop answering here.
    pub fn hold(&self, path: &'static str) {
        self.asked.lock().unwrap().clear();
        *self.held.lock().unwrap() = Some(path);
    }

    pub fn let_go(&self) {
        *self.held.lock().unwrap() = None;
    }

    /// Let these flows use it.
    pub fn serves(&self, accounts: Accounts<Acme>) -> Accounts<Acme> {
        let config = GoogleOAuthConfig::new("acme", CLIENT_SECRET, &self.redirect);
        let service = GoogleOAuthService::new(config).unwrap();
        let cipher = SecretCipher::from_key_string("KEY", KEY).unwrap();
        accounts.with_google(
            service.asking(&self.url, Duration::from_millis(900)),
            cipher,
        )
    }

    /// The person agrees, and Google sends their browser back.
    pub fn agree(&self, start: &GoogleStart, who: &Value) -> Back {
        let url = url::Url::parse(&start.authorization_url).unwrap();
        let asked: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(url.host_str(), Some("accounts.google.com"));
        assert_eq!(asked["code_challenge_method"], "S256");
        assert_eq!(asked["redirect_uri"], self.redirect);
        assert!(!asked.contains_key("access_type"));
        let code = format!("code/{}", Uuid::new_v7());
        let agreed = (asked["code_challenge"].clone(), who.clone());
        self.codes.lock().unwrap().insert(code.clone(), agreed);
        Back {
            cookie: Some(start.cookie.expose().to_string()),
            state: asked["state"].clone(),
            code: Some(code),
            error: None,
        }
    }

    /// Start in a browser of its own, and agree.
    pub async fn visit(&self, accounts: &Accounts<Acme>, who: &Value) -> Back {
        let start = accounts.google_start(me(), None).await;
        self.agree(&start.unwrap(), who)
    }

    /// The whole way through, for someone who answers Acme's questions.
    pub async fn sign_in(
        &self,
        accounts: &Accounts<Acme>,
        who: &Value,
    ) -> Result<SignIn, FlowError> {
        finish(accounts, &self.visit(accounts, who).await).await
    }
}

pub(super) async fn finish(accounts: &Accounts<Acme>, back: &Back) -> Result<SignIn, FlowError> {
    let answers = Answers::default();
    accounts
        .google_finish(me(), &back.callback(), Some(&answers))
        .await
}

/// The flows with a mailbox, an authenticator key and Google.
pub(super) async fn with_google(world: &World) -> (Accounts<Acme>, Mailbox, Google) {
    let google = Google::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    (google.serves(accounts), mail, google)
}
