//! Postgres tests for password sign-in. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::password_tests::
//! ```

use std::time::Duration;

use argon2::PasswordHasher;
use underlay_core::Uuid;

use super::code_tests::*;
use super::email_entry_tests::*;
use super::postgres_tests::{count, exec};
use super::session_race_tests::{make, waiting, Change, CHANGES};
use super::session_tests::*;
use super::*;
use crate::hashing::{Argon2Hasher, PasswordHasherExt, PasswordVerifierExt};

pub(super) const PASSWORD: &str = "a green bicycle";
const ROBIN: &str = "robin@acme.example";
const WRONG: &str = "auth.wrong_credentials";
const USED: &str = "auth.challenge_invalid";

/// As strong as [`with_mailbox`] makes new ones.
pub(super) fn hasher() -> Argon2Hasher {
    Argon2Hasher::with_params(8, 1, 1)
}

pub(super) async fn set_password(world: &World, account: Uuid, text: &str) {
    let hash = hasher().hash_password(text.as_bytes()).unwrap();
    set_hash(world, account, &hash).await;
}

async fn set_hash(world: &World, account: Uuid, hash: &str) {
    exec(
        world.pool(),
        format!(
            "UPDATE auth.credential SET secret_encrypted = '{hash}' \
             WHERE user_id = '{account}' AND type = 'password'"
        ),
    )
    .await;
}

async fn hash_of(world: &World, account: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT secret_encrypted FROM auth.credential WHERE user_id = $1 AND type = 'password'",
    )
    .bind(account.into_inner())
    .fetch_one(world.pool())
    .await
    .unwrap()
}

/// Someone with [`PASSWORD`] and a verified address.
pub(super) async fn member(world: &World, name: &str, roles: &[&str]) -> Person {
    let who = world.person(name, roles).await;
    set_password(world, who.id, PASSWORD).await;
    verify(world, who.id).await;
    who
}

/// What a sign-in asks for next, or its refusal.
pub(super) fn next(result: &Result<SignIn, FlowError>) -> String {
    match result {
        Ok(SignIn::Done(_)) => "done".to_string(),
        Ok(SignIn::NeedsSecondFactor(pending)) => format!("{:?}", pending.choices),
        Ok(SignIn::NeedsFactorSetup(_)) => "set up".to_string(),
        Ok(other) => panic!("{other:?}"),
        Err(_) => code(result).to_string(),
    }
}

pub(super) fn done(result: Result<SignIn, FlowError>) -> SignedIn {
    match result {
        Ok(SignIn::Done(signed_in)) => signed_in,
        other => panic!("{other:?}"),
    }
}

pub(super) fn challenge(result: Result<SignIn, FlowError>) -> Uuid {
    match result {
        Ok(SignIn::NeedsSecondFactor(pending)) => pending.login_state_id,
        other => panic!("{other:?}"),
    }
}

async fn user(world: &World, account: Uuid, condition: &str) -> bool {
    let row = format!("auth.users WHERE id = '{account}' AND {condition}");
    count(world.pool(), &row).await == 1
}

