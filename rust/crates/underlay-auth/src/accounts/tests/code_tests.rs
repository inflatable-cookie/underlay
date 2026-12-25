//! Postgres tests for emailed codes. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::code_tests::
//! ```

use std::future::Future;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgConnection;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use underlay_core::secret::HmacSecret;
use underlay_core::Uuid;

use super::codes::CodeParts;
use super::limits::Limits;
use super::postgres_tests::{count, exec};
use super::session_race_tests::{make, waiting, Change, CHANGES};
use super::session_tests::*;
use super::*;
use crate::hashing::Argon2Hasher;
use crate::ratelimit::PostgresBackend;
use crate::{AuthError, AuthResult};

/// Acme's mail. A code goes straight to a provider, which keeps it. A notice is a row of
/// `auth.acme_notice`, for a sender that is not here.
#[derive(Clone)]
pub(super) struct Mailbox {
    sent: Arc<Mutex<Vec<AccountCode>>>,
    pool: sqlx::PgPool,
    /// What the provider answers.
    pub answer: Arc<Mutex<Result<(), MailError>>>,
    /// It answers only with a permit in hand.
    pub open: Arc<Semaphore>,
    /// Why no notice can be saved.
    pub broken: Arc<Mutex<Option<&'static str>>>,
}

#[async_trait]
impl AccountMailer for Mailbox {
    async fn send_code(&self, code: AccountCode) -> Result<(), MailError> {
        self.sent.lock().unwrap().push(code);
        drop(self.open.acquire().await.unwrap());
        *self.answer.lock().unwrap()
    }

    async fn save_notice(&self, conn: &mut PgConnection, notice: &AccountNotice) -> AuthResult<()> {
        sqlx::query("INSERT INTO auth.acme_notice (account, address, content) VALUES ($1, $2, $3)")
            .bind(notice.account.into_inner())
            .bind(&notice.address)
            .bind(serde_json::to_value(&notice.content).unwrap())
            .execute(conn)
            .await
            .unwrap();
        match *self.broken.lock().unwrap() {
            Some(why) => Err(AuthError::Internal(why.into())),
            None => Ok(()),
        }
    }
}

impl Mailbox {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            sent: Arc::default(),
            pool,
            answer: Arc::new(Mutex::new(Ok(()))),
            open: Arc::new(Semaphore::new(1)),
            broken: Arc::default(),
        }
    }

    /// How many codes were sent.
    pub fn len(&self) -> usize {
        self.sent.lock().unwrap().len()
    }

    /// The last code sent to an address, and the attempt ID in the message.
    pub fn last(&self, address: &str) -> (String, Option<Uuid>) {
        // Let go of the lock before the panic, or every later test of a mailbox that is shared fails.
        let last = {
            let sent = self.sent.lock().unwrap();
            let last = sent.iter().rev().find(|code| code.address == address);
            last.map(|code| (code.code.expose().to_string(), code.attempt_id))
        };
        last.expect("no code was sent there")
    }

    /// The last code sent for one purpose, if there is one.
    pub fn code_for(&self, purpose: &Purpose) -> Option<String> {
        let sent = self.sent.lock().unwrap();
        let last = sent.iter().rev().find(|code| code.purpose == *purpose)?;
        Some(last.code.expose().to_string())
    }

    pub fn code(&self, address: &str) -> String {
        self.last(address).0
    }

    pub fn all_codes(&self) -> Vec<String> {
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .map(|code| code.code.expose().to_string())
            .collect()
    }

    /// Every notice committed for an address, in order.
    async fn notices(&self, address: &str) -> Vec<NoticeContent> {
        let rows: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT content FROM auth.acme_notice WHERE address = $1 ORDER BY n",
        )
        .bind(address)
        .fetch_all(&self.pool)
        .await
        .unwrap();
        let read = |row| serde_json::from_value(row).unwrap();
        rows.into_iter().map(read).collect()
    }

    /// The methods named in the last notice to an address, if it was about those.
    pub async fn named(&self, address: &str) -> Option<Vec<Method>> {
        match self.notices(address).await.pop()? {
            NoticeContent::AddressVerified { methods } => Some(methods),
            _ => None,
        }
    }

    /// The methods an address was told were added.
    pub async fn added(&self, address: &str) -> Vec<Method> {
        let notices = self.notices(address).await.into_iter();
        let added = notices.filter_map(|notice| match notice {
            NoticeContent::MethodAdded { method } => Some(method),
            _ => None,
        });
        added.collect()
    }

    /// What an address was told was removed or used up.
    pub async fn warned(&self, address: &str) -> Vec<String> {
        let notices = self.notices(address).await.into_iter();
        let warned = notices.filter_map(|notice| match notice {
            NoticeContent::MethodRemoved { method } => Some(format!("removed {method:?}")),
            NoticeContent::RecoveryCodeUsed { left } => Some(format!("{left} left")),
            _ => None,
        });
        warned.collect()
    }

    /// What an address was told about its account.
    pub async fn told(&self, address: &str) -> Vec<String> {
        let notices = self.notices(address).await;
        notices.iter().map(|notice| format!("{notice:?}")).collect()
    }
}

/// The same flows with a mailbox, and a hash cheap enough to run hundreds of times.
pub(super) fn with_mailbox(accounts: Accounts<Acme>) -> (Accounts<Acme>, Mailbox) {
    let mailbox = Mailbox::new(accounts.pool.clone());
    let limits = Limits {
        secret: HmacSecret::new([7; 32]),
        counters: PostgresBackend::new(accounts.pool.clone()),
    };
    let hasher = Argon2Hasher::with_params(8, 1, 1);
    let parts = CodeParts::new(Arc::new(mailbox.clone()), limits, hasher).unwrap();
    let accounts = Accounts {
        codes: Some(Arc::new(parts)),
        ..accounts
    };
    (accounts, mailbox)
}

pub(super) fn wrong(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}

pub(super) fn from_ip(ip: &str) -> Caller {
    Caller {
        ip: Some(ip.parse().unwrap()),
        ..caller()
    }
}

/// The same source each time. It lives for the whole run, so a call can be made
/// first and awaited later.
pub(super) fn me() -> &'static Caller {
    static ME: OnceLock<Caller> = OnceLock::new();
    ME.get_or_init(caller)
}

/// A different source for each number.
pub(super) fn stranger(n: usize) -> &'static Caller {
    Box::leak(Box::new(from_ip(&format!("198.51.100.{n}"))))
}

/// Forget every hourly count, as the next hour does.
pub(super) async fn next_hour(world: &World) {
    exec(world.pool(), "DELETE FROM auth.rate_limit_counters".into()).await;
}

/// Claim a code in a transaction of its own.
pub(super) async fn claim(world: &World, checked: &CheckedCode) -> Result<EmailedCode, FlowError> {
    let mut tx = world.pool().begin().await.unwrap();
    let claimed = claim_code(&mut tx, &checked.purpose, checked).await?;
    tx.commit().await.unwrap();
    Ok(claimed)
}

