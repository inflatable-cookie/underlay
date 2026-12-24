//! A code from the account flows to the provider and back, on real Postgres.

use async_trait::async_trait;
use sqlx::PgConnection;
use underlay_auth::accounts::{
    claim_code, AccountEvent, AccountMailer, AccountMessage, AccountProduct, AccountSettings,
    Accounts, AuthOutcome, Caller, Delivery as Told, DeviceKind, EmailFactor, FactorSetup,
    FlowError, MailError, MessageContent, Method, NewSession, ProductRefusal, ProvedIdentity,
    Purpose, SecondFactor, SignInPolicy, SignInProofs, SignedInEvent,
};
use underlay_auth::jwt::{JwtConfig, JwtService};
use underlay_auth::AuthResult;
use underlay_core::Uuid;
use underlay_email::{DeliveryOutcome, EmailContent, OutcomeReason};

use super::held;
use super::product::{address, bench, settings, started_with, Bench, ANN};
use super::send::everything;
use super::stops::suppress;
use crate::{CodeMailer, DeliveryError, Stop};

const SHAPES: &str =
    include_str!("../../../underlay-auth/migrations/0004_account_stored_shapes.sql");
const LIMITS: &str =
    include_str!("../../../underlay-auth/migrations/ratelimit/0001__rate_limit_counters.sql");

struct Members;

#[async_trait]
impl AccountProduct for Members {
    type SignUp = ();

    async fn roles(&self, _: &mut PgConnection, _: Uuid) -> AuthResult<Vec<String>> {
        Ok(vec!["member".into()])
    }

    fn policy_for(&self, _: &str) -> Option<SignInPolicy> {
        Some(SignInPolicy {
            second_factor: SecondFactor::WhenEnrolled,
            factor_setup: FactorSetup::AnyTime,
            email_as_second_factor: EmailFactor::Always,
            ..SignInPolicy::default()
        })
    }

    async fn may_create(
        &self,
        _: &mut PgConnection,
        _: &ProvedIdentity,
        _: Option<&()>,
    ) -> Result<(), ProductRefusal> {
        unreachable!("no account is created")
    }

    async fn created(
        &self,
        _: &mut PgConnection,
        _: Uuid,
        _: &ProvedIdentity,
        _: Option<&()>,
    ) -> AuthResult<()> {
        unreachable!("no account is created")
    }

    async fn signed_in(&self, _: &mut PgConnection, _: &SignedInEvent) -> AuthResult<()> {
        Ok(())
    }

    async fn changed(&self, _: &mut PgConnection, _: &AccountEvent) -> AuthResult<()> {
        Ok(())
    }
}

fn accounts(bench: &Bench) -> Accounts<Members> {
    accounts_with(bench, bench.delivery.clone())
}

/// What a product writes for each kind of message. Nothing here names a method.
fn render(message: &AccountMessage) -> Result<EmailContent, DeliveryError> {
    match &message.content {
        MessageContent::Code { code, .. } => EmailContent::new("Your code", code.expose()),
        MessageContent::AddressVerified { methods } => EmailContent::new(
            "Your address is verified",
            format!("Methods on your account: {}", methods.len()),
        ),
        MessageContent::MethodAdded { method } => EmailContent::new(
            "Something was added to your account",
            format!("Added: {}", method.as_str()),
        ),
        MessageContent::MethodRemoved { method } => EmailContent::new(
            "Something was removed from your account",
            format!("Removed: {}", method.as_str()),
        ),
        MessageContent::PasswordChanged { methods } => EmailContent::new(
            "Your password was changed",
            format!("Still on your account: {}", methods.len()),
        ),
        MessageContent::AddressChanged => {
            EmailContent::new("Your account has moved", "It has another address")
        }
        MessageContent::AddressTaken => {
            EmailContent::new("You have an account already", "Someone gave this address")
        }
        MessageContent::SecondFactorReset { removed } => EmailContent::new(
            "Your second factor was reset",
            format!("Reset: {}", removed.len()),
        ),
        MessageContent::RecoveryCodeUsed { left } => {
            EmailContent::new("A recovery code was used", format!("Left: {left}"))
        }
    }
    .map_err(DeliveryError::product)
}