fn refusal(result: Result<SignIn, FlowError>) -> Refusal {
    match result {
        Err(FlowError::Refused(refusal)) => refusal,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_right_password_gives_only_what_the_policy_allows() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    const AUTHENTICATOR: &str = "[Authenticator]";
    const EITHER: &str = "[Authenticator, EmailCode]";
    const EMAIL: &str = "[EmailCode]";
    let mut n = 0;
    for second in SECOND_FACTORS {
        for email in ["Never", "WhenNoneEnrolled", "Always"] {
            for bits in 0..16 {
                let [authenticator, passkey, requested, open] =
                    [1, 2, 4, 8].map(|bit| bits & bit != 0);
                n += 1;
                next_hour(&world).await;
                let role = format!("{second:?}/{email}");
                let case = format!("{role} {authenticator} {passkey} {requested} {open}");
                let who = member(&world, &format!("p{n}"), &[&role]).await;
                let address = format!("p{n}@acme.example");
                let phone = if authenticator {
                    Some(Phone::add(&world, who.id).await)
                } else {
                    None
                };
                if passkey {
                    world.add_method(who.id, "passkey").await;
                }
                if open {
                    let window = "factor_setup_until = now() + interval '1 hour'";
                    let sql = format!("UPDATE auth.users SET {window} WHERE id = '{}'", who.id);
                    exec(world.pool(), sql).await;
                }

                // The contract's tables, said again.
                let enrolled = authenticator || (passkey && second != SecondFactor::WhenEnrolled);
                let by_email = email == "Always" || (email == "WhenNoneEnrolled" && !enrolled);
                let needed = requested
                    || second == SecondFactor::Always
                    || (second == SecondFactor::WhenEnrolled && authenticator);
                let expected = match (needed, authenticator, by_email) {
                    (false, _, _) => "done",
                    (_, true, true) => EITHER,
                    (_, true, false) => AUTHENTICATOR,
                    (_, false, true) => EMAIL,
                    (_, false, false) if second != SecondFactor::Always || enrolled => {
                        "auth.2fa_required"
                    }
                    _ if open => EMAIL,
                    _ => "auth.mfa_enrolment_closed",
                };
                let password = accounts
                    .password_sign_in(me(), &address, PASSWORD, requested)
                    .await;
                assert_eq!(next(&password), expected, "{case}");
                if expected == "done" {
                    assert_eq!(done(password).methods, [Method::Password], "{case}");
                    continue;
                }
                assert_eq!(world.live(who.id).await, [], "{case}");
                let Ok(SignIn::NeedsSecondFactor(first)) = password else {
                    continue;
                };
                let mut id = first.login_state_id;
                if let Some(phone) = &phone {
                    let swapped = accounts.second_factor_by_email(me(), id).await;
                    if by_email {
                        let old = id;
                        id = swapped.unwrap().login_state_id;
                        let code = phone.next(&world).await;
                        let stopped = accounts.second_factor(me(), old, &code).await;
                        assert_eq!(next(&stopped), USED, "{case}");
                    } else {
                        assert_eq!(code(&swapped), "auth.forbidden", "{case}");
                        let code = phone.next(&world).await;
                        let signed_in = done(accounts.second_factor(me(), id, &code).await);
                        let used = [Method::Password, Method::Authenticator];
                        assert_eq!(signed_in.methods, used, "{case}");
                        continue;
                    }
                }
                let sent = mail.code(&address);
                let no = accounts.second_factor(me(), id, &wrong(&sent)).await;
                assert_eq!(next(&no), "auth.2fa_invalid", "{case}");
                let yes = accounts.second_factor(me(), id, &sent).await;
                if by_email {
                    let used = [Method::Password, Method::EmailCode];
                    assert_eq!(done(yes).methods, used, "{case}");
                } else {
                    // A first second factor has to be added before there is a session.
                    assert_eq!(next(&yes), "set up", "{case}");
                    assert_eq!(world.live(who.id).await, [], "{case}");
                }
            }
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn nobody_learns_about_an_address_before_the_right_password() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    for (name, change) in [
        ("robin", "status = 'active'"),
        ("suspended", "status = 'suspended'"),
        ("deleted", "status = 'deleted'"),
        ("locked", "lockout_until = now() + interval '1 hour'"),
    ] {
        let who = member(&world, name, &["staff"]).await;
        let sql = format!("UPDATE auth.users SET {change} WHERE id = '{}'", who.id);
        exec(pool, sql).await;
    }
    let sam = member(&world, "sam", &["learner"]).await;
    Phone::add(&world, sam.id).await;
    let none = member(&world, "none", &[]).await;
    let sql = format!("DELETE FROM auth.credential WHERE user_id = '{}'", none.id);
    exec(pool, sql).await;
    member(&world, "off", &["nothing"]).await;

    // Everything in the reply but the reason, which stays in the log.
    let mut replies = Vec::new();
    for name in [
        "robin",
        "suspended",
        "deleted",
        "locked",
        "sam",
        "none",
        "off",
        "nobody",
        "odd\0",
    ] {
        let address = format!(" {}@Acme.example", name.to_uppercase());
        let mut said = Vec::new();
        for _ in 0..11 {
            let reply = accounts.password_sign_in(me(), &address, "wrong", true);
            let reply = refusal(reply.await);
            let wait = reply.retry_after.map(|wait| wait.as_secs().div_ceil(60));
            said.push((reply.code, reply.http_status, wait));
        }
        let kept = "auth.rate_limit_counters WHERE key LIKE '%password%'";
        assert_eq!(count(pool, kept).await, 2, "{name}");
        next_hour(&world).await;
        replies.push(said);
    }
    assert!(
        replies.iter().all(|said| *said == replies[0]),
        "{replies:?}"
    );
    assert_eq!(replies[0][9], (WRONG, 400, None));
    assert_eq!(replies[0][10].0, "auth.rate_limited");

    // Each was recorded, and an unknown address names nobody.
    let nobody = "auth.login_attempt WHERE user_id IS NULL AND NOT success";
    assert_eq!(count(pool, nobody).await, 20);
    assert_eq!(count(pool, "auth.login_attempt").await, 90);

    // Then the right one.
    for (name, expected) in [
        ("suspended", "auth.account_suspended"),
        ("deleted", "auth.account_deleted"),
        ("locked", "auth.rate_limited"),
        ("off", WRONG),
        ("none", WRONG),
        ("nobody", WRONG),
    ] {
        let address = format!("{name}@acme.example");
        let reply = accounts.password_sign_in(me(), &address, PASSWORD, false);
        assert_eq!(next(&reply.await), expected, "{name}");
    }
    assert_eq!(count(pool, "auth.session").await, 0);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn lockout_stops_passwords_and_nothing_else() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &[]).await;
    let key = world.add_method(robin.id, "passkey").await;
    let try_it = |typed: &'static str| accounts.password_sign_in(me(), ROBIN, typed, false);
    let failed = |n: i32| format!("failed_login_count = {n}");
    let locked = "lockout_until > now() + interval '14 minutes'";

    for n in 1..=4 {
        assert_eq!(next(&try_it("wrong").await), WRONG);
        assert!(user(&world, robin.id, &failed(n)).await);
    }
    // A right one starts the count again.
    done(try_it(PASSWORD).await);
    assert!(user(&world, robin.id, &failed(0)).await);

    next_hour(&world).await;
    let mut said = Vec::new();
    for _ in 0..7 {
        said.push(format!("{:?}", refusal(try_it("wrong").await)));
    }
    said.dedup();
    assert_eq!(said.len(), 1, "{said:?}");
    // Wrong ones during lockout do not make it longer.
    assert!(user(&world, robin.id, &failed(5)).await);
    assert!(user(&world, robin.id, locked).await);
    let refused = refusal(try_it(PASSWORD).await);
    assert_eq!(
        (refused.code, refused.http_status),
        ("auth.rate_limited", 429)
    );
    let wait = refused.retry_after.unwrap().as_secs();
    assert!((14 * 60..=15 * 60).contains(&wait), "{wait}");
    assert!(user(&world, robin.id, &failed(5)).await);

    // The other ways in stay open, and do not clear it.
    let sent = send(&world, &accounts, &mail, ROBIN).await;
    sent.enter(&accounts).await.unwrap();
    let passkey = SignInProofs::Passkey { credential: key };
    world.try_sign_in(&robin, passkey).await.unwrap();
    let reset = accounts.reset_start(me(), ROBIN, None).await.unwrap();
    accounts.finish_sending().await;
    let typed = mail.code(ROBIN);
    let proof = accounts.reset_verify(me(), reset.attempt_id, &typed).await;
    proof.unwrap();
    assert!(user(&world, robin.id, locked).await);

    // When the wait ends the count stays, so one more wrong one locks again.
    let end = "UPDATE auth.users SET lockout_until = now() - interval '1 second'";
    exec(pool, end.into()).await;
    assert_eq!(next(&try_it("wrong").await), WRONG);
    assert!(user(&world, robin.id, &failed(6)).await);
    assert!(user(&world, robin.id, locked).await);
    exec(pool, end.into()).await;
    done(try_it(PASSWORD).await);
    assert!(
        user(
            &world,
            robin.id,
            "failed_login_count = 0 AND lockout_until IS NULL"
        )
        .await
    );

    // Many at once: each is counted, and it locks once.
    next_hour(&world).await;
    let mut tries = Vec::new();
    for n in 0..8 {
        let accounts = accounts.clone();
        tries.push(tokio::spawn(async move {
            next(
                &accounts
                    .password_sign_in(stranger(n), ROBIN, "wrong", false)
                    .await,
            )
        }));
    }
    for tried in tries {
        assert_eq!(tried.await.unwrap(), WRONG);
    }
    assert!(user(&world, robin.id, &failed(5)).await);
    assert!(user(&world, robin.id, locked).await);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn tries_are_limited_by_source_and_by_address() {
    let world = World::new().await;
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &[]).await;
    let sign_in = |from: &'static Caller, typed: &'static str| {
        let accounts = accounts.clone();
        async move { next(&accounts.password_sign_in(from, ROBIN, typed, false).await) }
    };
    // One source runs out at ten, and the owner elsewhere does not notice.
    for _ in 0..10 {
        assert_eq!(sign_in(stranger(1), "wrong").await, WRONG);
    }
    assert_eq!(sign_in(stranger(1), PASSWORD).await, "auth.rate_limited");
    exec(
        world.pool(),
        "UPDATE auth.users SET lockout_until = NULL".into(),
    )
    .await;
    assert_eq!(sign_in(me(), PASSWORD).await, "done");
    // Then the address does.
    for n in 0..19 {
        assert_eq!(sign_in(stranger(2 + n % 4), "wrong").await, WRONG);
    }
    assert_eq!(sign_in(stranger(9), PASSWORD).await, "auth.rate_limited");
    assert_eq!(world.live(robin.id).await.len(), 1);

    // One IPv6 customer is one source.
    next_hour(&world).await;
    for n in 0..10 {
        let from = from_ip(&format!("2001:db8:1:2::{n}"));
        let tried = accounts.password_sign_in(&from, "no@acme.example", "wrong", false);
        assert_eq!(next(&tried.await), WRONG);
    }
    let from = from_ip("2001:db8:1:2:ffff::1");
    let tried = accounts.password_sign_in(&from, "no@acme.example", "wrong", false);
    assert_eq!(next(&tried.await), "auth.rate_limited");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_try_counts_when_storage_fails_partway() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["Always/Never"]).await;
    let phone = Phone::add(&world, robin.id).await;
    let unavailable = |result: &Result<SignIn, FlowError>| {
        assert!(
            matches!(result, Err(FlowError::Unavailable(_))),
            "{result:?}"
        );
    };
    let rename = |from: &str, to: &str| format!("ALTER TABLE auth.{from} RENAME TO {to}");

    // The place it is recorded in is gone.
    exec(pool, rename("login_attempt", "gone")).await;
    for _ in 0..5 {
        for typed in ["wrong", PASSWORD] {
            unavailable(&accounts.password_sign_in(me(), ROBIN, typed, false).await);
        }
    }
    exec(pool, rename("gone", "login_attempt")).await;
    let right = || accounts.password_sign_in(me(), ROBIN, PASSWORD, false);
    assert_eq!(next(&right().await), "auth.rate_limited");
    assert_eq!(count(pool, "auth.state").await, 0);

    // The five wrong ones locked the account too, which outlasts the other limits.
    let locked = "failed_login_count = 5 AND lockout_until > now()";
    assert!(user(&world, robin.id, locked).await);
    next_hour(&world).await;
    assert_eq!(refusal(right().await).reason, "locked_out");
    let end = "UPDATE auth.users SET failed_login_count = 0, lockout_until = NULL";
    exec(pool, end.into()).await;

    // If nothing can be counted, nothing is compared.
    exec(pool, rename("rate_limit_counters", "gone")).await;
    unavailable(
        &accounts
            .password_sign_in(me(), ROBIN, PASSWORD, false)
            .await,
    );
    exec(pool, rename("gone", "rate_limit_counters")).await;

    // The second step, stopped at the last moment: the try counts, and the challenge
    // and the code still work.
    next_hour(&world).await;
    let id = challenge(
        accounts
            .password_sign_in(me(), ROBIN, PASSWORD, false)
            .await,
    );
    let typed = phone.next(&world).await;
    *world.acme.broken.lock().unwrap() = true;
    for _ in 0..4 {
        unavailable(&accounts.second_factor(me(), id, &typed).await);
    }
    *world.acme.broken.lock().unwrap() = false;
    let tried = format!("auth.state WHERE id = '{id}' AND state ->> 'attempts' = '4'");
    assert_eq!(count(pool, &tried).await, 1);
    assert_eq!(world.live(robin.id).await, []);
    done(accounts.second_factor(me(), id, &typed).await);
    world.done().await;
}

/// The costs here differ by thousands of times, so the bounds can allow for a busy
/// computer.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_wrong_password_takes_as_long_whatever_hash_is_stored_and_when() {
    let world = World::new().await;
    let hash = |memory, passes| {
        let hasher = Argon2Hasher::with_params(memory, passes, 1);
        hasher.hash_password(PASSWORD.as_bytes()).unwrap()
    };
    let mut ids = Vec::new();
    for name in ["stronger", "half", "weaker", "broken", "none"] {
        ids.push(member(&world, name, &[]).await.id);
    }
    let sql = format!("DELETE FROM auth.credential WHERE user_id = '{}'", ids[4]);
    exec(world.pool(), sql).await;

    // Two instances of the service, whose own cost is the lowest there is.
    let instances = [
        whole(world.accounts.clone()).0,
        whole(world.accounts.clone()).0,
    ];
    let names = ["stronger", "half", "weaker", "broken", "none", "nobody"];
    let quickest = async |rounds: usize| {
        let mut quickest = [Duration::MAX; 6];
        for _ in 0..rounds {
            for (name, quickest) in names.iter().zip(&mut quickest) {
                for accounts in &instances {
                    let address = format!("{name}@acme.example");
                    let start = std::time::Instant::now();
                    let reply = accounts.password_sign_in(me(), &address, "wrong", false);
                    assert_eq!(next(&reply.await), WRONG, "{name}");
                    *quickest = start.elapsed().min(*quickest);
                }
            }
        }
        quickest
    };

    // Both have been used before a stronger hash is stored, and then it counts at once.
    let before = quickest(1).await;
    set_hash(&world, ids[1], &hash(32_768, 2)).await;
    set_hash(&world, ids[3], "$argon2id$v=19$m=65536,t=2,p=1$?$?").await;
    set_hash(&world, ids[0], &hash(65_536, 2)).await;
    let after = quickest(2).await;
    println!("{names:?} {before:?} {after:?}");
    for (name, took) in names.iter().zip(after) {
        assert!(
            took * 4 > after[0] && took < after[0] * 4,
            "{name}: {after:?}"
        );
    }
    assert!(before[5] * 4 < after[5], "{before:?} {after:?}");

    // The right ones still work.
    let end = "UPDATE auth.users SET failed_login_count = 0, lockout_until = NULL";
    exec(world.pool(), end.into()).await;
    for name in ["weaker", "half", "stronger"] {
        let address = format!("{name}@acme.example");
        done(
            instances[0]
                .password_sign_in(me(), &address, PASSWORD, false)
                .await,
        );
    }

    // Looking for the strongest reads one row of the index, not every hash.
    let mut conn = world.pool().acquire().await.unwrap();
    let explain = format!("EXPLAIN {}", crate::accounts::password::PASSWORD_SQL);
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *conn)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(explain))
        .bind(ROBIN)
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    let plan = plan.join("\n");
    assert!(plan.contains("credential_password_cost_idx"), "{plan}");
    assert!(!plan.contains("Sort"), "{plan}");
    drop(conn);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_old_hash_still_works_and_is_made_stronger_once() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &[]).await;
    let old = |text: &str| {
        let params = argon2::Params::new(8, 1, 1, None).unwrap();
        let old = argon2::Argon2::new(argon2::Algorithm::Argon2i, argon2::Version::V0x10, params);
        let hash = old.hash_password_with_salt(text.as_bytes(), b"0123456789abcdef");
        hash.unwrap().to_string()
    };
    let sign_in = |typed: &'static str| accounts.password_sign_in(me(), ROBIN, typed, false);

    set_hash(&world, robin.id, &old(PASSWORD)).await;
    assert_eq!(next(&sign_in("wrong").await), WRONG);
    accounts.finish_sending().await;
    assert_eq!(hash_of(&world, robin.id).await, old(PASSWORD));
    let version = world.version(robin.id).await;
    done(sign_in(PASSWORD).await);
    accounts.finish_sending().await;
    let new = hash_of(&world, robin.id).await;
    assert!(new.starts_with("$argon2id$v=19$"), "{new}");
    assert_eq!(world.version(robin.id).await, version);
    done(sign_in(PASSWORD).await);
    accounts.finish_sending().await;
    assert_eq!(hash_of(&world, robin.id).await, new);

    // A stronger one is not made weaker.
    let strong = Argon2Hasher::with_params(64, 2, 1);
    let strong = strong.hash_password(PASSWORD.as_bytes()).unwrap();
    set_hash(&world, robin.id, &strong).await;
    done(sign_in(PASSWORD).await);
    accounts.finish_sending().await;
    assert_eq!(hash_of(&world, robin.id).await, strong);

    // Outer spaces do not matter, but one stored with them still works.
    next_hour(&world).await;
    done(sign_in("  a green bicycle ").await);
    set_hash(&world, robin.id, &old(" spaced ")).await;
    assert_eq!(next(&sign_in("spaced").await), WRONG);
    done(sign_in(" spaced ").await);
    accounts.finish_sending().await;
    let kept = hash_of(&world, robin.id).await;
    assert!(hasher().verify_password(b" spaced ", &kept).unwrap());

    // The password changes after it was accepted and before the new hash is stored.
    set_hash(&world, robin.id, &old(PASSWORD)).await;
    sqlx::raw_sql(
        "CREATE FUNCTION auth.acme_change() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
             NEW.secret_encrypted := 'changed'; RETURN NEW; END $$;
         CREATE TRIGGER acme_change BEFORE UPDATE OF last_used_at ON auth.credential
             FOR EACH ROW EXECUTE FUNCTION auth.acme_change();",
    )
    .execute(pool)
    .await
    .unwrap();
    done(sign_in(PASSWORD).await);
    accounts.finish_sending().await;
    assert_eq!(hash_of(&world, robin.id).await, "changed");

    // One that cannot be read is a wrong password, not a way to see that it is there.
    assert_eq!(next(&sign_in(PASSWORD).await), WRONG);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_during_a_sign_in_stops_it_and_is_not_a_wrong_password() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    for (n, change) in CHANGES.into_iter().chain([Change::Address]).enumerate() {
        let name = format!("p{n}");
        let who = member(&world, &name, &["WhenEnrolled/Always"]).await;
        let phone = Phone::add(&world, who.id).await;
        world.add_method(who.id, "passkey").await;
        let address = format!("{name}@acme.example");
        let ask = || accounts.password_sign_in(me(), &address, PASSWORD, false);
        let first = challenge(ask().await);
        let first = accounts.second_factor_by_email(me(), first).await;
        let emailed = first.unwrap().login_state_id;
        let sent = mail.code(&address);
        let waits = challenge(ask().await);
        let typed = phone.next(&world).await;

        // The password is being checked and both second steps wait.
        let mut tx = pool.begin().await.unwrap();
        make(&accounts, &mut tx, who.id, change).await;
        let (password, authenticator, email, ()) = tokio::join!(
            ask(),
            accounts.second_factor(me(), waits, &typed),
            accounts.second_factor(me(), emailed, &sent),
            async {
                waiting(pool, 3).await;
                tx.commit().await.unwrap();
            }
        );
        let swap = accounts.second_factor_by_email(me(), waits).await;
        assert_eq!(next(&password), WRONG, "{change:?}");
        assert_eq!(next(&authenticator), USED, "{change:?}");
        assert_eq!(next(&email), USED, "{change:?}");
        assert_eq!(code(&swap), USED, "{change:?}");
        assert!(user(&world, who.id, "failed_login_count = 0").await);
        assert_eq!(world.live(who.id).await, [], "{change:?}");
    }

    // A challenge with no version, as an older build would write it.
    let robin = member(&world, "robin", &["WhenEnrolled/Never"]).await;
    let phone = Phone::add(&world, robin.id).await;
    let id = challenge(
        accounts
            .password_sign_in(me(), ROBIN, PASSWORD, false)
            .await,
    );
    exec(pool, "UPDATE auth.state SET security_version = NULL".into()).await;
    let typed = phone.next(&world).await;
    assert_eq!(next(&accounts.second_factor(me(), id, &typed).await), USED);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_second_step_belongs_to_the_first_and_works_once() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &[]).await;
    let sam = member(&world, "sam", &[]).await;
    let phone = Phone::add(&world, robin.id).await;
    let other = Phone::add(&world, sam.id).await;
    let ask = || async { challenge(accounts.password_sign_in(me(), ROBIN, PASSWORD, true).await) };
    let id = ask().await;

    // Another browser, another person's code, and a challenge for something else.
    let agent = Caller {
        user_agent: Some("Other/1".into()),
        ..caller()
    };
    let typed = phone.next(&world).await;
    for from in [&agent, stranger(1)] {
        assert_eq!(next(&accounts.second_factor(from, id, &typed).await), USED);
        let swap = accounts.second_factor_by_email(from, id).await;
        assert_eq!(code(&swap), USED);
    }
    let theirs = other.next(&world).await;
    let refused = accounts.second_factor(me(), id, &theirs).await;
    assert_eq!(next(&refused), "auth.2fa_invalid");
    let missing = accounts.second_factor(me(), Uuid::new_v7(), &typed).await;
    assert_eq!(next(&missing), USED);

    // Two at once give one session.
    let (a, b) = tokio::join!(
        accounts.second_factor(me(), id, &typed),
        accounts.second_factor(me(), id, &typed)
    );
    let mut said = [next(&a), next(&b)];
    said.sort();
    assert_eq!(said, [USED, "done"]);
    assert_eq!(world.live(robin.id).await.len(), 1);

    // A code used in one sign-in does not work in the next. A recovery code works once.
    next_hour(&world).await;
    let id = ask().await;
    let replayed = accounts.second_factor(me(), id, &typed).await;
    assert_eq!(next(&replayed), "auth.2fa_invalid");
    let recovery = phone.recovery[0].clone();
    let signed_in = done(accounts.second_factor(me(), id, &recovery).await);
    assert_eq!(signed_in.methods, [Method::Password, Method::RecoveryCode]);
    assert_eq!(world.area(robin.id, signed_in.session).await, "ok");
    let id = ask().await;
    let again = accounts.second_factor(me(), id, &recovery).await;
    assert_eq!(next(&again), "auth.2fa_invalid");

    // Five tries, then the right one is too late.
    next_hour(&world).await;
    let id = ask().await;
    for _ in 0..5 {
        let tried = accounts.second_factor(me(), id, "000000x").await;
        assert_eq!(next(&tried), "auth.2fa_invalid");
    }
    let typed = phone.next(&world).await;
    let late = refusal(accounts.second_factor(me(), id, &typed).await);
    assert_eq!((late.code, late.http_status), ("auth.rate_limited", 429));
    assert!(late.retry_after.is_some());
    let swap = accounts.second_factor_by_email(me(), id).await;
    assert_eq!(code(&swap), "auth.rate_limited");

    // Five more in another sign-in use up the hour, for every flow.
    let id = ask().await;
    for _ in 0..5 {
        accounts
            .second_factor(me(), id, "000000x")
            .await
            .unwrap_err();
    }
    let id = ask().await;
    let full = accounts.second_factor(me(), id, &typed).await;
    assert_eq!(next(&full), "auth.rate_limited");

    // It lasts five minutes.
    next_hour(&world).await;
    let id = ask().await;
    let life = format!(
        "auth.state WHERE id = '{id}' AND expires_at - created_at \
         BETWEEN interval '299 seconds' AND interval '301 seconds'"
    );
    assert_eq!(count(pool, &life).await, 1);
    exec(pool, "UPDATE auth.state SET expires_at = now()".into()).await;
    assert_eq!(next(&accounts.second_factor(me(), id, &typed).await), USED);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_emailed_code_works_only_for_the_sign_in_it_was_sent_for() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["Always/Always"]).await;
    let ask = || async {
        challenge(
            accounts
                .password_sign_in(me(), ROBIN, PASSWORD, false)
                .await,
        )
    };

    let first = ask().await;
    let first_code = mail.code(ROBIN);
    let second = ask().await;
    let second_code = mail.code(ROBIN);
    for (id, typed) in [(first, &first_code), (first, &second_code)] {
        let refused = accounts.second_factor(me(), id, typed).await;
        assert_eq!(next(&refused), "auth.2fa_invalid");
    }
    // Nor does one the product asked for itself, or one for something else.
    let loose = accounts
        .check_code(me(), robin.id, &Purpose::Login, &second_code)
        .await;
    assert_eq!(code(&loose), "auth.2fa_invalid");
    let entry = send(&world, &accounts, &mail, ROBIN).await;
    let refused = accounts.second_factor(me(), second, &entry.code).await;
    assert_eq!(next(&refused), "auth.2fa_invalid");

    // Another code: the same challenge, the same count of tries, and the old code stops.
    let again = accounts.second_factor_by_email(me(), second).await.unwrap();
    accounts.finish_sending().await;
    assert_eq!(again.login_state_id, second);
    assert_eq!(again.choices, [Method::EmailCode]);
    let old = accounts.second_factor(me(), second, &second_code).await;
    assert_eq!(next(&old), "auth.2fa_invalid");
    let tried = format!("auth.state WHERE id = '{second}' AND state ->> 'attempts' = '2'");
    assert_eq!(count(world.pool(), &tried).await, 1);
    let signed_in = done(
        accounts
            .second_factor(me(), second, &mail.code(ROBIN))
            .await,
    );
    assert_eq!(world.area(robin.id, signed_in.session).await, "ok");

    // Sends are counted for the account. A failed one says so the first time.
    next_hour(&world).await;
    *mail.answer.lock().unwrap() = Err(MailError::NotSent);
    let failed = accounts
        .password_sign_in(me(), ROBIN, PASSWORD, false)
        .await;
    assert!(matches!(failed, Err(FlowError::NotSent)), "{failed:?}");
    *mail.answer.lock().unwrap() = Ok(());
    let id = ask().await;
    *mail.answer.lock().unwrap() = Err(MailError::NotSent);
    accounts.second_factor_by_email(me(), id).await.unwrap();
    accounts.finish_sending().await;
    for _ in 0..2 {
        accounts.second_factor_by_email(me(), id).await.unwrap();
    }
    let full = accounts.second_factor_by_email(me(), id).await;
    assert_eq!(code(&full), "auth.rate_limited");
    // The last one still works.
    accounts.finish_sending().await;
    done(accounts.second_factor(me(), id, &mail.code(ROBIN)).await);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_code_after_a_password_verifies_the_address_and_removes_nothing() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["Always/Always"]).await;
    world.add_method(robin.id, "oauth_google").await;
    let unverify = "UPDATE auth.users SET email_verified_at = NULL";
    exec(world.pool(), unverify.into()).await;
    let older = world.try_sign_in(&robin, two_step()).await;
    let older = older.map(|signed_in| signed_in.session);
    let version = world.version(robin.id).await;

    let id = challenge(
        accounts
            .password_sign_in(me(), ROBIN, PASSWORD, false)
            .await,
    );
    let signed_in = done(accounts.second_factor(me(), id, &mail.code(ROBIN)).await);
    accounts.finish_sending().await;
    assert!(verified(&world, robin.id).await);
    assert_eq!(signed_in.first_proof.unwrap().removed, []);
    let methods = vec![Method::Password, Method::Google];
    assert_eq!(mail.named(ROBIN).await, Some(methods));
    assert_eq!(world.version(robin.id).await, version);
    if let Ok(older) = older {
        assert!(world.live(robin.id).await.contains(&older));
    }

    // The next time there is nothing to tell.
    let sent = mail.len();
    let id = challenge(
        accounts
            .password_sign_in(me(), ROBIN, PASSWORD, false)
            .await,
    );
    let signed_in = done(accounts.second_factor(me(), id, &mail.code(ROBIN)).await);
    accounts.finish_sending().await;
    assert_eq!(signed_in.first_proof, None);
    assert_eq!(mail.len(), sent + 1);
    assert_eq!(mail.told(ROBIN).await.len(), 1);

    // A password alone verifies nothing.
    let sam = member(&world, "sam", &["learner"]).await;
    exec(world.pool(), unverify.into()).await;
    let from = "sam@acme.example";
    done(accounts.password_sign_in(me(), from, PASSWORD, false).await);
    assert!(!verified(&world, sam.id).await);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn alerts_are_raised_once_each_and_never_change_the_reply() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let alerts = || {
        let heard = world.acme.heard.lock().unwrap().clone();
        let mut alerts: Vec<String> = heard
            .into_iter()
            .filter_map(|what| what.strip_prefix("alert ").map(str::to_string))
            .collect();
        alerts.sort();
        alerts
    };
    let fail = |from: Caller, name: String, times: usize| {
        let accounts = accounts.clone();
        async move {
            for _ in 0..times {
                let address = format!("{name}@acme.example");
                let tried = accounts.password_sign_in(&from, &address, "wrong", false);
                assert_eq!(next(&tried.await), WRONG);
            }
            accounts.finish_sending().await;
        }
    };

    // Twenty from one source, at addresses nobody has.
    fail(from_ip("192.0.2.1"), "x".into(), 10).await;
    fail(from_ip("192.0.2.1"), "y".into(), 9).await;
    assert_eq!(alerts(), Vec::<String>::new());
    fail(from_ip("192.0.2.1"), "y".into(), 1).await;
    assert_eq!(alerts(), ["FailuresFromIp [192.0.2.1] 20 0"]);
    fail(from_ip("192.0.2.1"), "z".into(), 3).await;
    assert_eq!(alerts().len(), 1);
    // Half an hour later it is worth saying again.
    let earlier = "UPDATE auth.security_alert_event SET created_at = now() - interval '31 minutes'";
    exec(pool, earlier.into()).await;
    fail(from_ip("192.0.2.1"), "z".into(), 1).await;
    assert_eq!(alerts().len(), 2);
    world.acme.heard.lock().unwrap().clear();

    // Five accounts from one IPv6 customer. Its neighbour is not counted.
    for n in 0..5 {
        member(&world, &format!("p{n}"), &[]).await;
    }
    fail(from_ip("2001:db8:0:1::1"), "p0".into(), 1).await;
    for n in 1..5 {
        assert_eq!(alerts(), Vec::<String>::new());
        fail(from_ip(&format!("2001:db8::{n}")), format!("p{n}"), 1).await;
    }
    assert_eq!(alerts(), Vec::<String>::new());
    fail(from_ip("2001:db8::ffff:0:0:1"), "p0".into(), 1).await;
    assert_eq!(alerts(), ["ManyAccountsFromIp [2001:db8:0:0::/64] 5 5"]);
    world.acme.heard.lock().unwrap().clear();

    // The right password of a suspended account. The product's step fails, which
    // changes neither the reply nor the alert.
    let suspend = format!(
        "UPDATE auth.users SET status = 'suspended' WHERE id = '{}'",
        robin.id
    );
    exec(pool, suspend).await;
    *world.acme.broken.lock().unwrap() = true;
    for _ in 0..2 {
        let refused = accounts
            .password_sign_in(me(), ROBIN, PASSWORD, false)
            .await;
        assert_eq!(next(&refused), "auth.account_suspended");
        accounts.finish_sending().await;
    }
    *world.acme.broken.lock().unwrap() = false;
    let said = format!("SuspendedAccountPassword [{}] 0 0", robin.id);
    assert_eq!(alerts(), std::slice::from_ref(&said));
    let row = "auth.security_alert_event WHERE alert_type = 'suspended_account_password'";
    assert_eq!(count(pool, row).await, 1);
    let undone = format!("auth.acme_audit WHERE what = 'alert {said}'");
    assert_eq!(count(pool, &undone).await, 0);
    world.acme.heard.lock().unwrap().clear();

    // Requests with no IP, on any public flow, many at once.
    let nowhere = Caller {
        ip: None,
        ..caller()
    };
    let (a, b, c, d) = tokio::join!(
        accounts.password_sign_in(&nowhere, ROBIN, "wrong", false),
        accounts.reset_start(&nowhere, ROBIN, None),
        accounts.email_entry_start(&nowhere, ROBIN, None),
        accounts.contact_confirm_check(&nowhere, robin.id, "123456")
    );
    assert_eq!(next(&a), WRONG);
    assert_eq!((code(&b), code(&c)), ("ok", "ok"));
    assert_eq!(code(&d), "auth.email_totp.invalid_code");
    accounts.finish_sending().await;
    assert_eq!(alerts(), ["NoIpAddress [] 0 0"]);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_password_or_code_is_never_logged_or_printed() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["Always/Always"]).await;
    let phone = Phone::add(&world, robin.id).await;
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
    for typed in ["a wrong bicycle", PASSWORD] {
        let tried = accounts.password_sign_in(me(), ROBIN, typed, false).await;
        printed += &format!("{tried:?}");
    }
    let id = challenge(
        accounts
            .password_sign_in(me(), ROBIN, PASSWORD, false)
            .await,
    );
    let shown = phone.next(&world).await;
    let tried = accounts.second_factor(me(), id, &wrong(&shown)).await;
    printed += &format!("{tried:?}");
    let swap = accounts.second_factor_by_email(me(), id).await.unwrap();
    let sent = mail.code(ROBIN);
    let tried = accounts
        .second_factor(me(), swap.login_state_id, &wrong(&sent))
        .await;
    printed += &format!("{tried:?}{swap:?}");
    let tried = accounts
        .second_factor(me(), swap.login_state_id, &sent)
        .await;
    printed += &format!("{tried:?}");
    accounts.finish_sending().await;
    drop(listening);
    let logged = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    assert!(
        logged.contains("a password sign-in was refused"),
        "{logged}"
    );
    let tokens = done(tried).tokens;
    for text in [&logged, &printed] {
        assert!(!text.contains("bicycle"), "{text}");
        assert!(!text.contains("acme.example"), "{text}");
        assert!(!text.contains(&tokens.refresh_token), "{text}");
        let text = text.replace('.', "a");
        let words: Vec<&str> = text.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        for code in [&shown, &sent, &wrong(&shown), &wrong(&sent)] {
            assert!(!words.contains(&code.as_str()), "{code} in {text}");
        }
    }
    world.done().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn passwords_and_changes_at_once_never_deadlock() {
    let world = World::new().await;
    let codes = CodeSettings {
        guesses_per_ip: 100_000,
        ..CodeSettings::default()
    };
    let passwords = PasswordSettings {
        wrong_before_lockout: 10,
        ..PasswordSettings::default()
    };
    let settings = AccountSettings::new()
        .with_codes(codes)
        .with_passwords(passwords);
    let (accounts, mail) = whole(world.having(settings));
    let robin = member(&world, "robin", &["Always/Always", "limited"]).await;
    let phone = std::sync::Arc::new(Phone::add(&world, robin.id).await);
    let mut workers = Vec::new();
    for worker in 0..6_usize {
        let (accounts, mail, pool) = (accounts.clone(), mail.clone(), world.pool().clone());
        let (account, phone) = (robin.id, phone.clone());
        workers.push(tokio::spawn(async move {
            let mut signed_in = 0;
            for turn in 0..25_usize {
                if worker == 0 {
                    let mut tx = pool.begin().await.unwrap();
                    security_changed(&mut tx, account, SessionEffect::Keep)
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                    let clean = "DELETE FROM auth.rate_limit_counters WHERE ctid IN \
                         (SELECT ctid FROM auth.rate_limit_counters FOR UPDATE SKIP LOCKED)";
                    exec(&pool, clean.into()).await;
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    continue;
                }
                let from = stranger(worker);
                // Not all at once, which would lock the account.
                let typed = if (turn + worker) % 8 == 0 {
                    "wrong"
                } else {
                    PASSWORD
                };
                let refused = |error: FlowError| match error {
                    FlowError::Refused(_) => {}
                    error => panic!("{error}"),
                };
                let id = match accounts.password_sign_in(from, ROBIN, typed, false).await {
                    Ok(SignIn::NeedsSecondFactor(pending)) => pending.login_state_id,
                    Ok(other) => panic!("{other:?}"),
                    Err(error) => {
                        refused(error);
                        continue;
                    }
                };
                let (id, typed) = if turn % 2 == 0 {
                    match accounts.second_factor_by_email(from, id).await {
                        Ok(pending) => (pending.login_state_id, mail.code(ROBIN)),
                        Err(error) => {
                            refused(error);
                            continue;
                        }
                    }
                } else {
                    {
                        exec(
                            &pool,
                            "UPDATE auth.totp_credential SET last_counter = 0".into(),
                        )
                        .await;
                        (id, phone.shows(0))
                    }
                };
                match accounts.second_factor(from, id, &typed).await {
                    Ok(_) => signed_in += 1,
                    Err(error) => refused(error),
                }
            }
            signed_in
        }));
    }
    let mut signed_in = 0;
    for worker in workers {
        signed_in += worker.await.unwrap();
    }
    assert!(signed_in > 5, "{signed_in}");
    world.done().await;
}

