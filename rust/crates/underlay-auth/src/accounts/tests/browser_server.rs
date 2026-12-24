//! The handlers, for a real browser. `ts/tests/browser` starts this and drives it:
//!
//! ```bash
//! effigy test:browser
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Json, Request, State};
use axum::http::{header, HeaderName};
use axum::middleware::map_request;
use axum::response::Html;
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use underlay_http::{cors_layer, CorsConfig};

use super::code_tests::Mailbox;
use super::email_entry_tests::{whole, Phone};
use super::google_script::{elsewhere, gmail, Google};
use super::http_client::{every, web};
use super::password_tests::{member, PASSWORD};
use super::postgres_tests::exec;
use super::session_tests::*;
use super::*;
use crate::webauthn::{WebAuthnConfig, WebAuthnService};

struct Stage {
    world: World,
    accounts: Accounts<Acme>,
    mail: Mailbox,
    google: Google,
    stop: Notify,
}

/// The header in which each browser says its IP, so that they do not share limits.
const IP: &str = "x-test-ip";

type Act = (State<Arc<Stage>>, Json<Value>);

fn text<'a>(ask: &'a Value, name: &str) -> &'a str {
    ask[name]
        .as_str()
        .unwrap_or_else(|| panic!("no {name} in {ask}"))
}

/// Someone with a password, a verified address and maybe an authenticator.
async fn person((State(stage), Json(ask)): Act) -> Json<Value> {
    let who = member(&stage.world, text(&ask, "name"), &[text(&ask, "role")]).await;
    let phone = match ask["authenticator"].as_bool() {
        Some(true) => Some(Phone::add(&stage.world, who.id).await),
        _ => None,
    };
    Json(json!({
        "id": who.id,
        "password": PASSWORD,
        "secret": phone.as_ref().map(Phone::base32),
        "recovery": phone.map(|phone| phone.recovery),
    }))
}

/// The last code sent to an address, and the attempt ID in its message.
async fn mailed((State(stage), Json(ask)): Act) -> Json<Value> {
    stage.accounts.finish_sending().await;
    let (code, attempt_id) = stage.mail.last(text(&ask, "address"));
    Json(json!({ "code": code, "attempt_id": attempt_id }))
}

/// What an authenticator shows, `step` half minutes from now.
async fn shows(Json(ask): Json<Value>) -> Json<Value> {
    let phone = Phone::scan(text(&ask, "secret"));
    Json(json!({ "code": phone.shows(ask["step"].as_i64().unwrap_or_default()) }))
}

/// Someone agrees at Google. Where it sends their browser.
async fn agree((State(stage), Json(ask)): Act) -> Json<Value> {
    let (id, address) = (text(&ask, "id"), text(&ask, "address"));
    let who = match ask["hosted"].as_bool() {
        Some(true) => gmail(id, address),
        _ => elsewhere(id, address),
    };
    let start = GoogleStart {
        authorization_url: text(&ask, "url").to_string(),
        cookie: SecretCode::new(String::new()),
    };
    let back = stage.google.agree(&start, &who);
    let mut to = url::Url::parse(&stage.google.redirect).unwrap();
    to.query_pairs_mut()
        .append_pair("state", &back.state)
        .append_pair("code", &back.code.unwrap());
    Json(json!({ "to": to }))
}

async fn sql((State(stage), Json(ask)): Act) -> Json<Value> {
    exec(stage.world.pool(), text(&ask, "sql").to_string()).await;
    Json(json!({}))
}

async fn stop(State(stage): State<Arc<Stage>>) {
    stage.stop.notify_one();
}

async fn from_its_ip(mut request: Request) -> Request {
    let ip = request.headers().get(IP);
    let ip = ip.map_or("192.0.2.7", |ip| ip.to_str().unwrap());
    let address = std::net::SocketAddr::new(ip.parse().unwrap(), 4000);
    request.extensions_mut().insert(ConnectInfo(address));
    request
}

/// The page is the same at every path.
fn pages(built: PathBuf) -> Router {
    let script = std::fs::read_to_string(built.join("page.js")).unwrap();
    let page = "<!doctype html><meta charset=utf-8><title>Acme</title><link rel=icon href=data:,>\
                <div id=app></div><script type=module src=/page.js></script>";
    let script = || async move { ([(header::CONTENT_TYPE, "text/javascript")], script) };
    Router::new()
        .route("/page.js", get(script))
        .fallback(move || async move { Html(page) })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "serves the browser tests: effigy test:browser"]
async fn serve() {
    // Everything that is ignored runs together too, and then nobody is there to stop it.
    let Some(built) = std::env::var_os("UNDERLAY_BROWSER_PAGE") else {
        return;
    };
    let listener = || async { TcpListener::bind("127.0.0.1:0").await.unwrap() };
    let (page, api) = (listener().await, listener().await);
    // Two origins of one site, as an app's pages and its API often are.
    let origin = |at: &TcpListener| format!("http://localhost:{}", at.local_addr().unwrap().port());
    let (site, api_url) = (origin(&page), origin(&api));

    let world = World::new().await;
    let google = Google::sending_back_to(&format!("{site}/google")).await;
    let (accounts, mail) = whole(world.accounts.clone());
    let passkeys = WebAuthnConfig::new("localhost", &site, "Acme");
    let accounts = google
        .serves(accounts)
        .with_passkeys(WebAuthnService::new(passkeys).unwrap());
    let cors = CorsConfig::new()
        .with_origins([&site])
        .with_credentials(true)
        .with_headers(vec![
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::IF_MATCH,
            HeaderName::from_static("x-csrf-token"),
            HeaderName::from_static(IP),
        ])
        .with_exposed_header(header::RETRY_AFTER);
    let stage = Arc::new(Stage {
        world,
        accounts,
        mail,
        google,
        stop: Notify::new(),
    });
    let acts = Router::new()
        .route("/test/person", post(person))
        .route("/test/mailed", post(mailed))
        .route("/test/shows", post(shows))
        .route("/test/agree", post(agree))
        .route("/test/sql", post(sql))
        .route("/test/stop", post(stop))
        .with_state(stage.clone());
    let routes = every()
        .with_state(web(&stage.accounts))
        .layer(cors_layer(cors))
        .merge(acts)
        .layer(map_request(from_its_ip));
    println!("\nserving {}", json!({ "site": site, "api": api_url }));
    tokio::select! {
        served = async { axum::serve(page, pages(built.into())).await } => served.unwrap(),
        served = async { axum::serve(api, routes).await } => served.unwrap(),
        () = stage.stop.notified() => {}
        // Whoever started it is gone.
        () = tokio::time::sleep(std::time::Duration::from_secs(600)) => {}
    }
    let Ok(stage) = Arc::try_unwrap(stage) else {
        return;
    };
    stage.world.done().await;
}
