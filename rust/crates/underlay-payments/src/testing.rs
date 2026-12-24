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
    /// Oldest first.
    objects: Vec<Value>,
    page: usize,
    plays: HashMap<String, Play>,
    down: bool,
    seen: Vec<String>,
    /// Replies to keep back once each, worked out when they were asked for.
    #[cfg(test)]
    held: HashMap<String, Arc<tokio::sync::Notify>>,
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
            objects: Vec::new(),
            page: 100,
            plays: HashMap::new(),
            down: false,
            seen: Vec::new(),
            #[cfg(test)]
            held: HashMap::new(),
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

    /// Go back to answering it.
    #[cfg(test)]
    pub(crate) fn allow(&self, path: &str) {
        locked(&self.script).plays.remove(path);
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

    /// Add an object, such as a checkout session or a refund, or replace the one
    /// with its ID. Give it whole, as Stripe would return it with
    /// `latest_charge` and `amount_paid_off_stripe` asked for. A deleted invoice
    /// is one with `"deleted": true`. Give an invoice all its lines, and a
    /// subscription all its items.
    ///
    /// # Panics
    ///
    /// Panics if it has no ID, or is of a kind that payments never read.
    pub fn put(&self, object: Value) {
        assert!(object["id"].is_string(), "an object needs an ID");
        let kind = object["object"].as_str().unwrap_or_default();
        assert!(
            COLLECTIONS.iter().any(|(_, known)| *known == kind),
            "{kind:?} is not an object that payments read"
        );
        let mut script = locked(&self.script);
        let mut objects = script.objects.iter_mut();
        match objects.find(|known| known["id"] == object["id"]) {
            Some(known) => *known = object,
            None => script.objects.push(object),
        }
    }

    /// Keep back the next answer to a path that starts like this until told to
    /// let go. It says what was true when it was asked.
    #[cfg(test)]
    pub(crate) fn hold(&self, path: &str) -> Arc<tokio::sync::Notify> {
        let let_go = Arc::new(tokio::sync::Notify::new());
        let mut script = locked(&self.script);
        script.held.insert(path.to_owned(), let_go.clone());
        let_go
    }

    /// Wait until a held answer has been asked for.
    #[cfg(test)]
    pub(crate) async fn until_held(&self) {
        while !locked(&self.script).held.is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Everything put here, by ID.
    #[cfg(all(test, feature = "subscriptions"))]
    pub(crate) fn objects(&self) -> HashMap<String, Value> {
        let script = locked(&self.script);
        let objects = script.objects.iter();
        objects
            .filter_map(|object| Some((object["id"].as_str()?.to_owned(), object.clone())))
            .collect()
    }

    /// Put at most this many in each page of a list.
    #[cfg(test)]
    pub(crate) fn set_page(&self, page: usize) {
        locked(&self.script).page = page;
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
    let request = String::from_utf8_lossy(&request);
    let play = locked(&script).play(&request);
    #[cfg(test)]
    {
        let path = request.split(' ').nth(1).unwrap_or_default();
        let held = {
            let held = &mut locked(&script).held;
            let known = held.keys().find(|known| path.starts_with(*known)).cloned();
            known.and_then(|known| held.remove(&known))
        };
        if let Some(let_go) = held {
            let_go.notified().await;
        }
    }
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
                match event.cloned().or_else(|| self.read(&path)) {
                    Some(found) => found,
                    None => return Play::Reply(404, error("No such object")),
                }
            }
        };
        Play::Reply(200, reply.to_string())
    }
}

/// Where each kind of object is.
const COLLECTIONS: [(&str, &str); 9] = [
    ("/v1/checkout/sessions", "checkout.session"),
    ("/v1/payment_intents", "payment_intent"),
    ("/v1/charges", "charge"),
    ("/v1/invoices", "invoice"),
    ("/v1/invoice_payments", "invoice_payment"),
    ("/v1/credit_notes", "credit_note"),
    ("/v1/refunds", "refund"),
    ("/v1/disputes", "dispute"),
    ("/v1/subscriptions", "subscription"),
];