/// An app's build from before this step, with the older service on the same tables.
#[cfg(feature = "password")]
mod previous_build {
    use std::sync::Arc;

    use async_trait::async_trait;
    use sqlx::PgPool;
    use underlay_core::{RawUuid, Uuid};

    use super::*;
    use crate::password::{
        FailedLoginAttempt, PasswordAuthError, PasswordAuthRepository, PasswordAuthResult,
        PasswordAuthService, PasswordConfig,
    };
    use crate::ratelimit::InMemoryBackend;
    use crate::{Credential, CredentialMetadata, CredentialType, User, UserStatus};

    struct Previous(PgPool);

    #[async_trait]
    impl PasswordAuthRepository for Previous {
        async fn find_user_by_email(&self, email: &str) -> PasswordAuthResult<Option<User>> {
            let row: Option<(RawUuid, String)> =
                sqlx::query_as("SELECT id, status FROM auth.users WHERE lower(email) = $1")
                    .bind(email)
                    .fetch_optional(&self.0)
                    .await
                    .unwrap();
            Ok(row.map(|(id, status)| User {
                id: id.into(),
                email: email.to_string(),
                display_name: None,
                status: if status == "active" {
                    UserStatus::Active
                } else {
                    UserStatus::Suspended
                },
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            }))
        }