fn accounts_with(bench: &Bench, delivery: crate::Delivery) -> Accounts<Members> {
    let (config, _) = JwtConfig::generate().unwrap();
    let jwt = JwtService::new(config).unwrap();
    let mailer = CodeMailer::new(delivery, "sign_in", render);
    Accounts::new(bench.pool().clone(), jwt, Members, AccountSettings::new())
        .unwrap()
        .with_mailer(mailer, [7; 32])
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn a_requested_code_reaches_the_provider_and_the_answer_comes_back() {
    let bench = bench().await;
    bench.run(SHAPES).await;
    bench.run(LIMITS).await;
    let accounts = accounts(&bench);
    let me = Caller {
        request_id: "r-1".into(),
        ip: Some("198.51.100.7".parse().unwrap()),
        user_agent: None,
        origin: None,
        device: DeviceKind::Personal,
    };
    let (ann, purpose) = (Uuid::from(ANN), Purpose::EmailVerify);
    let unknown = DeliveryOutcome::Unknown {
        reason: OutcomeReason::ConnectionLost,
    };
    let refused = DeliveryOutcome::Refused {
        reason: OutcomeReason::Recipient,
    };

    // The code works if it went, and if nobody can say.
    for (answer, told) in [(None, Told::Accepted), (Some(unknown), Told::Unknown)] {
        bench.provider.will(answer);
        let sent = accounts.request_code(&me, ann, &purpose, None).await;
        assert_eq!(sent.unwrap().delivery, told);
        let (_, to, code) = bench.provider.calls.lock().unwrap().pop().unwrap();
        assert_eq!((to.as_str(), code.len()), ("ann@example.com", 6));
        let rows = everything(&bench).await;
        assert!(!rows.contains(&format!("{code}\"")), "{rows}");
        let checked = accounts
            .check_code(&me, ann, &purpose, &code)
            .await
            .unwrap();
        let mut tx = bench.pool().begin().await.unwrap();
        claim_code(&mut tx, &purpose, &checked).await.unwrap();
        tx.commit().await.unwrap();
    }
    let named = "delivery.message WHERE is_code AND person_id IS NOT NULL";
    assert_eq!(bench.count(named).await, 2);

    // One for an address the account is changing to goes there.
    let sent = accounts.request_new_address_code(&me, ann, "new@example.com");
    assert_eq!(sent.await.unwrap().delivery, Told::Accepted);
    let (_, to, _) = bench.provider.calls.lock().unwrap().pop().unwrap();
    assert_eq!(to, "new@example.com");

    // Refused by the provider, then by a stop, without a call.
    bench.provider.will([refused]);
    let sent = accounts.request_code(&me, ann, &purpose, None).await;
    assert!(matches!(sent, Err(FlowError::NotSent)), "{sent:?}");
    assert_eq!(bench.provider.sent(), 1);
    let stop = Stop::hard_bounce(address("ann@example.com"));
    suppress(&bench, stop).await.unwrap();
    let sent = accounts.request_code(&me, ann, &purpose, None).await;
    assert!(matches!(sent, Err(FlowError::NotSent)), "{sent:?}");
    assert_eq!(bench.provider.sent(), 1);

    // A public page sends behind its reply, and the row names nobody.
    let asked = accounts.contact_confirm_start(&me, "cy@example.com", None);
    asked.await.unwrap();
    accounts.finish_sending().await;
    assert_eq!(bench.provider.sent(), 2);
    let nobody = "delivery.message WHERE is_code AND person_id IS NULL AND status = 'sent'";
    assert_eq!(bench.count(nobody).await, 1);
    bench.done().await;
}

fn notice(to: &str) -> AccountMessage {
    AccountMessage {
        account: Some(Uuid::from(ANN)),
        address: to.into(),
        content: MessageContent::AddressVerified {
            methods: vec![Method::Password, Method::Google],
        },
    }
}

/// The database's clock is ahead of ours or behind it. A notice still has its ten minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn a_notice_ends_by_the_clock_it_is_compared_with() {
    for skew in ["10 minutes", "-10 minutes", "0 minutes"] {
        let bench = bench().await;
        let name = bench.db.database_name();
        let shim = format!(
            "CREATE SCHEMA skewed;
             CREATE FUNCTION skewed.clock_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE
                 AS $$ SELECT pg_catalog.clock_timestamp() + interval '{skew}' $$;
             ALTER DATABASE \"{name}\" SET search_path = skewed, pg_catalog, public"
        );
        let shim = sqlx::raw_sql(sqlx::AssertSqlSafe(shim));
        shim.execute(bench.pool()).await.unwrap();
        let options = (*bench.pool().connect_options()).clone();
        let pool = sqlx::PgPool::connect_with(options).await.unwrap();
        let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
        let delivery = started_with(&pool, held(None), acme, provider, settings(0)).await;
        let mailer = CodeMailer::new(delivery.unwrap(), "sign_in", render);
        assert_eq!(
            mailer.send(notice("ann@example.com")).await,
            Ok(()),
            "{skew}"
        );
        assert_eq!(bench.provider.sent(), 1, "{skew}");
        let left: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM expires_at - clock_timestamp())::float8
             FROM delivery.message",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!((560.0..=600.0).contains(&left), "{skew}: {left}");
        pool.close().await;
        bench.done().await;
    }
}

