//! Signing in and linking with the scripted Google, through only the public
//! surface an app's tests use. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth scripted_google
//! ```

#![cfg(feature = "testing")]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::{PgConnection, SqlSafeStr};
use underlay_auth::accounts::{
    AccountCode, AccountMailer, AccountNotice, AccountProduct, AccountSettings, Accounts,
    AuthOutcome, Caller, DeviceKind, EmailFactor, FactorSetup, FlowError, MailError, Method,
    ProductRefusal, ProvedIdentity, SecondFactor, SignIn, SignInPolicy,
};
use underlay_auth::jwt::{JwtConfig, JwtService};
use underlay_auth::testing::{elsewhere, gmail, workspace, ScriptedGoogle};
use underlay_auth::{AuthResult, SecretCipher};
use underlay_core::Uuid;
use underlay_testing::TestDbServer;

const STORED_SHAPES: &str = include_str!("../migrations/0004_account_stored_shapes.sql");
const PASSWORD_COST: &str = include_str!("../migrations/0005_password_cost_index.sql");
const REMOVED: &str = include_str!("../migrations/0006_create_removed_credential.sql");
const LAST_ACTIVE: &str = include_str!("../migrations/0007_add_user_last_active_at.sql");
const REDIRECT: &str = "https://acme.example/google";
const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc";

struct App;

#[async_trait]
impl AccountProduct for App {
    type SignUp = ();

    async fn roles(&self, _: &mut PgConnection, _: Uuid) -> AuthResult<Vec<String>> {
        Ok(vec!["member".to_string()])
    }

    fn policy_for(&self, role: &str) -> Option<SignInPolicy> {
        (role == "member").then_some(SignInPolicy {
            password: false,
            passkey: false,
            email_entry: true,
            google: true,
            second_factor: SecondFactor::WhenEnrolled,
            factor_setup: FactorSetup::AnyTime,
            email_as_second_factor: EmailFactor::Never,
            change_own_email: false,
            session_limit: None,
        })
    }

    async fn may_create(
        &self,
        _: &mut PgConnection,
        _: &ProvedIdentity,
        _: Option<&()>,
    ) -> Result<(), ProductRefusal> {
        Ok(())
    }

    async fn created(
        &self,
        _: &mut PgConnection,
        _: Uuid,
        _: &ProvedIdentity,
        _: Option<&()>,
    ) -> AuthResult<()> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Mail(Arc<Mutex<Vec<AccountCode>>>);

#[async_trait]
impl AccountMailer for Mail {
    async fn send_code(&self, code: AccountCode) -> Result<(), MailError> {
        self.0.lock().unwrap().push(code);
        Ok(())
    }

