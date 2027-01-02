//! Postgres tests for sessions. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::session_
//! ```

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use underlay_core::Uuid;
use underlay_testing::TestDatabase;

use super::policy_tests::open_policy;
use super::postgres_tests::{add_user, count, exec, migrated};
use super::*;
use crate::jwt::{token_fingerprint, JwtConfig, JwtService};
use crate::session::{
    AccountProvider, AccountState, AccountStatus, SessionRecord, SessionRepository, SessionService,
    SessionServiceConfig, Tokens,
};
use crate::{AuthError, AuthProvider, AuthResult};

pub(super) const SECOND_FACTORS: [SecondFactor; 3] = [
    SecondFactor::WhenEnrolled,
    SecondFactor::Always,
    SecondFactor::ForAreas,
];
const EMAIL_FACTORS: [EmailFactor; 3] = [
    EmailFactor::Never,
    EmailFactor::WhenNoneEnrolled,
    EmailFactor::Always,
];

/// An invented product. Its roles are rows of `auth.acme_role`. A role is either
/// a name below or `<second factor>/<email factor>` for an otherwise open policy.
#[derive(Clone, Default)]
pub(super) struct Acme {
    pub heard: Arc<Mutex<Vec<String>>>,
    /// Makes the product's step fail.
    pub broken: Arc<Mutex<bool>>,
}

/// What someone tells Acme when they sign up.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub(super) struct Answers {
    pub role: Option<String>,
    pub invitation: Option<String>,
}

impl Acme {
    async fn hear(&self, conn: &mut PgConnection, what: String) -> AuthResult<()> {
        sqlx::query("INSERT INTO auth.acme_audit (what) VALUES ($1)")
            .bind(&what)
            .execute(conn)
            .await
            .unwrap();
        self.heard.lock().unwrap().push(what);
        if *self.broken.lock().unwrap() {
            return Err(AuthError::Internal("acme step failed".to_string()));
        }
        Ok(())
    }
}

#[async_trait]
impl AccountProduct for Acme {
    type SignUp = Answers;

    async fn roles(&self, conn: &mut PgConnection, account: Uuid) -> AuthResult<Vec<String>> {
        let mut roles: Vec<String> =
            sqlx::query_scalar("SELECT role FROM auth.acme_role WHERE user_id = $1 ORDER BY role")
                .bind(account.into_inner())
                .fetch_all(conn)
                .await
                .map_err(|e| AuthError::Internal(e.to_string()))?;
        if roles.is_empty() {
            roles.push("member".to_string());
        }
        Ok(roles)
    }

    fn policy_for(&self, role: &str) -> Option<SignInPolicy> {
        let policy = match role {
            // Everything goes, and a second factor opens areas.
            "member" => SignInPolicy {
                second_factor: SecondFactor::ForAreas,
                ..open_policy()
            },
            "learner" => open_policy(),
            "limited" => SignInPolicy {
                session_limit: NonZeroU32::new(2),
                ..open_policy()
            },
            "officer" => SignInPolicy {
                second_factor: SecondFactor::ForAreas,
                factor_setup: FactorSetup::WhileOpen,
                email_as_second_factor: EmailFactor::Never,
                ..open_policy()
            },
            "staff" => SignInPolicy::default(),
            "googler" => SignInPolicy {
                email_entry: false,
                ..open_policy()
            },
            // Passkeys were allowed once.
            "keyless" => SignInPolicy {
                second_factor: SecondFactor::ForAreas,
                passkey: false,
                ..open_policy()
            },
            "no entry" => SignInPolicy {
                email_entry: false,
                google: false,
                ..open_policy()
            },
            "nothing" => SignInPolicy {
                password: false,
                passkey: false,
                email_entry: false,
                google: false,
                ..open_policy()
            },
            other => {
                let (second, email) = other.split_once('/')?;
                SignInPolicy {
                    second_factor: *SECOND_FACTORS.iter().find(|v| format!("{v:?}") == second)?,
                    email_as_second_factor: *EMAIL_FACTORS
                        .iter()
                        .find(|v| format!("{v:?}") == email)?,
                    ..open_policy()
                }
            }
        };
        Some(policy)
    }

    async fn may_create(
        &self,
        conn: &mut PgConnection,
        who: &ProvedIdentity,
        answers: Option<&Answers>,
    ) -> Result<(), ProductRefusal> {
        self.heard.lock().unwrap().push(format!("asked {who:?}"));
        let refused = |code: &str| ProductRefusal {
            code: code.to_string(),
            http_status: 422,
            message: "Acme says no".to_string(),
        };
        let answers = answers.ok_or_else(|| refused("acme.age_needed"))?;
        if let Some(invitation) = &answers.invitation {
            // It waits for anyone using the same one.
            sqlx::query("SELECT 1 FROM auth.acme_invitation WHERE word = $1 FOR UPDATE")
                .bind(invitation)
                .fetch_optional(conn)
                .await
                .unwrap()
                .ok_or_else(|| refused("acme.not_invited"))?;
        }
        Ok(())
    }

    async fn created(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        who: &ProvedIdentity,
        answers: Option<&Answers>,
    ) -> AuthResult<()> {
        let answers = answers.unwrap();
        if let Some(role) = &answers.role {
            sqlx::query("INSERT INTO auth.acme_role VALUES ($1, $2)")
                .bind(account.into_inner())
                .bind(role)
                .execute(&mut *conn)
                .await
                .unwrap();
            // As the product's own code for giving a role does.
            security_changed(conn, account, SessionEffect::EndAll { reason: "role" }).await?;
        }
        sqlx::query("DELETE FROM auth.acme_invitation WHERE word = $1")
            .bind(&answers.invitation)
            .execute(&mut *conn)
            .await
            .unwrap();
        self.hear(conn, format!("created {account} {}", who.email))
            .await
    }

    async fn signed_in(&self, conn: &mut PgConnection, event: &SignedInEvent) -> AuthResult<()> {
        self.hear(
            conn,
            format!(
                "signed_in {} {} {:?} {:?} {:?} {}",
                event.account,
                event.session,
                event.methods,
                event.auth_outcome,
                event.email_code,
                event.caller.request_id
            ),
        )
        .await
    }

    async fn changed(&self, conn: &mut PgConnection, event: &AccountEvent) -> AuthResult<()> {
        self.hear(
            conn,
            format!(
                "changed {} {:?} {}",
                event.account, event.change, event.caller.request_id
            ),
        )
        .await
    }

    async fn security_alert(
        &self,
        conn: &mut PgConnection,
        alert: &SecurityAlert,
    ) -> AuthResult<()> {
        let SecurityAlert {
            kind,
            scope_key,
            failed_attempts,
            distinct_accounts,
            ..
        } = alert;
        self.hear(
            conn,
            format!("alert {kind:?} [{scope_key}] {failed_attempts} {distinct_accounts}"),
        )
        .await
    }
}

pub(super) struct World {
    pub db: TestDatabase,
    pub jwt: JwtService,
    pub acme: Acme,
    pub accounts: Accounts<Acme>,
}

impl World {
    pub async fn new() -> Self {
        Self::with(AccountSettings::new()).await
    }

    pub async fn with(settings: AccountSettings) -> Self {
        let db = migrated().await;
        sqlx::raw_sql(
            "CREATE TABLE auth.acme_role (user_id UUID NOT NULL REFERENCES auth.users (id),
                 role TEXT NOT NULL, PRIMARY KEY (user_id, role));
             CREATE TABLE auth.acme_audit (what TEXT NOT NULL);
             CREATE TABLE auth.acme_notice (n BIGSERIAL PRIMARY KEY,
                 account UUID NOT NULL REFERENCES auth.users (id) ON DELETE CASCADE,
                 address TEXT NOT NULL, content JSONB NOT NULL);
             CREATE TABLE auth.acme_invitation (word TEXT PRIMARY KEY);
             CREATE TABLE auth.acme_challenge (id UUID PRIMARY KEY);",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let (config, _) = JwtConfig::generate().unwrap();
        let jwt = JwtService::new(config).unwrap();
        let acme = Acme::default();
        let accounts =
            Accounts::new(db.pool().clone(), jwt.clone(), acme.clone(), settings).unwrap();
        Self {
            db,
            jwt,
            acme,
            accounts,
        }
    }

    pub fn pool(&self) -> &PgPool {
        self.db.pool()
    }

    /// The same database and keys with other settings.
    pub fn having(&self, settings: AccountSettings) -> Accounts<Acme> {
        Accounts::new(
            self.pool().clone(),
            self.jwt.clone(),
            self.acme.clone(),
            settings,
        )
        .unwrap()
    }

