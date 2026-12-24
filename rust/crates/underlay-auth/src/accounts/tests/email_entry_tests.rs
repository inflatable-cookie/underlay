//! Postgres tests for email entry. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::email_entry_tests::
//! ```

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use underlay_core::Uuid;

use super::code_tests::*;
use super::postgres_tests::{add_user, count, exec};
use super::session_race_tests::{make, waiting, Change};
use super::session_tests::*;
use super::*;
use crate::totp::{totp_code, TotpAlgorithm, TotpSecret, TotpService};
use crate::SecretCipher;

pub(super) const INVALID: &str = "auth.email_entry.invalid";
pub(super) const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc";

/// The flows with a mailbox and an authenticator key.
pub(super) fn whole(accounts: Accounts<Acme>) -> (Accounts<Acme>, Mailbox) {
    let (accounts, mail) = with_mailbox(accounts);
    let cipher = SecretCipher::from_key_string("KEY", KEY).unwrap();
    (
        accounts.with_authenticator(TotpService::new(None), cipher),
        mail,
    )
}

/// An authenticator that is on, and its recovery codes.
pub(super) struct Phone {
    pub id: Uuid,
    secret: TotpSecret,
    pub recovery: Vec<String>,
}

impl Phone {
    pub async fn add(world: &World, account: Uuid) -> Self {
        let totp = TotpService::new(None);
        let secret = totp.generate_secret();
        let (recovery, hashes) = totp.generate_backup_codes(3);
        let id = world.add_method(account, "totp").await;
        let cipher = SecretCipher::from_key_string("KEY", KEY).unwrap();
        let stored = cipher.encrypt(&secret.base32).unwrap();
        exec(
            world.pool(),
            format!("UPDATE auth.credential SET secret_encrypted = '{stored}' WHERE id = '{id}'"),
        )
        .await;
        let hashes = serde_json::to_string(&hashes).unwrap();
        exec(
            world.pool(),
            format!(
                "INSERT INTO auth.totp_credential (credential_id, backup_code_hashes) \
                 VALUES ('{id}', '{hashes}')"
            ),
        )
        .await;
        Self {
            id,
            secret,
            recovery,
        }
    }

    /// An app that was shown this secret.
    pub fn scan(secret: &str) -> Self {
        Self {
            id: Uuid::new_v7(),
            secret: TotpSecret {
                base32: secret.to_string(),
                bytes: TotpService::new(None).decode_secret(secret).unwrap(),
            },
            recovery: Vec::new(),
        }
    }

    pub fn base32(&self) -> String {
        self.secret.base32.clone()
    }

    /// The code for a time step near now.
    pub fn shows(&self, step: i64) -> String {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let counter = (now.as_secs() / 30).checked_add_signed(step).unwrap();
        let code = totp_code(&self.secret.bytes, counter, 6, TotpAlgorithm::Sha1);
        format!("{code:06}")
    }

    /// Let the same code work again, as a later one would.
    pub async fn next(&self, world: &World) -> String {
        exec(
            world.pool(),
            "UPDATE auth.totp_credential SET last_counter = 0".into(),
        )
        .await;
        self.shows(0)
    }
}

pub(super) struct Sent {
    pub attempt: Uuid,
    pub code: String,
}

/// Ask for a code in an hour of its own, with every older one expired.
async fn send_alone(world: &World, accounts: &Accounts<Acme>, mail: &Mailbox, to: &str) -> Sent {
    exec(world.pool(), "DELETE FROM auth.email_code".into()).await;
    send(world, accounts, mail, to).await
}

/// Ask for a code. The hourly counts start again, and codes already sent still work.
pub(super) async fn send(
    world: &World,
    accounts: &Accounts<Acme>,
    mail: &Mailbox,
    address: &str,
) -> Sent {
    next_hour(world).await;
    let started = accounts.email_entry_start(me(), address, None).await;
    accounts.finish_sending().await;
    Sent {
        attempt: started.unwrap().attempt_id,
        code: mail.code(&fold_address(address)),
    }
}

impl Sent {
    pub async fn enter(&self, accounts: &Accounts<Acme>) -> Result<SignedIn, FlowError> {
        self.enter_with(accounts, None, &Answers::default()).await
    }

    pub async fn enter_with(
        &self,
        accounts: &Accounts<Acme>,
        second: Option<&str>,
        answers: &Answers,
    ) -> Result<SignedIn, FlowError> {
        accounts
            .email_entry_finish(me(), self.attempt, &self.code, second, Some(answers))
            .await
    }

    /// Whether nothing has used it up.
    async fn is_open(&self, world: &World) -> bool {
        let open = format!(
            "auth.email_code WHERE id = '{}' AND used_at IS NULL",
            self.attempt
        );
        count(world.pool(), &open).await == 1
    }
}