        async fn find_user_by_id(&self, _: Uuid) -> PasswordAuthResult<Option<User>> {
            unreachable!()
        }

        async fn find_password_credential(
            &self,
            user_id: Uuid,
        ) -> PasswordAuthResult<Option<Credential>> {
            let (id, secret_encrypted): (RawUuid, String) = sqlx::query_as(
                "SELECT id, secret_encrypted FROM auth.credential \
                 WHERE user_id = $1 AND type = 'password'",
            )
            .bind(user_id.into_inner())
            .fetch_one(&self.0)
            .await
            .unwrap();
            Ok(Some(Credential {
                id: id.into(),
                user_id,
                credential_type: CredentialType::Password,
                secret_encrypted,
                metadata: CredentialMetadata::Password {
                    algorithm: "argon2id".into(),
                    memory_kb: 8,
                    iterations: 1,
                    parallelism: 1,
                },
                verified: true,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                last_used_at: None,
            }))
        }

        async fn create_password_credential(
            &self,
            _: Uuid,
            _: &str,
        ) -> PasswordAuthResult<Credential> {
            unreachable!()
        }

        async fn update_password_credential(&self, _: Uuid, _: &str) -> PasswordAuthResult<()> {
            unreachable!()
        }

        async fn delete_password_credential(&self, _: Uuid) -> PasswordAuthResult<()> {
            unreachable!()
        }