    /// An account with a password and these roles.
    pub async fn person(&self, name: &str, roles: &[&str]) -> Person {
        let id = add_user(self.pool(), &format!("{name}@acme.example")).await;
        for role in roles {
            exec(
                self.pool(),
                format!("INSERT INTO auth.acme_role VALUES ('{id}', '{role}')"),
            )
            .await;
        }
        self.add_method(id, "password").await;
        Person {
            id,
            name: name.to_string(),
        }
    }

    pub async fn add_method(&self, account: Uuid, kind: &str) -> Uuid {
        let id = Uuid::new_v7();
        exec(
            self.pool(),
            format!(
                "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata) \
                 VALUES ('{id}', '{account}', '{kind}', 'x', \
                         '{{\"credential_id\": \"{id}\", \"google_user_id\": \"{id}\"}}')"
            ),
        )
        .await;
        id
    }

    pub async fn sign_in(&self, who: &Person) -> SignedIn {
        self.try_sign_in(who, password()).await.unwrap()
    }

    pub async fn try_sign_in(
        &self,
        who: &Person,
        proofs: SignInProofs,
    ) -> Result<SignedIn, FlowError> {
        let version = self.version(who.id).await;
        let tx = self.accounts.begin().await?;
        self.accounts
            .start_session(tx, new_session(who.id, version, proofs))
            .await
    }

    pub async fn version(&self, account: Uuid) -> i32 {
        sqlx::query_scalar("SELECT security_version FROM auth.users WHERE id = $1")
            .bind(account.into_inner())
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    pub async fn raise(
        &self,
        account: Uuid,
        session: Uuid,
        proof: RaiseProof,
    ) -> Result<RenewedSession, FlowError> {
        let security_version = Some(self.version(account).await);
        let tx = self.accounts.begin().await?;
        self.accounts
            .raise_session(
                tx,
                Raise {
                    caller: caller(),
                    account,
                    session,
                    security_version,
                    proof,
                },
            )
            .await
    }

    pub async fn row(&self, session: Uuid) -> Value {
        sqlx::query_scalar("SELECT to_jsonb(s) FROM auth.session AS s WHERE id = $1")
            .bind(session.into_inner())
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    pub async fn set(&self, session: Uuid, change: &str) {
        exec(
            self.pool(),
            format!("UPDATE auth.session SET {change} WHERE id = '{session}'"),
        )
        .await;
    }

    /// End a session as older code may: in both columns, with nothing else said.
    pub async fn sign_out(&self, session: Uuid) {
        self.set(session, "is_active = FALSE, status = 'revoked'")
            .await;
    }

    pub async fn last_active(&self, account: Uuid) -> Option<DateTime<Utc>> {
        self.accounts.last_active_at(account).await.unwrap()
    }

    pub async fn live(&self, account: Uuid) -> Vec<Uuid> {
        let sessions = self.accounts.sessions(account).await.unwrap();
        sessions.into_iter().map(|s| s.session).collect()
    }

    pub async fn area(&self, account: Uuid, session: Uuid) -> &'static str {
        code(&self.accounts.require_second_factor(account, session).await)
    }

    pub async fn done(self) {
        self.db.cleanup().await.unwrap();
    }
}

pub(super) struct Person {
    pub id: Uuid,
    pub name: String,
}

impl Person {
    pub fn emailed(&self) -> EmailedCode {
        EmailedCode {
            address: format!("{}@acme.example", self.name),
            id: None,
        }
    }
}

pub(super) fn caller() -> Caller {
    Caller {
        request_id: "req-1".to_string(),
        ip: Some("192.0.2.7".parse().unwrap()),
        user_agent: Some("Acme/1".to_string()),
        origin: None,
        device: DeviceKind::Personal,
    }
}

pub(super) fn new_session(account: Uuid, version: i32, proofs: SignInProofs) -> NewSession {
    NewSession {
        caller: caller(),
        account,
        security_version: Some(version),
        proofs,
        second_factor_requested: false,
        auth_outcome: AuthOutcome::Signin,
    }
}

pub(super) fn password() -> SignInProofs {
    SignInProofs::Password { second: None }
}

pub(super) const AUTHENTICATOR: RaiseProof = RaiseProof::Authenticator(AuthenticatorProof::Code);

/// The refusal's code, or `ok`.
pub(super) fn code<T>(result: &Result<T, FlowError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(FlowError::Refused(refusal)) => refusal.code,
        Err(error) => panic!("not a refusal: {error}"),
    }
}

fn reason<T: std::fmt::Debug>(result: &Result<T, FlowError>) -> (&'static str, &'static str) {
    match result {
        Err(FlowError::Refused(refusal)) => (refusal.code, refusal.reason),
        other => panic!("not a refusal: {other:?}"),
    }
}

