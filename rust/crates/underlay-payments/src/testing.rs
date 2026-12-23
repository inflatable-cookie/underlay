//! A scripted Stripe and a signer. For tests only: it holds no real account,
//! and nothing here calls Stripe.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::Utc;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use underlay_core::secret::HmacSecret;
use uuid::Uuid;

use crate::settings::{AccountMustBe, AccountName, AccountSettings};

/// Signs events the way Stripe does.
#[derive(Debug, Clone)]
pub struct EventSigner(HmacSecret);

impl EventSigner {
    pub fn new(secret: &str) -> Self {
        Self(HmacSecret::new(secret))
    }

    /// A `Stripe-Signature` header for this body, signed now.
    pub fn sign(&self, body: &[u8]) -> String {
        self.sign_at(body, Utc::now().timestamp())
    }

    /// The same, signed at another time, in seconds.
    pub fn sign_at(&self, body: &[u8], time: i64) -> String {
        let signature = self.0.sign(&[time.to_string().as_bytes(), b".", body]);
        let hex: String = signature.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("t={time},v1={hex}")
    }
}

/// What the scripted Stripe does with one path.
#[derive(Debug, Clone)]
pub(crate) enum Play {
    Reply(u16, String),
    /// Read the request and never answer.
    #[cfg_attr(not(test), expect(dead_code, reason = "only our own tests need it"))]
    Silence,
    /// Read the request and drop the connection.
    #[cfg_attr(not(test), expect(dead_code, reason = "only our own tests need it"))]
    Cut,
}

#[derive(Debug)]
struct Script {
    account_id: String,
    api_keys: Vec<String>,
    live: bool,
    events: HashMap<String, Value>,
    plays: HashMap<String, Play>,
    down: bool,
    seen: Vec<String>,
}

/// One Stripe account on a local port. It always says it is a test account, so
/// it cannot stand in for a live one.
///
/// Stops when dropped.
#[derive(Debug)]
pub struct ScriptedStripe {
    origin: String,
    signing_secret: String,
    script: Arc<Mutex<Script>>,
    server: JoinHandle<()>,
}

impl ScriptedStripe {
    /// Start one with a new account, key and signing secret.
    ///
    /// # Panics
    ///
    /// Panics if no local port can be opened.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("open a local port");
        let port = listener.local_addr().expect("a bound port").port();
        let id = Uuid::now_v7().simple().to_string();
        let script = Arc::new(Mutex::new(Script {
            account_id: format!("acct_{id}"),
            api_keys: vec![format!("scripted_key_{id}")],
            live: false,
            events: HashMap::new(),
            plays: HashMap::new(),
            down: false,
            seen: Vec::new(),
        }));
        let shared = script.clone();
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(answer(socket, shared.clone()));
            }
        });
        Self {
            origin: format!("http://127.0.0.1:{port}"),
            signing_secret: format!("scripted_signing_secret_{id}"),
            script,
            server,
        }
    }

    /// Answer as a live account. Not public: a product must never need it.
    #[cfg(test)]
    pub(crate) fn go_live(&self) {
        locked(&self.script).live = true;
    }

    /// Do this for one path, whatever the key.
    #[cfg(test)]
    pub(crate) fn play(&self, path: &str, play: Play) {
        locked(&self.script).plays.insert(path.to_owned(), play);
    }

    /// Give the account another key.
    #[cfg(test)]
    pub(crate) fn add_key(&self, key: &str) {
        locked(&self.script).api_keys.push(key.to_owned());
    }

    /// Settings for this account, which must be a test one.
    pub fn settings(&self, name: AccountName) -> AccountSettings {
        let key = locked(&self.script).api_keys[0].clone();
        self.settings_with(name, AccountMustBe::Test, &key, &[&self.signing_secret])
    }

    pub(crate) fn settings_with(
        &self,
        name: AccountName,
        must_be: AccountMustBe,
        key: &str,
        secrets: &[&str],
    ) -> AccountSettings {
        let mut settings = AccountSettings::new(name, must_be, key, secrets);
        settings.origin = self.origin.clone();
        settings
    }

    /// Stripe's ID for the account.
    pub fn account_id(&self) -> String {
        locked(&self.script).account_id.clone()
    }

    pub fn signing_secret(&self) -> &str {
        &self.signing_secret
    }

    pub fn signer(&self) -> EventSigner {
        EventSigner::new(&self.signing_secret)
    }

    /// Make an event that Stripe has, and return its body.
    ///
    /// `object` is the event's `data.object`.
    pub fn make_event(&self, kind: &str, object: Value) -> Vec<u8> {
        let id = format!("evt_{}", Uuid::now_v7().simple());
        let event = json!({
            "id": id, "object": "event", "type": kind, "created": Utc::now().timestamp(),
            "livemode": locked(&self.script).live, "data": { "object": object },
        });
        self.add_event(event)
    }

    /// Add a recorded event, and return its body.
    ///
    /// # Panics
    ///
    /// Panics if the event has no ID.
    pub fn add_event(&self, event: Value) -> Vec<u8> {
        let id = event["id"].as_str().expect("an event ID").to_owned();
        let body = event.to_string().into_bytes();
        locked(&self.script).events.insert(id, event);
        body
    }

    /// Answer everything with a server error, or go back to answering.
    pub fn set_down(&self, down: bool) {
        locked(&self.script).down = down;
    }

    /// The paths asked for so far.
    pub fn seen(&self) -> Vec<String> {
        locked(&self.script).seen.clone()
    }
}

impl Drop for ScriptedStripe {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn locked(script: &Mutex<Script>) -> MutexGuard<'_, Script> {
    script.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn answer(mut socket: TcpStream, script: Arc<Mutex<Script>>) {
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    while !request.windows(4).any(|part| part == b"\r\n\r\n") {
        match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
    let play = locked(&script).play(&String::from_utf8_lossy(&request));
    let (status, body) = match play {
        Play::Reply(status, body) => (status, body),
        Play::Silence => {
            tokio::time::sleep(Duration::from_secs(60)).await;
            return;
        }
        Play::Cut => return,
    };
    let reply = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    // The caller may have gone. That is its business.
    if socket.write_all(reply.as_bytes()).await.is_ok() {
        drop(socket.shutdown().await);
    }
}

impl Script {
    fn play(&mut self, request: &str) -> Play {
        let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
        self.seen.push(path.clone());
        if self.down {
            return Play::Reply(503, "{}".into());
        }
        if let Some(play) = self.plays.get(&path) {
            return play.clone();
        }
        let key = request.lines().find_map(|line| {
            let (name, value) = line.split_once(": ")?;
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.trim_start_matches("Bearer ").trim())
        });
        if !key.is_some_and(|key| self.api_keys.iter().any(|known| known == key)) {
            return Play::Reply(401, error("Invalid API key"));
        }
        let reply = match path.as_str() {
            "/v1/account" => json!({
                "id": self.account_id, "object": "account", "email": "owner@example.com",
            }),
            "/v1/balance" => json!({ "object": "balance", "available": [], "livemode": self.live }),
            _ => {
                let event = path
                    .strip_prefix("/v1/events/")
                    .and_then(|id| self.events.get(id));
                match event {
                    Some(event) => event.clone(),
                    None => return Play::Reply(404, error("No such object")),
                }
            }
        };
        Play::Reply(200, reply.to_string())
    }
}

fn error(message: &str) -> String {
    json!({ "error": { "type": "invalid_request_error", "message": message } }).to_string()
}
