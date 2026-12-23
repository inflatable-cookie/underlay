//! A code from the account flows to the provider and back, on real Postgres.

use async_trait::async_trait;
use sqlx::PgConnection;
use underlay_auth::accounts::{
    claim_code, AccountEvent, AccountProduct, AccountSettings, Accounts, Caller, Delivery as Told,
    DeviceKind, EmailFactor, FactorSetup, FlowError, MessageContent, ProductRefusal,
    ProvedIdentity, Purpose, SecondFactor, SignInPolicy, SignedInEvent,
};
use underlay_auth::jwt::{JwtConfig, JwtService};
use underlay_auth::AuthResult;
use underlay_core::Uuid;
use underlay_email::{DeliveryOutcome, EmailContent, OutcomeReason};

use super::product::{address, bench, Bench, ANN};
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
    let (config, _) = JwtConfig::generate().unwrap();
    let jwt = JwtService::new(config).unwrap();
    let mailer = CodeMailer::new(bench.delivery.clone(), "sign_in", |message| {
        let MessageContent::Code { code, .. } = &message.content else {
            return Err(DeliveryError::product("not a code"));
        };
        EmailContent::new("Your code", code.expose()).map_err(DeliveryError::product)
    });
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
