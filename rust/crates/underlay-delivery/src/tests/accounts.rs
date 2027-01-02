//! A code from the account flows to the provider and back, on real Postgres.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sqlx::PgConnection;
use underlay_auth::accounts::{
    claim_code, AccountCode, AccountEvent, AccountMailer, AccountNotice, AccountProduct,
    AccountSettings, Accounts, Action, AuthOutcome, Caller, Delivery as Told, DeviceKind,
    EmailFactor, FactorSetup, FlowError, Method, NewSession, NoticeContent, ProductRefusal,
    ProvedIdentity, Purpose, SecondFactor, SignInPolicy, SignInProofs, SignedInEvent,
};
use underlay_auth::jwt::{JwtConfig, JwtService};
use underlay_auth::AuthResult;
use underlay_core::Uuid;
use underlay_email::{DeliveryOutcome, EmailAddress, EmailContent, OutcomeReason};

use super::held;
use super::locks::{call, ready_for_calls, CALLS, INBOX};
use super::product::{address, app_bench, bench, settings, started_with, Bench, ANN, BO};
use super::send::{everything, not_ready, try_later};
use super::stops::suppress;
use crate::{CodeMailer, DeliveryError, EraseKind, Recipient, SavedNotice, Stop, Subject};

const SHAPES: &str =
    include_str!("../../../underlay-auth/migrations/0004_account_stored_shapes.sql");
const LIMITS: &str =
    include_str!("../../../underlay-auth/migrations/ratelimit/0001__rate_limit_counters.sql");
const LAST_ACTIVE: &str =
    include_str!("../../../underlay-auth/migrations/0007_add_user_last_active_at.sql");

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
            change_own_email: true,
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

fn caller() -> Caller {
    Caller {
        request_id: "r-1".into(),
        ip: Some("198.51.100.7".parse().unwrap()),
        user_agent: None,
        origin: None,
        device: DeviceKind::Personal,
    }
}

/// What a product writes for a code.
fn render(code: &AccountCode) -> Result<EmailContent, DeliveryError> {
    EmailContent::new("Your code", code.code.expose()).map_err(DeliveryError::product)
}

/// What a product writes for each kind of notice. Nothing here names a method.
pub(super) fn words(notice: &SavedNotice) -> Result<EmailContent, DeliveryError> {
    let (subject, text) = match &notice.content {
        NoticeContent::AddressVerified { methods } => (
            "Your address is verified",
            format!("Methods on your account: {}", methods.len()),
        ),
        NoticeContent::MethodAdded { method } => (
            "Something was added to your account",
            format!("Added: {}", method.as_str()),
        ),
        NoticeContent::MethodRemoved { method } => (
            "Something was removed from your account",
            format!("Removed: {}", method.as_str()),
        ),
        NoticeContent::PasswordChanged { methods } => (
            "Your password was changed",
            format!("Still on your account: {}", methods.len()),
        ),
        NoticeContent::AddressChanged => {
            ("Your account has moved", "It has another address".into())
        }
        NoticeContent::AddressTaken => (
            "You have an account already",
            "Someone gave this address".into(),
        ),
        NoticeContent::SecondFactorReset { removed } => (
            "Your second factor was reset",
            format!("Reset: {}", removed.len()),
        ),
        NoticeContent::RecoveryCodeUsed { left } => {
            ("A recovery code was used", format!("Left: {left}"))
        }
    };
    EmailContent::new(subject, text).map_err(DeliveryError::product)
}

fn mailer(delivery: &crate::Delivery) -> impl AccountMailer {
    CodeMailer::new(delivery.clone(), "sign_in", render).unwrap()
}

/// The rest of the account tables.
async fn with_accounts(bench: Bench) -> Bench {
    bench.run(SHAPES).await;
    bench.run(LIMITS).await;
    bench.run(LAST_ACTIVE).await;
    bench
}

