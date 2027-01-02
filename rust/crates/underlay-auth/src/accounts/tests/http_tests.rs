//! Postgres tests for the handlers, through a real router. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::http_
//! ```

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Extension, Router};
use serde::Serialize;
use serde_json::{json, Value};
use underlay_core::Uuid;
use underlay_http::AuthCookieConfig;

use super::code_tests::*;
use super::email_entry_tests::*;
use super::google_support::{elsewhere, workspace, Google, REDIRECT};
use super::http::*;
use super::http_client::*;
use super::passkey_tests::{keyed, Device};
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_tests::*;
use super::*;
use crate::AuthResult;

const ROBIN: &str = "robin@acme.example";
const HERE: &str = "192.0.2.7";

/// Acme says which shop someone belongs to.
#[derive(Debug, Default, Serialize)]
pub(super) struct AcmeFields {
    shop: Option<String>,
}

#[async_trait]
impl SignedInFields for Acme {
    type Fields = AcmeFields;

    async fn fields(&self, session: &SessionOf<'_>) -> AuthResult<AcmeFields> {
        Ok(AcmeFields {
            shop: Some(format!("shop of {}", session.roles.join("+"))),
        })
    }
}

/// Every flow with a mailbox, a key, passkeys and Google.
async fn shop(world: &World) -> (Accounts<Acme>, Mailbox, Google, Router) {
    let google = Google::start(REDIRECT).await;
    let (accounts, mail) = keyed(world.accounts.clone());
    let accounts = google.serves(accounts);
    let router = from(every().with_state(web(&accounts)), HERE);
    (accounts, mail, google, router)
}

fn login(address: &str) -> Value {
    json!({ "email": address, "password": PASSWORD })
}

/// In with an emailed code, so the sign-in is fresh and basic.
async fn signed_in(
    accounts: &Accounts<Acme>,
    mail: &Mailbox,
    router: &Router,
    address: &str,
) -> Client {
    let mut browser = Client::browser(router.clone());
    browser.enter(accounts, mail, address).await.ok();
    browser
}