pub(super) async fn verified(world: &World, account: Uuid) -> bool {
    let row = format!("auth.users WHERE id = '{account}' AND email_verified_at IS NOT NULL");
    count(world.pool(), &row).await == 1
}

pub(super) async fn verify(world: &World, account: Uuid) {
    exec(
        world.pool(),
        format!("UPDATE auth.users SET email_verified_at = now() WHERE id = '{account}'"),
    )
    .await;
}

/// Everything stored about accounts, to show that nothing changed.
pub(super) async fn stored(world: &World) -> String {
    sqlx::query_scalar(
        "SELECT concat((SELECT jsonb_agg(u ORDER BY id) FROM auth.users AS u),
                       (SELECT jsonb_agg(c ORDER BY id) FROM auth.credential AS c),
                       (SELECT jsonb_agg(t ORDER BY credential_id) FROM auth.totp_credential AS t),
                       (SELECT jsonb_agg(s ORDER BY id) FROM auth.session AS s),
                       (SELECT jsonb_agg(r ORDER BY user_id) FROM auth.acme_role AS r),
                       (SELECT jsonb_agg(a) FROM auth.acme_audit AS a),
                       (SELECT jsonb_agg(n ORDER BY n) FROM auth.acme_notice AS n))",
    )
    .fetch_one(world.pool())
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_code_creates_one_account_and_then_signs_in_to_it() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());

    let sent = send(&world, &accounts, &mail, "  Robin@ACME.example ").await;
    // It works for email entry only, and a code for something else does not work here.
    for purpose in [
        Purpose::ContactConfirm,
        Purpose::PasswordReset,
        Purpose::GoogleConfirm,
    ] {
        let other = accounts
            .check_attempt(me(), sent.attempt, &purpose, &sent.code)
            .await;
        assert_ne!(code(&other), "ok");
        let start = accounts.start_for_address(me(), &purpose, "robin@acme.example", None);
        let attempt = start.await.unwrap().attempt_id;
        accounts.finish_sending().await;
        let other = Sent {
            attempt,
            code: mail.code_for(&purpose).unwrap(),
        };
        assert_eq!(code(&other.enter(&accounts).await), INVALID, "{purpose:?}");
    }
    let typo = Sent {
        attempt: sent.attempt,
        code: wrong(&sent.code),
    };
    assert_eq!(code(&typo.enter(&accounts).await), INVALID);
    assert_eq!(count(pool, "auth.users").await, 0);

    let learner = Answers {
        role: Some("learner".to_string()),
        ..Answers::default()
    };
    let first = sent.enter_with(&accounts, None, &learner).await.unwrap();
    assert_eq!(first.auth_outcome, AuthOutcome::Signup);
    assert_eq!(first.roles, ["learner"]);
    assert_eq!(first.methods, [Method::EmailCode]);
    assert_eq!(first.email_code, Some(sent.attempt));
    assert_eq!(first.first_proof, None);
    assert!(verified(&world, first.account).await);
    let heard = world.acme.heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 3, "{heard:?}");
    assert!(heard[0].starts_with("asked ProvedIdentity { email: \"robin@acme.example\""));
    assert!(heard[1].starts_with("created"));
    assert!(heard[2].starts_with("signed_in") && heard[2].contains("Signup"));
    assert_eq!(code(&sent.enter(&accounts).await), INVALID);

    // However it is typed, it is the same address.
    for spelling in [
        "robin@acme.example",
        " ROBIN@acme.EXAMPLE",
        "rObin@Acme.example  ",
    ] {
        let sent = send(&world, &accounts, &mail, spelling).await;
        let again = sent.enter(&accounts).await.unwrap();
        assert_eq!(again.account, first.account);
        assert_eq!(again.auth_outcome, AuthOutcome::Signin);
        assert_eq!(again.first_proof, None);
    }
    assert_eq!(count(pool, "auth.users").await, 1);
    // Neither lockout nor a missing answer stops someone who has an account.
    exec(
        pool,
        "UPDATE auth.users SET lockout_until = now() + interval '1 hour'".into(),
    )
    .await;
    let sent = send(&world, &accounts, &mail, "robin@acme.example").await;
    let entered = accounts
        .email_entry_finish(me(), sent.attempt, &sent.code, None, None)
        .await;
    assert_eq!(entered.unwrap().account, first.account);

    // Older code stored this one with a space, which the unique index does not see.
    let spaced = add_user(pool, " Sam@acme.example ").await;
    let sent = send(&world, &accounts, &mail, "sam@acme.example").await;
    assert_eq!(sent.enter(&accounts).await.unwrap().account, spaced);
    let mut conn = pool.acquire().await.unwrap();
    for (address, free) in [
        (" ROBIN@acme.example", false),
        ("sam@acme.example", false),
        ("sasha@acme.example", true),
    ] {
        assert_eq!(address_is_free(&mut conn, address).await, Ok(free));
    }
    drop(conn);

    for text in [
        "",
        "robin",
        "@acme.example",
        "robin@",
        "robin@sam@acme.example",
        "robin@localhost",
        "robin@acme..example",
        "robin@acme.example.",
        &format!("robin@{}.com", "a".repeat(64)),
        "robin@acme.example\n",
        "ro bin@acme.example",
        "robin@mail.example,sam@acme.example",
        "Robin <robin@acme.example>",
        &format!("{}@acme.example", "r".repeat(250)),
    ] {
        let started = accounts.email_entry_start(me(), text, None).await;
        assert_eq!(code(&started), "auth.bad_request", "{text:?}");
        let started = accounts.contact_confirm_start(me(), text, None).await;
        assert_eq!(code(&started), "auth.bad_request", "{text:?}");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_new_account_that_is_refused_leaves_nothing_behind() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let sent = send(&world, &accounts, &mail, "robin@acme.example").await;
    let before = stored(&world).await;
    let role = |role: &str| Answers {
        role: Some(role.to_string()),
        ..Answers::default()
    };

    // The product's gate, then its own step.
    let ask = |answers| {
        let (accounts, sent) = (accounts.clone(), &sent);
        async move {
            accounts
                .email_entry_finish(me(), sent.attempt, &sent.code, None, answers)
                .await
        }
    };
    let refused = ask(None).await.unwrap_err();
    assert!(matches!(&refused, FlowError::Product(p) if p.code == "acme.age_needed"));
    let uninvited = Answers {
        invitation: Some("sesame".to_string()),
        ..Answers::default()
    };
    let refused = ask(Some(&uninvited)).await.unwrap_err();
    assert!(matches!(&refused, FlowError::Product(p) if p.code == "acme.not_invited"));
    *world.acme.broken.lock().unwrap() = true;
    let failed = ask(Some(&role("learner"))).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    *world.acme.broken.lock().unwrap() = false;
    assert!(sent.is_open(&world).await);
    assert_eq!(stored(&world).await, before);

    // Its guesses ran low, so the rest use another.
    let sent = send(&world, &accounts, &mail, "robin@acme.example").await;
    // A role that may not sign in this way, or needs a second factor nobody has yet.
    for (new, expected) in [("staff", INVALID), ("Always/Always", "auth.2fa_required")] {
        let refused = sent.enter_with(&accounts, None, &role(new)).await;
        assert_eq!(code(&refused), expected);
    }
    let needless = sent
        .enter_with(&accounts, Some("123456"), &role("learner"))
        .await;
    assert_eq!(code(&needless), "auth.2fa_invalid");
    // The last write of all fails.
    exec(
        pool,
        "CREATE FUNCTION auth.fail() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'no'; END $$"
            .into(),
    )
    .await;
    exec(
        pool,
        "CREATE CONSTRAINT TRIGGER fail AFTER INSERT ON auth.session \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION auth.fail()"
            .into(),
    )
    .await;
    let failed = sent.enter(&accounts).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    exec(pool, "DROP TRIGGER fail ON auth.session".into()).await;
    assert_eq!(stored(&world).await, before);

    assert_eq!(
        sent.enter(&accounts).await.unwrap().auth_outcome,
        AuthOutcome::Signup
    );
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_second_factor_is_asked_for_under_every_policy() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let mut checked = 0;
    for second_factor in SECOND_FACTORS {
        for email in ["Never", "WhenNoneEnrolled", "Always"] {
            for (authenticator, passkey) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                for proved in [true, false] {
                    checked += 1;
                    let policy = format!("{second_factor:?}/{email}");
                    let case = format!("{policy} {authenticator} {passkey} {proved}");
                    let who = world.person(&format!("p{checked}"), &[&policy]).await;
                    let address = format!("p{checked}@acme.example");
                    let phone = Phone::add(&world, who.id).await;
                    if !authenticator {
                        exec(
                            world.pool(),
                            format!("DELETE FROM auth.credential WHERE id = '{}'", phone.id),
                        )
                        .await;
                    }
                    if passkey {
                        world.add_method(who.id, "passkey").await;
                    }
                    if proved {
                        verify(&world, who.id).await;
                    }
                    let before = stored(&world).await;
                    let sent = send(&world, &accounts, &mail, &address).await;

                    let areas = second_factor == SecondFactor::ForAreas;
                    let has_one =
                        authenticator || (passkey && second_factor != SecondFactor::WhenEnrolled);
                    let alone = match second_factor {
                        SecondFactor::Always => false,
                        // Once the address is proved, the factor is for areas only.
                        SecondFactor::ForAreas => proved || !has_one,
                        SecondFactor::WhenEnrolled => !authenticator,
                    };
                    let with_wrong = sent
                        .enter_with(&accounts, Some("000000x"), &Answers::default())
                        .await;
                    assert_eq!(code(&with_wrong), "auth.2fa_invalid", "{case}");
                    assert_eq!(stored(&world).await, before, "{case}");

                    let entered = sent.enter(&accounts).await;
                    if alone {
                        let entered = entered.unwrap();
                        assert_eq!(entered.first_proof.is_some(), !proved, "{case}");
                        assert_eq!(entered.second_factor.raised_until, None, "{case}");
                        let removed = entered.first_proof.map(|first| {
                            assert_eq!(first.kept, [], "{case}");
                            first.removed.len()
                        });
                        let expected = 1 + usize::from(passkey);
                        assert_eq!(removed, (!proved).then_some(expected), "{case}");
                        continue;
                    }
                    assert_eq!(code(&entered), "auth.2fa_required", "{case}");
                    assert_eq!(stored(&world).await, before, "{case}");
                    assert!(sent.is_open(&world).await, "{case}");
                    if !authenticator {
                        continue;
                    }
                    // With it: in, verified, and nothing removed.
                    let entered = sent
                        .enter_with(&accounts, Some(&phone.shows(0)), &Answers::default())
                        .await
                        .unwrap();
                    assert_eq!(entered.methods, [Method::EmailCode, Method::Authenticator]);
                    assert!(entered.second_factor.raised_until.is_some(), "{case}");
                    let kept = if passkey && second_factor != SecondFactor::WhenEnrolled {
                        vec![Method::Authenticator, Method::Passkey]
                    } else {
                        vec![Method::Authenticator]
                    };
                    let first = (!proved).then_some(FirstProof {
                        removed: Vec::new(),
                        kept,
                    });
                    assert_eq!(entered.first_proof, first, "{case}");
                    assert!(verified(&world, who.id).await);
                    assert_eq!(world.version(who.id).await, 0, "{case}");
                    let methods = format!("auth.credential WHERE user_id = '{}'", who.id);
                    let expected = 2 + i64::from(passkey);
                    assert_eq!(count(world.pool(), &methods).await, expected, "{case}");
                    if areas {
                        assert_eq!(world.area(who.id, entered.session).await, "ok", "{case}");
                    }
                }
            }
        }
    }
    assert_eq!(checked, 72);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_authenticator_or_recovery_code_works_once_and_guesses_are_capped() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = world.person("robin", &["learner"]).await;
    let phone = Phone::add(&world, robin.id).await;
    let address = "robin@acme.example";
    let none = Answers::default();
    let enter = |second: String| {
        let (world, accounts, mail, none) = (&world, &accounts, &mail, &none);
        async move {
            let sent = send_alone(world, accounts, mail, address).await;
            sent.enter_with(accounts, Some(&second), none).await
        }
    };
    let shown = phone.shows(0);
    assert_eq!(code(&enter(shown.clone()).await), "ok");
    // The same one again, an older one, and one from too far ahead.
    assert_eq!(code(&enter(shown).await), "auth.2fa_invalid");
    assert_eq!(code(&enter(phone.shows(-1)).await), "auth.2fa_invalid");
    assert_eq!(code(&enter(phone.shows(5)).await), "auth.2fa_invalid");

    let typed = phone.recovery[0].to_lowercase().replace('-', " ");
    let entered = enter(typed.clone()).await.unwrap();
    assert_eq!(entered.methods, [Method::EmailCode, Method::RecoveryCode]);
    assert_eq!(code(&enter(typed).await), "auth.2fa_invalid");
    // Two at once, each with an emailed code of its own.
    let (one, two) = (
        send_alone(&world, &accounts, &mail, address).await,
        send(&world, &accounts, &mail, address).await,
    );
    let second = Some(phone.recovery[1].as_str());
    let (a, b) = tokio::join!(
        one.enter_with(&accounts, second, &none),
        two.enter_with(&accounts, second, &none)
    );
    let mut codes = [code(&a), code(&b)];
    codes.sort_unstable();
    assert_eq!(codes, ["auth.2fa_invalid", "ok"]);
    let left: i32 = sqlx::query_scalar(
        "SELECT jsonb_array_length(backup_code_hashes) FROM auth.totp_credential",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(left, 1);

    // A sign-in that fails gives the second code back.
    let sent = send_alone(&world, &accounts, &mail, address).await;
    let shown = phone.next(&world).await;
    *world.acme.broken.lock().unwrap() = true;
    let failed = sent.enter_with(&accounts, Some(&shown), &none).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    *world.acme.broken.lock().unwrap() = false;
    let entered = sent.enter_with(&accounts, Some(&shown), &none).await;
    assert_eq!(code(&entered), "ok");

    // Ten guesses an hour for the account, however many emailed codes they come with.
    next_hour(&world).await;
    exec(pool, "DELETE FROM auth.email_code".into()).await;
    let mut said = Vec::new();
    for n in 0..3 {
        let start = accounts.email_entry_start(stranger(n), address, None).await;
        accounts.finish_sending().await;
        let sent = Sent {
            attempt: start.unwrap().attempt_id,
            code: mail.code(address),
        };
        for _ in 0..4 {
            let guess = sent.enter_with(&accounts, Some("not it"), &none).await;
            said.push(code(&guess));
        }
        if n == 2 {
            let right = phone.next(&world).await;
            let late = sent.enter_with(&accounts, Some(&right), &none).await;
            assert_eq!(code(&late), "auth.rate_limited");
        }
    }
    assert_eq!(said[..10], ["auth.2fa_invalid"; 10]);
    assert_eq!(said[10..], ["auth.rate_limited"; 2]);

    // Someone who may not sign in this way hears the same as for a wrong code, and uses
    // up none of the account's guesses.
    for change in [
        format!(
            "INSERT INTO auth.acme_role VALUES ('{}', 'staff')",
            robin.id
        ),
        "UPDATE auth.users SET status = 'suspended'".to_string(),
        "UPDATE auth.users SET status = 'deleted'".to_string(),
        "UPDATE auth.users SET status = 'on_leave'".to_string(),
    ] {
        exec(
            pool,
            "ALTER TABLE auth.users DROP CONSTRAINT IF EXISTS users_status_check".into(),
        )
        .await;
        exec(pool, change.clone()).await;
        let sent = send_alone(&world, &accounts, &mail, address).await;
        for second in [None, Some("not it"), Some(phone.recovery[2].as_str())] {
            let refused = sent.enter_with(&accounts, second, &none).await;
            assert_eq!(code(&refused), INVALID, "{change} {second:?}");
        }
        // Asking for the code cleared the counts, and none of these guesses was counted.
        let counted = "auth.rate_limit_counters WHERE key LIKE '%authenticator%'";
        assert_eq!(count(pool, counted).await, 0, "{change}");
        assert!(sent.is_open(&world).await);
        exec(pool, "UPDATE auth.users SET status = 'active'".to_string()).await;
        if change.starts_with("INSERT") {
            exec(
                pool,
                "DELETE FROM auth.acme_role WHERE role = 'staff'".into(),
            )
            .await;
        }
    }

    // What cannot be checked is a failure, and never counts as off.
    let sent = send_alone(&world, &accounts, &mail, address).await;
    let shown = phone.next(&world).await;
    let (keyless, _) = with_mailbox(world.accounts.clone());
    let failed = sent.enter_with(&keyless, Some(&shown), &none).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    let other_key = keyless.with_authenticator(
        TotpService::new(None),
        SecretCipher::from_key_string("KEY", &SecretCipher::generate_key()).unwrap(),
    );
    let failed = sent.enter_with(&other_key, Some(&shown), &none).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    exec(pool, "DELETE FROM auth.totp_credential".into()).await;
    let failed = sent.enter_with(&accounts, Some(&shown), &none).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    assert_eq!(code(&sent.enter(&accounts).await), "auth.2fa_required");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_address_that_moves_before_the_lock_counts_no_authenticator_guess() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = world.person("robin", &["learner"]).await;
    let _phone = Phone::add(&world, robin.id).await;
    let none = Answers::default();
    let sent = send_alone(&world, &accounts, &mail, "robin@acme.example").await;

    // The address moves while the request waits for the account's lock. It was read
    // before, so the request goes on to count a guess unless it looks again.
    let mut moving = pool.begin().await.unwrap();
    sqlx::query("UPDATE auth.users SET email = 'moved@acme.example' WHERE id = $1")
        .bind(robin.id.into_inner())
        .execute(&mut *moving)
        .await
        .unwrap();
    let (entered, ()) = tokio::join!(sent.enter_with(&accounts, Some("not it"), &none), async {
        waiting(pool, 1).await;
        moving.commit().await.unwrap();
    });
    assert_eq!(code(&entered), "auth.2fa_invalid");
    let counted = "auth.rate_limit_counters WHERE key LIKE '%authenticator%'";
    assert_eq!(count(pool, counted).await, 0);

    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_first_proof_puts_out_whoever_was_there_before() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    // Someone opened this account on an address that is not theirs.
    let robin = world.person("robin", &["learner"]).await;
    let google = world.add_method(robin.id, "oauth_google").await;
    let passkey = world.add_method(robin.id, "passkey").await;
    let unfinished = world.add_method(robin.id, "totp").await;
    exec(
        pool,
        format!("UPDATE auth.credential SET verified = FALSE WHERE id = '{unfinished}'"),
    )
    .await;
    exec(
        pool,
        "UPDATE auth.users SET provider_verified_email = 'thief@mail.example'".into(),
    )
    .await;
    let theirs = world.sign_in(&robin).await;
    let action = Action {
        account: robin.id,
        session: theirs.session,
        purpose: &Purpose::PasskeyAdd,
        target: None,
    };
    let mut tx = pool.begin().await.unwrap();
    let proof = accounts
        .give_proof(&mut tx, &action, Some(0), StatedProof::Password)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    exec(
        pool,
        format!(
            "INSERT INTO auth.state (id, user_id, security_version, state_type, state, expires_at) \
             VALUES (gen_random_uuid(), '{}', 0, 'login', '{{}}', now() + interval '1 hour')",
            robin.id
        ),
    )
    .await;

    let sent = send(&world, &accounts, &mail, "robin@acme.example").await;
    let entered = sent.enter(&accounts).await.unwrap();
    assert_eq!(entered.auth_outcome, AuthOutcome::Signin);
    let mut first = entered.first_proof.clone().unwrap();
    first.removed.sort_by_key(|method| method.as_str());
    assert_eq!(
        first,
        FirstProof {
            removed: vec![Method::Google, Method::Passkey, Method::Password],
            kept: vec![],
        }
    );
    assert_eq!(world.live(robin.id).await, [entered.session]);
    assert_eq!(count(pool, "auth.credential").await, 0);
    assert_eq!(count(pool, "auth.state").await, 0);
    assert_eq!(
        count(
            pool,
            "auth.users WHERE provider_verified_email IS NOT NULL \
             OR factor_setup_until IS NOT NULL"
        )
        .await,
        0
    );
    let heard = world.acme.heard.lock().unwrap().join("\n");
    for told in [
        "MethodRemoved(Password)",
        "MethodRemoved(Passkey)",
        "MethodRemoved(Google)",
        "address_first_proved",
    ] {
        assert!(heard.contains(told), "{told}: {heard}");
    }

    // Nothing they had works again.
    let refresh = accounts.refresh(me(), &theirs.tokens.refresh_token).await;
    assert_eq!(code(&refresh), "auth.session_revoked");
    let access = accounts.authenticate(&theirs.tokens.access_token).await;
    assert_eq!(code(&access), "auth.session_revoked");
    let mut tx = pool.begin().await.unwrap();
    let spent = accounts.claim_proof(&mut tx, &action, proof.id).await;
    assert_eq!(code(&spent), "auth.sensitive_action.proof_invalid");
    drop(tx);
    for proofs in [
        password(),
        SignInProofs::Google { credential: google },
        SignInProofs::Passkey {
            credential: passkey,
        },
    ] {
        assert_ne!(code(&world.try_sign_in(&robin, proofs).await), "ok");
    }

    // It happens once. A password added since then stays.
    world.add_method(robin.id, "password").await;
    let sent = send(&world, &accounts, &mail, "robin@acme.example").await;
    assert_eq!(sent.enter(&accounts).await.unwrap().first_proof, None);
    assert_eq!(world.live(robin.id).await.len(), 2);
    assert_eq!(count(pool, "auth.credential").await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_first_proof_that_fails_changes_nothing() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = world.person("robin", &["learner"]).await;
    let theirs = world.sign_in(&robin).await;
    let sent = send(&world, &accounts, &mail, "robin@acme.example").await;
    let before = stored(&world).await;
    *world.acme.broken.lock().unwrap() = true;
    let failed = sent.enter(&accounts).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    *world.acme.broken.lock().unwrap() = false;
    assert_eq!(stored(&world).await, before);
    assert_eq!(world.live(robin.id).await, [theirs.session]);
    assert_eq!(code(&sent.enter(&accounts).await), "ok");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn two_requests_at_the_same_moment_make_one_account() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let invited = Answers {
        invitation: Some("sesame".to_string()),
        ..Answers::default()
    };
    let hold = "CREATE FUNCTION auth.wait() RETURNS trigger LANGUAGE plpgsql AS \
                $$ BEGIN PERFORM pg_advisory_xact_lock(7); RETURN NEW; END $$";
    exec(pool, hold.into()).await;
    // The first stops with its account stored and not committed. The second is waiting
    // for it when it goes on.
    exec(
        pool,
        "CREATE TRIGGER wait BEFORE INSERT ON auth.session \
         FOR EACH ROW EXECUTE FUNCTION auth.wait()"
            .into(),
    )
    .await;

    for (n, answers) in [&Answers::default(), &invited].into_iter().enumerate() {
        // Two codes to one address, then one code twice.
        for same in [false, true] {
            exec(
                pool,
                "INSERT INTO auth.acme_invitation VALUES ('sesame') ON CONFLICT DO NOTHING".into(),
            )
            .await;
            let address = format!("p{n}{same}@acme.example");
            let one = send(&world, &accounts, &mail, &address).await;
            let two = if same {
                Sent {
                    attempt: one.attempt,
                    code: one.code.clone(),
                }
            } else {
                send(&world, &accounts, &mail, &address).await
            };
            let mut gate = pool.begin().await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock(7)")
                .execute(&mut *gate)
                .await
                .unwrap();
            let (a, b, ()) = tokio::join!(
                one.enter_with(&accounts, None, answers),
                two.enter_with(&accounts, None, answers),
                async {
                    waiting(pool, 2).await;
                    gate.commit().await.unwrap();
                }
            );
            let accounts_made = format!("auth.users WHERE email = '{address}'");
            assert_eq!(count(pool, &accounts_made).await, 1);
            if same {
                let mut codes = [code(&a), code(&b)];
                codes.sort_unstable();
                assert_eq!(codes, [INVALID, "ok"], "{answers:?}");
            } else {
                let (a, b) = (a.unwrap(), b.unwrap());
                assert_eq!(a.account, b.account);
                assert_ne!(a.auth_outcome, b.auth_outcome);
                assert_eq!(a.first_proof.or(b.first_proof), None);
            }
        }
    }

    // Many at once, on addresses new and known, and with what a product adds itself.
    exec(pool, "DROP TRIGGER wait ON auth.session".into()).await;
    let known = world.person("known", &["learner"]).await;
    for address in ["new@acme.example", "known@acme.example"] {
        let mut sent = Vec::new();
        for _ in 0..4 {
            sent.push(send(&world, &accounts, &mail, address).await);
        }
        let results = tokio::join!(
            sent[0].enter(&accounts),
            sent[1].enter(&accounts),
            sent[2].enter(&accounts),
            sent[3].enter(&accounts),
        );
        let results = [results.0, results.1, results.2, results.3];
        let made = format!("auth.users WHERE email = '{address}'");
        assert_eq!(count(pool, &made).await, 1);
        let entered: Vec<_> = results.iter().flatten().collect();
        // The first proof of a known address closes the other codes sent to it.
        let expected = if address.starts_with("new") { 4 } else { 1 };
        assert_eq!(entered.len(), expected, "{results:?}");
        assert!(entered.iter().all(|s| s.account == entered[0].account));
        if expected == 1 {
            assert_eq!(entered[0].account, known.id);
            assert!(entered[0].first_proof.is_some());
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_while_the_code_is_used_wins() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    for (n, change) in [
        Change::Password,
        Change::Suspended,
        Change::Roles,
        Change::SignedOutEverywhere,
    ]
    .into_iter()
    .enumerate()
    {
        let who = world.person(&format!("p{n}"), &["learner"]).await;
        let sent = send(&world, &accounts, &mail, &format!("p{n}@acme.example")).await;
        let mut tx = pool.begin().await.unwrap();
        make(&accounts, &mut tx, who.id, change).await;
        let (entered, ()) = tokio::join!(sent.enter(&accounts), async {
            waiting(pool, 1).await;
            tx.commit().await.unwrap();
        });
        assert_eq!(code(&entered), INVALID, "{change:?}");
        assert_eq!(world.live(who.id).await, []);
        assert!(!verified(&world, who.id).await);
    }

    // The address moves away while its code is used. The account it left stays shut,
    // and whoever has the mailbox gets an account of their own.
    let who = world.person("moving", &["learner"]).await;
    let sent = send(&world, &accounts, &mail, "moving@acme.example").await;
    let mut tx = pool.begin().await.unwrap();
    make(&accounts, &mut tx, who.id, Change::Address).await;
    let (entered, ()) = tokio::join!(sent.enter(&accounts), async {
        waiting(pool, 1).await;
        tx.commit().await.unwrap();
    });
    let entered = entered.unwrap();
    assert_ne!(entered.account, who.id);
    assert_eq!(entered.auth_outcome, AuthOutcome::Signup);
    assert_eq!(world.live(who.id).await, []);

    // It moves to an address someone is just signing up with. Their code was sent
    // before, so it is closed.
    let sent = send(&world, &accounts, &mail, "new-taken@acme.example").await;
    let who = world.person("taken", &["learner"]).await;
    let mut tx = pool.begin().await.unwrap();
    make(&accounts, &mut tx, who.id, Change::Address).await;
    let (entered, ()) = tokio::join!(sent.enter(&accounts), async {
        waiting(pool, 1).await;
        tx.commit().await.unwrap();
    });
    assert_eq!(code(&entered), INVALID);
    assert_eq!(world.live(who.id).await, []);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn nobody_learns_who_has_an_account_before_they_prove_the_address() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = world.person("robin", &["learner"]).await;
    Phone::add(&world, robin.id).await;
    for (name, status) in [("banned", "suspended"), ("gone", "deleted")] {
        let who = world.person(name, &["learner"]).await;
        let set = format!(
            "UPDATE auth.users SET status = '{status}' WHERE id = '{}'",
            who.id
        );
        exec(pool, set).await;
    }
    world.person("staff", &["staff"]).await;

    // Nothing can find an account by its address now, or read its methods, and asking and
    // guessing still answer. So neither the reply nor its timing can depend on one.
    exec(
        pool,
        "ALTER TABLE auth.users RENAME COLUMN email TO away".into(),
    )
    .await;
    exec(pool, "ALTER TABLE auth.credential RENAME TO away".into()).await;
    let mut replies = Vec::new();
    for (n, name) in ["robin", "banned", "gone", "staff", "nobody"]
        .into_iter()
        .enumerate()
    {
        let address = format!("{name}@acme.example");
        let mut said = Vec::new();
        for ip in 0..3 {
            for _ in 0..3 {
                let from = stranger(n * 10 + ip);
                let start = accounts.email_entry_start(from, &address, None).await;
                said.push(code(&start));
                let Ok(start) = start else { continue };
                accounts.finish_sending().await;
                let typed = wrong(&mail.code(&address));
                for second in [None, Some("123456")] {
                    let answers = Answers::default();
                    let guess = accounts
                        .email_entry_finish(from, start.attempt_id, &typed, second, Some(&answers))
                        .await;
                    said.push(code(&guess));
                }
            }
        }
        replies.push(said);
    }
    assert_eq!(replies[0].iter().filter(|said| **said == "ok").count(), 5);
    assert!(
        replies.iter().all(|said| *said == replies[0]),
        "{replies:?}"
    );
    world.done().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn entries_and_changes_at_once_never_deadlock() {
    let world = World::new().await;
    let codes = CodeSettings {
        sends_per_ip: 100_000,
        guesses_per_ip: 100_000,
        ..CodeSettings::default()
    };
    let (accounts, mail) = whole(world.having(AccountSettings::new().with_codes(codes)));
    let robin = world.person("robin", &["limited"]).await;
    let mut workers = Vec::new();
    for worker in 0..6_usize {
        let (accounts, mail, pool) = (accounts.clone(), mail.clone(), world.pool().clone());
        let account = robin.id;
        workers.push(tokio::spawn(async move {
            let mut entered = 0;
            for turn in 0..30_usize {
                if worker == 0 {
                    let mut tx = pool.begin().await.unwrap();
                    // Now and then the address counts as unproved again.
                    sqlx::query("UPDATE auth.users SET email_verified_at = NULL WHERE id = $1")
                        .bind(account.into_inner())
                        .execute(&mut *tx)
                        .await
                        .unwrap();
                    security_changed(&mut tx, account, SessionEffect::Keep)
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                    // As the clean-up job does it: a plain delete could itself deadlock
                    // with the counts.
                    let clean = "DELETE FROM auth.rate_limit_counters WHERE ctid IN \
                         (SELECT ctid FROM auth.rate_limit_counters FOR UPDATE SKIP LOCKED)";
                    exec(&pool, clean.into()).await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                let address = if (worker + turn).is_multiple_of(2) {
                    "robin@acme.example".to_string()
                } else {
                    format!("p{turn}@acme.example")
                };
                let from = stranger(worker);
                let Ok(start) = accounts.email_entry_start(from, &address, None).await else {
                    continue;
                };
                accounts.finish_sending().await;
                // Another worker's code may have come since. Then this one is wrong.
                let typed = mail.code(&address);
                let answers = Answers::default();
                match accounts
                    .email_entry_finish(from, start.attempt_id, &typed, None, Some(&answers))
                    .await
                {
                    Ok(_) => entered += 1,
                    Err(FlowError::Refused(_)) => {}
                    Err(error) => panic!("{error}"),
                }
            }
            entered
        }));
    }
    let mut entered = 0;
    for worker in workers {
        entered += worker.await.unwrap();
    }
    assert!(entered > 20, "{entered}");
    let doubled = "(SELECT 1 FROM auth.users GROUP BY lower(email) HAVING count(*) > 1) AS d";
    assert_eq!(count(world.pool(), doubled).await, 0);
    world.done().await;
}
