//! The contract's four invented apps, each mounting its own handlers. `#[ignore]`d by
//! default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::http_app_tests::
//! ```

use std::num::NonZeroU32;
use std::time::Duration;

use async_trait::async_trait;
use axum::routing::{get, post};
use axum::{Extension, Router};
use serde_json::{json, Value};
use sqlx::PgConnection;
use underlay_core::Uuid;

use super::code_tests::*;
use super::email_entry_tests::*;
use super::google_support::{workspace, Google, REDIRECT};
use super::http::*;
use super::http_client::*;
use super::passkey_tests::service;
use super::password_tests::*;
use super::policy_tests::open_policy;
use super::postgres_tests::{add_user, count, exec};
use super::session_tests::*;
use super::*;
use crate::AuthResult;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Which {
    Lantern,
    Fernmark,
    Tidewell,
    Northfold,
}
use Which::*;

/// One of them. The people it knows of are rows of `auth.acme_invitation`.
struct App(Which);

#[derive(serde::Deserialize)]
struct SignUp {
    #[serde(default)]
    age_confirmed: bool,
}

fn limit(sessions: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(sessions)
}

#[async_trait]
impl AccountProduct for App {
    type SignUp = SignUp;

    async fn roles(&self, conn: &mut PgConnection, account: Uuid) -> AuthResult<Vec<String>> {
        let mut roles: Vec<String> =
            sqlx::query_scalar("SELECT role FROM auth.acme_role WHERE user_id = $1 ORDER BY role")
                .bind(account.into_inner())
                .fetch_all(conn)
                .await
                .unwrap();
        if roles.is_empty() {
            roles.push("ordinary".to_string());
        }
        Ok(roles)
    }

    fn policy_for(&self, role: &str) -> Option<SignInPolicy> {
        let ordinary = SignInPolicy {
            password: false,
            google: self.0 == Lantern,
            email_as_second_factor: EmailFactor::Never,
            ..open_policy()
        };
        Some(match (self.0, role) {
            (Lantern, "ordinary") => SignInPolicy {
                session_limit: limit(2),
                ..ordinary
            },
            (Fernmark, "ordinary") => SignInPolicy {
                session_limit: limit(3),
                ..ordinary
            },
            (Tidewell, "ordinary") => ordinary,
            (Northfold, "ordinary") => SignInPolicy {
                second_factor: SecondFactor::ForAreas,
                ..ordinary
            },
            // Staff, assessors and managers.
            (Lantern | Fernmark | Tidewell, "trusted") => SignInPolicy::default(),
            // An officer reads ordinary pages like any member.
            (Northfold, "trusted") => SignInPolicy {
                second_factor: SecondFactor::ForAreas,
                factor_setup: FactorSetup::WhileOpen,
                ..ordinary
            },
            _ => return None,
        })
    }

    async fn may_create(
        &self,
        conn: &mut PgConnection,
        who: &ProvedIdentity,
        answers: Option<&SignUp>,
    ) -> Result<(), ProductRefusal> {
        let listed = sqlx::query("SELECT 1 FROM auth.acme_invitation WHERE word = $1")
            .bind(&who.email)
            .fetch_optional(conn)
            .await
            .unwrap()
            .is_some();
        let (may, code) = match self.0 {
            Lantern => (answers.is_some_and(|a| a.age_confirmed), "lantern.age"),
            Fernmark => (listed, "fernmark.not_on_a_list"),
            Tidewell => (listed, "tidewell.not_invited"),
            Northfold => (false, "northfold.not_a_member"),
        };
        may.then_some(()).ok_or_else(|| ProductRefusal {
            code: code.to_string(),
            http_status: 403,
            message: "Not here".to_string(),
        })
    }

    async fn created(
        &self,
        _: &mut PgConnection,
        _: Uuid,
        _: &ProvedIdentity,
        _: Option<&SignUp>,
    ) -> AuthResult<()> {
        Ok(())
    }
}

/// None of them adds to the reply.
impl SignedInFields for App {
    type Fields = NoFields;
}

fn entry() -> Router<AccountsHttp<App>> {
    Router::new()
        .route("/entry", post(email_entry_start::<App>))
        .route("/entry/finish", post(email_entry_finish::<App>))
        .route("/csrf", get(csrf_token::<App>))
        .route("/refresh", post(refresh::<App>))
        .route("/logout", post(sign_out::<App>))
}