impl Script {
    /// One object, or one page of a list.
    fn read(&self, path: &str) -> Option<Value> {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let filters: Vec<(&str, &str)> = query
            .split('&')
            .filter_map(|filter| filter.split_once('='))
            .collect();
        let after = filters.iter().find(|(name, _)| *name == "starting_after");
        let after = after.map(|(_, after)| *after);
        let is_between = |object: &Value| {
            let made = object["created"].as_i64();
            filters.iter().all(|(name, value)| {
                let value: Option<i64> = value.parse().ok();
                match *name {
                    "created[gte]" => made >= value,
                    "created[lte]" => made <= value,
                    _ => true,
                }
            })
        };
        if path == "/v1/events" {
            let kinds: Vec<&str> = (filters.iter())
                .filter(|(name, _)| *name == "types[]")
                .map(|(_, kind)| *kind)
                .collect();
            assert!(kinds.len() <= 20, "Stripe takes 20 kinds at most");
            let mut events: Vec<&Value> = (self.events.values())
                .filter(|event| kinds.iter().any(|kind| event["type"] == *kind))
                .filter(|event| is_between(event))
                .collect();
            events.sort_by_key(|event| {
                std::cmp::Reverse((event["created"].as_i64(), event["id"].to_string()))
            });
            return Some(self.list(&events, after));
        }
        // Lists that Stripe keeps inside another object.
        let whole = |id: &str| self.objects.iter().find(|object| object["id"] == id);
        if let Some(invoice) = path
            .strip_prefix("/v1/invoices/")
            .and_then(|path| path.strip_suffix("/lines"))
        {
            let lines = whole(invoice)?["lines"]["data"].as_array()?;
            return Some(self.list(&lines.iter().collect::<Vec<_>>(), after));
        }
        if path == "/v1/subscription_items" {
            let (_, of) = filters.iter().find(|(name, _)| *name == "subscription")?;
            let items = whole(of)?["items"]["data"].as_array()?;
            return Some(self.list(&items.iter().collect::<Vec<_>>(), after));
        }
        let (at, kind) = COLLECTIONS.iter().find(|(at, _)| {
            path.strip_prefix(at)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })?;
        let mut of_kind = self
            .objects
            .iter()
            .filter(|object| object["object"] == *kind);
        if let Some(id) = path[at.len()..].strip_prefix('/') {
            let mut object = of_kind.find(|object| object["id"] == id)?.clone();
            // Stripe sends these two only when asked.
            if !query.contains("expand[]=latest_charge") && object["latest_charge"].is_object() {
                object["latest_charge"] = object["latest_charge"]["id"].clone();
            }
            if !query.contains("expand[]=amount_paid_off_stripe") {
                object
                    .as_object_mut()
                    .map(|object| object.remove("amount_paid_off_stripe"));
            }
            self.shorten(&mut object);
            return Some(object);
        }
        // Cancelled ones are left out unless every status is asked for.
        let every_status = filters.contains(&("status", "all"));
        let matches = |object: &&Value| {
            filters.iter().all(|(name, value)| match *name {
                "created[gte]" | "created[lte]" => is_between(object),
                "payment[type]" => object["payment"]["type"] == *value,
                "payment[payment_intent]" => object["payment"]["payment_intent"] == *value,
                "limit" | "starting_after" => true,
                "status" if *value == "all" => true,
                "subscription" if *kind == "invoice" => {
                    object["parent"]["subscription_details"]["subscription"] == *value
                }
                name => object[name] == *value,
            }) && (every_status || *kind != "subscription" || object["status"] != "canceled")
        };
        let mut newest_first: Vec<&Value> = of_kind.filter(matches).collect();
        newest_first.reverse();
        let mut page = self.list(&newest_first, after);
        for object in page["data"].as_array_mut().into_iter().flatten() {
            self.shorten(object);
        }
        Some(page)
    }

    /// Only the first page of a list inside another object is sent with it.
    fn shorten(&self, object: &mut Value) {
        for inner in ["lines", "items"] {
            if let Some(all) = object[inner]["data"].as_array() {
                object[inner] = self.list(&all.iter().collect::<Vec<_>>(), None);
            }
        }
    }

    /// A page of a list, from after the object with this ID.
    fn list(&self, all: &[&Value], after: Option<&str>) -> Value {
        let from = after.map_or(0, |after| {
            let last = all.iter().position(|object| object["id"] == after);
            last.map_or(all.len(), |last| last + 1)
        });
        let left = &all[from..];
        json!({
            "object": "list",
            "has_more": left.len() > self.page,
            "data": left.iter().take(self.page).collect::<Vec<_>>(),
        })
    }
}

fn error(message: &str) -> String {
    json!({ "error": { "type": "invalid_request_error", "message": message } }).to_string()
}