        async fn record_failed_login(
            &self,
            user_id: Uuid,
            most: u32,
            seconds: u64,
        ) -> PasswordAuthResult<FailedLoginAttempt> {
            let count: i32 = sqlx::query_scalar(
                "UPDATE auth.users SET failed_login_count = failed_login_count + 1, \
                     lockout_until = CASE WHEN failed_login_count + 1 >= $2 \
                         THEN now() + make_interval(secs => $3) END \
                 WHERE id = $1 RETURNING failed_login_count",
            )
            .bind(user_id.into_inner())
            .bind(i32::try_from(most).unwrap())
            .bind(seconds as f64)
            .fetch_one(&self.0)
            .await
            .unwrap();
            Ok(FailedLoginAttempt {
                count: count.unsigned_abs(),
                lockout_remaining_seconds: None,
            })
        }

        async fn reset_failed_logins(&self, user_id: Uuid) -> PasswordAuthResult<()> {
            exec(
                &self.0,
                format!(
                    "UPDATE auth.users SET failed_login_count = 0, lockout_until = NULL \
                     WHERE id = '{user_id}'"
                ),
            )
            .await;
            Ok(())
        }

        async fn get_failed_login_count(&self, _: Uuid) -> PasswordAuthResult<u32> {
            unreachable!()
        }