fn staff_login() -> Router<AccountsHttp<App>> {
    Router::new()
        .route("/login", post(password_sign_in::<App>))
        .route("/login/second", post(second_factor::<App>))
        .route("/first/app", post(first_authenticator_start::<App>))
        .route("/first/app/finish", post(first_authenticator_finish::<App>))
}

fn app(world: &World, which: Which, settings: AccountSettings) -> (Accounts<App>, Mailbox) {
    let theirs = whole(world.having(settings.clone()));
    // The same parts, for another product.
    let Accounts {
        pool,
        jwt,
        codes,
        authenticator,
        ..
    } = theirs.0;
    let accounts = Accounts::new(pool, jwt, App(which), settings).unwrap();
    let accounts = Accounts {
        codes,
        authenticator,
        ..accounts
    };
    (accounts, theirs.1)
}

fn at(routes: Router<AccountsHttp<App>>, accounts: &Accounts<App>) -> Router {
    let routes = Router::new().nest("/v1/auth", routes);
    from(routes.with_state(web(accounts)), "192.0.2.7")
}

async fn invite(world: &World, address: &str) {
    let sql = format!("INSERT INTO auth.acme_invitation VALUES ('{address}')");
    exec(world.pool(), sql).await;
}

/// Someone trusted with an authenticator and [`PASSWORD`].
async fn trusted(world: &World, name: &str) -> Phone {
    let who = member(world, name, &["trusted"]).await;
    Phone::add(world, who.id).await
}

