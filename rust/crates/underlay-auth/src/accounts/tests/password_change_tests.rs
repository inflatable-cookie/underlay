//! Postgres tests for setting, changing and resetting a password. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::password_change_tests::
//! ```

use chrono::{DateTime, Utc};
use underlay_core::Uuid;

use super::code_tests::*;
use super::email_entry_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_tests::*;
use super::*;

pub(super) const NEW: &str = "seven purple otters";
const NEWER: &str = "quiet harbour lanterns";
const ROBIN: &str = "robin@acme.example";
pub(super) const PROOF: &str = "auth.sensitive_action.proof_invalid";
const STALE: &str = "authenticated_at = now() - interval '16 minutes'";
const CHANGE: &Purpose = &Purpose::PasswordChange;
const SET: &Purpose = &Purpose::PasswordSet;

pub(super) fn action<'a>(account: Uuid, session: Uuid, purpose: &'a Purpose) -> Action<'a> {
    Action {
        account,
        session,
        purpose,
        target: None,
    }
}

/// Earn an action proof. A passkey's is stated, as its own tests check signatures.
pub(super) async fn prove(
    world: &World,
    accounts: &Accounts<Acme>,
    mail: &Mailbox,
    action: &Action<'_>,
    by: Method,
    phone: Option<&Phone>,
) -> Result<Uuid, FlowError> {
    let proof = match by {
        Method::Password => accounts.prove_by_password(me(), action, PASSWORD).await,
        Method::EmailCode => {
            accounts
                .request_code(me(), action.account, action.purpose, action.target)
                .await?;
            let typed = mail.code_for(action.purpose).unwrap();
            accounts.prove_by_code(me(), action, &typed).await
        }
        Method::Authenticator => {
            let typed = phone.unwrap().next(world).await;
            accounts.prove_by_authenticator(me(), action, &typed).await
        }
        Method::RecoveryCode => {
            let typed = &phone.unwrap().recovery[0];
            accounts.prove_by_authenticator(me(), action, typed).await
        }
        Method::Passkey => {
            let version = Some(world.version(action.account).await);
            let credential: underlay_core::RawUuid = sqlx::query_scalar(
                "SELECT id FROM auth.credential WHERE user_id = $1 AND type = 'passkey'",
            )
            .bind(action.account.into_inner())
            .fetch_one(world.pool())
            .await
            .unwrap();
            let stated = StatedProof::Passkey {
                credential: credential.into(),
            };
            let mut tx = world.pool().begin().await.unwrap();
            let proof = accounts.give_proof(&mut tx, action, version, stated).await;
            tx.commit().await.unwrap();
            proof
        }
        Method::Google => panic!("Google proves no action"),
    };
    proof.map(|proof| proof.id)
}

/// A proof from a code that reached the mailbox.
pub(super) async fn reset_proof(accounts: &Accounts<Acme>, mail: &Mailbox, address: &str) -> Uuid {
    let started = accounts.reset_start(me(), address, None).await.unwrap();
    accounts.finish_sending().await;
    let typed = mail.code(address);
    let proof = accounts.reset_verify(me(), started.attempt_id, &typed);
    proof.await.unwrap().id
}

async fn enters(accounts: &Accounts<Acme>, address: &str, text: &str) -> String {
    next(&accounts.password_sign_in(me(), address, text, false).await)
}

/// How many of the account's methods were moved out of use for this reason.
pub(super) async fn moved(world: &World, account: Uuid, reason: &str) -> i64 {
    let rows =
        format!("auth.removed_credential WHERE user_id = '{account}' AND reason = '{reason}'");
    count(world.pool(), &rows).await
}

/// What the product was told about an account since `from`, without the account and request.
pub(super) fn heard(world: &World, account: Uuid, from: usize) -> Vec<String> {
    let start = format!("changed {account} ");
    let heard = world.acme.heard.lock().unwrap();
    let ours = heard[from..]
        .iter()
        .filter_map(|what| what.strip_prefix(&start));
    ours.map(|what| what.trim_end_matches(" req-1").to_string())
        .collect()
}

pub(super) fn so_far(world: &World) -> usize {
    world.acme.heard.lock().unwrap().len()
}

