//! Postgres tests for someone moving their own account to another address. `#[ignore]`d by
//! default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::address_change_tests::
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_core::secret::HmacSecret;
use underlay_core::Uuid;

use super::code_tests::*;
use super::codes::CodeParts;
use super::email_entry_tests::*;
use super::limits::Limits;
use super::password_change_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_race_tests::waiting;
use super::session_tests::*;
use super::*;
use crate::hashing::Argon2Hasher;
use crate::ratelimit::PostgresBackend;
use crate::AuthResult;

const ROBIN: &str = "robin@acme.example";
const TO: &str = "new@acme.example";
const MOVE: &Purpose = &Purpose::EmailChange;
const INVALID: &str = "auth.email_totp.invalid_code";
const NONE_ACTIVE: &str = "auth.email_totp.no_active_code";
const TAKEN: &str = "auth.email_change.address_unavailable";
const PROVE: &str = "auth.mfa_required";

pub(super) async fn updated_at(world: &World, account: Uuid) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT updated_at FROM auth.users WHERE id = $1")
        .bind(account.into_inner())
        .fetch_one(world.pool())
        .await
        .unwrap()
}

pub(super) async fn address_of(world: &World, account: Uuid) -> String {
    sqlx::query_scalar("SELECT email FROM auth.users WHERE id = $1")
        .bind(account.into_inner())
        .fetch_one(world.pool())
        .await
        .unwrap()
}

/// Start a change with a proof by password.
pub(super) async fn start(
    world: &World,
    accounts: &Accounts<Acme>,
    account: Uuid,
    session: Uuid,
    to: &str,
) -> AddressChangeStarted {
    let to_move = action(account, session, MOVE);
    let proof = accounts.prove_by_password(me(), &to_move, PASSWORD).await;
    let seen = updated_at(world, account).await;
    let started = accounts
        .change_email_start(me(), account, session, proof.unwrap().id, seen, to)
        .await;
    accounts.finish_sending().await;
    started.unwrap()
}

async fn open_challenges(world: &World) -> i64 {
    count(
        world.pool(),
        "auth.state WHERE state_type = 'accounts.email_change'",
    )
    .await
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_address_changes_with_a_code_sent_to_the_new_one() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let other = world.sign_in(&robin).await.session;
    let session = world.sign_in(&robin).await.session;
    let started = start(&world, &accounts, robin.id, session, "  NEW@acme.example ").await;
    assert_eq!(address_of(&world, robin.id).await, ROBIN);
    // Things proved before the change, for something else.
    let reset = reset_proof(&accounts, &mail, ROBIN).await;
    let to_set = action(robin.id, session, &Purpose::PasswordChange);
    let password = accounts.prove_by_password(me(), &to_set, PASSWORD).await;
    let password = ChangeWith::Proof(password.unwrap().id);
    // Someone began to sign up with the new address.
    let entry = accounts.email_entry_start(me(), TO, None).await.unwrap();
    accounts.finish_sending().await;

    let typed = mail.code_for(&Purpose::EmailNewAddress).unwrap();
    let finish = |session, id, typed: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .change_email_finish(me(), robin.id, session, id, &typed)
                .await
        }
    };
    let id = started.challenge_id;
    // Another session, and an ID that is not there, are not guesses.
    assert_eq!(code(&finish(other, id, typed.clone()).await), NONE_ACTIVE);
    let missing = finish(session, Uuid::new_v7(), typed.clone()).await;
    assert_eq!(code(&missing), NONE_ACTIVE);
    let guessed = "auth.email_code WHERE purpose = 'email_new_address' AND attempts > 0";
    assert_eq!(count(pool, guessed).await, 0);
    assert_eq!(code(&finish(session, id, wrong(&typed)).await), INVALID);
    assert_eq!(count(pool, guessed).await, 1);

    // The product's step fails, and the code still works.
    *world.acme.broken.lock().unwrap() = true;
    let failed = finish(session, id, typed.clone()).await;
    assert!(
        matches!(failed, Err(FlowError::Unavailable(_))),
        "{failed:?}"
    );
    *world.acme.broken.lock().unwrap() = false;
    assert_eq!(address_of(&world, robin.id).await, ROBIN);

    let before = so_far(&world);
    finish(session, id, typed.clone()).await.unwrap();
    accounts.finish_sending().await;
    assert_eq!(address_of(&world, robin.id).await, TO);
    assert!(verified(&world, robin.id).await);
    assert_eq!(world.version(robin.id).await, 1);
    let mut live = world.live(robin.id).await;
    live.sort_unstable();
    assert_eq!(live, [other, session]);
    let event = format!("EmailChanged {{ old: \"{ROBIN}\", new: \"{TO}\" }}");
    assert_eq!(heard(&world, robin.id, before), [event]);
    assert_eq!(mail.told(ROBIN).await, ["AddressChanged"]);
    assert_eq!(mail.told(TO).await, [] as [&str; 0]);
    assert_eq!(code(&finish(session, id, typed).await), NONE_ACTIVE);

    // What was proved before is out of date.
    let refused = accounts.reset_finish(me(), reset, NEW).await;
    assert_eq!(code(&refused), PROOF);
    let refused = accounts.change_password(me(), robin.id, session, password, NEW);
    assert_eq!(code(&refused.await), PROOF);
    let entry = Sent {
        attempt: entry.attempt_id,
        code: mail.code_for(&Purpose::Entry).unwrap(),
    };
    assert_eq!(
        code(&entry.enter(&accounts).await),
        super::email_entry_tests::INVALID
    );
    // The new address signs in, and the old one does not.
    for (address, expected) in [(TO, "done"), (ROBIN, "auth.wrong_credentials")] {
        let entered = accounts.password_sign_in(me(), address, PASSWORD, false);
        assert_eq!(next(&entered.await), expected);
    }
    world.done().await;
}