pub(super) async fn confirm(
    world: &World,
    checked: &CheckedContact,
) -> Result<ConfirmedAddress, FlowError> {
    let mut tx = world.pool().begin().await.unwrap();
    let claimed = claim_contact(&mut tx, checked).await?;
    tx.commit().await.unwrap();
    Ok(claimed)
}

fn product_purpose(name: &str) -> Purpose {
    Purpose::Product(ProductPurpose::new(name).unwrap())
}

const INVALID: &str = "auth.email_totp.invalid_code";
const NONE_ACTIVE: &str = "auth.email_totp.no_active_code";

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_code_works_once_and_only_for_what_it_was_sent_for() {
    let world = World::new().await;
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let robin = world.person("robin", &[]).await;
    let sam = world.person("sam", &[]).await;
    let close = product_purpose("product.close_shop");
    let open = product_purpose("product.open_shop");

    accounts
        .request_code(me(), robin.id, &close, Some("shop-1"))
        .await
        .unwrap();
    let code_sent = mail.code("robin@acme.example");
    let check = |account, purpose: Purpose, target: Option<&'static str>| {
        let (accounts, typed) = (accounts.clone(), code_sent.clone());
        async move {
            accounts
                .check_account_code(me(), account, &purpose, target, &typed)
                .await
        }
    };
    for (account, purpose, target) in [
        (sam.id, close.clone(), Some("shop-1")),
        (robin.id, open.clone(), Some("shop-1")),
        (robin.id, Purpose::Login, None),
        (robin.id, close.clone(), Some("shop-2")),
        (robin.id, close.clone(), None),
    ] {
        let refused = code(&check(account, purpose.clone(), target).await);
        let expected = if purpose == Purpose::Login {
            "auth.2fa_invalid"
        } else {
            NONE_ACTIVE
        };
        assert_eq!(refused, expected, "{purpose:?} {target:?}");
    }
    // None of those was a guess at this code.
    assert_eq!(
        count(world.pool(), "auth.email_code WHERE attempts = 0").await,
        1
    );

    let checked = check(robin.id, close.clone(), Some("shop-1"))
        .await
        .unwrap();
    // Outside a transaction the claim would stand without what it allows.
    let mut conn = world.pool().acquire().await.unwrap();
    assert!(matches!(
        claim_code(&mut conn, &checked.purpose, &checked).await,
        Err(FlowError::Unavailable(_))
    ));
    drop(conn);
    // Rolled back, it still works. Committed, it does not.
    let mut tx = world.pool().begin().await.unwrap();
    claim_code(&mut tx, &checked.purpose, &checked)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let again = check(robin.id, close.clone(), Some("shop-1"))
        .await
        .unwrap();
    assert_eq!(
        claim(&world, &checked).await.unwrap().address,
        "robin@acme.example"
    );
    assert_eq!(code(&claim(&world, &again).await), NONE_ACTIVE);
    assert_eq!(
        code(&check(robin.id, close.clone(), Some("shop-1")).await),
        NONE_ACTIVE
    );

    // One live code for each purpose: the second replaces the first, even one that
    // was already checked.
    let ask = || accounts.request_code(me(), robin.id, &open, None);
    ask().await.unwrap();
    let first = mail.code("robin@acme.example");
    let checked = accounts
        .check_account_code(me(), robin.id, &open, None, &first)
        .await
        .unwrap();
    ask().await.unwrap();
    assert_eq!(code(&claim(&world, &checked).await), NONE_ACTIVE);

    // Too old, and too old by the time it is claimed.
    let second = mail.code("robin@acme.example");
    let check = || accounts.check_account_code(me(), robin.id, &open, None, &second);
    let checked = check().await.unwrap();
    exec(
        world.pool(),
        "UPDATE auth.email_code SET expires_at = now() WHERE used_at IS NULL".into(),
    )
    .await;
    assert_eq!(code(&claim(&world, &checked).await), NONE_ACTIVE);
    assert_eq!(code(&check().await), "auth.email_totp.code_expired");

    // An action has one way through, and a claim says what it is for.
    for purpose in [&open, &Purpose::PasswordChange, &Purpose::PasskeyRemove] {
        let refused = accounts.check_code(me(), robin.id, purpose, &second).await;
        assert_eq!(code(&refused), "auth.bad_request", "{purpose:?}");
    }
    accounts
        .request_code(me(), robin.id, &Purpose::EmailVerify, None)
        .await
        .unwrap();
    let typed = mail.code("robin@acme.example");
    let checked = accounts
        .check_code(me(), robin.id, &Purpose::EmailVerify, &typed)
        .await
        .unwrap();
    let mut tx = world.pool().begin().await.unwrap();
    let login = claim_code(&mut tx, &Purpose::Login, &checked).await;
    assert_eq!(code(&login), "auth.2fa_invalid");
    drop(tx);
    claim(&world, &checked).await.unwrap();

    // Purposes that have their own way in, and targets that do not fit.
    for (purpose, target) in [
        (Purpose::Entry, None),
        (Purpose::ContactConfirm, None),
        (Purpose::PasswordReset, None),
        (Purpose::EmailNewAddress, None),
        (Purpose::PasskeyRemove, None),
        (Purpose::PasskeyRemove, Some("")),
        (Purpose::PasskeyAdd, Some("x")),
        (close, Some("")),
    ] {
        let sent = accounts
            .request_code(me(), robin.id, &purpose, target)
            .await;
        assert_eq!(code(&sent), "auth.bad_request", "{purpose:?} {target:?}");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn two_uses_at_the_same_moment_give_one() {
    let world = World::new().await;
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let robin = world.person("robin", &[]).await;
    let address = "robin@acme.example";

    // Both checked before either claims. One holds the row while the other waits.
    accounts
        .request_code(me(), robin.id, &Purpose::EmailVerify, None)
        .await
        .unwrap();
    let typed = mail.code(address);
    let check = || accounts.check_account_code(me(), robin.id, &Purpose::EmailVerify, None, &typed);
    let (first, second) = (check().await.unwrap(), check().await.unwrap());
    let mut tx = world.pool().begin().await.unwrap();
    claim_code(&mut tx, &first.purpose, &first).await.unwrap();
    let (late, ()) = tokio::join!(claim(&world, &second), async {
        waiting(world.pool(), 1).await;
        tx.commit().await.unwrap();
    });
    assert_eq!(code(&late), NONE_ACTIVE);

    let sasha = "sasha@mail.example";
    let attempt = accounts
        .contact_confirm_start(me(), sasha, None)
        .await
        .unwrap()
        .attempt_id;
    accounts.finish_sending().await;
    let typed = mail.code(sasha);
    let check = || accounts.contact_confirm_check(me(), attempt, &typed);
    let (first, second) = (check().await.unwrap(), check().await.unwrap());
    let mut tx = world.pool().begin().await.unwrap();
    claim_contact(&mut tx, &first).await.unwrap();
    let (late, ()) = tokio::join!(confirm(&world, &second), async {
        waiting(world.pool(), 1).await;
        tx.commit().await.unwrap();
    });
    assert_eq!(code(&late), INVALID);

    // Whole flows at once, for the two that end in an action proof.
    let session = world.sign_in(&robin).await.session;
    accounts
        .request_code(me(), robin.id, &Purpose::PasskeyAdd, None)
        .await
        .unwrap();
    let action = Action {
        account: robin.id,
        session,
        purpose: &Purpose::PasskeyAdd,
        target: None,
    };
    let typed = mail.code(address);
    let prove = || accounts.prove_by_code(me(), &action, &typed);
    let (a, b, c) = tokio::join!(prove(), prove(), prove());
    assert_eq!([&a, &b, &c].iter().filter(|r| r.is_ok()).count(), 1);

    let attempt = accounts
        .reset_start(me(), address, None)
        .await
        .unwrap()
        .attempt_id;
    accounts.finish_sending().await;
    let typed = mail.code(address);
    let verify = || accounts.reset_verify(me(), attempt, &typed);
    let (a, b, c) = tokio::join!(verify(), verify(), verify());
    assert_eq!([&a, &b, &c].iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(count(world.pool(), "auth.verification_session").await, 2);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_guess_counts_whatever_happens_next() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let robin = world.person("robin", &[]).await;
    let session = world.sign_in(&robin).await.session;
    let action = Action {
        account: robin.id,
        session,
        purpose: &Purpose::PasswordChange,
        target: None,
    };
    let ask = || accounts.request_code(me(), robin.id, action.purpose, None);
    let attempts = || async {
        let made: i32 =
            sqlx::query_scalar("SELECT max(attempts) FROM auth.email_code WHERE used_at IS NULL")
                .fetch_one(pool)
                .await
                .unwrap();
        made
    };

    // The code is right, and storing what it earns fails.
    ask().await.unwrap();
    let typed = mail.code("robin@acme.example");
    exec(
        pool,
        "ALTER TABLE auth.verification_session RENAME TO away".into(),
    )
    .await;
    let failed = accounts.prove_by_code(me(), &action, &typed).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    assert_eq!(attempts().await, 1);
    exec(
        pool,
        "ALTER TABLE auth.away RENAME TO verification_session".into(),
    )
    .await;

    // Counting itself fails, so nothing is said about the code, right or wrong.
    exec(
        pool,
        "CREATE FUNCTION auth.fail() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'no'; END $$"
            .into(),
    )
    .await;
    exec(
        pool,
        "CREATE CONSTRAINT TRIGGER fail AFTER UPDATE ON auth.email_code
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION auth.fail()"
            .into(),
    )
    .await;
    let mut said = Vec::new();
    for typed in [typed.clone(), wrong(&typed)] {
        let failed = accounts.prove_by_code(me(), &action, &typed).await;
        said.push(format!("{failed:?}"));
        assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    }
    assert_eq!(said[0], said[1]);
    exec(pool, "DROP TRIGGER fail ON auth.email_code".into()).await;

    // The code still works after all that.
    accounts.prove_by_code(me(), &action, &typed).await.unwrap();

    // Parallel guesses cannot pass the limit, and then not even the code works.
    ask().await.unwrap();
    let typed = mail.code("robin@acme.example");
    let guesses = (0..20).map(|_| {
        let (accounts, typed) = (accounts.clone(), wrong(&typed));
        tokio::spawn(async move {
            code(
                &accounts
                    .check_account_code(me(), robin.id, &Purpose::PasswordChange, None, &typed)
                    .await,
            )
        })
    });
    let mut replies = Vec::new();
    for guess in guesses.collect::<Vec<_>>() {
        replies.push(guess.await.unwrap());
    }
    assert_eq!(replies.iter().filter(|r| **r == INVALID).count(), 5);
    let used_up = "auth.email_totp.too_many_attempts";
    assert_eq!(replies.iter().filter(|r| **r == used_up).count(), 15);
    assert_eq!(attempts().await, 5);
    let right = accounts.prove_by_code(me(), &action, &typed).await;
    assert_eq!(code(&right), used_up);
    // Asking for another is the way on.
    ask().await.unwrap();
    let typed = mail.code("robin@acme.example");
    accounts.prove_by_code(me(), &action, &typed).await.unwrap();

    // The same for an attempt nobody signed in for. The fifth guess may be right.
    for (right, reply) in [(5, "ok"), (6, "auth.password_reset.invalid_code")] {
        let attempt = accounts
            .reset_start(stranger(right), "robin@acme.example", None)
            .await
            .unwrap()
            .attempt_id;
        accounts.finish_sending().await;
        let typed = mail.code("robin@acme.example");
        for _ in 1..right {
            let guess = accounts.reset_verify(me(), attempt, &wrong(&typed)).await;
            assert_eq!(code(&guess), "auth.password_reset.invalid_code");
        }
        let last = accounts.reset_verify(me(), attempt, &typed).await;
        assert_eq!(code(&last), reply);
    }

    // Limits that cannot be read refuse, and nothing is sent.
    let sent = mail.len();
    exec(
        pool,
        "ALTER TABLE auth.rate_limit_counters RENAME TO away".into(),
    )
    .await;
    assert!(matches!(ask().await, Err(FlowError::Unavailable(_))));
    let start = accounts.reset_start(me(), "robin@acme.example", None);
    assert!(matches!(start.await, Err(FlowError::Unavailable(_))));
    let start = accounts.contact_confirm_start(me(), "robin@acme.example", None);
    assert!(matches!(start.await, Err(FlowError::Unavailable(_))));
    accounts.finish_sending().await;
    assert_eq!(mail.len(), sent);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_public_guess_counts_when_the_database_fails_between_its_counts() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    world.person("robin", &[]).await;
    let address = "robin@acme.example";
    exec(
        pool,
        "CREATE FUNCTION auth.fail() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'no'; END $$"
            .into(),
    )
    .await;
    // The write of the attempt's count fails, or its commit does.
    for trigger in [
        "TRIGGER fail BEFORE UPDATE ON auth.email_code",
        "CONSTRAINT TRIGGER fail AFTER UPDATE ON auth.email_code DEFERRABLE INITIALLY DEFERRED",
    ] {
        for purpose in [Purpose::PasswordReset, Purpose::ContactConfirm] {
            next_hour(&world).await;
            let started = if purpose == Purpose::PasswordReset {
                accounts.reset_start(stranger(1), address, None).await
            } else {
                accounts
                    .contact_confirm_start(stranger(1), address, None)
                    .await
            };
            let attempt = started.unwrap().attempt_id;
            accounts.finish_sending().await;
            let typed = mail.code(address);
            next_hour(&world).await;
            exec(
                pool,
                format!("CREATE {trigger} FOR EACH ROW EXECUTE FUNCTION auth.fail()"),
            )
            .await;
            let mut said = Vec::new();
            for (n, guess) in [wrong(&typed), typed.clone()].iter().enumerate() {
                let failed = accounts.check_attempt(me(), attempt, &purpose, guess).await;
                assert!(matches!(failed, Err(FlowError::Unavailable(_))));
                said.push(format!("{failed:?}"));
                let counted = format!("auth.rate_limit_counters WHERE count = {}", n + 1);
                assert_eq!(count(pool, &counted).await, 1, "{purpose:?} {trigger}");
            }
            assert_eq!(said[0], said[1]);
            exec(pool, "DROP TRIGGER fail ON auth.email_code".into()).await;
            // The code was neither compared nor used, and works once storage does.
            accounts
                .check_attempt(me(), attempt, &purpose, &typed)
                .await
                .unwrap();
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_to_the_account_closes_codes_even_while_they_are_checked() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    // The flows below use every connection of the usual pool.
    let options = pool.connect_options().as_ref().clone();
    let watching = sqlx::PgPool::connect_with(options).await.unwrap();
    for (n, change) in CHANGES.into_iter().chain([Change::Address]).enumerate() {
        next_hour(&world).await;
        let name = format!("p{n}");
        let address = format!("{name}@acme.example");
        // These were sent before there was an account, or before it had the address.
        let theirs = if change == Change::Address {
            format!("new-{address}")
        } else {
            address.clone()
        };
        let mut contacts = Vec::new();
        for _ in 0..2 {
            let start = accounts.contact_confirm_start(me(), &theirs, None);
            let attempt = start.await.unwrap().attempt_id;
            accounts.finish_sending().await;
            contacts.push((attempt, mail.code(&theirs)));
        }
        let entry = accounts
            .start_for_address(me(), &Purpose::Entry, &theirs, None)
            .await
            .unwrap()
            .attempt_id;
        accounts.finish_sending().await;
        let entry_code = mail.code(&theirs);

        let who = world.person(&name, &["member"]).await;
        world.add_method(who.id, "passkey").await;
        accounts
            .request_code(me(), who.id, &Purpose::Login, None)
            .await
            .unwrap();
        let login_code = mail.code(&address);
        accounts
            .request_new_address_code(me(), who.id, &format!("new-{address}"))
            .await
            .unwrap();
        let new_code = mail.code(&format!("new-{address}"));
        let mut resets = Vec::new();
        for _ in 0..2 {
            let start = accounts.reset_start(me(), &address, None).await;
            let attempt = start.unwrap().attempt_id;
            accounts.finish_sending().await;
            resets.push((attempt, mail.code(&address)));
        }

        let check = |purpose: Purpose, typed: String| {
            let accounts = accounts.clone();
            async move {
                accounts
                    .check_account_code(me(), who.id, &purpose, None, &typed)
                    .await
            }
        };
        let login = check(Purpose::Login, login_code.clone()).await.unwrap();
        let moving = check(Purpose::EmailNewAddress, new_code.clone())
            .await
            .unwrap();
        let contact = accounts
            .contact_confirm_check(me(), contacts[0].0, &contacts[0].1)
            .await
            .unwrap();
        // The reset has been proved, and waits for its new password.
        let proof = accounts
            .reset_verify(me(), resets[0].0, &resets[0].1)
            .await
            .unwrap();

        // Each claim starts before the change commits, and waits for it.
        let mut tx = pool.begin().await.unwrap();
        make(&world.accounts, &mut tx, who.id, change).await;
        let late_reset = async {
            let mut conn = pool.begin().await.unwrap();
            accounts.claim_reset_proof(&mut conn, proof.id).await
        };
        let (login, moving, contact, reset, ()) = tokio::join!(
            claim(&world, &login),
            claim(&world, &moving),
            confirm(&world, &contact),
            late_reset,
            async {
                waiting(&watching, 4).await;
                tx.commit().await.unwrap();
            }
        );
        assert_eq!(code(&login), "auth.2fa_invalid", "{change:?}");
        assert_eq!(code(&moving), NONE_ACTIVE, "{change:?}");
        assert_eq!(code(&contact), INVALID, "{change:?}");
        let refused = "auth.sensitive_action.proof_invalid";
        assert_eq!(code(&reset), refused, "{change:?}");

        // What nobody had typed yet is closed too.
        let late = check(Purpose::Login, login_code).await;
        assert_eq!(code(&late), "auth.2fa_invalid");
        let late = check(Purpose::EmailNewAddress, new_code).await;
        assert_eq!(code(&late), NONE_ACTIVE);
        let (attempt, typed) = &contacts[1];
        let late = accounts.contact_confirm_check(me(), *attempt, typed);
        assert_eq!(code(&late.await), INVALID);
        let (attempt, typed) = &resets[1];
        let late = accounts.reset_verify(me(), *attempt, typed).await;
        assert_eq!(code(&late), "auth.password_reset.invalid_code");
        let late = accounts
            .check_attempt(me(), entry, &Purpose::Entry, &entry_code)
            .await;
        assert_eq!(code(&late), "auth.email_entry.invalid");
    }

    // A code to an address the account has left does not work, whoever forgot to
    // say that it changed.
    let who = world.person("moved", &[]).await;
    accounts
        .request_code(me(), who.id, &Purpose::EmailVerify, None)
        .await
        .unwrap();
    let typed = mail.code("moved@acme.example");
    let checked = accounts
        .check_account_code(me(), who.id, &Purpose::EmailVerify, None, &typed)
        .await
        .unwrap();
    exec(
        pool,
        format!(
            "UPDATE auth.users SET email = 'x@acme.example' WHERE id = '{}'",
            who.id
        ),
    )
    .await;
    assert_eq!(code(&claim(&world, &checked).await), NONE_ACTIVE);
    watching.close().await;
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_reset_request_says_nothing_about_the_address() {
    let world = World::new().await;
    let pool = world.pool();
    let settings = || {
        AccountSettings::new().with_codes(CodeSettings {
            reset_lifts: vec!["too_quiet".to_string()],
            ..CodeSettings::default()
        })
    };
    let (accounts, mail) = with_mailbox(world.having(settings()));
    let robin = world.person("robin", &[]).await;
    for (name, status) in [
        ("banned", "'suspended', suspension_reason = 'fraud'"),
        ("quiet", "'suspended', suspension_reason = 'too_quiet'"),
        ("gone", "'deleted'"),
    ] {
        let who = world.person(name, &[]).await;
        exec(
            pool,
            format!(
                "UPDATE auth.users SET status = {status} WHERE id = '{}'",
                who.id
            ),
        )
        .await;
    }

    let names = ["robin", "banned", "quiet", "gone", "nobody"];
    let mut replies = Vec::new();
    for (n, name) in names.into_iter().enumerate() {
        let address = format!(" {}@ACME.example ", name.to_uppercase());
        let mut said = Vec::new();
        let before = count(pool, "auth.rate_limit_counters").await;
        // Two sources, up to and past the limit for the address.
        for ip in 0..3 {
            for _ in 0..3 {
                let start = accounts
                    .reset_start(stranger(n * 10 + ip), &address, None)
                    .await;
                said.push(match start {
                    Ok(PendingCode { attempt_id }) => {
                        let guess = accounts
                            .reset_verify(stranger(n * 10 + ip), attempt_id, "x")
                            .await;
                        code(&guess)
                    }
                    Err(FlowError::Refused(refusal)) => {
                        let wait = refusal.retry_after.unwrap();
                        assert!(wait > Duration::from_secs(3500));
                        refusal.code
                    }
                    Err(error) => panic!("{error}"),
                });
            }
        }
        accounts.finish_sending().await;
        said.push(
            match count(pool, "auth.rate_limit_counters").await - before {
                // Two for each of three sources, one for each of the two that got to
                // guess, and one for the address.
                9 => "same counts",
                n => panic!("{n} counts"),
            },
        );
        replies.push(said);
    }
    assert!(
        replies.iter().all(|said| *said == replies[0]),
        "{replies:?}"
    );
    let limited = replies[0].iter().filter(|r| **r == "auth.rate_limited");
    assert_eq!(limited.count(), 4);
    // Only those who may reset were sent anything.
    assert_eq!(mail.len(), 10);
    mail.code("robin@acme.example");
    mail.code("quiet@acme.example");

    // The reply waits for neither the account nor the mail provider.
    next_hour(&world).await;
    exec(pool, "UPDATE auth.email_code SET used_at = now()".into()).await;
    let shut = mail.open.clone().acquire_owned().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    lock_accounts(&mut tx, &[robin.id]).await.unwrap();
    let start = accounts.reset_start(me(), "robin@acme.example", None);
    let attempt = timeout(Duration::from_secs(5), start)
        .await
        .unwrap()
        .unwrap();
    waiting(pool, 1).await;
    tx.rollback().await.unwrap();
    // It is work in hand until the provider answers, so shutdown can wait for it.
    let sending = timeout(Duration::from_millis(200), accounts.finish_sending());
    assert!(sending.await.is_err());
    drop(shut);
    accounts.finish_sending().await;

    // A failed send says nothing either, and the code works if it arrives.
    for answer in [MailError::NotSent, MailError::Unknown] {
        *mail.answer.lock().unwrap() = Err(answer);
        let start = accounts.reset_start(me(), "robin@acme.example", None);
        let attempt = start.await.unwrap().attempt_id;
        accounts.finish_sending().await;
        let typed = mail.code("robin@acme.example");
        accounts.reset_verify(me(), attempt, &typed).await.unwrap();
    }

    // Enough are live already: the person is not told, and the earlier ones work.
    next_hour(&world).await;
    *mail.answer.lock().unwrap() = Ok(());
    exec(pool, "UPDATE auth.email_code SET used_at = now()".into()).await;
    let mut attempts = Vec::new();
    for n in 0..6 {
        if n == 5 {
            next_hour(&world).await;
        }
        let start = accounts.reset_start(stranger(n), "robin@acme.example", None);
        let attempt = start.await.unwrap().attempt_id;
        accounts.finish_sending().await;
        attempts.push((attempt, mail.code("robin@acme.example")));
    }
    let live = "auth.email_code WHERE used_at IS NULL AND purpose = 'password_reset'";
    assert_eq!(count(pool, live).await, 5);
    let (first, typed) = &attempts[0];
    accounts.reset_verify(me(), *first, typed).await.unwrap();
    assert_ne!(*first, attempt.attempt_id);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn nobody_can_use_up_someone_elses_codes() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let robin = world.person("robin", &[]).await;
    let address = "robin@acme.example";
    let start = |purpose: Purpose, who: &'static Caller| {
        let accounts = accounts.clone();
        async move {
            code(
                &accounts
                    .start_for_address(who, &purpose, address, None)
                    .await,
            )
        }
    };

    // One source can take 3 of the 5 places an address has, for each purpose. An
    // optional mailing form never takes one from signing in, nor the reverse.
    for (used_up, still_sent) in [
        (Purpose::ContactConfirm, Purpose::Entry),
        (Purpose::Entry, Purpose::ContactConfirm),
    ] {
        for (from_many, expected) in [(false, 3), (true, 5)] {
            next_hour(&world).await;
            exec(pool, "UPDATE auth.email_code SET used_at = now()".into()).await;
            let mut sent = 0;
            for n in 0..12 {
                let who = if from_many { stranger(n) } else { me() };
                match start(used_up.clone(), who).await {
                    "ok" => sent += 1,
                    refused => assert_eq!(refused, "auth.rate_limited"),
                }
            }
            assert_eq!(sent, expected, "{used_up:?}");
            for _ in 0..3 {
                assert_eq!(start(still_sent.clone(), me()).await, "ok");
            }
            assert_eq!(start(still_sent.clone(), stranger(50)).await, "ok");
        }
    }

    // The count for a whole IP is apart too.
    let codes = CodeSettings {
        sends_per_ip: 4,
        guesses_per_ip: 2,
        ..CodeSettings::default()
    };
    let (few, few_mail) = with_mailbox(world.having(AccountSettings::new().with_codes(codes)));
    next_hour(&world).await;
    for n in 0..6 {
        let other = format!("p{n}@mail.example");
        let sent = few.contact_confirm_start(me(), &other, None).await;
        let expected = if n < 4 { "ok" } else { "auth.rate_limited" };
        assert_eq!(code(&sent), expected);
        let guess = few.contact_confirm_check(me(), Uuid::new_v7(), "1").await;
        let expected = if n < 2 { INVALID } else { "auth.rate_limited" };
        assert_eq!(code(&guess), expected);
    }
    let attempt = few.reset_start(me(), address, None).await.unwrap();
    few.finish_sending().await;
    let typed = few_mail.code(address);
    few.reset_verify(me(), attempt.attempt_id, &typed)
        .await
        .unwrap();

    // Strangers can use up every public send. What someone asks for in a session,
    // after a password or through support is still sent.
    next_hour(&world).await;
    for n in 0..12 {
        let _ = accounts.reset_start(stranger(n), address, None).await;
        for purpose in [Purpose::Entry, Purpose::ContactConfirm] {
            start(purpose, stranger(n)).await;
        }
    }
    accounts.finish_sending().await;
    for purpose in [
        Purpose::Login,
        Purpose::PasswordChange,
        Purpose::EmailVerify,
    ] {
        accounts
            .request_code(me(), robin.id, &purpose, None)
            .await
            .unwrap();
    }
    accounts.send_reset_code(me(), robin.id).await.unwrap();
    let (typed, attempt) = mail.last(address);
    // It works from its own message.
    accounts
        .reset_verify(me(), attempt.unwrap(), &typed)
        .await
        .unwrap();
    for _ in 0..4 {
        accounts.send_reset_code(me(), robin.id).await.unwrap();
    }
    let sixth = accounts.send_reset_code(me(), robin.id).await;
    assert_eq!(code(&sixth), "auth.rate_limited");

    // Over the limit, the code already sent keeps working.
    for _ in 0..4 {
        accounts.resend_login_code(me(), robin.id).await.unwrap();
    }
    accounts.finish_sending().await;
    let typed = mail.code(address);
    let sixth = accounts.resend_login_code(me(), robin.id).await;
    assert_eq!(code(&sixth), "auth.rate_limited");
    let checked = accounts
        .check_account_code(me(), robin.id, &Purpose::Login, None, &typed)
        .await
        .unwrap();
    claim(&world, &checked).await.unwrap();

    // Everyone without an IP is one source, and so is one IPv6 network.
    next_hour(&world).await;
    let no_ip = Caller {
        ip: None,
        ..caller()
    };
    for (first, second) in [
        (no_ip.clone(), no_ip),
        (from_ip("2001:db8:1:2::1"), from_ip("2001:db8:1:2:ffff::9")),
        (from_ip("192.0.2.200"), from_ip("::ffff:192.0.2.200")),
    ] {
        let other = format!("{}@mail.example", Uuid::new_v7());
        for who in [&first, &second, &first] {
            accounts
                .contact_confirm_start(who, &other, None)
                .await
                .unwrap();
        }
        let fourth = accounts.contact_confirm_start(&second, &other, None).await;
        assert_eq!(code(&fourth), "auth.rate_limited");
        accounts
            .contact_confirm_start(stranger(1), &other, None)
            .await
            .unwrap();
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn many_sources_using_up_public_sends_leave_the_rest_working() {
    let world = World::new().await;
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let robin = world.person("robin", &[]).await;
    let session = world.sign_in(&robin).await.session;
    let address = "robin@acme.example";
    let start = |who: &'static Caller, purpose: Purpose| {
        let accounts = accounts.clone();
        async move {
            let started = if purpose == Purpose::PasswordReset {
                accounts.reset_start(who, address, None).await
            } else {
                accounts
                    .start_for_address(who, &purpose, address, None)
                    .await
            };
            accounts.finish_sending().await;
            started
        }
    };
    let public = [
        Purpose::PasswordReset,
        Purpose::Entry,
        Purpose::ContactConfirm,
    ];

    // The person asks first. Then many sources, one request each, take the rest.
    let mut theirs = Vec::new();
    for purpose in public.clone() {
        let attempt = start(me(), purpose.clone()).await.unwrap().attempt_id;
        theirs.push((purpose, attempt, mail.code(address)));
    }
    for purpose in public {
        for n in 0..20 {
            let expected = if n < 4 { "ok" } else { "auth.rate_limited" };
            let started = start(stranger(n), purpose.clone()).await;
            assert_eq!(code(&started), expected, "{purpose:?} {n}");
        }
        // The accepted risk: the person cannot have another public one this hour.
        let refused = start(me(), purpose.clone()).await;
        assert_eq!(code(&refused), "auth.rate_limited", "{purpose:?}");
    }

    // What they were already sent still works.
    for (purpose, attempt, typed) in &theirs {
        accounts
            .check_attempt(me(), *attempt, purpose, typed)
            .await
            .unwrap();
    }

    // Support, a code after a password and codes in a session still go out, and work.
    accounts.send_reset_code(me(), robin.id).await.unwrap();
    let (typed, attempt) = mail.last(address);
    accounts
        .reset_verify(me(), attempt.unwrap(), &typed)
        .await
        .unwrap();
    for purpose in [Purpose::Login, Purpose::EmailVerify] {
        accounts
            .request_code(me(), robin.id, &purpose, None)
            .await
            .unwrap();
        let checked = accounts
            .check_code(me(), robin.id, &purpose, &mail.code(address))
            .await
            .unwrap();
        claim(&world, &checked).await.unwrap();
    }
    let action = Action {
        account: robin.id,
        session,
        purpose: &Purpose::PasswordChange,
        target: None,
    };
    accounts
        .request_code(me(), robin.id, action.purpose, None)
        .await
        .unwrap();
    accounts
        .prove_by_code(me(), &action, &mail.code(address))
        .await
        .unwrap();
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn asking_again_replaces_only_your_own_attempt() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    world.person("robin", &[]).await;
    let address = "robin@acme.example";
    for purpose in [
        Purpose::ContactConfirm,
        Purpose::Entry,
        Purpose::PasswordReset,
    ] {
        next_hour(&world).await;
        let start = |n: usize, to: &'static str, resend: Option<Uuid>| {
            let (accounts, mail, purpose) = (accounts.clone(), mail.clone(), purpose.clone());
            async move {
                let who = stranger(n);
                let started = if purpose == Purpose::PasswordReset {
                    accounts.reset_start(who, to, resend).await
                } else {
                    accounts.start_for_address(who, &purpose, to, resend).await
                };
                accounts.finish_sending().await;
                started.map(|started| (started.attempt_id, mail.code(to)))
            }
        };
        let works = |(attempt, typed): (Uuid, String)| {
            let (accounts, purpose) = (accounts.clone(), purpose.clone());
            async move {
                accounts
                    .check_attempt(me(), attempt, &purpose, &typed)
                    .await
                    .is_ok()
            }
        };
        let mine = start(1, address, None).await.unwrap();
        let theirs = start(2, address, None).await.unwrap();
        // An attempt for another address is not theirs to replace.
        if purpose != Purpose::PasswordReset {
            start(3, "eve@mail.example", Some(mine.0)).await.unwrap();
        }
        assert!(works(mine.clone()).await && works(theirs.clone()).await);
        let next = start(1, address, Some(mine.0)).await.unwrap();
        assert_ne!(next.0, mine.0);
        assert!(!works(mine).await);
        assert!(works(theirs.clone()).await && works(next.clone()).await);

        // At the limit, the attempt it would have replaced stays.
        for n in 4..6 {
            start(n, address, None).await.unwrap();
        }
        assert_eq!(
            code(&start(6, address, Some(next.0)).await),
            "auth.rate_limited"
        );
        assert!(works(next).await && works(theirs).await);
    }

    // Many starts at once, as an hour turns, cannot make more live codes than one
    // hour's sends.
    for purpose in [Purpose::ContactConfirm, Purpose::Entry] {
        exec(pool, "UPDATE auth.email_code SET used_at = now()".into()).await;
        for _ in 0..2 {
            next_hour(&world).await;
            let starts = (0..10).map(|n| {
                let (accounts, purpose) = (accounts.clone(), purpose.clone());
                tokio::spawn(async move {
                    let started = accounts.start_for_address(stranger(n), &purpose, address, None);
                    code(&started.await)
                })
            });
            for start in starts.collect::<Vec<_>>() {
                assert!(["ok", "auth.rate_limited"].contains(&start.await.unwrap()));
            }
            assert_eq!(
                count(pool, "auth.email_code WHERE used_at IS NULL").await,
                5
            );
        }
    }
    // A reset holds the same limit under the account's lock, and never says so.
    exec(pool, "UPDATE auth.email_code SET used_at = now()".into()).await;
    for _ in 0..2 {
        next_hour(&world).await;
        let starts = (0..5).map(|n| accounts.reset_start(stranger(n), address, None));
        let mut starts = starts.collect::<Vec<_>>().into_iter();
        let mut next = || starts.next().unwrap();
        let started = tokio::join!(next(), next(), next(), next(), next());
        assert!(started.0.is_ok() && started.1.is_ok() && started.2.is_ok());
        assert!(started.3.is_ok() && started.4.is_ok());
        accounts.finish_sending().await;
        assert_eq!(
            count(pool, "auth.email_code WHERE used_at IS NULL").await,
            5
        );
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_contact_code_proves_an_address_and_nothing_else() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    world.person("robin", &[]).await;
    let snapshot = || async {
        let rows: String = sqlx::query_scalar(
            "SELECT (SELECT jsonb_agg(u) FROM auth.users u)::text \
                 || (SELECT count(*) FROM auth.session) \
                 || (SELECT count(*) FROM auth.verification_session)",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        rows
    };
    let before = snapshot().await;
    for address in ["robin@acme.example", "sasha@mail.example"] {
        let start = accounts.contact_confirm_start(me(), address, None);
        let attempt = start.await.unwrap().attempt_id;
        let entry = accounts
            .start_for_address(me(), &Purpose::Entry, address, None)
            .await
            .unwrap()
            .attempt_id;
        accounts.finish_sending().await;
        let codes = mail.all_codes();
        let [.., contact_code, entry_code] = codes.as_slice() else {
            panic!("two codes were sent");
        };
        // They are sent in either order, so try both on each.
        for typed in [contact_code, entry_code] {
            for purpose in [
                Purpose::Entry,
                Purpose::GoogleConfirm,
                Purpose::PasswordReset,
            ] {
                let used = accounts.check_attempt(me(), attempt, &purpose, typed).await;
                assert!(used.is_err(), "{purpose:?}");
            }
            let used = accounts.contact_confirm_check(me(), entry, typed).await;
            assert_eq!(code(&used), INVALID);
        }
        let mut checked = None;
        for typed in [contact_code, entry_code] {
            if let Ok(right) = accounts.contact_confirm_check(me(), attempt, typed).await {
                checked = Some(right);
            }
        }
        let started = chrono::Utc::now() - chrono::Duration::seconds(60);
        let confirmed = confirm(&world, &checked.unwrap()).await.unwrap();
        assert_eq!(confirmed.address, address);
        assert!(confirmed.proved_at > started);
    }
    assert_eq!(snapshot().await, before);
    // Neither kind of row ever says whose address it is.
    assert_eq!(
        count(pool, "auth.email_code WHERE user_id IS NOT NULL").await,
        0
    );
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_sign_in_code_is_used_in_the_sign_in_it_completes() {
    let world = World::new().await;
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let who = world.person("robin", &["Always/WhenNoneEnrolled"]).await;
    accounts
        .request_code(me(), who.id, &Purpose::Login, None)
        .await
        .unwrap();
    let typed = mail.code("robin@acme.example");
    let sign_in = |version: i32| {
        let (accounts, typed) = (accounts.clone(), typed.clone());
        async move {
            let checked = accounts
                .check_account_code(me(), who.id, &Purpose::Login, None, &typed)
                .await?;
            let mut tx = accounts.begin().await?;
            let used = claim_code(&mut tx, &checked.purpose, &checked).await?;
            let proofs = SignInProofs::Password {
                second: Some(PasswordSecond::EmailCode(used)),
            };
            accounts
                .start_session(tx, new_session(who.id, version, proofs))
                .await
        }
    };
    // The password was checked before a change. The refusal gives the code back.
    assert_eq!(code(&sign_in(-1).await), "auth.challenge_invalid");
    let signed_in = sign_in(0).await.unwrap();
    assert_eq!(signed_in.methods, [Method::Password, Method::EmailCode]);
    let used = count(world.pool(), "auth.email_code WHERE used_at IS NOT NULL").await;
    assert_eq!((used, signed_in.email_code.is_some()), (1, true));
    assert_eq!(code(&sign_in(0).await), "auth.2fa_invalid");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn someone_signed_in_is_told_what_became_of_the_send() {
    let world = World::new().await;
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let robin = world.person("robin", &[]).await;
    for answer in [Ok(()), Err(MailError::Unknown), Err(MailError::NotSent)] {
        *mail.answer.lock().unwrap() = answer;
        let sent = accounts
            .request_code(me(), robin.id, &Purpose::EmailVerify, None)
            .await;
        match answer {
            Ok(()) => assert_eq!(sent.unwrap().delivery, Delivery::Accepted),
            Err(MailError::Unknown) => assert_eq!(sent.unwrap().delivery, Delivery::Unknown),
            Err(MailError::NotSent) => assert_eq!(sent, Err(FlowError::NotSent)),
        }
        // Whatever was said, the code works if it arrives.
        let typed = mail.code("robin@acme.example");
        let checked = accounts
            .check_account_code(me(), robin.id, &Purpose::EmailVerify, None, &typed)
            .await
            .unwrap();
        claim(&world, &checked).await.unwrap();
    }
    // Each of them counted.
    let ask = || accounts.request_code(me(), robin.id, &Purpose::EmailVerify, None);
    let _ = (ask().await, ask().await);
    assert_eq!(code(&ask().await), "auth.rate_limited");

    // An account that is gone or not active gets no code.
    let gone = accounts.request_code(me(), Uuid::new_v7(), &Purpose::Login, None);
    assert_eq!(code(&gone.await), "auth.user_not_found");
    let gone = accounts.send_reset_code(me(), Uuid::new_v7()).await;
    assert_eq!(code(&gone), "auth.user_not_found");
    exec(
        world.pool(),
        format!(
            "UPDATE auth.users SET status = 'suspended' WHERE id = '{}'",
            robin.id
        ),
    )
    .await;
    let banned = accounts.request_code(me(), robin.id, &Purpose::Login, None);
    assert_eq!(code(&banned.await), "auth.account_suspended");
    let banned = accounts.send_reset_code(me(), robin.id).await;
    assert_eq!(code(&banned), "auth.account_suspended");

    // Without a mailer nothing pretends to work.
    let bare = &world.accounts;
    let asked = bare.request_code(me(), robin.id, &Purpose::Login, None);
    assert!(matches!(asked.await, Err(FlowError::Unavailable(_))));
    let started = bare.reset_start(me(), "robin@acme.example", None).await;
    assert!(matches!(started, Err(FlowError::Unavailable(_))));
    bare.finish_sending().await;
    world.done().await;
}

/// Everything logged on this thread.
#[derive(Clone, Default)]
pub(super) struct Logged(pub Arc<Mutex<Vec<u8>>>);

impl Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Every row of every table.
pub(super) async fn everything(pool: &sqlx::PgPool) -> String {
    sqlx::query_scalar(
        "SELECT string_agg(query_to_xml(format('SELECT * FROM %s', oid::regclass), \
                                        TRUE, TRUE, '')::text, '') \
         FROM pg_class WHERE relnamespace = 'auth'::regnamespace AND relkind = 'r'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_code_is_never_stored_logged_or_printed() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let robin = world.person("robin", &[]).await;
    let session = world.sign_in(&robin).await.session;
    let address = "robin@acme.example";
    // With one subscriber alive, tracing asks only the thread that reaches a log
    // call first, and another test's thread would switch it off for good.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let logged = Logged::default();
    let writer = logged.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let listening = tracing::subscriber::set_default(subscriber);

    let mut printed = String::new();
    for answer in [Ok(()), Err(MailError::NotSent), Err(MailError::Unknown)] {
        *mail.answer.lock().unwrap() = answer;
        let purpose = Purpose::PasswordChange;
        let sent = accounts.request_code(me(), robin.id, &purpose, None).await;
        let action = Action {
            account: robin.id,
            session,
            purpose: &purpose,
            target: None,
        };
        let typed = mail.code(address);
        let refused = accounts.prove_by_code(me(), &action, &wrong(&typed)).await;
        let checked = accounts
            .check_account_code(me(), robin.id, &purpose, None, &typed)
            .await;
        let proof = accounts.prove_by_code(me(), &action, &typed).await;
        let reset = accounts.reset_start(me(), address, None).await;
        let contact = accounts.contact_confirm_start(me(), address, None).await;
        accounts.finish_sending().await;
        printed += &format!("{sent:?}{refused:?}{checked:?}{proof:?}{reset:?}{contact:?}");
        let sasha = "sasha@acme.example";
        let entry = accounts.email_entry_start(me(), sasha, None).await.unwrap();
        accounts.finish_sending().await;
        let answers = Answers::default();
        for typed in [wrong(&mail.code(sasha)), mail.code(sasha)] {
            let entered = accounts
                .email_entry_finish(me(), entry.attempt_id, &typed, None, Some(&answers))
                .await;
            printed += &format!("{entered:?}");
        }
    }
    printed += &format!("{:?}", mail.sent.lock().unwrap());
    drop(listening);
    let logged = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    assert!(
        logged.contains("a code was not known to be sent"),
        "{logged}"
    );
    let stored = everything(pool).await;
    assert!(stored.contains("argon2id"));

    // As a number of its own: six digits also turn up inside IDs and times.
    let words = |text: &str| {
        text.split(|c: char| !c.is_ascii_alphanumeric())
            .map(str::to_string)
            .collect::<std::collections::HashSet<_>>()
    };
    let codes = mail.all_codes();
    assert_eq!(codes.len(), 12);
    for (place, text) in [
        ("log", &logged),
        ("output", &printed),
        ("database", &stored),
    ] {
        // Fractions of a second are six digits too.
        let words = words(&text.replace('.', "a"));
        for code in &codes {
            assert!(!words.contains(code), "a code is in the {place}");
        }
    }
    assert!(!logged.contains("@acme.example"), "{logged}");
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM auth.rate_limit_counters")
        .fetch_all(pool)
        .await
        .unwrap();
    assert!(keys
        .iter()
        .all(|key| !key.contains("robin") && !key.contains("192.0.2")));
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn codes_changes_and_clean_up_at_once_never_deadlock() {
    let world = World::new().await;
    let codes = CodeSettings {
        sends_per_ip: 10_000,
        guesses_per_ip: 10_000,
        ..CodeSettings::default()
    };
    let (accounts, mail) = with_mailbox(world.having(AccountSettings::new().with_codes(codes)));
    let robin = world.person("robin", &["member"]).await;
    let account = robin.id;
    let address = "robin@acme.example";
    let session = world.sign_in(&robin).await.session;
    let pool = world.pool().clone();

    fn fine<T>(result: Result<T, FlowError>) -> Option<T> {
        if let Err(FlowError::Unavailable(error)) = &result {
            panic!("{error}");
        }
        result.ok()
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let remaining = AtomicUsize::new(3);
    let remaining_ref = &remaining;
    /// Run one flow at least 40 times and until it has finished at least once,
    /// stopping at the deadline so a real livelock fails promptly.
    async fn many_until_finished<F: Future<Output = Option<()>>>(
        deadline: tokio::time::Instant,
        remaining: &AtomicUsize,
        mut one: impl FnMut() -> F,
    ) -> usize {
        let mut finished = 0;
        let mut attempts = 0;
        while (attempts < 40 || finished == 0) && tokio::time::Instant::now() < deadline {
            attempts += 1;
            if one().await.is_some() {
                if finished == 0 {
                    remaining.fetch_sub(1, Ordering::Relaxed);
                }
                finished += 1;
            }
        }
        finished
    }
    /// Run background contention for at least 40 turns and until every main flow
    /// has finished at least once, stopping at the deadline.
    async fn keep_running<F: Future<Output = Option<()>>>(
        deadline: tokio::time::Instant,
        remaining: &AtomicUsize,
        mut one: impl FnMut() -> F,
    ) {
        let mut attempts = 0;
        while (attempts < 40 || remaining.load(Ordering::Relaxed) > 0)
            && tokio::time::Instant::now() < deadline
        {
            attempts += 1;
            let _ = one().await;
        }
    }
    let in_session = many_until_finished(deadline, remaining_ref, || async {
        let purpose = Purpose::PasswordChange;
        let action = Action {
            account,
            session,
            purpose: &purpose,
            target: None,
        };
        fine(accounts.request_code(me(), account, &purpose, None).await)?;
        let typed = mail.code_for(&purpose)?;
        let proof = fine(accounts.prove_by_code(me(), &action, &typed).await)?;
        let mut tx = pool.begin().await.unwrap();
        fine(accounts.claim_proof(&mut tx, &action, proof.id).await)?;
        security_changed(&mut tx, account, SessionEffect::Keep)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        Some(())
    });
    let resetting = many_until_finished(deadline, remaining_ref, || async {
        let start = fine(accounts.reset_start(stranger(1), address, None).await)?;
        accounts.finish_sending().await;
        let typed = mail.code_for(&Purpose::PasswordReset)?;
        let proof = fine(accounts.reset_verify(me(), start.attempt_id, &typed).await)?;
        let mut tx = pool.begin().await.unwrap();
        fine(accounts.claim_reset_proof(&mut tx, proof.id).await)?;
        tx.commit().await.unwrap();
        Some(())
    });
    let confirming = many_until_finished(deadline, remaining_ref, || async {
        let start = accounts.contact_confirm_start(stranger(2), address, None);
        let attempt = fine(start.await)?.attempt_id;
        accounts.finish_sending().await;
        let typed = mail.code_for(&Purpose::ContactConfirm)?;
        let checked = accounts.contact_confirm_check(me(), attempt, &typed).await;
        fine(confirm(&world, &fine(checked)?).await).map(|_| ())
    });
    let changing = keep_running(deadline, remaining_ref, || async {
        let mut tx = pool.begin().await.unwrap();
        security_changed(&mut tx, account, SessionEffect::Keep)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        // Room for the others to finish something.
        tokio::time::sleep(Duration::from_millis(40)).await;
        Some(())
    });
    // As the clean-up jobs delete, but rows still in use too.
    let cleaning = keep_running(deadline, remaining_ref, || async {
        for table in ["email_code", "verification_session"] {
            exec(
                &pool,
                format!(
                    "WITH old AS (SELECT id FROM auth.{table} WHERE used_at IS NOT NULL \
                     LIMIT 5 FOR UPDATE SKIP LOCKED) \
                     DELETE FROM auth.{table} AS t USING old WHERE t.id = old.id"
                ),
            )
            .await;
        }
        // Every hourly count starts again, so the others go on.
        let counters = "WITH old AS (SELECT key FROM auth.rate_limit_counters \
                        FOR UPDATE SKIP LOCKED) \
                        DELETE FROM auth.rate_limit_counters AS r USING old WHERE r.key = old.key";
        exec(&pool, counters.into()).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        Some(())
    });
    let finished = tokio::join!(in_session, resetting, confirming, changing, cleaning);
    let (in_session, resetting, confirming, ..) = finished;
    assert!(
        in_session > 0 && resetting > 0 && confirming > 0,
        "{finished:?}"
    );
    world.done().await;
}