async fn rows(bench: &Bench) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT status, reason FROM delivery.message WHERE is_code ORDER BY id")
        .fetch_all(bench.pool())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn the_notice_of_a_first_proof_goes_the_way_a_code_does() {
    let bench = bench().await;
    bench.run(SHAPES).await;
    bench.run(LIMITS).await;
    let accounts = accounts(&bench);
    let me = Caller {
        request_id: "r-1".into(),
        ip: Some("198.51.100.7".parse().unwrap()),
        user_agent: None,
        origin: None,
        device: DeviceKind::Personal,
    };
    let ann = Uuid::from(ANN);
    bench
        .run(
            "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata)
             VALUES (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'password',
                     'x', '{}')",
        )
        .await;

    // Ann is signed in and proves her address with a code. Nothing is removed, and
    // the notice names the methods she has.
    let tx = accounts.begin().await.unwrap();
    let new = NewSession {
        caller: me.clone(),
        account: ann,
        security_version: Some(0),
        proofs: SignInProofs::Password { second: None },
        second_factor_requested: false,
        auth_outcome: AuthOutcome::Signin,
    };
    let session = accounts.start_session(tx, new).await.unwrap().session;
    accounts
        .verify_email_start(&me, ann, session)
        .await
        .unwrap();
    let (_, to, code) = bench.provider.calls.lock().unwrap().pop().unwrap();
    assert_eq!(to, "ann@example.com");
    accounts
        .verify_email_finish(&me, ann, session, &code)
        .await
        .unwrap();
    accounts.finish_sending().await;
    let calls = bench.provider.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].1, "ann@example.com");
    assert!(
        calls[0].2.starts_with("Methods on your account: "),
        "{calls:?}"
    );
    assert_eq!(
        rows(&bench).await,
        [("sent".into(), None), ("sent".into(), None)]
    );
    let named = "delivery.message WHERE is_code AND person_id IS NOT NULL";
    assert_eq!(bench.count(named).await, 2);
    // No row, job or attempt keeps what it said.
    assert_eq!(bench.count("platform.job").await, 0);
    let all = everything(&bench).await;
    assert!(!all.contains("Methods on your account"), "{all}");
    bench.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn a_notice_has_the_stops_holds_and_outcomes_of_other_service_mail() {
    let bench = bench().await;
    let mailer = CodeMailer::new(bench.delivery.clone(), "sign_in", render);
    let to = "ann@example.com";
    let unknown = DeliveryOutcome::Unknown {
        reason: OutcomeReason::ConnectionLost,
    };
    let refused = DeliveryOutcome::Refused {
        reason: OutcomeReason::Recipient,
    };

    for (answer, told, status) in [
        (None, Ok(()), "sent"),
        (Some(unknown), Err(MailError::Unknown), "unknown"),
        (Some(refused), Err(MailError::NotSent), "failed"),
    ] {
        bench.provider.will(answer);
        assert_eq!(mailer.send(notice(to)).await, told);
        assert_eq!(rows(&bench).await.pop().unwrap().0, status);
    }
    assert_eq!(bench.provider.sent(), 3);
    // A notice for an address that was never an account's goes to nobody by name.
    let method = Method::Passkey;
    for (n, (content, says)) in [
        (MessageContent::MethodAdded { method }, "Added: passkey"),
        (MessageContent::MethodRemoved { method }, "Removed: passkey"),
        (MessageContent::RecoveryCodeUsed { left: 9 }, "Left: 9"),
        (
            MessageContent::PasswordChanged {
                methods: vec![method],
            },
            "Still on your account: 1",
        ),
        (MessageContent::AddressChanged, "It has another address"),
        (MessageContent::AddressTaken, "Someone gave this address"),
        (
            MessageContent::SecondFactorReset {
                removed: vec![method, method],
            },
            "Reset: 2",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let told = AccountMessage {
            content,
            ..notice("new@example.com")
        };
        assert_eq!(mailer.send(told).await, Ok(()));
        assert_eq!(bench.provider.sent(), 4 + n);
        let (_, to_new, said) = bench.provider.calls.lock().unwrap()[3 + n].clone();
        assert_eq!((&*to_new, &*said), ("new@example.com", says));
    }

    // A stop on the address keeps it from going, as it keeps a code.
    suppress(&bench, Stop::hard_bounce(address(to)))
        .await
        .unwrap();
    assert_eq!(mailer.send(notice(to)).await, Err(MailError::NotSent));
    assert_eq!(bench.provider.sent(), 10);
    let last = rows(&bench).await.pop().unwrap();
    assert_eq!(last, ("skipped".into(), Some("suppressed".into())));

    // So does a restore that has not been released.
    let restored = bench.process(1).await;
    let held = CodeMailer::new(restored, "sign_in", render);
    let other = "bo@example.com";
    assert_eq!(held.send(notice(other)).await, Err(MailError::NotSent));
    assert_eq!(bench.provider.sent(), 10);
    let last = rows(&bench).await.pop().unwrap();
    assert_eq!(last, ("failed".into(), Some("held".into())));

    // A purpose the product does not have is a failure to send, not a crash.
    let wrong = CodeMailer::new(bench.delivery.clone(), "nothing", render);
    assert_eq!(wrong.send(notice(other)).await, Err(MailError::NotSent));
    assert_eq!(bench.provider.sent(), 10);
    bench.done().await;
}