fn accounts(bench: &Bench) -> Accounts<Members> {
    let (config, _) = JwtConfig::generate().unwrap();
    let jwt = JwtService::new(config).unwrap();
    let mailer = mailer(&bench.delivery);
    Accounts::new(bench.pool().clone(), jwt, Members, AccountSettings::new())
        .unwrap()
        .with_mailer(mailer, [7; 32])
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn a_requested_code_reaches_the_provider_and_the_answer_comes_back() {
    let bench = with_accounts(bench().await).await;
    let accounts = accounts(&bench);
    let me = caller();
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

/// Something that changes, and is told about in the same transaction. It is committed
/// unless the notice cannot be saved.
async fn change(
    bench: &Bench,
    mailer: &impl AccountMailer,
    account: uuid::Uuid,
    to: &str,
    content: NoticeContent,
) -> AuthResult<()> {
    let notice = AccountNotice {
        account: Uuid::from(account),
        address: to.into(),
        content,
    };
    let mut tx = bench.pool().begin().await.unwrap();
    sqlx::query("UPDATE auth.users SET failed_login_count = failed_login_count + 1 WHERE id = $1")
        .bind(account)
        .execute(&mut *tx)
        .await
        .unwrap();
    let saved = mailer.save_notice(&mut tx, &notice).await;
    if saved.is_ok() {
        tx.commit().await.unwrap();
    }
    saved
}

async fn changes(bench: &Bench) -> i64 {
    let sum = "SELECT sum(failed_login_count) FROM auth.users";
    let sum = sqlx::query_scalar(sum).fetch_one(bench.pool());
    sum.await.unwrap()
}

/// Who each call went to and what it said, and forget them.
fn heard(bench: &Bench) -> Vec<(String, String)> {
    let calls = std::mem::take(&mut *bench.provider.calls.lock().unwrap());
    calls.into_iter().map(|(_, to, said)| (to, said)).collect()
}

/// Every notice, in order.
async fn rows(bench: &Bench) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT status, reason FROM delivery.message WHERE NOT is_code ORDER BY id")
        .fetch_all(bench.pool())
        .await
        .unwrap()
}

/// Whatever is left to do, after any crash.
async fn finish(bench: &Bench, delivery: &crate::Delivery) {
    for _ in 0..2 {
        bench.later().await;
        delivery.sweep().await.unwrap();
        bench.work_as(delivery).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn each_notice_is_kept_with_its_change_and_sent_once() {
    let bench = with_accounts(bench().await).await;
    let mailer = mailer(&bench.delivery);
    let method = Method::Passkey;
    let all = [
        (
            NoticeContent::AddressVerified {
                methods: vec![Method::Password, Method::Google],
            },
            "Methods on your account: 2",
        ),
        (NoticeContent::MethodAdded { method }, "Added: passkey"),
        (NoticeContent::MethodRemoved { method }, "Removed: passkey"),
        (
            NoticeContent::PasswordChanged {
                methods: vec![method],
            },
            "Still on your account: 1",
        ),
        (NoticeContent::AddressChanged, "It has another address"),
        (NoticeContent::AddressTaken, "Someone gave this address"),
        (
            NoticeContent::SecondFactorReset {
                removed: vec![method, method],
            },
            "Reset: 2",
        ),
        (NoticeContent::RecoveryCodeUsed { left: 9 }, "Left: 9"),
    ];
    for (n, (content, says)) in all.into_iter().enumerate() {
        // Rolled back after it was saved.
        let notice = AccountNotice {
            account: Uuid::from(ANN),
            address: "old@example.com".into(),
            content: content.clone(),
        };
        let mut tx = bench.pool().begin().await.unwrap();
        mailer.save_notice(&mut tx, &notice).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(rows(&bench).await.len(), n, "{says}");
        assert_eq!(
            bench.count("platform.job WHERE status = 'pending'").await,
            0
        );

        // Committed, and then the process is gone. Another finds it. It goes to the address
        // it was made for, which is not Ann's now.
        change(&bench, &mailer, ANN, &notice.address, content)
            .await
            .unwrap();
        assert_eq!(bench.provider.sent(), 0, "{says}");
        let another = bench.process(0).await;
        bench.work_as(&another).await;
        finish(&bench, &another).await;
        assert_eq!(heard(&bench), [("old@example.com".into(), says.into())]);
        assert_eq!(rows(&bench).await[n], ("sent".into(), None));
    }

    // Its job is lost too: the sweep makes another.
    change(
        &bench,
        &mailer,
        ANN,
        "ann@example.com",
        NoticeContent::AddressChanged,
    )
    .await
    .unwrap();
    bench.run("DELETE FROM platform.job").await;
    finish(&bench, &bench.delivery).await;
    assert_eq!(heard(&bench).len(), 1);
    bench.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn a_notice_outlasts_the_provider_and_has_the_stops_and_holds_of_service_mail() {
    let bench = with_accounts(bench().await).await;
    let mailer = mailer(&bench.delivery);
    let to = "ann@example.com";
    let content = NoticeContent::RecoveryCodeUsed { left: 3 };

    // Down, then back. Then the account at the provider does not work, which pauses all mail.
    for (n, down) in [vec![try_later(), try_later()], vec![not_ready()]]
        .into_iter()
        .enumerate()
    {
        let tries = down.len();
        bench.provider.will(down);
        change(&bench, &mailer, ANN, to, content.clone())
            .await
            .unwrap();
        bench.work().await;
        assert_eq!(rows(&bench).await[n].0, "queued");
        for _ in 0..3 {
            finish(&bench, &bench.delivery).await;
        }
        assert_eq!(heard(&bench).len(), tries + 1, "accepted once");
        assert_eq!(rows(&bench).await[n], ("sent".into(), None));
    }

    // A restore holds it back.
    let restored = bench.process(1).await;
    let held = self::mailer(&restored);
    change(&bench, &held, BO, "bo@example.com", content.clone())
        .await
        .unwrap();
    finish(&bench, &restored).await;
    assert_eq!(rows(&bench).await[2].0, "queued");
    assert_eq!(heard(&bench), []);
    bench.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn a_stop_keeps_a_notice_back_and_a_notice_that_cannot_be_saved_undoes_the_change() {
    let bench = with_accounts(bench().await).await;
    let mailer = mailer(&bench.delivery);
    let to = "ann@example.com";
    let content = NoticeContent::RecoveryCodeUsed { left: 3 };
    suppress(&bench, Stop::hard_bounce(address(to)))
        .await
        .unwrap();
    change(&bench, &mailer, ANN, to, content.clone())
        .await
        .unwrap();
    finish(&bench, &bench.delivery).await;
    let stopped = ("skipped".into(), Some("suppressed".into()));
    assert_eq!(rows(&bench).await, [stopped]);
    assert_eq!(bench.provider.sent(), 0);
    assert_eq!(changes(&bench).await, 1);

    // No mail can go to these. The check that guide 190 gives, to find accounts that have
    // one, finds each of them. The long ones look like any other address.
    let usable = |to: &str| EmailAddress::new(to).and_then(|to| to.with_ascii_domain());
    let label = format!("ann@{}.com", "a".repeat(64));
    let domain = format!("ann@{}com", "acme.".repeat(51));
    let refused = [
        "nobody",
        "ann@localhost",
        "ann@acme..example",
        "ann@acme.example.",
        "ann@xn--a.example",
        &label,
        &domain,
    ];
    for to in refused {
        assert!(usable(to).is_err(), "{to}");
        let error = change(&bench, &mailer, ANN, to, content.clone()).await;
        let error = format!("{:?}", error.unwrap_err());
        assert!(error.contains("delivery.address"), "{error}");
        assert!(!error.contains(to), "{error}");
    }
    assert_eq!(changes(&bench).await, 1);
    // It finds no account that is fine, such as one stored with outer spaces.
    for to in [" ann@acme.example ", "ann@b\u{fc}cher.example"] {
        assert!(usable(to).is_ok(), "{to}");
        let mut tx = bench.pool().begin().await.unwrap();
        let notice = AccountNotice {
            account: ANN.into(),
            address: to.into(),
            content: content.clone(),
        };
        mailer.save_notice(&mut tx, &notice).await.unwrap();
        tx.rollback().await.unwrap();
    }
    // Nor can support move an account that has one, or give it one.
    bench
        .run("UPDATE auth.users SET email = 'ann@localhost' WHERE email LIKE 'ann@%'")
        .await;
    let accounts = accounts(&bench);
    let mut tx = bench.pool().begin().await.unwrap();
    let moved = accounts.change_email(&mut tx, Uuid::from(ANN), "new@example.com");
    let moved = moved.await;
    assert!(matches!(moved, Err(FlowError::Unavailable(_))), "{moved:?}");
    tx.rollback().await.unwrap();
    let still = "auth.users WHERE email = 'ann@localhost'";
    assert_eq!(bench.count(still).await, 1);
    let mut tx = bench.pool().begin().await.unwrap();
    let moved = accounts.change_email(&mut tx, Uuid::from(BO), "bo@localhost");
    let moved = moved.await;
    assert!(
        matches!(&moved, Err(FlowError::Refused(refusal)) if refusal.code == "auth.bad_request"),
        "{moved:?}"
    );
    drop(tx);
    assert_eq!(rows(&bench).await.len(), 1);

    // Anything else that keeps it from being saved undoes the change too.
    let wrong = CodeMailer::new(bench.delivery.clone(), "nothing", render).unwrap();
    let error = change(&bench, &wrong, ANN, to, content).await.unwrap_err();
    let error = format!("{error:?}");
    assert!(error.contains("delivery.purpose_unknown"), "{error}");
    assert!(!error.contains(to), "{error}");
    assert_eq!(changes(&bench).await, 1);
    // A product that does not know notices finds out at start-up.
    bench.acme.no_template.store(true, Ordering::Relaxed);
    let error = CodeMailer::new(bench.delivery.clone(), "sign_in", render).err();
    assert_eq!(error.unwrap().code(), "delivery.template_unknown");
    bench.done().await;
}

/// The database's clock is ahead of ours or behind it. A notice still has its three days.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn a_notice_ends_by_the_clock_it_is_compared_with() {
    for skew in ["4 days", "-4 days", "0 days"] {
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
        let notice = AccountNotice {
            account: Uuid::from(ANN),
            address: "ann@example.com".into(),
            content: NoticeContent::AddressChanged,
        };
        let mut tx = pool.begin().await.unwrap();
        let saved = mailer(&delivery.unwrap())
            .save_notice(&mut tx, &notice)
            .await;
        saved.unwrap();
        let (left, since): (f64, f64) = sqlx::query_as(
            "SELECT extract(epoch FROM expires_at - clock_timestamp())::float8,
                 extract(epoch FROM clock_timestamp() - (inputs->>'at')::timestamptz)::float8
             FROM delivery.message",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let days = 3.0 * 24.0 * 3600.0;
        assert!((days - 30.0..=days).contains(&left), "{skew}: {left}");
        assert!((0.0..=30.0).contains(&since), "{skew}: {since}");
        pool.close().await;
        bench.done().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn a_notice_is_exported_and_erased_with_the_account_it_belongs_to() {
    let bench = with_accounts(bench().await).await;
    let mailer = mailer(&bench.delivery);
    let bos = "bo@example.com";
    // Bo is told that someone asked for the address. Ann, who asked, has no part in it.
    let save = |content| change(&bench, &mailer, BO, bos, content);
    save(NoticeContent::AddressTaken).await.unwrap();
    let messages = |export: crate::SubjectExport| {
        let rows = export.rows.into_iter();
        rows.filter(|row| row.table == "message").count()
    };
    let (ann, bo) = (Subject::person(ANN), Subject::person(BO));
    assert_eq!(messages(super::erasure::export(&bench, &ann).await), 0);
    assert_eq!(messages(super::erasure::export(&bench, &bo).await), 1);

    let _ = super::erasure::start(&bench, 1, &bo).await.unwrap();
    finish(&bench, &bench.delivery).await;
    assert_eq!(rows(&bench).await[0].0, "cancelled");
    let _ = super::erasure::erase(&bench, 1, EraseKind::Messages)
        .await
        .unwrap();
    let all = everything(&bench).await;
    assert!(
        !all.contains(bos) && !all.contains("address_taken"),
        "{all}"
    );

    // Whoever asks for the address now sees no difference. Bo's own account changes no more.
    save(NoticeContent::AddressTaken).await.unwrap();
    let error = save(NoticeContent::AddressChanged).await.unwrap_err();
    assert!(format!("{error:?}").contains("delivery.person_erased"));
    assert_eq!(rows(&bench).await.len(), 1);
    assert_eq!(bench.provider.sent(), 0);
    bench.done().await;
}

/// "Address taken" does not take the lock that every other message does. An erasure at the
/// same moment still leaves none of it behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn an_erasure_misses_no_notice_that_an_address_is_taken() {
    let bench = with_accounts(bench().await).await;
    let mailer = mailer(&bench.delivery);
    let (bos, bo) = ("bo@example.com", Subject::person(BO));
    for round in 0..20 {
        let erased = async {
            let mut tx = bench.pool().begin().await.unwrap();
            let id = uuid::Uuid::from_u128(1);
            let done = bench.delivery.forget_person(&mut tx, id, &bo, None).await;
            let _ = done.unwrap();
            tx.commit().await.unwrap();
        };
        let taken = || change(&bench, &mailer, BO, bos, NoticeContent::AddressTaken);
        let ((), one, two) = tokio::join!(erased, taken(), taken());
        one.unwrap();
        two.unwrap();
        let left = "delivery.message WHERE person_id IS NOT NULL OR address IS NOT NULL";
        assert_eq!(bench.count(left).await, 0, "{round}");
        bench
            .run(
                "DELETE FROM delivery.message; DELETE FROM delivery.erasure_kind;
                 DELETE FROM delivery.erasure_address; DELETE FROM delivery.erasure",
            )
            .await;
    }
    bench.done().await;
}

/// Ann's account row first and the notice last, against each call the crate has.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_change_that_saves_a_notice_can_meet_every_call() {
    let bench = with_accounts(app_bench().await).await;
    let mailer = mailer(&bench.delivery);
    for other in 0..CALLS {
        ready_for_calls(&bench).await;
        for round in 0..3 {
            let content = NoticeContent::RecoveryCodeUsed { left: round };
            let (one, two, taken, other_way) = tokio::join!(
                change(&bench, &mailer, ANN, INBOX, content.clone()),
                change(&bench, &mailer, ANN, INBOX, content),
                change(&bench, &mailer, BO, INBOX, NoticeContent::AddressTaken),
                call(&bench, other, round),
            );
            taken.unwrap();
            assert!(other_way.is_ok(), "{other}: {other_way:?}");
            for saved in [one, two] {
                // Only an erasure keeps a change from happening.
                let erased = saved.is_err_and(|error| {
                    let error = format!("{error:?}");
                    assert!(error.contains("person_erased"), "{other}: {error}");
                    true
                });
                assert!(!erased || other == 5, "{other}");
            }
            bench.delivery.sweep().await.unwrap();
        }
    }
    bench.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn an_address_change_tells_the_old_address_or_the_one_who_has_the_new_one() {
    let bench = with_accounts(bench().await).await;
    let mover = Mover::new(&bench).await;

    // By turns, an address that Bo has and one that is free.
    let mut quickest = [Duration::MAX; 2];
    let mut started = None;
    let mut codes = Vec::new();
    for turn in 0..3 {
        for (to, quickest) in ["bo@example.com", "new@example.com"]
            .iter()
            .zip(&mut quickest)
        {
            let (proof, code) = mover.prove(&bench).await;
            codes.push(code);
            let (start, took) = mover.start(&bench, proof, to).await;
            *quickest = took.min(*quickest);
            started = Some(start);
            mover.accounts.finish_sending().await;
            let notices = rows(&bench).await.len();
            assert_eq!(notices, turn + 1, "only Bo is told");
            if *to == "new@example.com" {
                codes.push(heard(&bench).pop().unwrap().1);
            } else {
                assert_eq!(
                    heard(&bench),
                    [],
                    "no code, and no notice before the sender"
                );
            }
        }
    }
    let [taken, free] = quickest;
    println!("taken {taken:?}, free {free:?}");
    assert!(
        taken.abs_diff(free) * 3 < taken.min(free),
        "{taken:?} {free:?}"
    );
    let bos = "delivery.message WHERE NOT is_code AND address = 'bo@example.com'
        AND person_id = '00000000-0000-0000-0000-0000000000b0'";
    assert_eq!(bench.count(bos).await, 3);
    bench.work().await;
    let told = ("bo@example.com".into(), "Someone gave this address".into());
    assert_eq!(heard(&bench), vec![told; 3]);

    // The account moves, and the process stops. The old address is told by the next one.
    let code = codes.last().unwrap();
    let (accounts, ann) = (&mover.accounts, Uuid::from(ANN));
    accounts
        .change_email_finish(&caller(), ann, mover.session, started.unwrap(), code)
        .await
        .unwrap();
    drop(mover);
    assert_eq!(
        bench
            .count("auth.users WHERE email = 'new@example.com'")
            .await,
        1
    );
    let another = bench.process(0).await;
    finish(&bench, &another).await;
    let told = ("ann@example.com".into(), "It has another address".into());
    assert_eq!(heard(&bench), [told]);

    // No code is in any row, and nothing says that it was Ann who asked for Bo's address.
    let all = everything(&bench).await;
    for code in codes {
        assert!(!all.contains(&format!("{code}\"")), "{all}");
    }
    let bos: Vec<String> = sqlx::query_scalar(
        "SELECT to_jsonb(m)::text FROM delivery.message m WHERE address = 'bo@example.com'",
    )
    .fetch_all(bench.pool())
    .await
    .unwrap();
    assert!(!bos.concat().contains(&ANN.to_string()) && !bos.concat().contains("ann@"));
    bench.done().await;
}

/// Nothing that holds up Bo's account or mail may show in what Ann waits for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn a_busy_owner_does_not_show_that_an_address_is_taken() {
    let bench = with_accounts(bench().await).await;
    let mover = Mover::new(&bench).await;
    let (bos, free) = ("bo@example.com", "new@example.com");
    let bo = Recipient::person(BO, Some(address(bos)));

    // Bo's account row and every lock of Bo's mail, for longer than anyone waits.
    let mut quickest = [Duration::MAX; 2];
    for _ in 0..2 {
        for (to, quickest) in [bos, free].into_iter().zip(&mut quickest) {
            let (proof, _) = mover.prove(&bench).await;
            let mut busy = bench.pool().begin().await.unwrap();
            sqlx::query("SELECT FROM auth.users WHERE id = $1 FOR UPDATE")
                .bind(BO)
                .execute(&mut *busy)
                .await
                .unwrap();
            let who = std::slice::from_ref(&bo);
            bench
                .delivery
                .lock_recipients(&mut busy, who)
                .await
                .unwrap();
            let (_, took) = mover.start(&bench, proof, to).await;
            *quickest = took.min(*quickest);
            busy.rollback().await.unwrap();
            mover.accounts.finish_sending().await;
            heard(&bench);
        }
    }
    let [taken, not] = quickest;
    println!("with a busy owner: taken {taken:?}, free {not:?}");
    assert!(
        taken.abs_diff(not) * 3 < taken.min(not),
        "{taken:?} {not:?}"
    );
    assert_eq!(rows(&bench).await.len(), 2);

    // An erasure of Bo's holds up both, because it holds a lock that everyone shares.
    for to in [bos, free] {
        let (proof, _) = mover.prove(&bench).await;
        let mut erasing = bench.pool().begin().await.unwrap();
        let (id, who) = (uuid::Uuid::from_u128(1), Subject::person(BO));
        let _ = bench
            .delivery
            .start_erasure(&mut erasing, id, &who)
            .await
            .unwrap();
        let waited = async {
            let waits = "pg_locks l JOIN pg_database d ON d.oid = l.database
                WHERE l.locktype = 'advisory' AND NOT l.granted AND d.datname = current_database()";
            while bench.count(waits).await == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            erasing.rollback().await.unwrap();
        };
        let both = async { tokio::join!(mover.start(&bench, proof, to), waited) };
        tokio::time::timeout(Duration::from_secs(30), both)
            .await
            .unwrap_or_else(|_| panic!("{to} did not wait"));
        mover.accounts.finish_sending().await;
        heard(&bench);
    }
    drop(mover);
    bench.done().await;
}

/// Ann, signed in and about to move her account.
struct Mover {
    accounts: Accounts<Members>,
    session: Uuid,
}

impl Mover {
    async fn new(bench: &Bench) -> Self {
        bench
            .run(
                "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata)
                 VALUES (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'password',
                         'x', '{}');
                 UPDATE auth.users SET email_verified_at = now()",
            )
            .await;
        let accounts = accounts(bench);
        let tx = accounts.begin().await.unwrap();
        let new = NewSession {
            caller: caller(),
            account: Uuid::from(ANN),
            security_version: Some(0),
            proofs: SignInProofs::Password { second: None },
            second_factor_requested: false,
            auth_outcome: AuthOutcome::Signin,
        };
        let session = accounts.start_session(tx, new).await.unwrap().session;
        Self { accounts, session }
    }

    /// A proof for one change, and the code that earned it.
    async fn prove(&self, bench: &Bench) -> (Uuid, String) {
        bench.run("DELETE FROM auth.rate_limit_counters").await;
        let (accounts, me, account) = (&self.accounts, caller(), Uuid::from(ANN));
        let purpose = Purpose::EmailChange;
        let sent = accounts.request_code(&me, account, &purpose, None).await;
        assert_eq!(sent.unwrap().delivery, Told::Accepted);
        let code = heard(bench).pop().unwrap().1;
        let action = Action {
            account,
            session: self.session,
            purpose: &purpose,
            target: None,
        };
        let proof = accounts.prove_by_code(&me, &action, &code).await;
        (proof.unwrap().id, code)
    }

    /// The open change, and how long the reply took.
    async fn start(&self, bench: &Bench, proof: Uuid, to: &str) -> (Uuid, Duration) {
        let seen = updated(bench).await;
        let clock = Instant::now();
        let started = self
            .accounts
            .change_email_start(&caller(), ANN.into(), self.session, proof, seen, to)
            .await;
        (started.unwrap().challenge_id, clock.elapsed())
    }
}

async fn updated(bench: &Bench) -> chrono::DateTime<chrono::Utc> {
    sqlx::query_scalar("SELECT updated_at FROM auth.users WHERE id = $1")
        .bind(ANN)
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

/// Something else holds Bo's deletion, so his closed account keeps the address after delivery
/// has forgotten whose erasure it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Postgres"]
async fn someone_being_deleted_is_never_told_their_address_is_taken() {
    let bench = with_accounts(bench().await).await;
    let removed =
        include_str!("../../../underlay-auth/migrations/0006_create_removed_credential.sql");
    bench.run(removed).await;
    let mover = Mover::new(&bench).await;
    let mut tx = bench.pool().begin().await.unwrap();
    let closed = underlay_auth::accounts::close_account(&mut tx, BO.into()).await;
    assert!(closed.unwrap());
    let id = uuid::Uuid::from_u128(1);
    let bo = Subject::person(BO);
    let forget = bench.delivery.forget_person(&mut tx, id, &bo, None);
    let _ = forget.await.unwrap();
    tx.commit().await.unwrap();
    for compacted in [false, true] {
        if compacted {
            let old = "UPDATE delivery.erasure SET started_at = now() - interval '40 days';
                UPDATE delivery.erasure_kind SET cleared_at = now() - interval '40 days'";
            bench.run(old).await;
            bench.delivery.sweep().await.unwrap();
            let done = "delivery.erasure WHERE subject_cleared_at IS NOT NULL";
            assert_eq!(bench.count(done).await, 1);
        }
        let (proof, _) = mover.prove(&bench).await;
        mover.start(&bench, proof, "bo@example.com").await;
        mover.accounts.finish_sending().await;
        bench.work().await;
        let his = format!("delivery.message WHERE person_id = '{BO}'");
        let left = (heard(&bench).len(), bench.count(&his).await);
        assert_eq!(left, (0, 0), "compacted {compacted}");
    }
    bench.done().await;
}