async fn proof(browser: &mut Client, purpose: &str) -> Value {
    let ask = json!({ "purpose": purpose, "password": PASSWORD });
    browser.post("/prove/password", ask).await.ok()["proof_id"].clone()
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn email_entry_refresh_and_sign_out() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let mut browser = Client::browser(router);

    let started = browser.post("/entry", json!({ "email": ROBIN })).await;
    let started = started.ok();
    assert_eq!(started.as_object().unwrap().len(), 1);
    accounts.finish_sending().await;
    let typed = mail.code(ROBIN);
    let mut finish = json!({ "attempt_id": started["attempt_id"], "code": wrong(&typed) });
    let no = browser.post("/entry/finish", finish.clone()).await;
    assert_eq!(no.told(), (400, "auth.email_entry.invalid"));
    assert!(no.set_cookies().is_empty());
    finish["code"] = json!(typed);
    // The product's own refusal, in its own words. The code still works.
    let no = browser.post("/entry/finish", finish.clone()).await;
    assert_eq!(no.told(), (422, "acme.age_needed"));
    assert_eq!(no.body["message"], "Acme says no");
    finish["answers"] = json!({ "role": "limited" });
    let done = browser.post("/entry/finish", finish.clone()).await;

    let refresh = done.cookie("refresh_token").unwrap().to_string();
    for part in ["; HttpOnly", "; Secure", "; Path=/v1/auth", "; Max-Age="] {
        assert!(refresh.contains(part), "{refresh}");
    }
    let token = browser.cookie("refresh_token").unwrap().to_string();
    assert!(token.len() > 40 && !done.text.contains(&token));
    let body = done.ok();
    assert_eq!(body["user"]["email"], ROBIN);
    assert_eq!(body["user"]["email_verified"], true);
    assert_eq!(body["roles"], json!(["limited"]));
    assert_eq!(body["auth_outcome"], "signup");
    assert_eq!(body["second_factor"]["enrolled"], false);
    assert_eq!(body["shop"], "shop of limited");
    let mut names: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    names.sort_unstable();
    let shape = "access_token access_token_expires_at auth_outcome refresh_token_expires_at roles \
                 second_factor session_id shop user";
    assert_eq!(names, shape.split_whitespace().collect::<Vec<_>>());

    // Another site can send the cookie, but not the header.
    for path in ["/refresh", "/logout"] {
        let no = browser.post(path, json!({})).await;
        assert_eq!(no.told(), (403, "auth.csrf.invalid"), "{path}");
        assert!(no.set_cookies().is_empty());
    }
    let csrf = browser.get("/csrf").await.ok();
    assert_eq!(csrf["csrf_token"], browser.cookie("csrf_token").unwrap());
    let again = browser.get("/csrf").await.ok();
    assert_eq!(csrf, again, "two tabs share one");
    browser
        .headers
        .push(("x-csrf-token", "guessed".to_string()));
    let no = browser.post("/refresh", json!({})).await;
    assert_eq!(no.told(), (403, "auth.csrf.invalid"));
    browser.headers.pop();

    // The refresh token works only from the cookie.
    let renewed = browser.send("POST", "/refresh", None).await;
    let next = browser.cookie("refresh_token").unwrap().to_string();
    assert!(next != token && !renewed.text.contains(&next));
    let renewed = renewed.ok();
    assert_eq!(renewed["session_id"], body["session_id"]);
    assert!(renewed.get("auth_outcome").is_none());
    assert_eq!(renewed["shop"], "shop of limited");
    let kept = std::mem::take(&mut browser.cookies);
    let no = browser
        .post("/refresh", json!({ "refresh_token": next }))
        .await;
    assert_eq!(no.told(), (401, "auth.missing_refresh_token"));
    browser.cookies = kept;

    let out = browser.post("/logout", json!({})).await;
    assert_eq!(out.told(), (204, "ok"));
    assert!(browser.cookies.is_empty(), "{:?}", browser.cookies);
    let no = browser.get("/sessions").await;
    assert_eq!(no.told(), (401, "auth.session_revoked"));
    assert_eq!(browser.post("/logout", json!({})).await.status, 204);

    // A dead token's cookies go too, and it is not called a sign-out.
    browser.access = None;
    browser.enter(&accounts, &mail, ROBIN).await.ok();
    browser.get("/csrf").await;
    exec(
        world.pool(),
        "UPDATE auth.session SET is_active = FALSE, status = 'revoked'".into(),
    )
    .await;
    let no = browser.post("/refresh", json!({})).await;
    assert_eq!(no.told(), (401, "auth.session_revoked"));
    assert!(browser.cookie("refresh_token").is_some());
    let no = browser.post("/logout", json!({})).await;
    assert_eq!(no.told(), (401, "auth.session_revoked"));
    assert!(browser.cookies.is_empty());
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn body_mode_is_not_for_pages() {
    let world = World::new().await;
    let (accounts, mail, google, router) = shop(&world).await;
    member(&world, "robin", &["learner"]).await;

    // The code, the password and the session outlast each refusal.
    let mut native = Client::native(router.clone());
    let started = native.post("/entry", json!({ "email": ROBIN })).await.ok();
    accounts.finish_sending().await;
    let finish = json!({ "attempt_id": started["attempt_id"], "code": mail.code(ROBIN) });
    let before = stored(&world).await;
    for (name, value) in [
        ("origin", SHOP),
        ("origin", "null"),
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-site", "none"),
        ("cookie", "theme=dark; refresh_token=anything"),
        ("cookie", "theme=dark; refresh_token="),
    ] {
        native.headers.push((name, value.to_string()));
        for path in [
            "/entry/finish",
            "/login",
            "/login/second",
            "/passkey/finish",
            "/google",
            "/google/finish",
            "/google/confirm",
            "/first/app/finish",
            "/first/passkey/finish",
            "/raise/app",
            "/raise/email/finish",
            "/raise/passkey/finish",
            "/app/finish",
            "/passkeys/finish",
            "/google/add",
            "/refresh",
            "/logout",
        ] {
            let no = native.post(path, finish.clone()).await;
            assert_eq!(no.told(), (400, "auth.bad_request"), "{name} {path}");
            assert!(no.set_cookies().is_empty());
        }
        native.headers.pop();
    }
    assert_eq!(stored(&world).await, before);

    let done = native.post("/entry/finish", finish).await;
    assert!(done.set_cookies().is_empty());
    let done = done.ok();
    let first = done["refresh_token"].as_str().unwrap().to_string();
    let renewed = native
        .post("/refresh", json!({ "refresh_token": first }))
        .await;
    assert!(renewed.set_cookies().is_empty());
    let second = renewed.ok()["refresh_token"].clone();
    assert_ne!(second, first);
    let no = native.send("POST", "/refresh", None).await;
    assert_eq!(no.told(), (401, "auth.missing_refresh_token"));
    let no = native.post("/logout", json!({ "refresh_token": "" })).await;
    assert_eq!(no.told(), (401, "auth.missing_refresh_token"));

    // It keeps Google's cookie itself, and a page cannot bring one.
    let start = native.post("/google", json!({})).await;
    assert!(start.set_cookies().is_empty());
    let start = start.ok();
    let back = agree(
        &google,
        &start,
        start["cookie"].as_str().unwrap(),
        &workspace("g-1", ROBIN),
    );
    let mut page = Client::browser(router);
    let no = page.post("/google/finish", back.clone()).await;
    assert_eq!(no.told(), (400, "auth.challenge_invalid"));
    let done = native.post("/google/finish", back).await.ok();
    assert_eq!(done["status"], "signed_in");
    assert!(done["refresh_token"].is_string());

    let out = native
        .post("/logout", json!({ "refresh_token": second }))
        .await;
    assert_eq!(out.told(), (204, "ok"));
    assert!(out.set_cookies().is_empty());
    world.done().await;
}

/// The person agrees at Google. What the page then sends, with the cookie's value beside it.
fn agree(
    google: &Google,
    start: &Value,
    cookie: &str,
    who: &crate::testing::GooglePerson,
) -> Value {
    let authorization_url = start["authorization_url"].as_str().unwrap();
    let back = google.agree(authorization_url, who);
    json!({ "state": back.state, "code": back.code, "cookie": cookie, "answers": {} })
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn password_second_step_and_first_set_up() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let robin = member(&world, "robin", &["learner"]).await;
    let mut browser = Client::browser(router.clone());
    let no = browser
        .post("/login", json!({ "email": ROBIN, "password": "no" }))
        .await;
    assert_eq!(no.told(), (400, "auth.wrong_credentials"));
    let done = browser.post("/login", login(ROBIN)).await;
    assert!(done.cookie("refresh_token").is_some());
    let done = done.ok();
    assert_eq!(done["status"], "signed_in");
    assert_eq!(done["auth_outcome"], "signin");

    // With an authenticator, or an emailed code in its place.
    let phone = Phone::add(&world, robin.id).await;
    let asked = browser.post("/login", login(ROBIN)).await;
    assert!(asked.set_cookies().is_empty() && !asked.text.contains("access_token"));
    let asked = asked.ok();
    assert_eq!(asked["status"], "second_factor");
    assert_eq!(asked["choices"], json!(["totp", "email_totp"]));
    let mut second = json!({ "login_state_id": asked["login_state_id"], "code": "000" });
    let no = browser.post("/login/second", second.clone()).await;
    assert_eq!(no.told(), (400, "auth.2fa_invalid"));
    second["code"] = json!(phone.shows(0));
    let done = browser.post("/login/second", second).await.ok();
    assert_eq!(done["status"], "signed_in");
    assert!(done["second_factor"]["until"].is_string());
    let asked = browser.post("/login", login(ROBIN)).await.ok();
    let state = json!({ "login_state_id": asked["login_state_id"] });
    let emailed = browser.post("/login/email", state).await.ok();
    assert_eq!(emailed["choices"], json!(["email_totp"]));
    let second = json!({ "login_state_id": emailed["login_state_id"],
                         "code": mail.code_for(&Purpose::Login) });
    browser.post("/login/second", second).await.ok();

    // Email entry says so as a refusal, and takes both codes at once.
    next_hour(&world).await;
    let mut other = Client::browser(router.clone());
    let strict = member(&world, "sam", &["Always/Never"]).await;
    let sams = Phone::add(&world, strict.id).await;
    let started = other
        .post("/entry", json!({ "email": "sam@acme.example" }))
        .await
        .ok();
    accounts.finish_sending().await;
    let mut finish = json!({ "attempt_id": started["attempt_id"],
                             "code": mail.code("sam@acme.example") });
    let no = other.post("/entry/finish", finish.clone()).await;
    assert_eq!(no.told(), (400, "auth.2fa_required"));
    finish["second_factor_code"] = json!(sams.shows(0));
    other.post("/entry/finish", finish).await.ok();

    // The first factor finishes the sign-in, and nothing before it does.
    for name in ["kim", "lee"] {
        let who = member(&world, name, &["Always/Always"]).await;
        exec(
            world.pool(),
            format!(
                "UPDATE auth.users SET factor_setup_until = now() + interval '1 hour' \
                 WHERE id = '{}'",
                who.id
            ),
        )
        .await;
        exec(
            world.pool(),
            format!(
                "UPDATE auth.acme_role SET role = 'staff' WHERE user_id = '{}'",
                who.id
            ),
        )
        .await;
        let mut browser = Client::browser(router.clone());
        let address = format!("{name}@acme.example");
        let asked = browser.post("/login", login(&address)).await.ok();
        assert_eq!(asked["status"], "second_factor", "{asked}");
        accounts.finish_sending().await;
        let second = json!({ "login_state_id": asked["login_state_id"],
                             "code": mail.code(&address) });
        let asked = browser.post("/login/second", second).await;
        assert!(asked.set_cookies().is_empty());
        let asked = asked.ok();
        assert_eq!(asked["status"], "factor_setup");
        let state = json!({ "setup_state_id": asked["setup_state_id"] });
        let on = if name == "kim" {
            let setup = browser.post("/first/app", state).await.ok();
            assert!(setup["qr_svg"].as_str().unwrap().contains("<svg"));
            let app = Phone::scan(setup["secret"].as_str().unwrap());
            let finish = json!({ "setup_state_id": setup["setup_state_id"], "code": app.shows(0) });
            let on = browser.post("/first/app/finish", finish).await;
            assert_eq!(on.body["recovery_codes"].as_array().unwrap().len(), 10);
            on
        } else {
            browser
                .make_passkey(&mut Device::new(), "/first/passkey", state)
                .await
        };
        assert!(on.cookie("refresh_token").is_some());
        assert_eq!(on.ok()["session"]["second_factor"]["enrolled"], true);
        browser.get("/sessions").await.ok();
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_reset_and_the_changes_to_an_account() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let mut browser = signed_in(&accounts, &mail, &router, ROBIN).await;
    let mut other = signed_in(&accounts, &mail, &router, ROBIN).await;

    let weak = browser
        .post("/password", json!({ "password": "password" }))
        .await;
    assert_eq!(weak.told(), (400, "auth.password_weak"));
    let set = json!({ "password": PASSWORD });
    assert_eq!(browser.post("/password", set.clone()).await.status, 204);
    let no = browser.post("/password", set).await;
    assert_eq!(no.told(), (409, "auth.password.exists"));

    // The list says what there is, and gives the version an address change needs.
    let listed = browser.get("/methods").await;
    let etag = listed.response.header("etag").unwrap().to_string();
    let listed = listed.ok();
    assert_eq!(listed["email"], ROBIN);
    assert_eq!(listed["methods"][0]["method"], "password");
    let moving = json!({ "email": "new@acme.example",
                         "proof_id": proof(&mut browser, "email_change").await });
    let no = browser.post("/email", moving.clone()).await;
    assert_eq!(no.told(), (428, "resource.precondition_required"));
    for old in ["\"old\"".to_string(), format!("W/{etag}")] {
        browser.headers.push(("if-match", old));
        let no = browser.post("/email", moving.clone()).await;
        assert_eq!(no.told(), (412, "resource.precondition_failed"));
        browser.headers.pop();
    }
    browser.headers.push(("if-match", etag));
    let started = browser.post("/email", moving).await.ok();
    browser.headers.pop();
    accounts.finish_sending().await;
    let mut finish = json!({ "challenge_id": started["challenge_id"], "code": "000000" });
    let no = browser.post("/email/finish", finish.clone()).await;
    assert_eq!(no.status, 400);
    finish["code"] = json!(mail.code("new@acme.example"));
    let moved = browser.post("/email/finish", finish).await;
    assert_eq!(moved.told(), (204, "ok"));
    assert_eq!(
        browser.get("/methods").await.ok()["email"],
        "new@acme.example"
    );

    // Changing the password signs out this browser too, and says so with its cookies.
    let both = json!({ "password": "a yellow tandem", "current_password": PASSWORD,
                       "proof_id": Uuid::new_v7() });
    for bad in [both, json!({ "password": "a yellow tandem" })] {
        let no = browser.post("/password/change", bad).await;
        assert_eq!(no.told(), (400, "auth.bad_request"));
    }
    let change = json!({ "password": "a yellow tandem", "current_password": PASSWORD });
    let changed = browser.post("/password/change", change).await;
    assert_eq!(changed.told(), (204, "ok"));
    assert!(browser.cookies.is_empty());
    assert_eq!(other.get("/methods").await.status, 401);

    let started = other
        .post("/reset", json!({ "email": "new@acme.example" }))
        .await;
    let attempt = started.ok()["attempt_id"].clone();
    accounts.finish_sending().await;
    let code = mail.code("new@acme.example");
    let mut verify = json!({ "attempt_id": attempt, "code": wrong(&code) });
    let no = other.post("/reset/verify", verify.clone()).await;
    assert_eq!(no.told(), (400, "auth.password_reset.invalid_code"));
    verify["code"] = json!(code);
    let earned = other.post("/reset/verify", verify).await.ok();
    let finish = json!({ "proof_id": earned["proof_id"], "password": PASSWORD });
    let done = other.post("/reset/finish", finish).await;
    assert!(done.set_cookies().is_empty(), "a reset signs nobody in");
    assert_eq!(done.ok(), json!({}));
    let done = other.post("/login", login("new@acme.example")).await.ok();
    assert_eq!(done["status"], "signed_in");

    // Verifying an address inside a session.
    member(&world, "sam", &["learner"]).await;
    exec(
        world.pool(),
        "UPDATE auth.users SET email_verified_at = NULL WHERE email LIKE 'sam@%'".into(),
    )
    .await;
    let mut sam = Client::browser(router);
    let done = sam.post("/login", login("sam@acme.example")).await.ok();
    assert_eq!(done["user"]["email_verified"], false);
    let sent = sam.send("POST", "/verify", None).await.ok();
    assert!(sent["expires_at"].is_string());
    let code = json!({ "code": mail.code("sam@acme.example") });
    assert_eq!(sam.post("/verify/finish", code).await.status, 204);
    assert_eq!(sam.get("/methods").await.ok()["email_verified"], true);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn factors_proofs_and_raises() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let robin = member(&world, "robin", &["ForAreas/Always"]).await;
    let mut browser = Client::browser(router.clone());
    browser.post("/login", login(ROBIN)).await.ok();
    let until = |answer: Answer| answer.ok()["second_factor"]["until"].clone();

    // Raise with an emailed code, while there is no factor.
    browser.send("POST", "/raise/email", None).await.ok();
    let code = json!({ "code": mail.code(ROBIN) });
    let raised = browser.post("/raise/email/finish", code).await;
    assert!(raised.cookie("refresh_token").is_some());
    assert!(until(raised).is_string());

    let setup = browser.post("/app", json!({})).await.ok();
    let app = Phone::scan(setup["secret"].as_str().unwrap());
    let finish = json!({ "setup_state_id": setup["setup_state_id"], "code": app.shows(0) });
    let on = browser.post("/app/finish", finish).await.ok();
    assert!(on["session"]["access_token"].is_string());
    let recovery = on["recovery_codes"][0].clone();
    let mut device = Device::new();
    let ask = json!({ "purpose": "passkey_add", "code": recovery });
    let earned = browser.post("/prove/app", ask).await.ok();
    let ask = json!({ "proof_id": earned["proof_id"] });
    let added = browser
        .make_passkey(&mut device, "/passkeys", ask)
        .await
        .ok();
    let key = added["passkey_id"].as_str().unwrap().to_string();

    // Raise a second session with each.
    let mut other = signed_in(&accounts, &mail, &router, ROBIN).await;
    let typed = json!({ "code": app.next(&world).await });
    assert!(until(other.post("/raise/app", typed).await).is_string());
    let raised = other
        .use_passkey(&mut device, "/raise/passkey", json!({}), json!({}))
        .await;
    assert!(until(raised).is_string());
    let mut keyholder = Client::browser(router.clone());
    let done = keyholder
        .use_passkey(
            &mut device,
            "/passkey",
            json!({}),
            json!({ "email": ROBIN }),
        )
        .await;
    assert!(done.cookie("refresh_token").is_some());

    // Name it, see it in the list, and remove it with a proof made for it.
    let path = format!("/passkeys/{key}");
    let named = browser.send("PUT", &path, Some(json!({ "name": "Red key" })));
    assert_eq!(named.await.status, 204);
    let listed = browser.get("/methods").await;
    assert!(!listed.text.contains("credential") && !listed.text.contains("enc:"));
    let listed = listed.ok();
    let kinds = listed["methods"].as_array().unwrap().iter();
    let kinds: Vec<_> = kinds.map(|one| &one["method"]).collect();
    assert_eq!(kinds, ["password", "totp", "passkey"]);
    assert_eq!(listed["methods"][2]["label"], "Red key");
    assert_eq!(listed["methods"][2]["passkey_id"], key);
    assert!(listed["methods"][1].get("passkey_id").is_none());
    let ask = json!({ "purpose": "passkey_remove", "target": key });
    let earned = browser
        .use_passkey(&mut device, "/prove/passkey", ask.clone(), ask)
        .await
        .ok();
    let no = browser
        .send("DELETE", "/passkeys/7", Some(json!({ "proof_id": key })))
        .await;
    assert_eq!(no.told(), (400, "validation.invalid_id"));
    let with = json!({ "proof_id": earned["proof_id"] });
    let gone = browser.send("DELETE", &path, Some(with.clone())).await;
    assert_eq!(gone.told(), (204, "ok"));

    // An emailed code earns one too. Used once, a proof is spent.
    let ask = json!({ "purpose": "authenticator_remove" });
    browser.post("/code", ask).await.ok();
    let ask = json!({ "purpose": "authenticator_remove", "code": mail.code(ROBIN) });
    let earned = browser.post("/prove/code", ask).await.ok();
    let no = browser.post("/app/remove", with).await;
    assert_eq!(no.told(), (400, "auth.sensitive_action.proof_invalid"));
    let with = json!({ "proof_id": earned["proof_id"] });
    assert_eq!(browser.post("/app/remove", with).await.status, 204);
    let left = format!("auth.credential WHERE user_id = '{}'", robin.id);
    assert_eq!(count(world.pool(), &left).await, 1);

    // Codes that sign someone in are not for asking for here.
    for purpose in [
        "login",
        "email_verify",
        "password_reset",
        "entry",
        "sensitive_action",
    ] {
        let no = browser.post("/code", json!({ "purpose": purpose })).await;
        assert_eq!(no.told(), (400, "auth.bad_request"), "{purpose}");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn google_and_its_cookie() {
    let world = World::new().await;
    let (accounts, mail, google, router) = shop(&world).await;
    let mut browser = Client::browser(router.clone());
    let robin = workspace("g-1", ROBIN);

    let start = browser.send("POST", "/google", None).await;
    let value = browser.cookie("__Host-google_sign_in").unwrap().to_string();
    let cookie = start.cookie("__Host-google_sign_in").unwrap().to_string();
    assert_eq!(
        cookie,
        format!(
            "__Host-google_sign_in={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age=1800; Secure"
        )
    );
    assert!(!start.text.contains(&value), "script would see it");
    let start = start.ok();
    // A second tab gets the same one, so both work.
    let tab = browser.post("/google", json!({})).await.ok();
    assert_eq!(
        browser.cookie("__Host-google_sign_in"),
        Some(value.as_str())
    );
    let back = agree(&google, &start, &value, &robin);
    let mut thief = Client::browser(router.clone());
    let no = thief.post("/google/finish", back).await;
    assert_eq!(no.told(), (400, "auth.challenge_invalid"));
    let back = agree(&google, &tab, &value, &robin);
    let done = browser.post("/google/finish", back).await;
    assert!(done.cookie("refresh_token").is_some());
    assert_eq!(done.ok()["auth_outcome"], "signup");
    let listed = browser.get("/methods").await.ok();
    assert_eq!(listed["methods"][0]["method"], "oauth_google");
    assert_eq!(listed["methods"][0]["label"], ROBIN);
    // The last way in with no password stays, but email entry is one here.
    let ask = json!({ "purpose": "google_remove" });
    browser.post("/code", ask).await.ok();
    let ask = json!({ "purpose": "google_remove", "code": mail.code(ROBIN) });
    let earned = browser.post("/prove/code", ask).await.ok();
    let with = json!({ "proof_id": earned["proof_id"] });
    assert_eq!(browser.post("/google/remove", with).await.status, 204);

    // Linked again from the session, with whatever address it has.
    let start = browser.post("/google/add", json!({})).await.ok();
    let back = agree(
        &google,
        &start,
        "not used",
        &elsewhere("g-2", "rob@home.example"),
    );
    let added = browser.post("/google/add/finish", back).await;
    assert_eq!(added.told(), (204, "ok"));
    let listed = browser.get("/methods").await.ok();
    assert_eq!(listed["methods"][0]["label"], "rob@home.example");

    // An address Google does not speak for takes a code as well.
    let mut sam = Client::browser(router);
    let start = sam.post("/google", json!({})).await.ok();
    let who = elsewhere("g-3", "sam@home.example");
    let asked = sam
        .post("/google/finish", agree(&google, &start, "", &who))
        .await;
    assert!(asked.cookie("refresh_token").is_none());
    let asked = asked.ok();
    assert_eq!(asked["status"], "email_code");
    accounts.finish_sending().await;
    let confirm = json!({ "attempt_id": asked["attempt_id"],
                          "code": mail.code("sam@home.example"), "answers": {} });
    let done = sam.post("/google/confirm", confirm).await;
    assert!(done.cookie("refresh_token").is_some());
    let no = sam
        .post(
            "/google/finish",
            json!({ "state": "x", "error": "access_denied" }),
        )
        .await;
    assert_eq!(no.status, 400);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn google_cookie_modes_shared_and_planted() {
    let world = World::new().await;
    let (accounts, _, google, router) = shop(&world).await;
    let robin = workspace("g-1", ROBIN);

    // Over plain HTTP the plain name stays, on the refresh cookie's path.
    let plain = from(
        every().with_state(web_with(&accounts, AuthCookieConfig::local_dev())),
        HERE,
    );
    let mut local = Client::browser(plain);
    let start = local.send("POST", "/google", None).await;
    let value = local.cookie("google_sign_in").unwrap().to_string();
    let cookie = start.cookie("google_sign_in").unwrap().to_string();
    assert_eq!(
        cookie,
        format!("google_sign_in={value}; HttpOnly; SameSite=Lax; Path=/v1/auth; Max-Age=1800")
    );
    assert!(local.cookie("__Host-google_sign_in").is_none());
    let start = start.ok();
    let back = agree(&google, &start, &value, &robin);
    let done = local.post("/google/finish", back).await;
    assert!(done.cookie("refresh_token").is_some());
    assert_eq!(done.ok()["auth_outcome"], "signup");

    // On a shared device the `__Host-` cookie has no `Max-Age`.
    let shared = router.clone().layer(Extension(DeviceKind::Shared));
    let mut tablet = Client::browser(shared);
    let start = tablet.send("POST", "/google", None).await;
    let value = tablet.cookie("__Host-google_sign_in").unwrap().to_string();
    let cookie = start.cookie("__Host-google_sign_in").unwrap().to_string();
    assert_eq!(
        cookie,
        format!("__Host-google_sign_in={value}; HttpOnly; SameSite=Lax; Path=/; Secure")
    );

    // A plain cookie planted by another subdomain does not finish a sign-in when
    // cookies are secure, and the browser that started still can.
    let mut victim = Client::browser(router.clone());
    let start = victim.post("/google", json!({})).await.ok();
    let real = victim.cookie("__Host-google_sign_in").unwrap().to_string();
    let pat = workspace("g-4", "pat@acme.example");
    let back = agree(&google, &start, &real, &pat);
    let mut thief = Client::browser(router.clone());
    thief
        .cookies
        .push(("google_sign_in".to_string(), real.clone()));
    let no = thief.post("/google/finish", back).await;
    assert_eq!(no.told(), (400, "auth.challenge_invalid"));
    assert!(no.cookie("refresh_token").is_none());
    assert!(no.set_cookies().is_empty());
    let back = agree(&google, &start, &real, &pat);
    let done = victim.post("/google/finish", back).await;
    assert!(done.cookie("refresh_token").is_some());
    assert_eq!(done.ok()["auth_outcome"], "signup");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn sign_out_keeps_cookies_when_storage_fails() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let mut browser = signed_in(&accounts, &mail, &router, ROBIN).await;
    browser.get("/csrf").await.ok();
    assert!(browser.cookie("refresh_token").is_some());

    let fail = "CREATE FUNCTION auth.fail() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'no'; END $$";
    exec(world.pool(), fail.into()).await;
    exec(
        world.pool(),
        "CREATE TRIGGER fail_sign_out BEFORE UPDATE ON auth.session \
         FOR EACH ROW EXECUTE FUNCTION auth.fail()"
            .into(),
    )
    .await;
    let no = browser.post("/logout", json!({})).await;
    assert_eq!(no.told(), (500, "auth.internal"));
    assert!(no.set_cookies().is_empty());
    assert!(
        browser.cookie("refresh_token").is_some(),
        "the cookies stay, so the person can try again"
    );
    assert!(browser.cookie("csrf_token").is_some());

    exec(
        world.pool(),
        "DROP TRIGGER fail_sign_out ON auth.session".into(),
    )
    .await;
    exec(world.pool(), "DROP FUNCTION auth.fail()".into()).await;
    let out = browser.post("/logout", json!({})).await;
    assert_eq!(out.told(), (204, "ok"));
    assert!(browser.cookies.is_empty());
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn sessions_are_listed_and_ended() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let mut here = signed_in(&accounts, &mail, &router, ROBIN).await;
    let mut there = signed_in(&accounts, &mail, &router, ROBIN).await;
    let mut sam = signed_in(&accounts, &mail, &router, "sam@acme.example").await;

    let listed = here.get("/sessions").await.ok();
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(listed[0]["current"], false);
    assert_eq!(listed[1]["current"], true);
    assert_eq!(listed[0]["methods"], json!(["email_totp"]));
    let path = |n: usize| format!("/sessions/{}", listed[n]["session_id"].as_str().unwrap());
    let no = sam.send("DELETE", &path(0), None).await;
    assert_eq!(no.told(), (404, "auth.session_not_found"));
    let ended = here.send("DELETE", &path(0), None).await;
    assert_eq!(ended.told(), (204, "ok"));
    assert!(ended.set_cookies().is_empty());
    assert_eq!(there.get("/methods").await.status, 401);
    here.send("DELETE", &path(1), None).await;
    assert!(here.cookies.is_empty());

    next_hour(&world).await;
    let mut here = signed_in(&accounts, &mail, &router, ROBIN).await;
    let mut there = signed_in(&accounts, &mail, &router, ROBIN).await;
    let ended = here.post("/logout-all", json!({ "keep_this": true })).await;
    assert_eq!(ended.told(), (204, "ok"));
    assert!(here.cookie("refresh_token").is_some());
    assert_eq!(there.get("/methods").await.status, 401);
    here.post("/logout-all", json!({})).await;
    assert!(here.cookies.is_empty());
    assert_eq!(here.get("/methods").await.status, 401);
    here.access = None;
    let no = here.get("/methods").await;
    assert_eq!(no.told(), (401, "auth.unauthorized"));
    world.done().await;
}

/// The JSON with every string and number blanked. The IDs of passkeys, real and made up,
/// differ in length from one device to another.
fn shape(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let blank = fields
                .iter()
                .filter(|(name, _)| *name != "id")
                .map(|(name, value)| (name.clone(), shape(value)));
            Value::Object(blank.collect())
        }
        Value::Array(items) => items.iter().map(shape).collect(),
        Value::String(text) => {
            if chrono::DateTime::parse_from_rfc3339(text).is_ok() {
                json!("timestamp")
            } else {
                json!(format!("{} characters", text.len()))
            }
        }
        Value::Number(_) => json!(0),
        other => other.clone(),
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn replies_do_not_say_who_has_an_account() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let robin = member(&world, "robin", &["learner"]).await;
    Phone::add(&world, robin.id).await;
    exec(
        world.pool(),
        "UPDATE auth.credential SET metadata = '{}' WHERE type = 'totp'".into(),
    )
    .await;
    member(&world, "gone", &["learner"]).await;
    exec(
        world.pool(),
        "UPDATE auth.users SET status = 'suspended' WHERE email LIKE 'gone@%'".into(),
    )
    .await;
    for sending in [Ok(()), Err(MailError::NotSent), Err(MailError::Unknown)] {
        *mail.answer.lock().unwrap() = sending;
        next_hour(&world).await;
        // Clear codes from the previous sending mode so /entry and /reset test the
        // send reply itself rather than hitting the live-code cap with ticking retry-after.
        exec(world.pool(), "DELETE FROM auth.email_code".into()).await;
        let attempt = Uuid::new_v7();
        for (path, body) in [
            ("/entry", json!({})),
            ("/entry", json!({ "resend": attempt })),
            ("/reset", json!({})),
            ("/reset", json!({ "resend": attempt })),
            ("/passkey", json!({})),
            ("/login", json!({ "password": "wrong for all" })),
        ] {
            let mut seen = Vec::new();
            for address in [
                "robin@acme.example",
                "gone@acme.example",
                "nobod@acme.example",
            ] {
                let mut body = body.clone();
                body["email"] = json!(address);
                let answer = Client::browser(router.clone()).post(path, body).await;
                accounts.finish_sending().await;
                seen.push((
                    answer.status,
                    answer.headers().to_string(),
                    shape(&answer.body),
                ));
            }
            assert_eq!(seen[0], seen[1], "{path}");
            assert_eq!(seen[0], seen[2], "{path}");
        }
    }

    // Codes that lead nowhere, too: a real attempt with a wrong code, and no attempt.
    *mail.answer.lock().unwrap() = Ok(());
    next_hour(&world).await;
    exec(world.pool(), "DELETE FROM auth.email_code".into()).await;
    for (start, finish) in [("/entry", "/entry/finish"), ("/reset", "/reset/verify")] {
        let mut seen = Vec::new();
        for address in [ROBIN, "nobod@acme.example"] {
            let mut browser = Client::browser(router.clone());
            let started = browser.post(start, json!({ "email": address })).await.ok();
            accounts.finish_sending().await;
            let guess = json!({ "attempt_id": started["attempt_id"], "code": "not it" });
            let answer = browser.post(finish, guess).await;
            seen.push((
                answer.status,
                answer.headers().to_string(),
                answer.body.clone(),
            ));
        }
        assert_eq!(seen[0], seen[1], "{finish}");
    }

    // Signed in, or after the right password, a failed send is said.
    *mail.answer.lock().unwrap() = Err(MailError::NotSent);
    let mut browser = Client::browser(router);
    exec(
        world.pool(),
        "DELETE FROM auth.credential WHERE type = 'totp'".into(),
    )
    .await;
    browser.post("/login", login(ROBIN)).await.ok();
    let no = browser
        .post("/code", json!({ "purpose": "password_change" }))
        .await;
    assert_eq!(no.told(), (500, "auth.email_send_failed"));
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_shared_device_forgets_when_its_browser_closes() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let shared = router.layer(Extension(DeviceKind::Shared));
    let mut tablet = Client::browser(shared);
    let done = tablet.enter(&accounts, &mail, ROBIN).await;
    let csrf = tablet.get("/csrf").await;
    let renewed = tablet.post("/refresh", json!({})).await;
    assert_eq!((done.told(), renewed.told()), ((200, "ok"), (200, "ok")));
    for cookie in [
        done.cookie("refresh_token"),
        done.cookie("logged_in"),
        csrf.cookie("csrf_token"),
        renewed.cookie("refresh_token"),
    ] {
        let cookie = cookie.unwrap();
        assert!(
            !cookie.contains("Max-Age") && !cookie.contains("Expires"),
            "{cookie}"
        );
        assert!(cookie.contains("; Secure"), "{cookie}");
    }
    assert_eq!(tablet.get("/sessions").await.ok()[0]["device"], "shared");

    // On a personal one it lasts as long as the token.
    let personal = from(every().with_state(web(&accounts)), HERE);
    let mut laptop = Client::browser(personal);
    next_hour(&world).await;
    let done = laptop.enter(&accounts, &mail, ROBIN).await;
    let cookie = done.cookie("refresh_token").unwrap();
    let left: i64 = cookie
        .split("Max-Age=")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let ends: chrono::DateTime<chrono::Utc> = done.body["refresh_token_expires_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let expected = (ends - chrono::Utc::now()).num_seconds();
    assert!((expected - left).abs() < 5, "{left} {expected}");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_request_with_no_ip_is_limited_and_reported() {
    let codes = CodeSettings {
        sends_per_ip: 2,
        ..CodeSettings::default()
    };
    let world = World::with(AccountSettings::new().with_codes(codes)).await;
    let (accounts, _, _, _) = shop(&world).await;
    let nowhere: Router = every().with_state(web(&accounts));
    // A header nobody vouches for is not an IP.
    let ask = |n: usize| {
        let mut browser = Client::browser(nowhere.clone());
        browser
            .headers
            .push(("x-forwarded-for", format!("192.0.2.{n}")));
        async move {
            let body = json!({ "email": format!("p{n}@acme.example") });
            browser.post("/entry", body).await
        }
    };
    ask(1).await.ok();
    ask(2).await.ok();
    let no = ask(3).await;
    assert_eq!(no.told(), (429, "auth.rate_limited"));
    let wait: u64 = no.response.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=3600).contains(&wait), "{wait}");
    accounts.finish_sending().await;
    let alerts = "auth.security_alert_event WHERE alert_type = 'requests_without_ip'";
    assert_eq!(count(world.pool(), alerts).await, 1);
    let known = from(every().with_state(web(&accounts)), HERE);
    let body = json!({ "email": "p4@acme.example" });
    Client::browser(known).post("/entry", body).await.ok();
    world.done().await;
}

const OLD_CODES: Renames = Renames(&[
    Rename {
        code: "auth.bad_request",
        reason: Some("unknown_purpose"),
        to: "acme.no_such_thing",
        status: StatusCode::NOT_FOUND,
    },
    Rename {
        code: "auth.bad_request",
        reason: Some("target_does_not_fit"),
        to: "acme.which_one",
        status: StatusCode::UNPROCESSABLE_ENTITY,
    },
    Rename {
        code: "auth.rate_limited",
        reason: None,
        to: "acme.slow_down",
        status: StatusCode::BAD_REQUEST,
    },
    Rename {
        code: "auth.unauthorized",
        reason: None,
        to: "acme.who_are_you",
        status: StatusCode::FORBIDDEN,
    },
]);

/// Everything logged on this thread until the guard goes.
fn listen() -> (
    Arc<Mutex<Vec<u8>>>,
    tracing::Dispatch,
    tracing::subscriber::DefaultGuard,
) {
    // With one subscriber alive, tracing asks only the thread that reaches a log
    // call first, and another test's thread would switch it off for good.
    let second = tracing::Dispatch::new(tracing_subscriber::registry());
    let logged = Logged::default();
    let writer = logged.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (
        logged.0,
        second,
        tracing::subscriber::set_default(subscriber),
    )
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_route_can_rename_its_refusals() {
    let world = World::new().await;
    let (accounts, mail, _, router) = shop(&world).await;
    let mut browser = signed_in(&accounts, &mail, &router, ROBIN).await;
    let old = Router::new()
        .route("/v1/auth/old/code", post(request_code::<Acme>))
        .layer(Extension(OLD_CODES))
        .with_state(web(&accounts));
    let access = browser.access.take();
    browser = Client::browser(from(old.merge(router), HERE));
    let no = browser
        .post("/old/code", json!({ "purpose": "password_change" }))
        .await;
    assert_eq!(no.told(), (403, "acme.who_are_you"));
    browser.access = access;

    // One code, two reasons, and a third the table does not name.
    let (logged, _second, listening) = listen();
    for (body, renamed, reason) in [
        (
            json!({ "purpose": "nonsense" }),
            (404, "acme.no_such_thing"),
            "unknown_purpose",
        ),
        (
            json!({ "purpose": "passkey_remove" }),
            (422, "acme.which_one"),
            "target_does_not_fit",
        ),
        (
            json!({ "purpose": "login" }),
            (400, "auth.bad_request"),
            "purpose_gives_no_proof",
        ),
    ] {
        let shared = browser.post("/code", body.clone()).await;
        assert_eq!(shared.told(), (400, "auth.bad_request"));
        logged.lock().unwrap().clear();
        let no = browser.post("/old/code", body).await;
        assert_eq!(no.told(), renamed);
        assert_eq!(no.response.header("x-error-code"), Some(renamed.1));
        assert_eq!(
            no.body["message"], shared.body["message"],
            "only code and status change"
        );
        assert!(!no.text.contains(reason));
        let logged = String::from_utf8(logged.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains(reason) && logged.contains("auth.bad_request"),
            "{logged}"
        );
    }
    drop(listening);

    // A renamed limit still says how long to wait.
    for _ in 0..5 {
        browser
            .post("/old/code", json!({ "purpose": "password_change" }))
            .await
            .ok();
    }
    let no = browser
        .post("/old/code", json!({ "purpose": "password_change" }))
        .await;
    assert_eq!(no.told(), (400, "acme.slow_down"));
    assert!(no.response.header("retry-after").is_some());
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn nothing_secret_is_logged() {
    let world = World::new().await;
    let (accounts, mail, google, router) = shop(&world).await;
    let robin = member(&world, "robin", &["learner"]).await;
    let (logged, _second, listening) = listen();
    let mut secrets = vec![PASSWORD.to_string()];
    let mut browser = Client::browser(router.clone());
    browser.post("/login", login(ROBIN)).await.ok();
    browser.get("/csrf").await.ok();
    browser.post("/refresh", json!({})).await.ok();
    let setup = browser.post("/app", json!({})).await.ok();
    let secret = setup["secret"].as_str().unwrap();
    let typed = Phone::scan(secret).shows(0);
    let finish = json!({ "setup_state_id": setup["setup_state_id"], "code": typed });
    let on = browser.post("/app/finish", finish).await.ok();
    secrets.push(secret.to_string());
    let recovery = on["recovery_codes"].as_array().unwrap().iter();
    secrets.extend(recovery.map(|code| code.as_str().unwrap().to_string()));
    let start = browser.post("/google", json!({})).await.ok();
    let back = agree(&google, &start, "", &workspace("g-9", "zed@acme.example"));
    secrets.push(back["state"].as_str().unwrap().to_string());
    secrets.push(back["code"].as_str().unwrap().to_string());
    // Bodies that cannot be read, with a secret where something else belongs.
    for (path, body) in [
        (
            "/login",
            json!({ "email": ROBIN, "password": { "is": PASSWORD } }),
        ),
        (
            "/login",
            json!({ "email": ROBIN, "password": PASSWORD, "second_factor": PASSWORD }),
        ),
        (
            "/reset/finish",
            json!({ "proof_id": PASSWORD, "password": PASSWORD }),
        ),
    ] {
        let no = browser.post(path, body).await;
        assert_eq!(no.told(), (400, "auth.validation_failed"));
        assert!(!no.text.contains(PASSWORD), "{}", no.text);
    }
    secrets.extend(browser.cookies.iter().map(|(_, value)| value.clone()));
    secrets.retain(|secret| secret != "1");
    secrets.extend(browser.access.clone());
    secrets.extend(mail.all_codes());
    accounts.finish_sending().await;
    drop(listening);
    let logged = String::from_utf8(logged.lock().unwrap().clone()).unwrap();
    assert!(logged.len() > 1000 && robin.name == "robin");
    for secret in secrets {
        assert!(!logged.contains(&secret), "logged {secret}");
    }
    world.done().await;
}

/// Every shared refusal, as the contract's table has it.
const STATUSES: &[(u16, &[&str])] = &[
    (429, &["auth.rate_limited"]),
    (
        401,
        &[
            "auth.session_expired",
            "auth.session_revoked",
            "auth.token_invalid",
            "auth.token_malformed",
            "auth.token_not_yet_valid",
            "auth.token_fingerprint_mismatch",
            "auth.missing_refresh_token",
            "auth.unauthorized",
        ],
    ),
    (
        403,
        &[
            "auth.forbidden",
            "auth.recent_sign_in_required",
            "auth.email_not_verified",
            "auth.email_change.not_allowed",
            "auth.mfa_required",
            "auth.mfa_enrolment_required",
            "auth.mfa_enrolment_closed",
            "auth.csrf.invalid",
        ],
    ),
    (404, &["auth.session_not_found"]),
    (
        409,
        &[
            "auth.password.exists",
            "auth.sign_in_method.last_method",
            "auth.last_mfa_factor",
            "auth.email_change.address_unavailable",
        ],
    ),
    (412, &["resource.precondition_failed"]),
    (428, &["resource.precondition_required"]),
    (500, &["auth.internal", "auth.email_send_failed"]),
    (
        400,
        &[
            "auth.bad_request",
            "auth.wrong_credentials",
            "auth.wrong_password",
            "auth.2fa_required",
            "auth.2fa_invalid",
            "auth.2fa_not_set_up",
            "auth.challenge_invalid",
            "auth.email_entry.invalid",
            "auth.password_reset.invalid_code",
            "auth.email_totp.invalid_code",
            "auth.email_totp.code_expired",
            "auth.email_totp.no_active_code",
            "auth.email_totp.too_many_attempts",
            "auth.sensitive_action.proof_invalid",
            "auth.account_suspended",
            "auth.account_deleted",
            "auth.password_weak",
            "auth.password_compromised",
            "auth.password_same_as_current",
            "auth.email_change.same_address",
            "auth.oauth_access_denied",
            "auth.oauth_error",
            "auth.oauth_already_connected",
            "auth.oauth_not_connected",
            "auth.passkey_authentication_failed",
            "auth.passkey_credential_not_found",
            "auth.passkey_registration_failed",
            "auth.passkey_counter_regression",
            "auth.user_not_found",
        ],
    ),
];

/// Acme's own handler, which answers as the shared ones do.
async fn refuses(
    call: Call<Acme>,
    axum::extract::Path(n): axum::extract::Path<usize>,
) -> axum::response::Response {
    let codes = STATUSES.iter().flat_map(|(_, codes)| codes.iter());
    let code = codes.copied().nth(n).unwrap();
    call.refuse(super::refusal::refused(code, "a_reason"))
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn each_refusal_has_its_status() {
    let world = World::new().await;
    let router: Router = Router::new()
        .route("/v1/auth/refuses/{n}", post(refuses))
        .with_state(web(&world.accounts));
    let mut browser = Client::browser(router);
    let mut n = 0;
    for (status, codes) in STATUSES {
        for code in *codes {
            let no = browser.post(&format!("/refuses/{n}"), json!({})).await;
            assert_eq!(no.told(), (*status, *code));
            assert_eq!(no.response.header("x-error-code"), Some(*code));
            assert!(!no.text.contains("a_reason"));
            assert_eq!(no.body.as_object().unwrap().len(), 2);
            n += 1;
        }
    }
    world.done().await;
}