async fn staff_sign_in(client: &mut Client, address: &str, phone: &Phone) {
    let asked = client
        .post("/login", json!({ "email": address, "password": PASSWORD }))
        .await
        .ok();
    assert_eq!(asked["status"], "second_factor");
    assert_eq!(asked["choices"], json!(["totp"]));
    let second = json!({ "login_state_id": asked["login_state_id"], "code": phone.shows(0) });
    let done = client.post("/login/second", second).await.ok();
    assert_eq!(done["roles"], json!(["trusted"]));
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn lantern_takes_anyone_of_age_by_email_or_google() {
    let world = World::new().await;
    let google = Google::start(REDIRECT).await;
    let (accounts, mail) = app(&world, Lantern, AccountSettings::new());
    let served = google.serves(world.accounts.clone()).google;
    let accounts = Accounts {
        google: served,
        ..accounts
    };
    let routes = entry()
        .merge(staff_login())
        .route("/google", post(google_start::<App>))
        .route("/google/finish", post(google_finish::<App>));
    let router = at(routes, &accounts);
    let ada = "ada@lantern.example";

    let mut learner = Client::browser(router.clone());
    let no = learner.enter(&accounts, &mail, ada).await;
    assert_eq!(no.told(), (403, "lantern.age"));
    let start = learner.post("/google", json!({})).await.ok();
    let back = google.agree(
        start["authorization_url"].as_str().unwrap(),
        &workspace("g-ada", ada),
    );
    let answers = json!({ "state": back.state, "code": back.code,
                          "answers": { "age_confirmed": true } });
    let done = learner.post("/google/finish", answers).await.ok();
    assert_eq!(done["auth_outcome"], "signup");

    // Two sessions at once, and the third ends the first.
    let mut others = [
        Client::browser(router.clone()),
        Client::browser(router.clone()),
    ];
    for other in &mut others {
        other.enter(&accounts, &mail, ada).await.ok();
    }
    learner.get("/csrf").await.ok();
    let no = learner.post("/refresh", json!({})).await;
    assert_eq!(no.told(), (401, "auth.session_revoked"));

    let phone = trusted(&world, "staff").await;
    let mut staff = Client::browser(router);
    staff_sign_in(&mut staff, "staff@acme.example", &phone).await;
    let no = staff.post("/passkey", json!({})).await;
    assert_eq!(no.status, 404, "it has not mounted that");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn fernmark_has_centre_lists_and_exam_rooms() {
    let world = World::new().await;
    let (accounts, mail) = app(&world, Fernmark, AccountSettings::new());
    let router = at(entry().merge(staff_login()), &accounts);
    let exam_room = router.clone().layer(Extension(DeviceKind::Shared));
    invite(&world, "bo@centre.example").await;

    let mut stranger = Client::browser(router.clone());
    let no = stranger.enter(&accounts, &mail, "zed@centre.example").await;
    assert_eq!(no.told(), (403, "fernmark.not_on_a_list"));
    let mut home = Client::browser(router.clone());
    let done = home.enter(&accounts, &mail, "bo@centre.example").await;
    assert!(done.cookie("refresh_token").unwrap().contains("Max-Age"));
    let mut machine = Client::browser(exam_room);
    let done = machine.enter(&accounts, &mail, "bo@centre.example").await;
    assert!(!done.cookie("refresh_token").unwrap().contains("Max-Age"));
    let ends: chrono::DateTime<chrono::Utc> = done.ok()["refresh_token_expires_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    // The latest end is counted from the database clock, so the bound is too.
    let db_now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(world.pool())
        .await
        .unwrap();
    assert!(ends <= db_now + Duration::from_secs(24 * 3600));

    // An assessor never gets in by email alone.
    let phone = trusted(&world, "assessor").await;
    let mut assessor = Client::browser(router);
    let no = assessor
        .enter(&accounts, &mail, "assessor@acme.example")
        .await;
    assert_eq!(no.told(), (400, "auth.email_entry.invalid"));
    staff_sign_in(&mut assessor, "assessor@acme.example", &phone).await;
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn tidewell_invites_people_to_shared_tablets() {
    let world = World::new().await;
    let hour = Duration::from_secs(3600);
    let settings = AccountSettings::new().with_shared_device(10 * hour, Some(hour / 2));
    let (accounts, mail) = app(&world, Tidewell, settings);
    let routes = entry().merge(staff_login());
    let router = at(routes, &accounts).layer(Extension(DeviceKind::Shared));

    let mut tablet = Client::browser(router.clone());
    let no = tablet.enter(&accounts, &mail, "cy@tide.example").await;
    assert_eq!(no.told(), (403, "tidewell.not_invited"));
    invite(&world, "cy@tide.example").await;
    next_hour(&world).await;
    let done = tablet.enter(&accounts, &mail, "cy@tide.example").await.ok();
    let session = id(&done["session_id"]);
    let row = world.row(session).await;
    assert_eq!(row["device_kind"], "shared");
    assert_eq!(row["idle_timeout_secs"], 1800);
    tablet.get("/csrf").await.ok();
    tablet.post("/refresh", json!({})).await.ok();
    world
        .set(session, "last_used_at = now() - interval '31 minutes'")
        .await;
    let no = tablet.post("/refresh", json!({})).await;
    assert_eq!(no.told(), (401, "auth.session_expired"));

    let phone = trusted(&world, "manager").await;
    staff_sign_in(&mut Client::browser(router), "manager@acme.example", &phone).await;
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn northfold_knows_its_members_and_raises_its_officers() {
    let world = World::new().await;
    let (accounts, mail) = app(&world, Northfold, AccountSettings::new());
    let accounts = accounts.with_passkeys(service());
    let routes = entry()
        .route("/raise/app", post(raise_by_authenticator::<App>))
        .route("/passkey", post(passkey_start::<App>));
    let router = at(routes, &accounts);

    let mut stranger = Client::browser(router.clone());
    let no = stranger.enter(&accounts, &mail, "zed@north.example").await;
    assert_eq!(no.told(), (403, "northfold.not_a_member"));
    assert_eq!(count(world.pool(), "auth.users").await, 0);
    add_user(world.pool(), "di@north.example").await;
    let mut di = Client::browser(router.clone());
    let done = di.enter(&accounts, &mail, "di@north.example").await.ok();
    assert_eq!(done["auth_outcome"], "signin");
    assert_eq!(done["second_factor"]["until"], Value::Null);

    // An officer comes in like any member, and proves more for an area.
    let phone = trusted(&world, "officer").await;
    let mut officer = Client::browser(router.clone());
    let done = officer
        .enter(&accounts, &mail, "officer@acme.example")
        .await;
    let done = done.ok();
    assert_eq!(done["second_factor"]["enrolled"], true);
    let (account, session) = (id(&done["user"]["id"]), id(&done["session_id"]));
    let closed = accounts.require_second_factor(account, session).await;
    assert_eq!(code(&closed), "auth.mfa_required");
    let raised = officer
        .post("/raise/app", json!({ "code": phone.shows(0) }))
        .await
        .ok();
    assert!(raised["second_factor"]["until"].is_string());
    let open = accounts.require_second_factor(account, session).await;
    assert_eq!(code(&open), "ok");

    // Both of its sites start a passkey, and nobody else's does.
    for (site, status) in [
        (SHOP, 200),
        ("https://admin.acme.example", 200),
        ("https://acme.example.evil.example", 403),
    ] {
        let mut browser = Client::browser(router.clone());
        browser.headers[0].1 = site.to_string();
        let answer = browser.post("/passkey", json!({})).await;
        assert_eq!(answer.status, status, "{site}");
    }
    world.done().await;
}