/// Someone with a verified address and no password.
pub(super) async fn passwordless(world: &World, name: &str, roles: &[&str]) -> (Person, Uuid) {
    let who = world.person(name, roles).await;
    let gone = format!("DELETE FROM auth.credential WHERE user_id = '{}'", who.id);
    exec(world.pool(), gone).await;
    verify(world, who.id).await;
    let proofs = SignInProofs::EmailCode {
        code: who.emailed(),
        second: None,
    };
    let session = world.try_sign_in(&who, proofs).await.unwrap().session;
    (who, session)
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_first_password_needs_a_verified_address_and_a_fresh_sign_in_or_proof() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let (robin, session) = passwordless(&world, "robin", &["learner"]).await;
    let set = |text, proof| accounts.set_password(me(), robin.id, session, text, proof);

    exec(
        pool,
        "UPDATE auth.users SET email_verified_at = NULL".into(),
    )
    .await;
    assert_eq!(code(&set(NEW, None).await), "auth.email_not_verified");
    verify(&world, robin.id).await;
    let role = |role: &str| format!("UPDATE auth.acme_role SET role = '{role}'");
    exec(pool, role("nothing")).await;
    assert_eq!(code(&set(NEW, None).await), "auth.forbidden");
    exec(pool, role("learner")).await;
    world.set(session, STALE).await;
    // Someone who may not set one is not told what is wrong with it.
    assert_eq!(code(&set("x", None).await), "auth.recent_sign_in_required");

    let to_set = action(robin.id, session, SET);
    let to_change = action(robin.id, session, CHANGE);
    let by = Method::EmailCode;
    let other = prove(&world, &accounts, &mail, &to_change, by, None).await;
    assert_eq!(code(&set(NEW, other.ok()).await), PROOF);
    let proof = prove(&world, &accounts, &mail, &to_set, by, None)
        .await
        .ok();
    let sent = mail.len();
    let long = "purple otters ".repeat(80);
    for weak in ["", "   ", "short", "password123", "aaaaaaaaaaaaaaa", &long] {
        assert_eq!(
            code(&set(weak, proof).await),
            "auth.password_weak",
            "{weak}"
        );
    }
    // The product's step fails, and nothing is left behind.
    *world.acme.broken.lock().unwrap() = true;
    let failed = set(NEW, proof).await;
    assert!(
        matches!(failed, Err(FlowError::Unavailable(_))),
        "{failed:?}"
    );
    *world.acme.broken.lock().unwrap() = false;
    accounts.finish_sending().await;
    assert_eq!(count(pool, "auth.credential").await, 0);
    assert_eq!(mail.len(), sent);
    assert_eq!(mail.told(ROBIN).await, [] as [&str; 0]);

    let before = so_far(&world);
    let spaced = format!("  {NEW} ");
    set(&spaced, proof).await.unwrap();
    accounts.finish_sending().await;
    // Nothing else changes: the session stays, and so does what was proved.
    assert_eq!(world.live(robin.id).await, [session]);
    assert_eq!(world.version(robin.id).await, 0);
    assert_eq!(heard(&world, robin.id, before), ["MethodAdded(Password)"]);
    assert_eq!(mail.added(ROBIN).await, [Method::Password]);
    assert_eq!(enters(&accounts, ROBIN, NEW).await, "done");
    assert_eq!(code(&set(NEWER, None).await), "auth.password.exists");
    assert_eq!(enters(&accounts, ROBIN, NEW).await, "done");

    // From a fresh sign-in, in place of one that was never finished.
    let (sam, session) = passwordless(&world, "sam", &["learner"]).await;
    world.add_method(sam.id, "password").await;
    let unfinished = "UPDATE auth.credential SET verified = FALSE WHERE secret_encrypted = 'x'";
    exec(pool, unfinished.into()).await;
    accounts
        .set_password(me(), sam.id, session, NEW, None)
        .await
        .unwrap();
    assert_eq!(enters(&accounts, "sam@acme.example", NEW).await, "done");

    // With a second factor, only a session that has proved it.
    let (kim, session) = passwordless(&world, "kim", &["ForAreas/Never"]).await;
    let credential = world.add_method(kim.id, "passkey").await;
    let set = || accounts.set_password(me(), kim.id, session, NEW, None);
    assert_eq!(code(&set().await), "auth.mfa_required");
    let refused = accounts.request_code(me(), kim.id, SET, None).await;
    assert_eq!(code(&refused), "auth.forbidden");
    let key = RaiseProof::Passkey { credential };
    world.raise(kim.id, session, key).await.unwrap();
    set().await.unwrap();

    // Two at once give one password.
    let (alex, session) = passwordless(&world, "alex", &["learner"]).await;
    let (a, b) = tokio::join!(
        accounts.set_password(me(), alex.id, session, NEW, None),
        accounts.set_password(me(), alex.id, session, NEWER, None),
    );
    let mut said = [code(&a), code(&b)];
    said.sort_unstable();
    assert_eq!(said, ["auth.password.exists", "ok"]);
    let kept = if a.is_ok() { NEW } else { NEWER };
    assert_eq!(enters(&accounts, "alex@acme.example", kept).await, "done");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn changing_a_password_takes_the_old_one_or_a_proof_and_ends_every_session() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let other = world.sign_in(&robin).await.session;
    let session = world.sign_in(&robin).await.session;
    // It asks for no fresh sign-in: the old password is enough.
    world.set(session, STALE).await;
    let change = |typed, text| {
        accounts.change_password(
            me(),
            robin.id,
            session,
            ChangeWith::CurrentPassword(typed),
            text,
        )
    };
    for (typed, text, expected) in [
        ("wrong", NEW, "auth.wrong_password"),
        ("", NEW, "auth.wrong_password"),
        (PASSWORD, "password123", "auth.password_weak"),
        // Without the old one, nothing says that this is it.
        ("wrong", PASSWORD, "auth.wrong_password"),
        (PASSWORD, PASSWORD, "auth.password_same_as_current"),
        (
            PASSWORD,
            " a green bicycle ",
            "auth.password_same_as_current",
        ),
    ] {
        assert_eq!(code(&change(typed, text).await), expected, "{typed} {text}");
    }
    *world.acme.broken.lock().unwrap() = true;
    let failed = change(PASSWORD, NEW).await;
    assert!(
        matches!(failed, Err(FlowError::Unavailable(_))),
        "{failed:?}"
    );
    *world.acme.broken.lock().unwrap() = false;
    accounts.finish_sending().await;
    assert_eq!(world.version(robin.id).await, 0);
    assert_eq!(world.live(robin.id).await.len(), 2);
    assert_eq!(moved(&world, robin.id, "replaced").await, 0);
    assert_eq!(mail.told(ROBIN).await, [] as [&str; 0]);

    let before = so_far(&world);
    change(PASSWORD, NEW).await.unwrap();
    accounts.finish_sending().await;
    assert_eq!(world.live(robin.id).await, []);
    assert_eq!(world.version(robin.id).await, 1);
    assert_eq!(moved(&world, robin.id, "replaced").await, 1);
    let events = heard(&world, robin.id, before);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0], "PasswordChanged");
    assert!(events[1].contains("password_changed"), "{events:?}");
    assert!(events[1].contains(&other.to_string()), "{events:?}");
    assert_eq!(mail.told(ROBIN).await, ["PasswordChanged { methods: [] }"]);
    assert_eq!(
        enters(&accounts, ROBIN, PASSWORD).await,
        "auth.wrong_credentials"
    );
    assert_eq!(enters(&accounts, ROBIN, NEW).await, "done");
    assert_eq!(code(&change(NEW, NEWER).await), "auth.session_revoked");

    // With each kind of proof, which a refused password leaves usable.
    for (n, by) in [Method::Password, Method::EmailCode, Method::Passkey]
        .into_iter()
        .enumerate()
    {
        next_hour(&world).await;
        let who = member(&world, &format!("p{n}"), &["learner"]).await;
        world.add_method(who.id, "passkey").await;
        let session = world.sign_in(&who).await.session;
        let change = |proof, text| {
            let with = ChangeWith::Proof(proof);
            accounts.change_password(me(), who.id, session, with, text)
        };
        let to_set = action(who.id, session, SET);
        let wrong = prove(&world, &accounts, &mail, &to_set, by, None).await;
        assert_eq!(code(&change(wrong.unwrap(), NEW).await), PROOF);
        assert_eq!(code(&change(Uuid::new_v7(), "x").await), PROOF);
        let to_change = action(who.id, session, CHANGE);
        let proof = prove(&world, &accounts, &mail, &to_change, by, None).await;
        let proof = proof.unwrap();
        assert_eq!(code(&change(proof, "x").await), "auth.password_weak");
        let same = change(proof, PASSWORD).await;
        assert_eq!(code(&same), "auth.password_same_as_current");
        // It belongs to the session that earned it.
        let second = world.sign_in(&who).await.session;
        let with = ChangeWith::Proof(proof);
        let elsewhere = accounts.change_password(me(), who.id, second, with, NEW);
        assert_eq!(code(&elsewhere.await), PROOF);
        change(proof, NEW).await.unwrap();
        assert_eq!(world.live(who.id).await, [], "{by:?}");
        // Used up, from whatever session is live now.
        set_password(&world, who.id, PASSWORD).await;
        let third = world.sign_in(&who).await.session;
        let again = accounts.change_password(me(), who.id, third, with, NEW);
        assert_eq!(code(&again.await), PROOF);
    }

    // No password to change, and a policy that takes none.
    let (sam, session) = passwordless(&world, "sam", &["learner"]).await;
    let change = || {
        let with = ChangeWith::CurrentPassword(PASSWORD);
        accounts.change_password(me(), sam.id, session, with, NEW)
    };
    assert_eq!(code(&change().await), "auth.wrong_credentials");
    exec(pool, "UPDATE auth.acme_role SET role = 'nothing'".into()).await;
    assert_eq!(code(&change().await), "auth.forbidden");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_basic_session_changes_no_password_once_there_is_a_second_factor() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    for (n, role) in ["ForAreas/Never", "ForAreas/Always"]
        .into_iter()
        .enumerate()
    {
        let who = member(&world, &format!("p{n}"), &[role]).await;
        let phone = Phone::add(&world, who.id).await;
        let session = world.sign_in(&who).await.session;
        let to_change = action(who.id, session, CHANGE);
        let change = |with| accounts.change_password(me(), who.id, session, with, NEW);
        let current = ChangeWith::CurrentPassword(PASSWORD);
        assert_eq!(code(&change(current).await), "auth.mfa_required", "{role}");
        // The password proves nothing here that the second factor should.
        for by in [Method::Password, Method::EmailCode, Method::Authenticator] {
            let proof = prove(&world, &accounts, &mail, &to_change, by, Some(&phone)).await;
            let expected = match by {
                Method::Password => "auth.forbidden",
                Method::EmailCode if role == "ForAreas/Never" => "auth.forbidden",
                _ => "auth.mfa_required",
            };
            assert_eq!(code(&proof), expected, "{role} {by:?}");
        }
        world.raise(who.id, session, AUTHENTICATOR).await.unwrap();
        change(current).await.unwrap();
        // The authenticator is still on.
        accounts.finish_sending().await;
        let told = mail.told(&format!("p{n}@acme.example")).await;
        assert_eq!(told, ["PasswordChanged { methods: [Authenticator] }"]);
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn every_guess_at_a_password_in_a_session_has_one_cap() {
    let world = World::new().await;
    let passwords = PasswordSettings {
        guesses_in_session: 5,
        ..PasswordSettings::default()
    };
    let settings = AccountSettings::new().with_passwords(passwords);
    let (accounts, mail) = whole(world.having(settings));
    let robin = member(&world, "robin", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
    let to_change = action(robin.id, session, CHANGE);
    let email = prove(
        &world,
        &accounts,
        &mail,
        &to_change,
        Method::EmailCode,
        None,
    );
    let with = ChangeWith::Proof(email.await.unwrap());
    let change = |with, text| accounts.change_password(me(), robin.id, session, with, text);
    let prove = |typed| accounts.prove_by_password(me(), &to_change, typed);
    let guess = ChangeWith::CurrentPassword("wrong");
    let limited = "auth.rate_limited";

    assert_eq!(code(&prove("wrong").await), "auth.wrong_password");
    assert_eq!(code(&change(guess, NEW).await), "auth.wrong_password");
    assert_eq!(code(&prove("wrong").await), "auth.wrong_password");
    // A proof does not let someone try passwords without a count.
    let same = "auth.password_same_as_current";
    assert_eq!(code(&change(with, PASSWORD).await), same);
    assert_eq!(code(&change(with, PASSWORD).await), same);
    let current = ChangeWith::CurrentPassword(PASSWORD);
    for late in [change(with, NEW).await, change(current, NEW).await] {
        assert_eq!(code(&late), limited);
    }
    assert_eq!(code(&prove(PASSWORD).await), limited);
    // It is one account's, and signing in has its own.
    let sam = member(&world, "sam", &["learner"]).await;
    let session = world.sign_in(&sam).await.session;
    let change = accounts.change_password(me(), sam.id, session, current, NEW);
    change.await.unwrap();
    assert_eq!(enters(&accounts, ROBIN, PASSWORD).await, "done");
    let lockout = "auth.users WHERE failed_login_count > 0";
    assert_eq!(count(world.pool(), lockout).await, 0);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_reset_gives_no_session_and_leaves_the_second_factor_on() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["WhenEnrolled/Never"]).await;
    world.sign_in(&robin).await;
    let phone = Phone::add(&world, robin.id).await;
    let locked = "UPDATE auth.users SET failed_login_count = 7, \
                  lockout_until = now() + interval '1 hour'";
    exec(pool, locked.into()).await;
    let proof = reset_proof(&accounts, &mail, ROBIN).await;
    let finish = |text| accounts.reset_finish(me(), proof, text);

    let missing = accounts.reset_finish(me(), Uuid::new_v7(), "x").await;
    assert_eq!(code(&missing), PROOF);
    assert_eq!(code(&finish("password123").await), "auth.password_weak");
    *world.acme.broken.lock().unwrap() = true;
    let failed = finish(NEW).await;
    assert!(
        matches!(failed, Err(FlowError::Unavailable(_))),
        "{failed:?}"
    );
    *world.acme.broken.lock().unwrap() = false;
    assert_eq!(world.live(robin.id).await.len(), 1);
    assert_eq!(world.version(robin.id).await, 0);

    let before = so_far(&world);
    let reset = finish(NEW).await.unwrap();
    accounts.finish_sending().await;
    let expected = PasswordReset {
        account: robin.id,
        first_proof: None,
    };
    assert_eq!(reset, expected);
    assert_eq!(world.live(robin.id).await, []);
    assert_eq!(world.version(robin.id).await, 1);
    assert_eq!(moved(&world, robin.id, "replaced").await, 1);
    let events = heard(&world, robin.id, before);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0], "PasswordChanged");
    assert!(events[1].contains("password_reset"), "{events:?}");
    let told = ["PasswordChanged { methods: [Authenticator] }"];
    assert_eq!(mail.told(ROBIN).await, told);
    let clear = "auth.users WHERE failed_login_count = 0 AND lockout_until IS NULL \
                 AND factor_setup_until IS NULL AND status = 'active'";
    assert_eq!(count(pool, clear).await, 1);
    assert_eq!(code(&finish(NEWER).await), PROOF);

    // The second factor is still asked for, and still works.
    let entered = accounts.password_sign_in(me(), ROBIN, NEW, false).await;
    assert_eq!(next(&entered), "[Authenticator]");
    let typed = phone.next(&world).await;
    let id = challenge(entered);
    done(accounts.second_factor(me(), id, &typed).await);

    // Someone with the mailbox learns nothing about the password by resetting to it.
    let proof = reset_proof(&accounts, &mail, ROBIN).await;
    accounts.reset_finish(me(), proof, NEW).await.unwrap();

    // One proof used twice at once.
    next_hour(&world).await;
    let proof = reset_proof(&accounts, &mail, ROBIN).await;
    let (a, b) = tokio::join!(
        accounts.reset_finish(me(), proof, NEW),
        accounts.reset_finish(me(), proof, NEWER),
    );
    let mut said = [code(&a), code(&b)];
    said.sort_unstable();
    assert_eq!(said, [PROOF, "ok"]);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_reset_works_only_for_the_account_rules_and_address_it_was_made_for() {
    let world = World::new().await;
    let pool = world.pool();
    let codes = CodeSettings {
        reset_lifts: vec!["too_many_failures".to_string()],
        ..CodeSettings::default()
    };
    let (accounts, mail) = whole(world.having(AccountSettings::new().with_codes(codes)));
    // Each changes the account in one way once the proof is there.
    for (n, (change, expected)) in [
        ("UPDATE auth.users SET email = 'new-' || email", PROOF),
        (
            "UPDATE auth.users SET security_version = security_version + 1",
            PROOF,
        ),
        (
            "UPDATE auth.users SET status = 'suspended', suspension_reason = 'fraud'",
            PROOF,
        ),
        ("UPDATE auth.users SET status = 'suspended'", PROOF),
        ("UPDATE auth.users SET status = 'deleted'", PROOF),
        ("UPDATE auth.acme_role SET role = 'nothing'", PROOF),
        (
            "UPDATE auth.verification_session SET expires_at = now()",
            PROOF,
        ),
        (
            "UPDATE auth.verification_session SET purpose = 'password_change'",
            PROOF,
        ),
        (
            "UPDATE auth.verification_session SET verified_email = NULL",
            PROOF,
        ),
        (
            "UPDATE auth.users SET status = 'suspended', suspension_reason = 'too_many_failures'",
            "ok",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        next_hour(&world).await;
        let name = format!("p{n}");
        let address = format!("{name}@acme.example");
        let who = world.person(&name, &["learner"]).await;
        set_password(&world, who.id, PASSWORD).await;
        let proof = reset_proof(&accounts, &mail, &address).await;
        exec(pool, change.into()).await;
        let weak = accounts.reset_finish(me(), proof, "x").await;
        let refused = if expected == "ok" {
            "auth.password_weak"
        } else {
            PROOF
        };
        assert_eq!(code(&weak), refused, "{change}");
        let reset = accounts.reset_finish(me(), proof, NEW).await;
        assert_eq!(code(&reset), expected, "{change}");
        assert_eq!(verified(&world, who.id).await, expected == "ok", "{change}");
        if expected == "ok" {
            let active = "auth.users WHERE status = 'active' AND suspension_reason IS NULL \
                          AND security_version > 0";
            assert_eq!(count(pool, active).await, 1);
            assert_eq!(enters(&accounts, &address, NEW).await, "done");
        } else {
            assert_eq!(moved(&world, who.id, "replaced").await, 0, "{change}");
        }
        for table in [
            "session",
            "acme_role",
            "verification_session",
            "credential",
            "email_code",
            "users",
        ] {
            exec(pool, format!("DELETE FROM auth.{table}")).await;
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_reset_that_first_proves_the_address_clears_what_was_there_before() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let mut n = 0;
    for second in SECOND_FACTORS {
        for factor in [None, Some("totp"), Some("passkey")] {
            n += 1;
            next_hour(&world).await;
            let case = format!("{second:?} {factor:?}");
            let address = format!("p{n}@acme.example");
            let who = world
                .person(&format!("p{n}"), &[&format!("{second:?}/Never")])
                .await;
            set_password(&world, who.id, PASSWORD).await;
            world.add_method(who.id, "oauth_google").await;
            if let Some(kind) = factor {
                world.add_method(who.id, kind).await;
            }
            let stays = match factor {
                Some("totp") => vec![Method::Authenticator],
                Some(_) if second != SecondFactor::WhenEnrolled => vec![Method::Passkey],
                _ => vec![],
            };
            let proof = reset_proof(&accounts, &mail, &address).await;
            assert!(!verified(&world, who.id).await);
            let reset = accounts.reset_finish(me(), proof, NEW).await.unwrap();
            let first = reset.first_proof.unwrap();
            assert_eq!(first.kept, stays, "{case}");
            let went = 2 + usize::from(factor.is_some()) - stays.len();
            assert_eq!(first.removed.len(), went, "{case}");
            assert_eq!(
                moved(&world, who.id, "removed").await,
                went as i64,
                "{case}"
            );
            assert!(verified(&world, who.id).await, "{case}");
            assert_eq!(world.live(who.id).await, [], "{case}");
            // The new password, and what stayed.
            let mine = format!("auth.credential WHERE user_id = '{}'", who.id);
            assert_eq!(count(pool, &mine).await, 1 + stays.len() as i64, "{case}");
            accounts.finish_sending().await;
            let told = format!("PasswordChanged {{ methods: {stays:?} }}");
            assert_eq!(mail.told(&address).await.last(), Some(&told), "{case}");
            let window = "auth.users WHERE factor_setup_until IS NOT NULL";
            assert_eq!(count(pool, window).await, 0, "{case}");
        }
    }
    world.done().await;
}

#[cfg(feature = "password-hibp")]
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_breached_password_is_refused_and_so_is_one_nobody_could_check() {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use sha1::{Digest, Sha1};

    use crate::password::{HibpRangeClient, PasswordAuthError, PasswordAuthResult};

    /// The suffix it lists, and what it was asked.
    struct List(Option<String>, Arc<Mutex<Vec<String>>>);

    #[async_trait]
    impl HibpRangeClient for List {
        async fn fetch_range(&self, prefix: &str) -> PasswordAuthResult<String> {
            self.1.lock().unwrap().push(prefix.to_string());
            match &self.0 {
                Some(suffix) => Ok(format!("{suffix}:3\r\n")),
                None => Err(PasswordAuthError::Internal("no answer".into())),
            }
        }
    }

    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let proof = reset_proof(&accounts, &mail, ROBIN).await;
    let hash: String = Sha1::digest(NEW)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let with = |suffix: Option<&str>| Accounts {
        breached: Some(Arc::new(List(suffix.map(String::from), asked.clone()))),
        ..accounts.clone()
    };
    let listed = with(Some(&hash[5..])).reset_finish(me(), proof, NEW).await;
    assert_eq!(code(&listed), "auth.password_compromised");
    assert_eq!(*asked.lock().unwrap(), [&hash[..5]]);
    let down = with(None).reset_finish(me(), proof, NEW).await;
    assert!(matches!(down, Err(FlowError::Unavailable(_))), "{down:?}");
    assert_eq!(world.version(robin.id).await, 0);
    let other = with(Some("0")).reset_finish(me(), proof, NEW).await;
    other.unwrap();

    let real = |at| world.accounts.clone().with_breached_passwords(at, "acme");
    assert!(real("https://pwned.example").is_ok());
    assert!(real("http://pwned.example").is_err());
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_new_password_or_code_is_never_stored_logged_or_printed() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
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

    let mut seen = String::new();
    let to_change = action(robin.id, session, CHANGE);
    for typed in ["a wrong bicycle", PASSWORD] {
        let proved = accounts.prove_by_password(me(), &to_change, typed).await;
        let with = ChangeWith::CurrentPassword(typed);
        let changed = accounts.change_password(me(), robin.id, session, with, "otters");
        seen += &format!("{proved:?} {with:?} {:?}", changed.await);
    }
    // The change of address too.
    let to_move = action(robin.id, session, &Purpose::EmailChange);
    let proof = accounts.prove_by_password(me(), &to_move, PASSWORD).await;
    let updated: DateTime<Utc> = sqlx::query_scalar("SELECT updated_at FROM auth.users")
        .fetch_one(pool)
        .await
        .unwrap();
    let to = "new@acme.example";
    let started = accounts
        .change_email_start(me(), robin.id, session, proof.unwrap().id, updated, to)
        .await;
    seen += &format!("{started:?}");
    let id = started.unwrap().challenge_id;
    accounts.finish_sending().await;
    let typed = mail.code(to);
    for typed in [wrong(&typed), typed] {
        let finished = accounts.change_email_finish(me(), robin.id, session, id, &typed);
        seen += &format!("{:?}", finished.await);
    }
    let proof = reset_proof(&accounts, &mail, to).await;
    let reset = accounts.reset_finish(me(), proof, NEW).await;
    seen += &format!("{reset:?}");
    reset.unwrap();
    accounts.finish_sending().await;
    drop(listening);
    let logged = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("a password was refused inside a session"));
    assert!(logged.contains("an address change was started"));
    assert!(!logged.contains("acme.example"), "{logged}");
    seen += &logged;
    seen += &everything(pool).await;
    for text in ["bicycle", "otters"] {
        assert!(!seen.contains(text), "{text}");
    }
    // The digits after a dot are parts of a second.
    let seen = seen.replace('.', "a");
    let words: Vec<&str> = seen.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    for code in mail.all_codes() {
        assert!(!words.contains(&code.as_str()), "{code}");
    }
    world.done().await;
}