    async fn save_notice(&self, _: &mut PgConnection, _: &AccountNotice) -> AuthResult<()> {
        Ok(())
    }
}

impl Mail {
    fn code(&self, address: &str) -> String {
        let sent = self.0.lock().unwrap();
        let found = sent
            .iter()
            .rev()
            .find(|code| code.address == address)
            .expect("a code for this address");
        found.code.expose().to_string()
    }
}

fn caller() -> Caller {
    Caller {
        request_id: "req-1".to_string(),
        ip: Some("192.0.2.7".parse().unwrap()),
        user_agent: Some("Acme/1".to_string()),
        origin: None,
        device: DeviceKind::Personal,
    }
}

fn code<T>(result: &Result<T, FlowError>) -> &str {
    match result {
        Ok(_) => "ok",
        Err(FlowError::Refused(refusal)) => refusal.code,
        Err(other) => panic!("not a refusal: {other:?}"),
    }
}

async fn database() -> underlay_testing::TestDatabase {
    let migrations = [STORED_SHAPES, PASSWORD_COST, REMOVED, LAST_ACTIVE]
        .into_iter()
        .enumerate()
        .map(|(n, sql)| {
            Migration::new(
                n as i64 + 1,
                "shape".into(),
                MigrationType::Simple,
                sql.into_sql_str(),
                false,
            )
        })
        .collect::<Vec<_>>();
    TestDbServer::new()
        .await
        .expect("test database server")
        .create_database(&Migrator::with_migrations(migrations))
        .await
        .expect("database")
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_app_can_sign_up_sign_in_link_and_refuse_with_the_scripted_google() {
    let db = database().await;
    let (config, _) = JwtConfig::generate().unwrap();
    let jwt = JwtService::new(config).unwrap();
    let mail = Mail::default();
    let google = ScriptedGoogle::start(REDIRECT).await;
    let cipher = SecretCipher::from_key_string("KEY", KEY).unwrap();
    let accounts = Accounts::new(db.pool().clone(), jwt, App, AccountSettings::new())
        .unwrap()
        .with_google(google.service(), cipher)
        .with_mailer(mail.clone(), [7u8; 32])
        .unwrap();
    let me = caller();

    // Sign up with a Gmail address: Google speaks for it, so there is no code.
    let start = accounts.google_start(&me, None).await.unwrap();
    let back = google.agree(&start.authorization_url, &gmail("robin", "robin@gmail.com"));
    let signed_in = match accounts
        .google_finish(&me, &back.callback(Some(start.cookie.expose())), None)
        .await
        .unwrap()
    {
        SignIn::Done(signed_in) => signed_in,
        other => panic!("{other:?}"),
    };
    assert_eq!(signed_in.auth_outcome, AuthOutcome::Signup);
    assert!(signed_in.methods.contains(&Method::Google));

    // An address Google verified but does not speak for needs a code, and
    // google_confirm finishes in the same browser.
    let start = accounts.google_start(&me, None).await.unwrap();
    let back = google.agree(
        &start.authorization_url,
        &elsewhere("pat", "pat@acme.example"),
    );
    let attempt = match accounts
        .google_finish(&me, &back.callback(Some(start.cookie.expose())), None)
        .await
        .unwrap()
    {
        SignIn::NeedsEmailCode(pending) => pending.attempt_id,
        other => panic!("{other:?}"),
    };
    accounts.finish_sending().await;
    let typed = mail.code("pat@acme.example");
    let pat = accounts
        .google_confirm(&me, Some(start.cookie.expose()), attempt, &typed, None)
        .await
        .unwrap();
    assert_eq!(pat.auth_outcome, AuthOutcome::Signup);
    assert!(pat.methods.contains(&Method::Google));

    // Sign up another way, then link a Google account with add_google_finish.
    let started = accounts
        .email_entry_start(&me, "sam@acme.example", None)
        .await
        .unwrap();
    accounts.finish_sending().await;
    let typed = mail.code("sam@acme.example");
    let sam = accounts
        .email_entry_finish(&me, started.attempt_id, &typed, None, None)
        .await
        .unwrap();
    let start = accounts
        .add_google_start(sam.account, sam.session, None, None)
        .await
        .unwrap();
    let back = google.agree(
        &start.authorization_url,
        &workspace("sam-google", "sam@acme.example"),
    );
    accounts
        .add_google_finish(
            &me,
            sam.account,
            sam.session,
            &back.callback(Some(start.cookie.expose())),
        )
        .await
        .unwrap();
    let status = accounts.google_status(sam.account).await.unwrap().unwrap();
    assert_eq!(status.address.as_deref(), Some("sam@acme.example"));

    // Saying no to Google is passed on as access_denied.
    let start = accounts.google_start(&me, None).await.unwrap();
    let back = google.deny(&start.authorization_url);
    let refused = accounts
        .google_finish(&me, &back.callback(Some(start.cookie.expose())), None)
        .await;
    assert_eq!(code(&refused), "auth.oauth_access_denied");

    // The token and profile calls can be made to fail.
    for fail in [
        ScriptedGoogle::fail_tokens as fn(&ScriptedGoogle),
        ScriptedGoogle::fail_profile,
    ] {
        let start = accounts.google_start(&me, None).await.unwrap();
        let back = google.agree(
            &start.authorization_url,
            &workspace("robin", "robin@acme.example"),
        );
        fail(&google);
        let failed = accounts
            .google_finish(&me, &back.callback(Some(start.cookie.expose())), None)
            .await;
        assert_eq!(code(&failed), "auth.oauth_error");
        google.stop_failing();
    }

    db.cleanup().await.unwrap();
}