        async fn get_lockout_remaining_seconds(
            &self,
            user_id: Uuid,
        ) -> PasswordAuthResult<Option<u64>> {
            let left: Option<i64> = sqlx::query_scalar(
                "SELECT EXTRACT(EPOCH FROM lockout_until - now())::bigint FROM auth.users \
                 WHERE id = $1 AND lockout_until > now()",
            )
            .bind(user_id.into_inner())
            .fetch_optional(&self.0)
            .await
            .unwrap();
            Ok(left.map(i64::unsigned_abs))
        }
    }

    #[tokio::test]
    #[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
    async fn passwords_work_in_the_previous_build_and_this_one() {
        let world = World::new().await;
        let (new, mail) = whole(world.accounts.clone());
        let old = PasswordAuthService::new(
            Arc::new(Previous(world.pool().clone())),
            Arc::new(hasher()),
            Arc::new(hasher()),
            Arc::new(InMemoryBackend::new()),
            Some(PasswordConfig::default()),
        );
        let robin = member(&world, "robin", &["learner"]).await;
        let by_new = |typed: &'static str| new.password_sign_in(me(), ROBIN, typed, false);

        // Each accepts what the other left, and they share one count and one lockout.
        done(by_new(PASSWORD).await);
        old.verify_login(ROBIN, PASSWORD).await.unwrap();
        for _ in 0..2 {
            assert_eq!(next(&by_new("wrong").await), WRONG);
            old.verify_login(ROBIN, "wrong").await.unwrap_err();
        }
        assert_eq!(next(&by_new("wrong").await), WRONG);
        let locked = old.verify_login(ROBIN, PASSWORD).await.unwrap_err();
        assert!(
            matches!(locked, PasswordAuthError::AccountLocked { .. }),
            "{locked:?}"
        );
        assert_eq!(next(&by_new(PASSWORD).await), "auth.rate_limited");
        let end = "UPDATE auth.users SET lockout_until = now() - interval '1 second'";
        exec(world.pool(), end.into()).await;
        old.verify_login(ROBIN, "wrong").await.unwrap_err();
        assert_eq!(next(&by_new(PASSWORD).await), "auth.rate_limited");
        exec(world.pool(), end.into()).await;
        old.verify_login(ROBIN, PASSWORD).await.unwrap();
        next_hour(&world).await;
        done(by_new(PASSWORD).await);

        // A hash this build made stronger works there too.
        let old_hash = argon2::Argon2::new(
            argon2::Algorithm::Argon2i,
            argon2::Version::V0x13,
            argon2::Params::new(8, 1, 1, None).unwrap(),
        )
        .hash_password_with_salt(PASSWORD.as_bytes(), b"0123456789abcdef");
        set_hash(&world, robin.id, &old_hash.unwrap().to_string()).await;
        done(by_new(PASSWORD).await);
        new.finish_sending().await;
        assert!(hash_of(&world, robin.id).await.starts_with("$argon2id$"));
        old.verify_login(ROBIN, PASSWORD).await.unwrap();

        // Someone kept out here by a closed window is let in there, which does not look
        // at it. Back here, they need it opened.
        let sam = member(&world, "sam", &["staff"]).await;
        let address = "sam@acme.example";
        let closed = new.password_sign_in(me(), address, PASSWORD, false).await;
        assert_eq!(next(&closed), "auth.mfa_enrolment_closed");
        old.verify_login(address, PASSWORD).await.unwrap();
        world.try_sign_in(&sam, two_step()).await.unwrap_err();
        assert_eq!(
            new.open_factor_setup_for_existing().await.unwrap(),
            [sam.id]
        );
        old.verify_login(address, PASSWORD).await.unwrap();
        let open = new.password_sign_in(me(), address, PASSWORD, false).await;
        let set_up = new
            .second_factor(me(), challenge(open), &mail.code(address))
            .await;
        assert_eq!(next(&set_up), "set up");
        world.done().await;
    }
}