/// Which proofs move an account, for everything it can have. The contract's table, said
/// again.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_proof_that_moves_an_account_follows_the_table() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let mut n = 0;
    for second in SECOND_FACTORS {
        for email in ["Never", "WhenNoneEnrolled", "Always"] {
            for bits in 0..8 {
                let [password, authenticator, passkey] = [1, 2, 4].map(|bit| bits & bit != 0);
                n += 1;
                next_hour(&world).await;
                let case = format!("{second:?}/{email} {password} {authenticator} {passkey}");
                let who = member(&world, &format!("p{n}"), &["learner"]).await;
                let session = world.sign_in(&who).await.session;
                let phone = if authenticator {
                    Some(Phone::add(&world, who.id).await)
                } else {
                    None
                };
                let key = if passkey {
                    Some(world.add_method(who.id, "passkey").await)
                } else {
                    None
                };
                if !password {
                    let gone = "DELETE FROM auth.credential WHERE type = 'password' AND user_id";
                    exec(world.pool(), format!("{gone} = '{}'", who.id)).await;
                }
                let enrolled = authenticator || (passkey && second != SecondFactor::WhenEnrolled);
                let role = format!(
                    "UPDATE auth.acme_role SET role = '{second:?}/{email}' WHERE user_id = '{}'",
                    who.id
                );
                exec(world.pool(), role).await;
                if enrolled {
                    let by = if authenticator {
                        AUTHENTICATOR
                    } else {
                        RaiseProof::Passkey {
                            credential: key.unwrap(),
                        }
                    };
                    world.raise(who.id, session, by).await.unwrap();
                }

                let to_move = action(who.id, session, MOVE);
                for by in [
                    Method::Password,
                    Method::EmailCode,
                    Method::Authenticator,
                    Method::RecoveryCode,
                    Method::Passkey,
                ] {
                    let there = match by {
                        Method::Password => password,
                        Method::Passkey => passkey,
                        Method::EmailCode => true,
                        _ => authenticator,
                    };
                    if !there {
                        continue;
                    }
                    let counts = !enrolled
                        || match by {
                            Method::Password => false,
                            Method::EmailCode => email == "Always",
                            _ => true,
                        };
                    let proof = prove(&world, &accounts, &mail, &to_move, by, phone.as_ref()).await;
                    let expected = if counts { "ok" } else { "auth.forbidden" };
                    assert_eq!(code(&proof), expected, "{case} {by:?}");
                    let Ok(proof) = proof else { continue };
                    let to = format!("new{n}@acme.example");
                    let seen = updated_at(&world, who.id).await;
                    let started = accounts
                        .change_email_start(me(), who.id, session, proof, seen, &to)
                        .await;
                    assert_eq!(code(&started), "ok", "{case} {by:?}");
                    accounts.finish_sending().await;
                }
                let to = format!("new{n}@acme.example");
                let id: underlay_core::RawUuid = sqlx::query_scalar(
                    "SELECT id FROM auth.state WHERE user_id = $1 \
                     AND state_type = 'accounts.email_change'",
                )
                .bind(who.id.into_inner())
                .fetch_one(world.pool())
                .await
                .unwrap();
                accounts
                    .change_email_finish(me(), who.id, session, id.into(), &mail.code(&to))
                    .await
                    .unwrap();
                assert_eq!(address_of(&world, who.id).await, to, "{case}");
            }
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_without_everything_it_needs_sends_and_uses_nothing() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["ForAreas/Never"]).await;
    let session = world.sign_in(&robin).await.session;
    let elsewhere = world.sign_in(&robin).await.session;
    let to_move = action(robin.id, session, MOVE);
    let password = Method::Password;
    let proof = prove(&world, &accounts, &mail, &to_move, password, None).await;
    let proof = proof.unwrap();
    let to_change = action(robin.id, session, &Purpose::PasswordChange);
    let another = prove(&world, &accounts, &mail, &to_change, password, None).await;
    let seen = updated_at(&world, robin.id).await;
    let try_it = |session, proof, seen, to: &'static str| {
        accounts.change_email_start(me(), robin.id, session, proof, seen, to)
    };
    let set = |sql: &str| exec(pool, sql.to_string());
    let late = seen - chrono::Duration::microseconds(1);
    for (session, proof, seen, to, expected) in [
        (session, proof, seen, "nobody", "auth.bad_request"),
        (session, Uuid::new_v7(), seen, TO, PROOF),
        (session, another.unwrap(), seen, TO, PROOF),
        (elsewhere, proof, seen, TO, PROOF),
        (session, proof, late, TO, "resource.precondition_failed"),
        (
            session,
            proof,
            seen,
            " Robin@acme.example",
            "auth.email_change.same_address",
        ),
    ] {
        let refused = try_it(session, proof, seen, to).await;
        assert_eq!(code(&refused), expected, "{to}");
    }
    for (change, back, expected) in [
        (
            "UPDATE auth.users SET email_verified_at = NULL",
            "UPDATE auth.users SET email_verified_at = now()",
            "auth.email_not_verified",
        ),
        (
            "UPDATE auth.session SET authenticated_at = now() - interval '16 minutes'",
            "UPDATE auth.session SET authenticated_at = now()",
            "auth.recent_sign_in_required",
        ),
        (
            "UPDATE auth.users SET status = 'suspended'",
            "UPDATE auth.users SET status = 'active'",
            "auth.account_suspended",
        ),
        (
            "UPDATE auth.session SET is_active = FALSE, status = 'revoked'",
            "UPDATE auth.session SET is_active = TRUE, status = 'active'",
            "auth.session_revoked",
        ),
        // The policy of staff lets nobody move their own account.
        (
            "UPDATE auth.acme_role SET role = 'staff'",
            "UPDATE auth.acme_role SET role = 'ForAreas/Never'",
            "auth.email_change.not_allowed",
        ),
    ] {
        set(change).await;
        let refused = try_it(session, proof, seen, TO).await;
        assert_eq!(code(&refused), expected, "{change}");
        set(back).await;
    }
    assert_eq!(mail.len(), 0);
    let sends = "auth.rate_limit_counters WHERE key LIKE '%account_send%'";
    let counted = count(pool, sends).await;
    assert_eq!(counted, 0);
    assert_eq!(open_challenges(&world).await, 0);

    // The code cannot be sent. The reply does not say so, or a taken address would show,
    // and the proof is used up.
    *mail.answer.lock().unwrap() = Err(MailError::NotSent);
    try_it(session, proof, seen, TO).await.unwrap();
    accounts.finish_sending().await;
    *mail.answer.lock().unwrap() = Ok(());
    assert_eq!(code(&try_it(session, proof, seen, TO).await), PROOF);

    // Over the send limit the proof stays good. An earlier change in this hour counts.
    let mut last = start(&world, &accounts, robin.id, session, TO).await;
    for _ in 0..3 {
        last = start(&world, &accounts, robin.id, session, TO).await;
    }
    let proof = prove(&world, &accounts, &mail, &to_move, password, None).await;
    let proof = proof.unwrap();
    let limited = try_it(session, proof, seen, TO).await;
    assert_eq!(code(&limited), "auth.rate_limited");
    assert_eq!(open_challenges(&world).await, 1);
    next_hour(&world).await;

    // A second factor that is there by the finish asks for more.
    let phone = Phone::add(&world, robin.id).await;
    let finish = |typed: String| {
        let accounts = accounts.clone();
        let id = last.challenge_id;
        async move {
            accounts
                .change_email_finish(me(), robin.id, session, id, &typed)
                .await
        }
    };
    let typed = mail.code(TO);
    assert_eq!(code(&finish(typed.clone()).await), PROVE);
    let gone = format!("DELETE FROM auth.credential WHERE id = '{}'", phone.id);
    exec(pool, gone).await;
    set("UPDATE auth.acme_role SET role = 'staff'").await;
    let refused = finish(typed.clone()).await;
    assert_eq!(code(&refused), "auth.email_change.not_allowed");
    set("UPDATE auth.acme_role SET role = 'ForAreas/Never'").await;
    // None of that was a guess, or used the code up.
    finish(typed).await.unwrap();
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_code_works_only_for_the_change_it_was_sent_for() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
    let first = start(&world, &accounts, robin.id, session, "first@acme.example").await;
    let second = start(&world, &accounts, robin.id, session, "second@acme.example").await;
    let finish = |id, typed: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .change_email_finish(me(), robin.id, session, id, &typed)
                .await
        }
    };
    let old = mail.code("first@acme.example");
    let new = mail.code("second@acme.example");
    assert_eq!(
        code(&finish(first.challenge_id, old.clone()).await),
        NONE_ACTIVE
    );
    assert_eq!(
        code(&finish(first.challenge_id, new.clone()).await),
        NONE_ACTIVE
    );
    if old != new {
        assert_eq!(code(&finish(second.challenge_id, old).await), INVALID);
    }

    // Too many guesses, and too late.
    for _ in 0..5 {
        finish(second.challenge_id, wrong(&new)).await.unwrap_err();
    }
    let used_up = finish(second.challenge_id, new).await;
    assert_ne!(code(&used_up), "ok");
    next_hour(&world).await;
    let third = start(&world, &accounts, robin.id, session, TO).await;
    let typed = mail.code(TO);
    for table in ["email_code", "state"] {
        exec(pool, format!("UPDATE auth.{table} SET expires_at = now()")).await;
        let late = finish(third.challenge_id, typed.clone()).await;
        assert_eq!(code(&late), "auth.email_totp.code_expired", "{table}");
    }

    // The same code twice at once.
    let fourth = start(&world, &accounts, robin.id, session, TO).await;
    let typed = mail.code(TO);
    let (a, b) = tokio::join!(
        finish(fourth.challenge_id, typed.clone()),
        finish(fourth.challenge_id, typed),
    );
    let mut said = [code(&a), code(&b)];
    said.sort_unstable();
    assert_eq!(said, [NONE_ACTIVE, "ok"]);
    assert_eq!(world.version(robin.id).await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn only_a_correct_code_tells_that_an_address_is_taken() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let sam = member(&world, "sam", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
    let their_session = world.sign_in(&sam).await.session;
    let finish = |id, typed: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .change_email_finish(me(), robin.id, session, id, &typed)
                .await
        }
    };

    // Taken and free look the same: the replies, what is stored and what is counted.
    let mut seen = Vec::new();
    for to in ["Sam@acme.example", "free@acme.example"] {
        next_hour(&world).await;
        let started = start(&world, &accounts, robin.id, session, to).await;
        let left = started.expires_at - Utc::now();
        assert!((9..=10).contains(&left.num_minutes()) || left.num_seconds() > 590);
        let mut said = Vec::new();
        for guess in 0..6 {
            let guess = finish(started.challenge_id, format!("{guess:06}")).await;
            said.push(match guess {
                Err(FlowError::Refused(refusal)) => format!("{refusal:?}"),
                other => panic!("{other:?}"),
            });
        }
        let counted: Vec<i64> =
            sqlx::query_scalar("SELECT count::bigint FROM auth.rate_limit_counters ORDER BY count")
                .fetch_all(pool)
                .await
                .unwrap();
        let codes = count(pool, "auth.email_code WHERE purpose = 'email_new_address'").await;
        exec(pool, "DELETE FROM auth.email_code".into()).await;
        seen.push((said, counted, codes));
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!(mail.told("sam@acme.example").await, ["AddressTaken"]);
    // It is Sam's, with nothing about who asked. The free address got the only code, and no
    // notice.
    let sams = format!(
        "auth.acme_notice AS n WHERE account = '{}' AND content = '{{\"kind\": \"address_taken\"}}'",
        sam.id
    );
    assert_eq!(count(pool, &sams).await, 1);
    assert_eq!(count(pool, "auth.acme_notice").await, 1);
    assert_eq!(mail.len(), 1);
    mail.code("free@acme.example");

    // Taken after the code went out. A wrong one says nothing about it.
    next_hour(&world).await;
    let started = start(&world, &accounts, robin.id, session, TO).await;
    let typed = mail.code(TO);
    let theirs = start(&world, &accounts, sam.id, their_session, TO).await;
    let their_code = mail.code(TO);
    accounts
        .change_email_finish(
            me(),
            sam.id,
            their_session,
            theirs.challenge_id,
            &their_code,
        )
        .await
        .unwrap();
    let guess = finish(started.challenge_id, wrong(&typed)).await;
    assert_eq!(code(&guess), INVALID);
    let before = so_far(&world);
    let refused = finish(started.challenge_id, typed).await;
    assert_eq!(code(&refused), TAKEN);
    assert_eq!(address_of(&world, robin.id).await, ROBIN);
    assert_eq!(world.version(robin.id).await, 0);
    assert_eq!(heard(&world, robin.id, before), [] as [&str; 0]);

    // The address that is free now can be had.
    let started = start(&world, &accounts, robin.id, session, "sam@acme.example").await;
    let typed = mail.code("sam@acme.example");
    finish(started.challenge_id, typed).await.unwrap();
    world.done().await;
}