fn time(row: &Value, column: &str) -> DateTime<Utc> {
    row[column].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn only_the_listed_proofs_start_a_session() {
    let world = World::new().await;
    let mut checked = 0;
    for second_factor in SECOND_FACTORS {
        for email in EMAIL_FACTORS {
            for (authenticator, passkey) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let case = format!("{second_factor:?}/{email:?}");
                let who = world.person(&format!("p{checked}"), &[&case]).await;
                let google = world.add_method(who.id, "oauth_google").await;
                if authenticator {
                    world.add_method(who.id, "totp").await;
                }
                let key = if passkey {
                    Some(world.add_method(who.id, "passkey").await)
                } else {
                    None
                };

                // One proof is enough under `ForAreas`, or under `WhenEnrolled`
                // with no authenticator.
                let one = match (second_factor, authenticator) {
                    (SecondFactor::ForAreas, _) | (SecondFactor::WhenEnrolled, false) => "ok",
                    _ => "auth.2fa_required",
                };
                // What counts as enrolled for `WhenNoneEnrolled`.
                let enrolled =
                    authenticator || (passkey && second_factor != SecondFactor::WhenEnrolled);
                let by_email = match email {
                    EmailFactor::Always => "ok",
                    EmailFactor::WhenNoneEnrolled if !enrolled => "ok",
                    _ => "auth.forbidden",
                };
                let mut rows = vec![
                    (password(), one),
                    (SignInProofs::Google { credential: google }, one),
                    (
                        SignInProofs::EmailCode {
                            code: who.emailed(),
                            second: None,
                        },
                        one,
                    ),
                    (
                        SignInProofs::Password {
                            second: Some(PasswordSecond::EmailCode(who.emailed())),
                        },
                        by_email,
                    ),
                ];
                for second in [AuthenticatorProof::Code, AuthenticatorProof::RecoveryCode] {
                    rows.push((
                        SignInProofs::Password {
                            second: Some(PasswordSecond::Authenticator(second)),
                        },
                        if authenticator {
                            "ok"
                        } else {
                            "auth.challenge_invalid"
                        },
                    ));
                    rows.push((
                        SignInProofs::EmailCode {
                            code: who.emailed(),
                            second: Some(second),
                        },
                        if authenticator {
                            "ok"
                        } else {
                            "auth.email_entry.invalid"
                        },
                    ));
                }
                if let Some(credential) = key {
                    rows.push((SignInProofs::Passkey { credential }, "ok"));
                }

                for (proofs, expected) in rows {
                    let result = world.try_sign_in(&who, proofs.clone()).await;
                    assert_eq!(
                        code(&result),
                        expected,
                        "{case} {authenticator} {passkey} {proofs:?}"
                    );
                    if let Ok(session) = result {
                        let area = world.area(who.id, session.session).await;
                        let two = session.methods.len() == 2;
                        let passkey_opens = matches!(proofs, SignInProofs::Passkey { .. })
                            && second_factor != SecondFactor::WhenEnrolled;
                        let expected = if two || passkey_opens {
                            "ok"
                        } else if enrolled {
                            "auth.mfa_required"
                        } else {
                            "auth.mfa_enrolment_required"
                        };
                        assert_eq!(
                            area, expected,
                            "{case} {authenticator} {passkey} {proofs:?}"
                        );
                        assert_eq!(session.second_factor.raised_until.is_some(), area == "ok");
                        assert_eq!(session.second_factor.enrolled, enrolled);
                    }

                    // Asking for a second factor never lets anyone in.
                    let two_in_one = !matches!(
                        proofs,
                        SignInProofs::Google { .. }
                            | SignInProofs::Password { second: None }
                            | SignInProofs::EmailCode { second: None, .. }
                    );
                    let mut asked = new_session(who.id, 0, proofs);
                    asked.second_factor_requested = true;
                    let tx = world.accounts.begin().await.unwrap();
                    let result = world.accounts.start_session(tx, asked).await;
                    if two_in_one {
                        assert_eq!(code(&result), expected);
                    } else {
                        assert_eq!(code(&result), "auth.2fa_required");
                    }
                }
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 36);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_method_the_policy_turns_off_does_not_sign_in() {
    let world = World::new().await;
    // Every role has to allow it, and a role nobody wrote a policy for allows little.
    for (n, roles) in [vec!["nothing"], vec!["learner", "nothing"]]
        .iter()
        .enumerate()
    {
        let who = world.person(&format!("p{n}"), roles).await;
        let google = world.add_method(who.id, "oauth_google").await;
        let passkey = world.add_method(who.id, "passkey").await;
        world.add_method(who.id, "totp").await;
        for (proofs, expected) in [
            (password(), "auth.wrong_credentials"),
            (
                SignInProofs::Password {
                    second: Some(PasswordSecond::Authenticator(AuthenticatorProof::Code)),
                },
                "auth.wrong_credentials",
            ),
            (
                SignInProofs::EmailCode {
                    code: who.emailed(),
                    second: Some(AuthenticatorProof::Code),
                },
                "auth.email_entry.invalid",
            ),
            (
                SignInProofs::Google { credential: google },
                "auth.2fa_required",
            ),
            (
                SignInProofs::Passkey {
                    credential: passkey,
                },
                "auth.passkey_authentication_failed",
            ),
        ] {
            let result = world.try_sign_in(&who, proofs).await;
            assert_eq!(reason(&result), (expected, "method_not_allowed"));
        }
        assert!(world.live(who.id).await.is_empty());
    }
    for roles in [vec!["staff"], vec!["ghost"], vec!["learner", "ghost"]] {
        let who = world.person(roles.join("-").as_str(), &roles).await;
        let entry = SignInProofs::EmailCode {
            code: who.emailed(),
            second: None,
        };
        assert_eq!(
            code(&world.try_sign_in(&who, entry).await),
            "auth.email_entry.invalid"
        );
        assert_eq!(
            code(&world.try_sign_in(&who, password()).await),
            "auth.2fa_required"
        );
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_proof_that_stopped_counting_starts_nothing_and_is_given_back() {
    let world = World::new().await;
    let pool = world.pool();
    exec(
        pool,
        "ALTER TABLE auth.users DROP CONSTRAINT users_status_check".to_string(),
    )
    .await;
    let who = world.person("robin", &[]).await;
    let other = world.person("sam", &[]).await;
    let others_key = world.add_method(other.id, "passkey").await;
    let others_google = world.add_method(other.id, "oauth_google").await;
    let key = world.add_method(who.id, "passkey").await;
    let unfinished = world.add_method(who.id, "passkey").await;
    exec(
        pool,
        format!("UPDATE auth.credential SET verified = FALSE WHERE id = '{unfinished}'"),
    )
    .await;
    world.add_method(who.id, "totp").await;
    exec(
        pool,
        format!(
            "UPDATE auth.users SET security_version = 3 WHERE id = '{}'",
            who.id
        ),
    )
    .await;

    let entry = |address: &str| SignInProofs::EmailCode {
        code: EmailedCode {
            address: address.to_string(),
            id: None,
        },
        second: None,
    };
    let two_step = SignInProofs::Password {
        second: Some(PasswordSecond::Authenticator(AuthenticatorProof::Code)),
    };
    let passkey = |credential| SignInProofs::Passkey { credential };
    let google = |credential| SignInProofs::Google { credential };

    let mut rows = Vec::new();
    // A version from before a change, one that never was, and none at all.
    for version in [Some(2), Some(4), None] {
        for (proofs, expected) in [
            (password(), "auth.wrong_credentials"),
            (two_step.clone(), "auth.challenge_invalid"),
            (passkey(key), "auth.passkey_authentication_failed"),
            (entry("robin@acme.example"), "auth.email_entry.invalid"),
            (google(others_google), "auth.challenge_invalid"),
        ] {
            rows.push((who.id, version, proofs, expected, "proof_out_of_date"));
        }
    }
    let gone = "proof_not_on_account";
    rows.extend([
        (
            who.id,
            Some(3),
            passkey(others_key),
            "auth.passkey_authentication_failed",
            gone,
        ),
        (
            who.id,
            Some(3),
            passkey(unfinished),
            "auth.passkey_authentication_failed",
            gone,
        ),
        (
            who.id,
            Some(3),
            google(others_google),
            "auth.challenge_invalid",
            gone,
        ),
        (
            who.id,
            Some(3),
            entry("old@acme.example"),
            "auth.email_entry.invalid",
            "address_changed",
        ),
        (
            Uuid::new_v7(),
            Some(0),
            password(),
            "auth.wrong_credentials",
            "account_missing",
        ),
    ]);

    let attempt = |account, version, proofs| {
        let accounts = &world.accounts;
        async move {
            let mut tx = accounts.begin().await.unwrap();
            assert!(lock_accounts(&mut tx, &[account]).await.unwrap().len() <= 1);
            sqlx::query("INSERT INTO auth.acme_challenge VALUES ($1)")
                .bind(Uuid::new_v7().into_inner())
                .execute(&mut *tx)
                .await
                .unwrap();
            let mut new = new_session(account, 0, proofs);
            new.security_version = version;
            accounts.start_session(tx, new).await
        }
    };
    for (account, version, proofs, expected, why) in rows {
        let result = attempt(account, version, proofs.clone()).await;
        assert_eq!(reason(&result), (expected, why), "{version:?} {proofs:?}");
    }

    // The status is shown only to a proof that still counts, and email entry hides it.
    for (status, expected) in [
        ("suspended", "auth.account_suspended"),
        ("deleted", "auth.account_deleted"),
        ("paused", "auth.unauthorized"),
    ] {
        exec(
            pool,
            format!(
                "UPDATE auth.users SET status = '{status}' WHERE id = '{}'",
                who.id
            ),
        )
        .await;
        for (version, proofs, expected) in [
            (3, password(), expected),
            (3, passkey(key), expected),
            (3, entry("robin@acme.example"), "auth.email_entry.invalid"),
            (2, password(), "auth.wrong_credentials"),
        ] {
            let result = attempt(who.id, Some(version), proofs).await;
            assert_eq!(code(&result), expected, "{status}");
        }
    }
    assert_eq!(count(pool, "auth.session").await, 0);
    assert_eq!(count(pool, "auth.acme_audit").await, 0);
    // Each claim made in the transaction rolled back with the refusal.
    assert_eq!(count(pool, "auth.acme_challenge").await, 0);

    // The address is compared folded, and a claim commits with its session.
    exec(
        pool,
        format!(
            "UPDATE auth.users SET status = 'active', email = 'Robin@acme.example' WHERE id = '{}'",
            who.id
        ),
    )
    .await;
    assert_eq!(
        code(&attempt(who.id, Some(3), entry(" ROBIN@Acme.example ")).await),
        "ok"
    );
    assert_eq!(count(pool, "auth.acme_challenge").await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_new_session_stores_what_the_contract_lists() {
    let world = World::with(
        AccountSettings::new()
            .with_idle_time(Some(Duration::from_secs(7 * 24 * 3600)))
            .with_shared_device(Duration::from_secs(600), Some(Duration::from_secs(1800))),
    )
    .await;
    let who = world.person("robin", &["learner"]).await;
    world.add_method(who.id, "totp").await;
    let code_id = Uuid::new_v7();
    let mut new = new_session(
        who.id,
        0,
        SignInProofs::EmailCode {
            code: EmailedCode {
                id: Some(code_id),
                ..who.emailed()
            },
            second: Some(AuthenticatorProof::RecoveryCode),
        },
    );
    new.auth_outcome = AuthOutcome::Signup;
    let tx = world.accounts.begin().await.unwrap();
    let signed_in = world.accounts.start_session(tx, new.clone()).await.unwrap();

    let row = world.row(signed_in.session).await;
    let at = row["created_at"].clone();
    assert_eq!(row["user_id"], json!(who.id));
    assert_eq!(row["roles"], json!(["learner"]));
    assert_eq!(row["is_active"], json!(true));
    assert_eq!(row["status"], json!("active"));
    assert_eq!(row["ip_address"], json!("192.0.2.7"));
    assert_eq!(row["user_agent"], json!("Acme/1"));
    assert_eq!(row["device_kind"], json!("personal"));
    assert_eq!(row["idle_timeout_secs"], json!(7 * 24 * 3600));
    assert_eq!(row["authenticated_at"], at);
    let created = time(&row, "created_at");
    assert_eq!(
        time(&row, "absolute_expires_at") - created,
        chrono::Duration::days(30)
    );
    let proofs: Vec<SessionProof> = serde_json::from_value(row["auth_methods"].clone()).unwrap();
    assert_eq!(
        proofs,
        [Method::EmailCode, Method::RecoveryCode].map(|method| SessionProof {
            method,
            at: created
        })
    );
    // Only fingerprints of the tokens are stored.
    assert_eq!(
        row["refresh_token_fingerprint"],
        json!(token_fingerprint(&signed_in.tokens.refresh_token))
    );
    assert_eq!(
        row["access_token_fingerprint"],
        json!(token_fingerprint(&signed_in.tokens.access_token))
    );
    let printed = format!("{row} {signed_in:?}");
    assert!(!printed.contains(&signed_in.tokens.access_token));
    assert!(!printed.contains(&signed_in.tokens.refresh_token));

    assert_eq!(signed_in.auth_outcome, AuthOutcome::Signup);
    assert_eq!(signed_in.email_code, Some(code_id));
    assert_eq!(signed_in.roles, ["learner"]);
    assert_eq!(
        *world.acme.heard.lock().unwrap(),
        [format!(
            "signed_in {} {} [EmailCode, RecoveryCode] Signup Some({code_id:?}) req-1",
            who.id, signed_in.session
        )]
    );
    assert_eq!(count(world.pool(), "auth.acme_audit").await, 1);

    // A shared device ends sooner, and its access token no later than it does.
    new.caller.device = DeviceKind::Shared;
    let tx = world.accounts.begin().await.unwrap();
    let shared = world.accounts.start_session(tx, new).await.unwrap();
    let row = world.row(shared.session).await;
    let end = time(&row, "absolute_expires_at");
    assert_eq!(
        end - time(&row, "created_at"),
        chrono::Duration::minutes(10)
    );
    assert_eq!(row["idle_timeout_secs"], json!(1800));
    assert_eq!(row["device_kind"], json!("shared"));
    assert!(shared.access_token_expires_at <= end);
    assert!(end - shared.access_token_expires_at < chrono::Duration::seconds(2));
    assert_eq!(shared.refresh_token_expires_at, end);
    assert_eq!(shared.second_factor.raised_until, Some(end));
    let claims = world
        .jwt
        .verify_access_token(&shared.tokens.access_token)
        .unwrap();
    assert!(claims.common.expires_at as i64 <= end.timestamp());
    let refreshed = world
        .accounts
        .refresh(&caller(), &shared.tokens.refresh_token)
        .await
        .unwrap();
    assert_eq!(refreshed.device, DeviceKind::Shared);
    assert!(refreshed.access_token_expires_at <= end);
    assert_eq!(
        time(&world.row(shared.session).await, "absolute_expires_at"),
        end
    );
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_product_step_that_fails_leaves_nothing_behind() {
    let world = World::new().await;
    let who = world.person("robin", &["limited"]).await;
    world.add_method(who.id, "totp").await;
    let first = world.sign_in_two(&who).await;
    let second = world.sign_in_two(&who).await;
    let before = (
        world.row(first.session).await,
        world.row(second.session).await,
    );
    let audits = count(world.pool(), "auth.acme_audit").await;

    *world.acme.broken.lock().unwrap() = true;
    let version = world.version(who.id).await;
    let failed = [
        world.try_sign_in(&who, two_step()).await.err(),
        world
            .raise(who.id, first.session, AUTHENTICATOR)
            .await
            .err(),
        world
            .accounts
            .sign_out(&caller(), &first.tokens.refresh_token)
            .await
            .err(),
        world
            .accounts
            .end_session(&caller(), who.id, first.session)
            .await
            .err(),
        world
            .accounts
            .sign_out_everywhere(&caller(), who.id, None)
            .await
            .err(),
    ];
    for error in failed {
        assert_eq!(
            error,
            Some(FlowError::Unavailable(AuthError::Internal(
                "acme step failed".to_string()
            )))
        );
    }
    *world.acme.broken.lock().unwrap() = false;
    assert_eq!(
        before,
        (
            world.row(first.session).await,
            world.row(second.session).await
        )
    );
    assert_eq!(count(world.pool(), "auth.session").await, 2);
    assert_eq!(count(world.pool(), "auth.acme_audit").await, audits);
    assert_eq!(world.version(who.id).await, version);
    // The refresh token was not spent by the raise that failed.
    world
        .accounts
        .refresh(&caller(), &first.tokens.refresh_token)
        .await
        .unwrap();
    world.done().await;
}

pub(super) fn two_step() -> SignInProofs {
    SignInProofs::Password {
        second: Some(PasswordSecond::Authenticator(AuthenticatorProof::Code)),
    }
}

impl World {
    pub async fn sign_in_two(&self, who: &Person) -> SignedIn {
        self.try_sign_in(who, two_step()).await.unwrap()
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_limit_ends_only_the_oldest_live_sessions() {
    let world = World::new().await;
    let who = world.person("robin", &["limited"]).await;
    let mut sessions = Vec::new();
    // Six that take no place: each is over in its own way.
    for change in [
        "is_active = FALSE, status = 'revoked'",
        "is_active = FALSE, status = 'expired'",
        "refresh_token_expires_at = now()",
        "absolute_expires_at = now()",
        "absolute_expires_at = NULL, created_at = now() - interval '30 days'",
        "idle_timeout_secs = 1800, last_used_at = now() - interval '31 minutes'",
    ] {
        let session = world.sign_in(&who).await.session;
        world.set(session, change).await;
        sessions.push(session);
    }
    let first = world.sign_in(&who).await.session;
    let second = world.sign_in(&who).await.session;
    assert_eq!(world.live(who.id).await, [second, first]);
    for session in &sessions {
        let reason = &world.row(*session).await["revocation_reason"];
        assert_ne!(reason, &json!("session_cap_exceeded"));
    }

    // An older session that was used most recently is still the oldest.
    world
        .set(first, "last_used_at = now() + interval '1 minute'")
        .await;
    let third = world.sign_in(&who).await.session;
    assert_eq!(world.live(who.id).await, [third, second]);
    let row = world.row(first).await;
    assert_eq!(row["revocation_reason"], json!("session_cap_exceeded"));
    assert_eq!(
        (&row["is_active"], &row["status"]),
        (&json!(false), &json!("revoked"))
    );

    // A lower limit after a role change of someone with more: all but one go.
    let many = world.person("sam", &["learner"]).await;
    for _ in 0..5 {
        world.sign_in(&many).await;
    }
    assert_eq!(world.live(many.id).await.len(), 5);
    exec(
        world.pool(),
        format!(
            "INSERT INTO auth.acme_role VALUES ('{}', 'limited')",
            many.id
        ),
    )
    .await;
    let last = world.sign_in(&many).await.session;
    let live = world.live(many.id).await;
    assert_eq!((live.len(), live[0]), (2, last));
    // Nobody else's sessions moved.
    assert_eq!(world.live(who.id).await, [third, second]);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_session_that_is_not_live_is_refused_everywhere() {
    let world = World::new().await;
    let who = world.person("robin", &[]).await;
    world.add_method(who.id, "totp").await;
    for (change, expected, settled) in [
        (
            "is_active = FALSE, status = 'expired'",
            "auth.session_expired",
            "expired",
        ),
        (
            "is_active = FALSE, status = 'revoked'",
            "auth.session_revoked",
            "revoked",
        ),
        (
            "refresh_token_expires_at = now()",
            "auth.session_expired",
            "expired",
        ),
        (
            "absolute_expires_at = now()",
            "auth.session_expired",
            "expired",
        ),
        (
            "absolute_expires_at = NULL, created_at = now() - interval '30 days'",
            "auth.session_expired",
            "expired",
        ),
        (
            "idle_timeout_secs = 1800, last_used_at = now() - interval '30 minutes'",
            "auth.session_expired",
            "expired",
        ),
    ] {
        let signed_in = world.sign_in_two(&who).await;
        let session = signed_in.session;
        assert_eq!(world.area(who.id, session).await, "ok");
        // A replay inside the window is checked the same way.
        let renewed = world
            .accounts
            .refresh(&caller(), &signed_in.tokens.refresh_token)
            .await
            .unwrap();
        world.set(session, change).await;

        let accounts = &world.accounts;
        let access = accounts.authenticate(&renewed.tokens.access_token).await;
        assert_eq!(code(&access), expected, "{change}");
        assert!(accounts
            .authenticate_bearer(&renewed.tokens.access_token)
            .await
            .is_err());
        assert_eq!(world.area(who.id, session).await, expected);
        let raise = world.raise(who.id, session, AUTHENTICATOR).await;
        assert_eq!(code(&raise), expected);
        assert!(world.live(who.id).await.is_empty());
        let end = accounts.end_session(&caller(), who.id, session).await;
        assert_eq!(code(&end), "auth.session_not_found");
        for token in [&signed_in.tokens, &renewed.tokens] {
            let out = accounts.sign_out(&caller(), &token.refresh_token).await;
            assert_eq!(code(&out), expected);
        }
        for token in [&signed_in.tokens, &renewed.tokens] {
            let refresh = accounts.refresh(&caller(), &token.refresh_token).await;
            assert_eq!(code(&refresh), expected, "{change}");
        }

        settle_ended_sessions(world.pool(), Duration::from_secs(30 * 24 * 3600), 10)
            .await
            .unwrap();
        let row = world.row(session).await;
        assert_eq!(
            (&row["is_active"], &row["status"]),
            (&json!(false), &json!(settled))
        );
        assert!(!row["revoked_at"].is_null() || change.contains("is_active = FALSE, status"));
        exec(
            world.pool(),
            format!("DELETE FROM auth.session WHERE id = '{session}'"),
        )
        .await;
        let access = accounts.authenticate(&renewed.tokens.access_token).await;
        assert_eq!(code(&access), "auth.session_revoked");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn ended_sessions_are_settled_and_live_ones_left() {
    let world = World::new().await;
    let who = world.person("robin", &["learner"]).await;
    let mut rows = Vec::new();
    for (change, status, why) in [
        ("roles = '[\"x\"]'", "active", Value::Null),
        (
            "refresh_token_expires_at = now()",
            "expired",
            json!("refresh_expired"),
        ),
        (
            "absolute_expires_at = now()",
            "expired",
            json!("absolute_timeout"),
        ),
        (
            "idle_timeout_secs = 1800, last_used_at = now() - interval '1 hour'",
            "expired",
            json!("idle_timeout"),
        ),
        // Ended already, so there is nothing to settle.
        (
            "is_active = FALSE, status = 'revoked', revocation_reason = 'password_changed'",
            "revoked",
            json!("password_changed"),
        ),
    ] {
        let session = world.sign_in(&who).await.session;
        world.set(session, change).await;
        rows.push((session, status, why));
    }
    let latest_end = Duration::from_secs(30 * 24 * 3600);
    // One a flow holds is left for the next run.
    let mut flow = world.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM auth.session WHERE id = $1 FOR UPDATE")
        .bind(rows[1].0.into_inner())
        .execute(&mut *flow)
        .await
        .unwrap();
    let settle = || settle_ended_sessions(world.pool(), latest_end, 1);
    assert_eq!(settle().await, Ok(1));
    assert_eq!(settle().await, Ok(1));
    assert_eq!(settle().await, Ok(0));
    flow.rollback().await.unwrap();
    assert_eq!(settle().await, Ok(1));
    assert_eq!(settle().await, Ok(0));
    for (session, status, why) in rows {
        let row = world.row(session).await;
        assert_eq!(row["status"], json!(status));
        assert_eq!(row["is_active"], json!(status == "active"));
        assert_eq!(row["revocation_reason"], why);
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_refresh_rotates_the_tokens_and_nothing_about_the_sign_in() {
    let world = World::new().await;
    let accounts = &world.accounts;
    let who = world.person("robin", &["officer"]).await;
    world.add_method(who.id, "totp").await;
    let first = world.sign_in_two(&who).await;
    world
        .set(
            first.session,
            "last_used_at = now() - interval '1 hour', authenticated_at = now() - interval '2 hours'",
        )
        .await;
    let before = world.row(first.session).await;

    // The product changed a role and forgot to end the sessions: picked up here.
    exec(
        world.pool(),
        format!(
            "INSERT INTO auth.acme_role VALUES ('{}', 'learner')",
            who.id
        ),
    )
    .await;
    let mut moved = caller();
    moved.ip = Some("198.51.100.4".parse().unwrap());
    moved.user_agent = None;
    let second = accounts
        .refresh(&moved, &first.tokens.refresh_token)
        .await
        .unwrap();
    assert_eq!(second.session, first.session);
    assert_eq!(second.roles, ["learner", "officer"]);
    assert_ne!(second.tokens.refresh_token, first.tokens.refresh_token);
    let after = world.row(first.session).await;
    for column in [
        "auth_methods",
        "authenticated_at",
        "absolute_expires_at",
        "idle_timeout_secs",
        "created_at",
        "device_kind",
    ] {
        assert_eq!(before[column], after[column], "{column}");
    }
    assert!(time(&after, "last_used_at") > time(&before, "last_used_at"));
    assert_eq!(after["refresh_token_version"], json!(2));
    assert_eq!(after["ip_address"], json!("198.51.100.4"));
    assert_eq!(after["user_agent"], json!("Acme/1"));
    assert_eq!(
        second.second_factor.raised_until,
        first.second_factor.raised_until
    );

    // Both access tokens work, with the roles of the row.
    for token in [&first.tokens, &second.tokens] {
        let session = accounts.authenticate(&token.access_token).await.unwrap();
        assert_eq!(session.roles, ["learner", "officer"]);
        assert_eq!((session.account, session.session), (who.id, first.session));
    }

    // The previous token gets the same current one back, and writes nothing.
    let replay = accounts
        .refresh(&caller(), &first.tokens.refresh_token)
        .await
        .unwrap();
    assert_eq!(replay.tokens.refresh_token, second.tokens.refresh_token);
    assert_eq!(replay.second_factor, second.second_factor);
    assert_eq!(world.row(first.session).await, after);

    // Two behind is reuse, and ends the session for everyone.
    accounts
        .refresh(&caller(), &second.tokens.refresh_token)
        .await
        .unwrap();
    let reuse = accounts
        .refresh(&caller(), &first.tokens.refresh_token)
        .await;
    assert_eq!(reason(&reuse), ("auth.token_invalid", "refresh_reuse"));
    let row = world.row(first.session).await;
    assert_eq!(row["revocation_reason"], json!("refresh_reuse_detected"));
    assert_eq!(
        (&row["is_active"], &row["status"]),
        (&json!(false), &json!("revoked"))
    );
    assert_eq!(
        code(&accounts.authenticate(&second.tokens.access_token).await),
        "auth.session_revoked"
    );

    // The wrong kind of token, or another key's, changes nothing.
    let session = world.sign_in(&who).await;
    let access = accounts
        .refresh(&caller(), &session.tokens.access_token)
        .await;
    assert_eq!(code(&access), "auth.token_invalid");
    let refresh = accounts.authenticate(&session.tokens.refresh_token).await;
    assert_eq!(code(&refresh), "auth.token_invalid");
    let (config, _) = JwtConfig::generate().unwrap();
    let (forged, _) = JwtService::new(config)
        .unwrap()
        .issue_refresh_token(who.id, session.session, None, 1)
        .unwrap();
    assert_eq!(
        code(&accounts.refresh(&caller(), &forged).await),
        "auth.token_invalid"
    );
    assert_eq!(world.live(who.id).await, [session.session]);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn using_an_account_is_noted_once_an_hour_and_outlives_its_sessions() {
    let world = World::new().await;
    let (accounts, pool) = (&world.accounts, world.pool());
    let who = world.person("robin", &["member"]).await;
    world.add_method(who.id, "totp").await;
    let other = world.person("sam", &["member"]).await;
    let ago = |minutes: i64| {
        let (world, id) = (&world, who.id);
        async move {
            exec(
                pool,
                format!(
                    "UPDATE auth.users SET last_active_at = now() - interval '{minutes} minutes' \
                     WHERE id = '{id}'"
                ),
            )
            .await;
            world.last_active(id).await
        }
    };
    assert_eq!(world.last_active(who.id).await, None);

    // The same moment as the session it starts.
    let first = world.sign_in(&who).await;
    let noted = world.last_active(who.id).await;
    let row = world.row(first.session).await;
    assert_eq!(noted, Some(time(&row, "created_at")));
    assert_eq!(world.last_active(other.id).await, None);

    // Inside the hour neither another sign-in, a refresh nor a raise moves it.
    let recent = ago(59).await;
    let second = world.sign_in(&who).await;
    let token = &second.tokens.refresh_token;
    let second = accounts.refresh(&caller(), token).await.unwrap();
    world
        .raise(who.id, second.session, AUTHENTICATOR)
        .await
        .unwrap();
    assert_eq!(world.last_active(who.id).await, recent);

    // After it, each does.
    ago(60).await;
    let token = &first.tokens.refresh_token;
    let first = accounts.refresh(&caller(), token).await.unwrap();
    let row = world.row(first.session).await;
    let noted = world.last_active(who.id).await;
    assert_eq!(noted, Some(time(&row, "last_used_at")));
    let old = ago(61).await;
    world
        .raise(who.id, second.session, AUTHENTICATOR)
        .await
        .unwrap();
    assert!(world.last_active(who.id).await > old);
    let old = ago(61).await;
    let third = world.sign_in(&who).await;
    assert!(world.last_active(who.id).await > old);

    // A refused refresh notes nothing.
    let old = ago(120).await;
    let access = &first.tokens.access_token;
    assert!(accounts.refresh(&caller(), access).await.is_err());
    assert_eq!(world.last_active(who.id).await, old);

    // Nothing that ends or deletes a session clears it.
    let token = &first.tokens.refresh_token;
    accounts.sign_out(&caller(), token).await.unwrap();
    assert_eq!(world.last_active(who.id).await, old);
    accounts
        .end_session(&caller(), who.id, third.session)
        .await
        .unwrap();
    assert_eq!(world.last_active(who.id).await, old);
    accounts
        .sign_out_everywhere(&caller(), who.id, None)
        .await
        .unwrap();
    assert!(world.live(who.id).await.is_empty());
    assert_eq!(world.last_active(who.id).await, old);
    settle_ended_sessions(pool, Duration::from_secs(1800), 10)
        .await
        .unwrap();
    exec(pool, "DELETE FROM auth.session".into()).await;
    assert_eq!(world.last_active(who.id).await, old);

    let missing = accounts.last_active_at(Uuid::new_v7()).await;
    assert_eq!(code(&missing), "auth.user_not_found");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_refresh_ends_the_session_of_an_account_that_is_not_active() {
    let world = World::new().await;
    exec(
        world.pool(),
        "ALTER TABLE auth.users DROP CONSTRAINT users_status_check".to_string(),
    )
    .await;
    for (status, expected, why) in [
        ("suspended", "auth.account_suspended", "account_suspended"),
        ("deleted", "auth.account_deleted", "account_deleted"),
        ("paused", "auth.unauthorized", "account_status_unknown"),
    ] {
        let who = world.person(status, &[]).await;
        world.add_method(who.id, "totp").await;
        let session = world.sign_in_two(&who).await;
        // Written by code that forgot to end the sessions.
        exec(
            world.pool(),
            format!(
                "UPDATE auth.users SET status = '{status}' WHERE id = '{}'",
                who.id
            ),
        )
        .await;
        assert_eq!(world.area(who.id, session.session).await, expected);
        let raise = world.raise(who.id, session.session, AUTHENTICATOR).await;
        assert_eq!(code(&raise), expected);
        let refresh = world
            .accounts
            .refresh(&caller(), &session.tokens.refresh_token)
            .await;
        assert_eq!(code(&refresh), expected);
        assert_eq!(
            world.row(session.session).await["revocation_reason"],
            json!(why)
        );
        assert!(world.live(who.id).await.is_empty());
    }

    // The account's row is gone and its session was left behind.
    let who = world.person("gone", &[]).await;
    let session = world.sign_in(&who).await;
    for sql in [
        "ALTER TABLE auth.session DROP CONSTRAINT session_user_id_fkey".to_string(),
        format!("DELETE FROM auth.users WHERE id = '{}'", who.id),
    ] {
        exec(world.pool(), sql).await;
    }
    let refresh = world
        .accounts
        .refresh(&caller(), &session.tokens.refresh_token)
        .await;
    assert_eq!(code(&refresh), "auth.session_revoked");

    // A strict client fingerprint refuses without ending anything.
    let strict = world.having(
        AccountSettings::new()
            .with_session(SessionServiceConfig::new().with_refresh_fingerprint_strict(true)),
    );
    let who = world.person("robin", &[]).await;
    let session = world.sign_in(&who).await;
    let mut moved = caller();
    moved.user_agent = Some("Other/1".to_string());
    let refresh = strict.refresh(&moved, &session.tokens.refresh_token).await;
    assert_eq!(code(&refresh), "auth.token_fingerprint_mismatch");
    assert_eq!(world.live(who.id).await, [session.session]);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_lowered_session_is_not_a_fresh_sign_in() {
    let world = World::new().await;
    let who = world.person("robin", &["ForAreas/Always"]).await;
    world.add_method(who.id, "totp").await;
    let kept = world.sign_in(&who).await;
    let lowered = world.sign_in(&who).await;
    let signed_in_at = || async {
        let mut at = Vec::new();
        for session in [&kept, &lowered] {
            let token = &session.tokens.access_token;
            at.push(
                world
                    .accounts
                    .authenticate(token)
                    .await
                    .unwrap()
                    .authenticated_at,
            );
        }
        (at[0], at[1])
    };
    let before = signed_in_at().await;
    let mut tx = world.pool().begin().await.unwrap();
    let effect = SessionEffect::Lower {
        except: Some(kept.session),
    };
    security_changed(&mut tx, who.id, effect).await.unwrap();
    tx.commit().await.unwrap();
    // Not even as fresh as when it was created.
    assert_eq!(
        signed_in_at().await,
        (before.0, DateTime::<Utc>::UNIX_EPOCH)
    );
    // Proving something in it makes it fresh again.
    world
        .raise(who.id, lowered.session, AUTHENTICATOR)
        .await
        .unwrap();
    assert!(signed_in_at().await.1 >= before.1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn raising_opens_areas_in_one_session_until_it_lapses() {
    let world = World::new().await;
    let accounts = &world.accounts;
    let who = world.person("robin", &["ForAreas/Always"]).await;
    let other = world.sign_in(&who).await;
    let entry = SignInProofs::EmailCode {
        code: who.emailed(),
        second: None,
    };

    // Nothing is enrolled, so only an emailed code can raise, after a password.
    let session = world.sign_in(&who).await;
    assert_eq!(
        world.area(who.id, session.session).await,
        "auth.mfa_enrolment_required"
    );
    let key = Uuid::new_v7();
    for (proof, expected) in [
        (AUTHENTICATOR, "auth.2fa_not_set_up"),
        (
            RaiseProof::Passkey { credential: key },
            "auth.2fa_not_set_up",
        ),
        (
            RaiseProof::EmailCode(EmailedCode {
                address: "old@acme.example".to_string(),
                id: None,
            }),
            "auth.2fa_invalid",
        ),
    ] {
        let raise = world.raise(who.id, session.session, proof).await;
        assert_eq!(code(&raise), expected);
    }
    let by_code = world.try_sign_in(&who, entry).await.unwrap();
    let raise = world
        .raise(
            who.id,
            by_code.session,
            RaiseProof::EmailCode(who.emailed()),
        )
        .await;
    assert_eq!(code(&raise), "auth.forbidden");

    let key = world.add_method(who.id, "passkey").await;
    let theirs = world.person("sam", &[]).await;
    let others_key = world.add_method(theirs.id, "passkey").await;
    world.add_method(who.id, "totp").await;
    let raise = world
        .raise(
            who.id,
            session.session,
            RaiseProof::Passkey {
                credential: others_key,
            },
        )
        .await;
    assert_eq!(code(&raise), "auth.passkey_credential_not_found");
    // Someone else's session is the same as none.
    let raise = world.raise(theirs.id, session.session, AUTHENTICATOR).await;
    assert_eq!(code(&raise), "auth.session_revoked");
    assert_eq!(
        world.area(theirs.id, session.session).await,
        "auth.session_revoked"
    );

    for proof in [
        AUTHENTICATOR,
        RaiseProof::Authenticator(AuthenticatorProof::RecoveryCode),
        RaiseProof::Passkey { credential: key },
        RaiseProof::EmailCode(who.emailed()),
    ] {
        let session = world.sign_in(&who).await;
        assert_eq!(
            world.area(who.id, session.session).await,
            "auth.mfa_required"
        );
        world
            .set(
                session.session,
                "created_at = now() - interval '1 hour', authenticated_at = NULL",
            )
            .await;
        let raised = world
            .raise(who.id, session.session, proof.clone())
            .await
            .unwrap();
        let row = world.row(session.session).await;
        let stored: Vec<SessionProof> =
            serde_json::from_value(row["auth_methods"].clone()).unwrap();
        let methods: Vec<Method> = stored.iter().map(|p| p.method).collect();
        assert_eq!(methods, [Method::Password, proof.method()]);
        let at = stored[1].at;
        assert_eq!(time(&row, "authenticated_at"), at);
        assert_eq!(raised.second_factor.proved_at, Some(at));
        assert_eq!(
            raised.second_factor.raised_until,
            Some(at + chrono::Duration::hours(12))
        );
        assert_eq!(world.area(who.id, session.session).await, "ok");
        // Only here, whatever the other session does.
        assert_eq!(world.area(who.id, other.session).await, "auth.mfa_required");
        assert_eq!(
            world.acme.heard.lock().unwrap().last().unwrap(),
            &format!(
                "changed {} {:?} req-1",
                who.id,
                AccountChange::Raised {
                    session: session.session,
                    method: proof.method()
                }
            )
        );

        // The token rotated. A replay of the old one, and a refresh, report the
        // raise and leave it as it is.
        assert_ne!(raised.tokens.refresh_token, session.tokens.refresh_token);
        let replay = accounts
            .refresh(&caller(), &session.tokens.refresh_token)
            .await
            .unwrap();
        assert_eq!(replay.tokens.refresh_token, raised.tokens.refresh_token);
        assert_eq!(replay.second_factor, raised.second_factor);
        let refreshed = accounts
            .refresh(&caller(), &raised.tokens.refresh_token)
            .await
            .unwrap();
        assert_eq!(refreshed.second_factor, raised.second_factor);

        // It lapses to basic without ending the session, and a refresh does not
        // bring it back. Proving again does.
        world
            .set(
                session.session,
                "auth_methods = jsonb_set(auth_methods, '{1,at}', \
                     to_jsonb(now() - interval '12 hours'))",
            )
            .await;
        assert_eq!(
            world.area(who.id, session.session).await,
            "auth.mfa_required"
        );
        let refreshed = accounts
            .refresh(&caller(), &refreshed.tokens.refresh_token)
            .await
            .unwrap();
        assert_eq!(refreshed.second_factor.raised_until, None);
        assert!(refreshed.second_factor.proved_at.is_some());
        assert_eq!(
            world.area(who.id, session.session).await,
            "auth.mfa_required"
        );
        world.raise(who.id, session.session, proof).await.unwrap();
        assert_eq!(world.area(who.id, session.session).await, "ok");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_raise_from_an_old_proof_or_of_an_old_session_is_refused() {
    let world = World::new().await;
    let who = world.person("robin", &[]).await;
    world.add_method(who.id, "totp").await;
    let key = world.add_method(who.id, "passkey").await;
    let session = world.sign_in(&who).await;
    exec(
        world.pool(),
        format!(
            "UPDATE auth.users SET security_version = 1 WHERE id = '{}'",
            who.id
        ),
    )
    .await;
    let before = world.row(session.session).await;
    for security_version in [Some(0), Some(2), None] {
        for (proof, expected) in [
            (AUTHENTICATOR, "auth.2fa_invalid"),
            (RaiseProof::EmailCode(who.emailed()), "auth.2fa_invalid"),
            (
                RaiseProof::Passkey { credential: key },
                "auth.challenge_invalid",
            ),
        ] {
            let tx = world.accounts.begin().await.unwrap();
            let raise = world
                .accounts
                .raise_session(
                    tx,
                    Raise {
                        caller: caller(),
                        account: who.id,
                        session: session.session,
                        security_version,
                        proof,
                    },
                )
                .await;
            assert_eq!(reason(&raise), (expected, "proof_out_of_date"));
        }
    }
    assert_eq!(world.row(session.session).await, before);

    // An older session has no list of proofs, which is basic. So is one with a
    // proof this build does not know.
    for methods in [
        "[]",
        r#"[{"method": "future", "at": "2030-01-01T00:00:00Z"}, 7]"#,
    ] {
        world
            .set(session.session, &format!("auth_methods = '{methods}'"))
            .await;
        assert_eq!(
            world.area(who.id, session.session).await,
            "auth.mfa_required"
        );
        world
            .raise(who.id, session.session, AUTHENTICATOR)
            .await
            .unwrap();
        assert_eq!(world.area(who.id, session.session).await, "ok");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_emailed_raise_stops_counting_once_a_factor_is_enrolled() {
    let world = World::new().await;
    for (n, (role, method, still)) in [
        ("ForAreas/WhenNoneEnrolled", "totp", false),
        ("ForAreas/WhenNoneEnrolled", "passkey", false),
        ("Always/WhenNoneEnrolled", "passkey", false),
        // A passkey is no second factor here, so nothing is enrolled.
        ("WhenEnrolled/WhenNoneEnrolled", "passkey", true),
        ("ForAreas/Always", "totp", true),
    ]
    .into_iter()
    .enumerate()
    {
        let who = world.person(&format!("p{n}"), &[role]).await;
        let session = world
            .try_sign_in(
                &who,
                SignInProofs::Password {
                    second: Some(PasswordSecond::EmailCode(who.emailed())),
                },
            )
            .await
            .unwrap();
        assert_eq!(world.area(who.id, session.session).await, "ok");
        world.add_method(who.id, method).await;
        let expected = if still { "ok" } else { "auth.mfa_required" };
        assert_eq!(
            world.area(who.id, session.session).await,
            expected,
            "{role} {method}"
        );
        let raise = world
            .raise(
                who.id,
                session.session,
                RaiseProof::EmailCode(who.emailed()),
            )
            .await;
        let expected = if still { "ok" } else { "auth.forbidden" };
        assert_eq!(code(&raise), expected, "{role} {method}");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_role_with_areas_leaves_ordinary_sign_in_alone() {
    let world = World::new().await;
    // A member who is also an officer: the area needs a factor, signing in does not,
    // and the officer's "email never" holds for both roles.
    let who = world.person("robin", &["member", "officer"]).await;
    let session = world.sign_in(&who).await;
    assert_eq!(
        world.area(who.id, session.session).await,
        "auth.mfa_enrolment_closed"
    );
    let raise = world
        .raise(
            who.id,
            session.session,
            RaiseProof::EmailCode(who.emailed()),
        )
        .await;
    assert_eq!(code(&raise), "auth.forbidden");
    world.add_method(who.id, "totp").await;
    let session = world.sign_in(&who).await;
    assert_eq!(
        world.area(who.id, session.session).await,
        "auth.mfa_required"
    );
    world
        .raise(who.id, session.session, AUTHENTICATOR)
        .await
        .unwrap();
    assert_eq!(world.area(who.id, session.session).await, "ok");

    // Becoming staff as well ends every session, and changes how to sign in.
    let mut tx = world.accounts.begin().await.unwrap();
    lock_accounts(&mut tx, &[who.id]).await.unwrap();
    sqlx::query("INSERT INTO auth.acme_role VALUES ($1, 'staff')")
        .bind(who.id.into_inner())
        .execute(&mut *tx)
        .await
        .unwrap();
    let change = world.accounts.roles_changed(&mut tx, who.id).await.unwrap();
    drop(tx);
    // Rolled back with the product's own change.
    assert_eq!(change.sessions_ended.len(), 2);
    assert_eq!(world.live(who.id).await.len(), 2);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_person_lists_and_ends_only_their_own_sessions() {
    let world = World::new().await;
    let accounts = &world.accounts;
    let who = world.person("robin", &[]).await;
    let other = world.person("sam", &[]).await;
    let theirs = world.sign_in(&other).await;
    let first = world.sign_in(&who).await;
    let second = world.sign_in(&who).await;
    let third = world.sign_in(&who).await;

    let list = accounts.sessions(who.id).await.unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[2].session, first.session);
    assert_eq!(list[2].ip_address.as_deref(), Some("192.0.2.7"));
    assert_eq!(list[2].user_agent.as_deref(), Some("Acme/1"));
    assert_eq!(list[2].proofs[0].method, Method::Password);

    for session in [theirs.session, Uuid::new_v7()] {
        let end = accounts.end_session(&caller(), who.id, session).await;
        assert_eq!(code(&end), "auth.session_not_found");
    }
    let version = world.version(who.id).await;
    accounts
        .end_session(&caller(), who.id, first.session)
        .await
        .unwrap();
    assert_eq!(
        accounts
            .sign_out(&caller(), &second.tokens.refresh_token)
            .await,
        Ok(EndedSession {
            account: who.id,
            session: second.session
        })
    );
    let again = accounts
        .sign_out(&caller(), &second.tokens.refresh_token)
        .await;
    assert_eq!(code(&again), "auth.session_revoked");
    // Ending one session leaves other proofs alone. Ending them all does not.
    assert_eq!(world.version(who.id).await, version);
    let fourth = world.sign_in(&who).await;
    let ended = accounts
        .sign_out_everywhere(&caller(), who.id, Some(fourth.session))
        .await
        .unwrap();
    assert_eq!(ended, [third.session]);
    assert_eq!(world.version(who.id).await, version + 1);
    assert_eq!(world.live(who.id).await, [fourth.session]);
    // Naming someone else's session to keep keeps nothing of one's own.
    let ended = accounts
        .sign_out_everywhere(&caller(), who.id, Some(theirs.session))
        .await
        .unwrap();
    assert_eq!(ended, [fourth.session]);
    assert_eq!(world.live(other.id).await, [theirs.session]);
    let missing = accounts
        .sign_out_everywhere(&caller(), Uuid::new_v7(), None)
        .await;
    assert_eq!(code(&missing), "auth.user_not_found");

    let heard: Vec<String> = world.acme.heard.lock().unwrap().clone();
    let ended: Vec<&String> = heard
        .iter()
        .filter(|h| h.contains("SessionsEnded"))
        .collect();
    assert_eq!(ended.len(), 4);
    for (heard, (session, why)) in ended.iter().zip([
        (first.session, "ended_by_owner"),
        (second.session, "logout"),
        (third.session, "signed_out_everywhere"),
        (fourth.session, "signed_out_everywhere"),
    ]) {
        assert!(
            heard.contains(&session.to_string()) && heard.contains(why),
            "{heard}"
        );
    }
    world.done().await;
}

/// The session code an app runs before this step: the older service over a
/// repository that names no new column.
struct PreviousBuild(PgPool);

#[async_trait]
impl SessionRepository for PreviousBuild {
    async fn get_session(&self, session_id: Uuid) -> AuthResult<Option<SessionRecord>> {
        let row: Option<Value> =
            sqlx::query_scalar("SELECT to_jsonb(s) FROM auth.session AS s WHERE id = $1")
                .bind(session_id.into_inner())
                .fetch_optional(&self.0)
                .await
                .unwrap();
        Ok(row.map(|row| {
            let text = |column: &str| row[column].as_str().unwrap().to_string();
            SessionRecord {
                id: session_id,
                user_id: text("user_id").parse().unwrap(),
                roles: serde_json::from_value(row["roles"].clone()).unwrap(),
                is_active: row["is_active"].as_bool().unwrap() && text("status") == "active",
                access_token_fingerprint: text("access_token_fingerprint"),
                refresh_token_fingerprint: text("refresh_token_fingerprint"),
                refresh_token_id: text("refresh_token_id").parse().unwrap(),
                refresh_token_version: row["refresh_token_version"].as_i64().unwrap() as i32,
                access_token_expires_at: time(&row, "access_token_expires_at"),
                refresh_token_expires_at: time(&row, "refresh_token_expires_at"),
                created_at: time(&row, "created_at"),
                updated_at: time(&row, "updated_at"),
                last_used_at: time(&row, "last_used_at"),
                ip_address: row["ip_address"].as_str().map(str::to_string),
                user_agent: row["user_agent"].as_str().map(str::to_string),
                revoked_reason: None,
                revoked_at: None,
            }
        }))
    }

    async fn insert_session(&self, s: &SessionRecord) -> AuthResult<()> {
        sqlx::query(
            "INSERT INTO auth.session (id, user_id, roles, is_active, access_token_fingerprint, \
             refresh_token_fingerprint, refresh_token_id, refresh_token_version, \
             access_token_expires_at, refresh_token_expires_at, ip_address, user_agent) \
             VALUES ($1, $2, $3, TRUE, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(s.id.into_inner())
        .bind(s.user_id.into_inner())
        .bind(json!(s.roles))
        .bind(&s.access_token_fingerprint)
        .bind(&s.refresh_token_fingerprint)
        .bind(s.refresh_token_id.into_inner())
        .bind(s.refresh_token_version)
        .bind(s.access_token_expires_at)
        .bind(s.refresh_token_expires_at)
        .bind(&s.ip_address)
        .bind(&s.user_agent)
        .execute(&self.0)
        .await
        .unwrap();
        Ok(())
    }

    async fn rotate_session_if_current(
        &self,
        s: &SessionRecord,
        expected_id: Uuid,
        expected_version: i32,
    ) -> AuthResult<bool> {
        let done = sqlx::query(
            "UPDATE auth.session SET roles = $2, access_token_fingerprint = $3, \
             refresh_token_fingerprint = $4, refresh_token_id = $5, refresh_token_version = $6, \
             access_token_expires_at = $7, refresh_token_expires_at = $8, last_used_at = now(), \
             updated_at = now() \
             WHERE id = $1 AND is_active AND status = 'active' \
               AND refresh_token_id = $9 AND refresh_token_version = $10",
        )
        .bind(s.id.into_inner())
        .bind(json!(s.roles))
        .bind(&s.access_token_fingerprint)
        .bind(&s.refresh_token_fingerprint)
        .bind(s.refresh_token_id.into_inner())
        .bind(s.refresh_token_version)
        .bind(s.access_token_expires_at)
        .bind(s.refresh_token_expires_at)
        .bind(expected_id.into_inner())
        .bind(expected_version)
        .execute(&self.0)
        .await
        .unwrap();
        Ok(done.rows_affected() == 1)
    }

    async fn revoke_session(&self, id: Uuid, reason: &str) -> AuthResult<()> {
        sqlx::query(
            "UPDATE auth.session SET is_active = FALSE, status = 'revoked', revoked_at = now(), \
             revocation_reason = $2 WHERE id = $1",
        )
        .bind(id.into_inner())
        .bind(reason)
        .execute(&self.0)
        .await
        .unwrap();
        Ok(())
    }

    async fn revoke_session_if_current(&self, s: &SessionRecord, reason: &str) -> AuthResult<bool> {
        self.revoke_session(s.id, reason).await?;
        Ok(true)
    }

    async fn list_sessions_for_user(&self, _: Uuid) -> AuthResult<Vec<SessionRecord>> {
        unreachable!()
    }

    async fn revoke_all_sessions_for_user(&self, _: Uuid, _: &str) -> AuthResult<u64> {
        unreachable!()
    }
}

struct PreviousAccounts;

#[async_trait]
impl AccountProvider for PreviousAccounts {
    async fn account_state(&self, _: Uuid) -> AuthResult<Option<AccountState>> {
        Ok(Some(AccountState {
            status: AccountStatus::Active,
            roles: vec!["member".to_string()],
        }))
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn sessions_work_in_the_previous_build_and_this_one() {
    let world = World::new().await;
    let new = &world.accounts;
    let old = SessionService::new(
        world.jwt.clone(),
        PreviousBuild(world.pool().clone()),
        PreviousAccounts,
    );
    let who = world.person("robin", &[]).await;
    world.add_method(who.id, "totp").await;

    let started_by_old = || async {
        let (tokens, record) = old
            .create_session(who.id, vec!["member".to_string()], None)
            .await
            .unwrap();
        (tokens, record.id)
    };
    let started_by_new = || async {
        let signed_in = world.sign_in_two(&who).await;
        (signed_in.tokens, signed_in.session)
    };
    async fn works(
        new: &Accounts<Acme>,
        old: &SessionService<PreviousBuild, PreviousAccounts>,
        tokens: &Tokens,
    ) {
        let session = new.authenticate(&tokens.access_token).await.unwrap();
        let (user, roles) = old
            .verify_access_principal(&tokens.access_token)
            .await
            .unwrap();
        assert_eq!((user, roles), (session.account, session.roles));
    }

    for old_first in [true, false] {
        // Tokens cross in both directions, more than once, and so does a replay.
        let (tokens, session) = if old_first {
            started_by_old().await
        } else {
            started_by_new().await
        };
        works(new, &old, &tokens).await;
        let by_new = new.refresh(&caller(), &tokens.refresh_token).await.unwrap();
        works(new, &old, &by_new.tokens).await;
        let replayed = old.refresh(&tokens.refresh_token, None).await.unwrap();
        assert_eq!(replayed.tokens.refresh_token, by_new.tokens.refresh_token);
        let by_old = old
            .refresh(&by_new.tokens.refresh_token, None)
            .await
            .unwrap();
        works(new, &old, &by_old.tokens).await;
        let replayed = new
            .refresh(&caller(), &by_new.tokens.refresh_token)
            .await
            .unwrap();
        assert_eq!(replayed.tokens.refresh_token, by_old.tokens.refresh_token);
        assert_eq!(world.live(who.id).await, [session]);

        // The older build keeps what it does not know about, and an older session
        // is basic until it is raised.
        let expected = if old_first { "auth.mfa_required" } else { "ok" };
        assert_eq!(world.area(who.id, session).await, expected);
        let raised = world.raise(who.id, session, AUTHENTICATOR).await.unwrap();
        works(new, &old, &raised.tokens).await;
        let by_old = old
            .refresh(&raised.tokens.refresh_token, None)
            .await
            .unwrap();
        assert_eq!(world.area(who.id, session).await, "ok");

        // Ended by either, it is over for both.
        if old_first {
            old.logout(&by_old.tokens.refresh_token).await.unwrap();
        } else {
            new.sign_out(&caller(), &by_old.tokens.refresh_token)
                .await
                .unwrap();
        }
        assert_eq!(
            code(&new.authenticate(&by_old.tokens.access_token).await),
            "auth.session_revoked"
        );
        assert_eq!(
            old.verify_access_principal(&by_old.tokens.access_token)
                .await,
            Err(AuthError::SessionRevoked)
        );

        // Reuse seen by either ends it for both.
        let (tokens, _) = if old_first {
            started_by_old().await
        } else {
            started_by_new().await
        };
        let second = new.refresh(&caller(), &tokens.refresh_token).await.unwrap();
        let third = old
            .refresh(&second.tokens.refresh_token, None)
            .await
            .unwrap();
        if old_first {
            assert!(new.refresh(&caller(), &tokens.refresh_token).await.is_err());
        } else {
            assert!(old.refresh(&tokens.refresh_token, None).await.is_err());
        }
        assert!(new
            .refresh(&caller(), &third.tokens.refresh_token)
            .await
            .is_err());
        assert!(old
            .refresh(&third.tokens.refresh_token, None)
            .await
            .is_err());
    }

    // An older session counts towards the limit, and its end comes from the setting.
    let who = world.person("sam", &["limited"]).await;
    let (_, oldest) = {
        let (tokens, record) = old
            .create_session(who.id, vec!["limited".to_string()], None)
            .await
            .unwrap();
        (tokens, record.id)
    };
    world.sign_in(&who).await;
    world.sign_in(&who).await;
    assert_eq!(
        world.row(oldest).await["revocation_reason"],
        json!("session_cap_exceeded")
    );
    world.done().await;
}