/// Mail that takes a while, both to go out and to be saved.
struct SlowMail;

#[async_trait::async_trait]
impl AccountMailer for SlowMail {
    async fn send_code(&self, _: AccountCode) -> Result<(), MailError> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(())
    }

    async fn save_notice(&self, _: &mut PgConnection, _: &AccountNotice) -> AuthResult<()> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(())
    }
}

/// Skipping the hash or the notice, or waiting for the code, for one of the two, would show: each
/// takes far longer than everything else here.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_taken_address_takes_as_long_as_a_free_one() {
    let world = World::new().await;
    let limits = Limits {
        secret: HmacSecret::new([7; 32]),
        counters: PostgresBackend::new(world.pool().clone()),
    };
    let slow = Argon2Hasher::with_params(8_192, 2, 1);
    let parts = CodeParts::new(Arc::new(SlowMail), limits, slow).unwrap();
    let accounts = Accounts {
        codes: Some(Arc::new(parts)),
        ..world.accounts.clone()
    };
    let robin = member(&world, "robin", &["learner"]).await;
    member(&world, "sam", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
    let to_move = action(robin.id, session, MOVE);

    // The quickest start and wrong code of each, by turns.
    let mut quickest = [[Duration::MAX; 2]; 2];
    for _ in 0..4 {
        for (to, quickest) in ["sam@acme.example", TO].iter().zip(&mut quickest) {
            next_hour(&world).await;
            let proof = accounts.prove_by_password(me(), &to_move, PASSWORD).await;
            let seen = updated_at(&world, robin.id).await;
            let proof = proof.unwrap().id;
            let clock = Instant::now();
            let started = accounts
                .change_email_start(me(), robin.id, session, proof, seen, to)
                .await
                .unwrap();
            quickest[0] = clock.elapsed().min(quickest[0]);
            for _ in 0..3 {
                let id = started.challenge_id;
                let clock = Instant::now();
                let guess = accounts
                    .change_email_finish(me(), robin.id, session, id, "not it")
                    .await;
                quickest[1] = clock.elapsed().min(quickest[1]);
                assert_eq!(code(&guess), INVALID);
            }
        }
    }
    let [taken, free] = quickest;
    println!("start and wrong code: taken {taken:?}, free {free:?}");
    for (taken, free) in taken.into_iter().zip(free) {
        let apart = taken.abs_diff(free);
        assert!(apart * 3 < taken.min(free), "{taken:?} {free:?}");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn two_accounts_after_one_address_or_each_others_leave_one_owner() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let sam = member(&world, "sam", &["learner"]).await;
    let mine = world.sign_in(&robin).await.session;
    let theirs = world.sign_in(&sam).await.session;
    let a = start(&world, &accounts, robin.id, mine, TO).await;
    let a_code = mail.code(TO);
    let b = start(&world, &accounts, sam.id, theirs, TO).await;
    let b_code = mail.code(TO);

    // Robin's move is written and waits at the product's step. Sam's waits for the index.
    let gate = super::session_race_tests::hold(pool, "acme_audit").await;
    let (first, second, ()) = tokio::join!(
        accounts.change_email_finish(me(), robin.id, mine, a.challenge_id, &a_code),
        async {
            waiting(pool, 1).await;
            accounts
                .change_email_finish(me(), sam.id, theirs, b.challenge_id, &b_code)
                .await
        },
        async {
            waiting(pool, 2).await;
            gate.commit().await.unwrap();
        }
    );
    first.unwrap();
    assert_eq!(code(&second), TAKEN);
    assert_eq!(address_of(&world, robin.id).await, TO);
    assert_eq!(address_of(&world, sam.id).await, "sam@acme.example");

    // Support swaps two addresses through a third, while the owners' own changes run.
    next_hour(&world).await;
    let a = start(&world, &accounts, robin.id, mine, "x@acme.example").await;
    let a_code = mail.code("x@acme.example");
    let mut tx = pool.begin().await.unwrap();
    lock_accounts(&mut tx, &[robin.id, sam.id]).await.unwrap();
    let finish = accounts.change_email_finish(me(), robin.id, mine, a.challenge_id, &a_code);
    let swap = async {
        waiting(pool, 1).await;
        for (account, to) in [
            (robin.id, "spare@acme.example"),
            (sam.id, TO),
            (robin.id, "sam@acme.example"),
        ] {
            let moved = accounts.change_email(&mut tx, account, to).await.unwrap();
            assert_eq!(moved.new, to);
        }
        tx.commit().await.unwrap();
    };
    let (finished, ()) = tokio::join!(finish, swap);
    assert_eq!(code(&finished), "auth.session_revoked");
    assert_eq!(address_of(&world, robin.id).await, "sam@acme.example");
    assert_eq!(address_of(&world, sam.id).await, TO);
    world.done().await;
}
