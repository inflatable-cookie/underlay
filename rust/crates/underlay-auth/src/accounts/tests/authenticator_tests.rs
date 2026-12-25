//! Postgres tests for authenticators. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::authenticator_tests::
//! ```

use std::collections::HashSet;

use underlay_core::Uuid;

use super::code_tests::*;
use super::email_entry_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_race_tests::waiting;
use super::session_tests::*;
use super::*;
use crate::totp::TotpService;
use crate::SecretCipher;

const ROBIN: &str = "robin@acme.example";
const USED: &str = "auth.challenge_invalid";
const WRONG: &str = "auth.2fa_invalid";
const PROVE: &str = "auth.mfa_required";
const PROOF: &str = "auth.sensitive_action.proof_invalid";
const LIMITED: &str = "auth.rate_limited";
const LAST: &str = "auth.last_mfa_factor";
const OFF: &str = "auth.2fa_not_set_up";
const STALE: &str = "authenticated_at = now() - interval '16 minutes'";

fn on(result: Result<AuthenticatorOn, FlowError>) -> AuthenticatorOn {
    result.unwrap()
}

fn unavailable<T>(result: Result<T, FlowError>) -> String {
    match result {
        Err(FlowError::Unavailable(error)) => format!("{error:?}"),
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("it went ahead"),
    }
}

async fn have(world: &World, account: Uuid, kind: &str) -> i64 {
    let rows = format!("auth.credential WHERE user_id = '{account}' AND type = '{kind}'");
    count(world.pool(), &rows).await
}

fn remove(account: Uuid, session: Uuid) -> Action<'static> {
    Action {
        account,
        session,
        purpose: &Purpose::AuthenticatorRemove,
        target: None,
    }
}

async fn open_window(world: &World) {
    let sql = "UPDATE auth.users SET factor_setup_until = now() + interval '1 hour'";
    exec(world.pool(), sql.into()).await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn only_the_session_that_started_a_set_up_finishes_it() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["member"]).await;
    let sam = member(&world, "sam", &["member"]).await;
    let session = world.sign_in(&robin).await.session;
    let other = world.sign_in(&robin).await.session;
    let sams = world.sign_in(&sam).await.session;
    let start = |session| accounts.start_authenticator(me(), robin.id, session, None);
    let finish = |account, session, setup: &AuthenticatorSetup, typed: String| {
        let (accounts, id) = (accounts.clone(), setup.setup_state_id);
        async move {
            accounts
                .finish_authenticator(me(), account, session, id, &typed)
                .await
        }
    };

    // Nothing is on until the first code, and what older code left behind is off too.
    let left = world.add_method(robin.id, "totp").await;
    exec(
        pool,
        format!("UPDATE auth.credential SET verified = FALSE WHERE id = '{left}'"),
    )
    .await;
    let replaced = start(session).await.unwrap();
    let setup = start(session).await.unwrap();
    let theirs = start(other).await.unwrap();
    let minutes = (setup.expires_at - chrono::Utc::now()).num_minutes();
    assert!((14..=15).contains(&minutes), "{minutes}");
    let app = Phone::scan(setup.secret.expose());
    assert!(setup.otpauth_uri.expose().contains(setup.secret.expose()));
    assert!(setup.qr_svg.expose().contains("<svg"));
    assert_eq!(
        world.area(robin.id, session).await,
        "auth.mfa_enrolment_required"
    );

    // Another session of the same person, another person, and a set-up that was replaced.
    let typed = app.shows(0);
    for (account, session) in [(robin.id, other), (sam.id, sams), (robin.id, sams)] {
        let tried = finish(account, session, &setup, typed.clone()).await;
        assert_eq!(code(&tried), USED);
    }
    let old = Phone::scan(replaced.secret.expose()).shows(0);
    assert_eq!(code(&finish(robin.id, session, &replaced, old).await), USED);
    let id = setup.setup_state_id;
    let sam_tries = accounts
        .finish_authenticator(me(), sam.id, session, id, &typed)
        .await;
    assert_eq!(code(&sam_tries), USED);
    // Nor does it finish a sign-in.
    let at_sign_in = accounts
        .finish_authenticator_at_sign_in(me(), id, &typed)
        .await;
    assert_eq!(code(&at_sign_in), USED);
    assert_eq!(code(&accounts.second_factor(me(), id, &typed).await), USED);

    // A wrong first code leaves it, and the sign-in may grow old meanwhile.
    let no = finish(robin.id, session, &setup, wrong(&typed)).await;
    assert_eq!(code(&no), WRONG);
    world.set(session, STALE).await;
    assert_eq!(code(&start(session).await), "auth.recent_sign_in_required");
    let done = on(finish(robin.id, session, &setup, typed.clone()).await);
    accounts.finish_sending().await;
    assert!(matches!(done.added, FactorAdded::Raised(_)));
    assert_eq!(have(&world, robin.id, "totp").await, 1);
    assert_eq!(world.area(robin.id, session).await, "ok");
    assert_eq!(world.area(robin.id, other).await, PROVE);
    assert_eq!(mail.added(ROBIN).await, [Method::Authenticator]);
    let codes: HashSet<&str> = done.recovery_codes.iter().map(SecretCode::expose).collect();
    assert_eq!(codes.len(), 10);

    // It is on, so no other set-up starts or finishes.
    let again = finish(robin.id, session, &setup, app.shows(1)).await;
    assert_eq!(code(&again), USED);
    let typed = Phone::scan(theirs.secret.expose()).shows(0);
    assert_eq!(code(&finish(robin.id, other, &theirs, typed).await), PROVE);
    assert_eq!(code(&start(session).await), USED);

    // The first code is used up, and the next one works.
    let raise = |typed: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .raise_by_authenticator(me(), robin.id, other, &typed)
                .await
        }
    };
    assert_eq!(code(&raise(app.shows(0)).await), WRONG);
    assert_eq!(code(&raise(app.shows(1)).await), "ok");
    let kept = format!("auth.removed_credential WHERE credential_id = '{left}' AND NOT verified");
    assert_eq!(count(pool, &kept).await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_set_up_checks_the_account_again_before_it_finishes() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    for (n, (role, change, expected)) in [
        ("officer", "window", "auth.mfa_enrolment_closed"),
        ("member", "address", "auth.email_not_verified"),
        ("member", "version", USED),
        ("member", "signed out", "auth.session_revoked"),
        ("member", "suspended", "auth.account_suspended"),
        ("member", "expired", USED),
        // A thief started it with a password, and the owner added a passkey since.
        ("member", "passkey", PROVE),
        // Google cannot carry a second factor.
        ("learner", "only google", "auth.sign_in_method.last_method"),
    ]
    .into_iter()
    .enumerate()
    {
        let who = member(&world, &format!("p{n}"), &[role]).await;
        open_window(&world).await;
        let session = world.sign_in(&who).await.session;
        let setup = accounts.start_authenticator(me(), who.id, session, None);
        let setup = setup.await.unwrap();
        let user = |set: &str| format!("UPDATE auth.users SET {set} WHERE id = '{}'", who.id);
        match change {
            "window" => exec(pool, user("factor_setup_until = now()")).await,
            "address" => exec(pool, user("email_verified_at = NULL")).await,
            "suspended" => exec(pool, user("status = 'suspended'")).await,
            "version" => {
                let mut tx = pool.begin().await.unwrap();
                let keep = SessionEffect::Keep;
                security_changed(&mut tx, who.id, keep).await.unwrap();
                tx.commit().await.unwrap();
            }
            "signed out" => world.set(session, "is_active = FALSE").await,
            "expired" => exec(pool, "UPDATE auth.state SET expires_at = now()".into()).await,
            "passkey" => drop(world.add_method(who.id, "passkey").await),
            _ => {
                world.add_method(who.id, "oauth_google").await;
                exec(
                    pool,
                    format!(
                        "DELETE FROM auth.credential WHERE user_id = '{}' AND type = 'password'",
                        who.id
                    ),
                )
                .await;
                exec(
                    pool,
                    format!(
                        "UPDATE auth.acme_role SET role = 'googler' WHERE user_id = '{}'",
                        who.id
                    ),
                )
                .await;
            }
        }
        let typed = Phone::scan(setup.secret.expose()).shows(0);
        let done = accounts
            .finish_authenticator(me(), who.id, session, setup.setup_state_id, &typed)
            .await;
        assert_eq!(code(&done), expected, "{change}");
        assert_eq!(have(&world, who.id, "totp").await, 0, "{change}");
        if change == "only google" {
            let start = accounts.start_authenticator(me(), who.id, session, None);
            assert_eq!(code(&start.await), expected);
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_stale_session_starts_a_set_up_only_with_a_proof() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
    world.set(session, STALE).await;
    let start = |proof| accounts.start_authenticator(me(), robin.id, session, proof);
    assert_eq!(code(&start(None).await), "auth.recent_sign_in_required");

    let purpose = Purpose::AuthenticatorAdd;
    let sent = accounts.request_code(me(), robin.id, &purpose, None).await;
    sent.unwrap();
    let action = Action {
        purpose: &purpose,
        ..remove(robin.id, session)
    };
    let typed = mail.code(ROBIN);
    let proof = accounts.prove_by_code(me(), &action, &typed).await;
    let proof = proof.unwrap().id;
    let setup = start(Some(proof)).await.unwrap();
    // It was spent at the start, and the set-up carries on from there.
    assert_eq!(code(&start(Some(proof)).await), PROOF);
    let typed = Phone::scan(setup.secret.expose()).shows(0);
    let done = accounts
        .finish_authenticator(me(), robin.id, session, setup.setup_state_id, &typed)
        .await;
    assert_eq!(code(&done), "ok");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_first_authenticator_finishes_a_sign_in() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["staff"]).await;
    open_window(&world).await;
    let pending = accounts
        .password_sign_in(me(), ROBIN, PASSWORD, false)
        .await;
    let typed = mail.code(ROBIN);
    let waits = accounts
        .second_factor(me(), challenge(pending), &typed)
        .await;
    let Ok(SignIn::NeedsFactorSetup(waits)) = waits else {
        panic!("{waits:?}");
    };
    let id = waits.setup_state_id;
    let start = |from| accounts.start_authenticator_at_sign_in(from, id);
    let finish = |from, typed: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .finish_authenticator_at_sign_in(from, id, &typed)
                .await
        }
    };

    // There is no secret to have a code of yet.
    assert_eq!(code(&finish(me(), "000000".into()).await), USED);
    assert_eq!(code(&start(stranger(1)).await), USED);
    let first = start(me()).await.unwrap();
    let setup = start(me()).await.unwrap();
    assert_eq!(setup.setup_state_id, id);
    // Asking again gives no more time and no more tries.
    assert_eq!(first.expires_at, setup.expires_at);
    let app = Phone::scan(setup.secret.expose());
    let old = Phone::scan(first.secret.expose()).shows(0);
    assert_eq!(code(&finish(me(), old).await), WRONG);
    assert_eq!(code(&finish(stranger(1), app.shows(0)).await), USED);

    // The window closes while it waits. That was a try too.
    exec(
        pool,
        "UPDATE auth.users SET factor_setup_until = now()".into(),
    )
    .await;
    let closed = finish(me(), app.shows(0)).await;
    assert_eq!(code(&closed), "auth.mfa_enrolment_closed");
    open_window(&world).await;
    assert_eq!(world.live(robin.id).await, []);

    // Two at once: one is signed in.
    let (a, b) = tokio::join!(finish(me(), app.shows(0)), finish(me(), app.shows(0)));
    let mut said = [code(&a), code(&b)];
    said.sort_unstable();
    assert_eq!(said, [USED, "ok"]);
    let done = on([a, b].into_iter().find(Result::is_ok).unwrap());
    let FactorAdded::SignedIn(signed_in) = done.added else {
        panic!("{done:?}");
    };
    accounts.finish_sending().await;
    assert_eq!(signed_in.methods, [Method::Password, Method::Authenticator]);
    assert_eq!(world.live(robin.id).await, [signed_in.session]);
    assert_eq!(world.area(robin.id, signed_in.session).await, "ok");
    assert_eq!(have(&world, robin.id, "totp").await, 1);
    assert_eq!(mail.added(ROBIN).await, [Method::Authenticator]);
    let open = "auth.users WHERE factor_setup_until > clock_timestamp()";
    assert_eq!(count(pool, open).await, 0);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_try_at_a_set_up_counts_and_two_at_once_give_one() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["member"]).await;
    let session = world.sign_in(&robin).await.session;
    let begin = || async {
        let setup = accounts.start_authenticator(me(), robin.id, session, None);
        let setup = setup.await.unwrap();
        (
            setup.setup_state_id,
            Phone::scan(setup.secret.expose()).shows(0),
        )
    };
    let finish = |id, typed: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .finish_authenticator(me(), robin.id, session, id, &typed)
                .await
        }
    };
    let (id, right) = begin().await;

    // Storage fails after the code was found right. Nothing is left, and the try counts.
    let rename = |from: &str, to: &str| format!("ALTER TABLE auth.{from} RENAME TO {to}");
    exec(pool, rename("totp_credential", "gone")).await;
    for _ in 0..2 {
        unavailable(finish(id, right.clone()).await);
    }
    exec(pool, rename("gone", "totp_credential")).await;
    *world.acme.broken.lock().unwrap() = true;
    unavailable(finish(id, right.clone()).await);
    *world.acme.broken.lock().unwrap() = false;
    assert_eq!(have(&world, robin.id, "totp").await, 0);
    assert_eq!(mail.added(ROBIN).await, []);
    for _ in 0..2 {
        assert_eq!(code(&finish(id, wrong(&right)).await), WRONG);
    }
    assert_eq!(code(&finish(id, right).await), LIMITED);

    let (id, right) = begin().await;
    let (a, b) = tokio::join!(finish(id, right.clone()), finish(id, right));
    let mut said = [code(&a), code(&b)];
    said.sort_unstable();
    assert_eq!(said, [USED, "ok"]);
    assert_eq!(have(&world, robin.id, "totp").await, 1);
    assert_eq!(count(pool, "auth.totp_credential").await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn turning_it_off_leaves_nobody_as_if_they_still_had_it() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    // What else is on the account, whether it may go, and what the session it went in
    // opens afterwards.
    for (n, (role, passkey, password, expected, area)) in [
        ("WhenEnrolled/Never", false, true, "ok", None),
        (
            "ForAreas/Never",
            false,
            true,
            "ok",
            Some("auth.mfa_enrolment_required"),
        ),
        ("ForAreas/Never", true, true, "ok", Some("ok")),
        ("officer", false, true, LAST, None),
        ("officer", true, true, "ok", Some("ok")),
        ("staff", false, true, LAST, None),
        ("staff", true, true, "ok", Some("ok")),
        (
            "Always/Always",
            false,
            true,
            "ok",
            Some("auth.mfa_enrolment_required"),
        ),
        (
            "Always/WhenNoneEnrolled",
            false,
            true,
            "ok",
            Some("auth.mfa_enrolment_required"),
        ),
        // An emailed code alone is not two proofs.
        ("Always/Always", false, false, LAST, None),
    ]
    .into_iter()
    .enumerate()
    {
        next_hour(&world).await;
        let case = format!("{role} {passkey} {password}");
        let name = format!("p{n}");
        let address = format!("{name}@acme.example");
        let who = member(&world, &name, &[role]).await;
        let phone = Phone::add(&world, who.id).await;
        if passkey {
            world.add_method(who.id, "passkey").await;
        }
        let here = world.sign_in_two(&who).await.session;
        let there = world.sign_in_two(&who).await.session;
        if !password {
            let sql = "DELETE FROM auth.credential WHERE type = 'password' AND user_id = ";
            exec(pool, format!("{sql}'{}'", who.id)).await;
        }
        let action = remove(who.id, here);
        let typed = phone.next(&world).await;
        let proof = accounts.prove_by_authenticator(me(), &action, &typed).await;
        let proof = proof.unwrap().id;
        let version = world.version(who.id).await;
        // The proof belongs to one session.
        let elsewhere = accounts.remove_authenticator(me(), who.id, there, proof);
        assert_eq!(code(&elsewhere.await), PROOF, "{case}");
        let off = || accounts.remove_authenticator(me(), who.id, here, proof);
        // The product's step fails, and everything stays.
        *world.acme.broken.lock().unwrap() = expected == "ok";
        if expected == "ok" {
            unavailable(off().await);
        }
        *world.acme.broken.lock().unwrap() = false;
        assert_eq!(world.area(who.id, there).await, "ok", "{case}");

        let done = off().await;
        accounts.finish_sending().await;
        assert_eq!(code(&done), expected, "{case}");
        let open = format!("auth.verification_session WHERE id = '{proof}' AND used_at IS NULL");
        if expected != "ok" {
            assert_eq!(count(pool, &open).await, 1, "{case}");
            assert_eq!(have(&world, who.id, "totp").await, 1, "{case}");
            assert_eq!(mail.warned(&address).await, [""; 0], "{case}");
            continue;
        }
        assert_eq!(count(pool, &open).await, 0, "{case}");
        assert_eq!(have(&world, who.id, "totp").await, 0, "{case}");
        assert_eq!(count(pool, "auth.totp_credential AS t WHERE NOT EXISTS (SELECT 1 FROM auth.credential AS c WHERE c.id = t.credential_id)").await, 0);
        assert_eq!(world.version(who.id).await, version + 1, "{case}");
        assert_eq!(
            mail.warned(&address).await,
            ["removed Authenticator"],
            "{case}"
        );
        assert!(world
            .acme
            .heard
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .contains("MethodRemoved(Authenticator)"));
        // Both sessions stay. The other is basic and no longer fresh.
        assert_eq!(world.live(who.id).await.len(), 2, "{case}");
        let basic = if passkey {
            PROVE
        } else {
            "auth.mfa_enrolment_required"
        };
        assert_eq!(world.area(who.id, there).await, basic, "{case}");
        assert!(world.row(there).await["authenticated_at"]
            .as_str()
            .unwrap()
            .starts_with("1970"));
        if let Some(area) = area {
            assert_eq!(world.area(who.id, here).await, area, "{case}");
        }
        // Again changes nothing, whatever the proof.
        assert_eq!(code(&off().await), "ok");
        // Kept whole as evidence, and only once.
        let moved = format!(
            "auth.removed_credential WHERE user_id = '{}' AND verified AND reason = 'removed' \
             AND backup_code_hashes IS NOT NULL",
            who.id
        );
        assert_eq!(count(pool, &moved).await, 1, "{case}");
        assert_eq!(world.version(who.id).await, version + 1, "{case}");
        assert_eq!(mail.warned(&address).await.len(), 1, "{case}");
        let gone = accounts.raise_by_authenticator(me(), who.id, here, &typed);
        assert_eq!(code(&gone.await), OFF);
        let gone = accounts.prove_by_authenticator(me(), &action, &typed);
        assert_eq!(code(&gone.await), OFF);
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_passkey_the_policy_no_longer_allows_keeps_no_session_raised() {
    let world = World::new().await;
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["keyless"]).await;
    let phone = Phone::add(&world, robin.id).await;
    world.add_method(robin.id, "passkey").await;
    let session = world.sign_in_two(&robin).await.session;
    assert_eq!(world.area(robin.id, session).await, "ok");

    let typed = phone.next(&world).await;
    let action = remove(robin.id, session);
    let proof = accounts.prove_by_authenticator(me(), &action, &typed).await;
    let proof = proof.unwrap().id;
    let off = accounts.remove_authenticator(me(), robin.id, session, proof);
    assert_eq!(code(&off.await), "ok");
    assert_eq!(world.area(robin.id, session).await, PROVE);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn turning_it_off_needs_a_proof_that_counts_and_works_once() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["ForAreas/Never"]).await;
    let phone = Phone::add(&world, robin.id).await;
    let basic = world.sign_in(&robin).await.session;
    let raised = world.sign_in_two(&robin).await.session;
    let off = |session, proof| accounts.remove_authenticator(me(), robin.id, session, proof);

    assert_eq!(code(&off(raised, Uuid::new_v7()).await), PROOF);
    // A basic session has to be raised first, even with a right code. That uses nothing.
    let typed = phone.next(&world).await;
    let action = remove(robin.id, basic);
    let proved = accounts.prove_by_authenticator(me(), &action, &typed);
    assert_eq!(code(&proved.await), PROVE);
    // An emailed code does not count, and neither does a proof for another purpose.
    let sent = accounts.request_code(me(), robin.id, &Purpose::AuthenticatorRemove, None);
    assert_eq!(code(&sent.await), "auth.forbidden");
    let add = Action {
        purpose: &Purpose::AuthenticatorAdd,
        ..remove(robin.id, raised)
    };
    let proof = accounts.prove_by_authenticator(me(), &add, &typed).await;
    assert_eq!(code(&off(raised, proof.unwrap().id).await), PROOF);

    // A session refreshes while the authenticator goes, and two requests remove it.
    let there = world.sign_in_two(&robin).await;
    let typed = phone.next(&world).await;
    let proof = accounts
        .prove_by_authenticator(me(), &remove(robin.id, raised), &typed)
        .await
        .unwrap()
        .id;
    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM auth.session WHERE id = $1 FOR UPDATE")
        .bind(there.session.into_inner())
        .execute(&mut *held)
        .await
        .unwrap();
    let (a, b, refreshed, ()) = tokio::join!(
        off(raised, proof),
        off(raised, proof),
        accounts.refresh(me(), &there.tokens.refresh_token),
        async {
            waiting(pool, 3).await;
            held.commit().await.unwrap();
        }
    );
    assert_eq!([code(&a), code(&b), code(&refreshed)], ["ok"; 3]);
    assert_eq!(have(&world, robin.id, "totp").await, 0);
    assert_eq!(
        world.area(robin.id, there.session).await,
        "auth.mfa_enrolment_required"
    );
    let removed = "auth.acme_audit WHERE what LIKE '%MethodRemoved%'";
    assert_eq!(count(pool, removed).await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_code_raises_one_session_and_works_once_everywhere() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["officer"]).await;
    let sam = member(&world, "sam", &["officer"]).await;
    let first = world.sign_in(&robin).await;
    let session = first.session;
    let other = world.sign_in(&robin).await.session;
    let sams = world.sign_in(&sam).await.session;
    let raise = |session, typed: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .raise_by_authenticator(me(), robin.id, session, &typed)
                .await
        }
    };
    assert_eq!(code(&raise(session, "000000".into()).await), OFF);
    let phone = Phone::add(&world, robin.id).await;
    assert_eq!(
        code(&raise(sams, phone.shows(0)).await),
        "auth.session_revoked"
    );
    // None of those was counted as a guess.
    assert_eq!(count(pool, "auth.rate_limit_counters").await, 0);

    let raised = raise(session, phone.shows(0)).await.unwrap();
    assert_ne!(raised.tokens.refresh_token, first.tokens.refresh_token);
    assert_eq!(world.area(robin.id, session).await, "ok");
    assert_eq!(world.area(robin.id, other).await, PROVE);
    assert_eq!(code(&raise(other, phone.shows(0)).await), WRONG);

    // The same code, or recovery code, for two things at once.
    let action = remove(robin.id, session);
    let recovery = phone.recovery[0].clone();
    for (n, typed) in [phone.next(&world).await, recovery.clone()]
        .into_iter()
        .enumerate()
    {
        let (a, b) = tokio::join!(
            raise(other, typed.clone()),
            accounts.prove_by_authenticator(me(), &action, &typed)
        );
        let mut said = [code(&a), code(&b)];
        said.sort_unstable();
        assert_eq!(said, [WRONG, "ok"], "{n}");
    }
    assert_eq!(code(&raise(other, recovery).await), WRONG);
    accounts.finish_sending().await;
    assert_eq!(mail.warned(ROBIN).await, ["2 left"]);

    // One hourly cap, whatever asks. It counts when storage fails, and gives the code back.
    next_hour(&world).await;
    let rename = |from: &str, to: &str| format!("ALTER TABLE auth.{from} RENAME TO {to}");
    let recovery = phone.recovery[1].clone();
    *world.acme.broken.lock().unwrap() = true;
    unavailable(raise(other, recovery.clone()).await);
    *world.acme.broken.lock().unwrap() = false;
    exec(pool, rename("verification_session", "gone")).await;
    unavailable(
        accounts
            .prove_by_authenticator(me(), &action, &recovery)
            .await,
    );
    exec(pool, rename("gone", "verification_session")).await;
    for n in 0..7 {
        let refused = if n % 2 == 0 {
            code(&raise(other, "AAAA".into()).await)
        } else {
            code(&accounts.prove_by_authenticator(me(), &action, "AAAA").await)
        };
        assert_eq!(refused, WRONG);
    }
    assert_eq!(code(&raise(other, recovery.clone()).await), "ok");
    let proved = accounts.prove_by_authenticator(me(), &action, &recovery);
    assert_eq!(code(&proved.await), LIMITED);
    let pending = accounts.password_sign_in(me(), ROBIN, PASSWORD, true).await;
    let last = phone.recovery[2].clone();
    let step = accounts
        .second_factor(me(), challenge(pending), &last)
        .await;
    assert_eq!(code(&step), LIMITED);
    accounts.finish_sending().await;
    assert_eq!(mail.warned(ROBIN).await, ["2 left", "1 left"]);

    // If nothing can be counted, nothing is checked.
    next_hour(&world).await;
    exec(pool, rename("rate_limit_counters", "gone")).await;
    unavailable(raise(other, last.clone()).await);
    exec(pool, rename("gone", "rate_limit_counters")).await;
    assert_eq!(code(&raise(other, last).await), "ok");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_emailed_code_raises_only_where_the_policy_accepts_it() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    for (n, (role, phone, password, expected)) in [
        ("ForAreas/Never", false, true, "auth.forbidden"),
        ("ForAreas/WhenNoneEnrolled", false, true, "ok"),
        ("ForAreas/WhenNoneEnrolled", true, true, "auth.forbidden"),
        ("ForAreas/Always", true, true, "ok"),
        ("ForAreas/Always", false, false, "auth.forbidden"),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("p{n}");
        let who = member(&world, &name, &[role]).await;
        if phone {
            Phone::add(&world, who.id).await;
        }
        let proofs = if password {
            super::session_tests::password()
        } else {
            SignInProofs::EmailCode {
                code: who.emailed(),
                second: None,
            }
        };
        let session = world.try_sign_in(&who, proofs).await.unwrap().session;
        let start = accounts.raise_by_email_start(me(), who.id, session).await;
        assert_eq!(code(&start), expected, "{role} {phone} {password}");
        let finish = |session, typed: String| {
            let accounts = accounts.clone();
            async move {
                accounts
                    .raise_by_email_finish(me(), who.id, session, &typed)
                    .await
            }
        };
        if expected != "ok" {
            let tried = finish(session, "000000".into()).await;
            assert_eq!(code(&tried), "auth.forbidden");
            continue;
        }
        let typed = mail.code(&format!("{name}@acme.example"));
        // It is for this session, and not a sign-in's.
        let other = world.sign_in(&who).await.session;
        assert_eq!(code(&finish(other, typed.clone()).await), WRONG);
        let sign_in = accounts.check_code(me(), who.id, &Purpose::Login, &typed);
        assert_eq!(code(&sign_in.await), WRONG);
        assert_eq!(code(&finish(session, wrong(&typed)).await), WRONG);
        assert_eq!(code(&finish(session, typed.clone()).await), "ok");
        assert_eq!(code(&finish(session, typed).await), WRONG);
        assert_eq!(world.area(who.id, session).await, "ok");
        assert_ne!(world.area(who.id, other).await, "ok");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn someone_who_lost_the_phone_comes_back_with_a_recovery_code() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    for (name, role) in [("robin", "WhenEnrolled/Never"), ("sam", "staff")] {
        let address = format!("{name}@acme.example");
        let who = member(&world, name, &[role]).await;
        let phone = Phone::add(&world, who.id).await;
        let sign_in = |typed: String| {
            let (accounts, address) = (accounts.clone(), address.clone());
            async move {
                let pending = accounts
                    .password_sign_in(me(), &address, PASSWORD, false)
                    .await;
                let id = challenge(pending);
                accounts.second_factor(me(), id, &typed).await
            }
        };
        let [one, two, three] = [0, 1, 2].map(|n| phone.recovery[n].clone());
        let session = done(sign_in(one).await).session;
        let action = remove(who.id, session);
        let proof = accounts.prove_by_authenticator(me(), &action, &two).await;
        let proof = proof.unwrap().id;
        let off = accounts.remove_authenticator(me(), who.id, session, proof);
        let off = code(&off.await);
        accounts.finish_sending().await;
        let warned = mail.warned(&address).await;
        assert_eq!(warned[..2], ["2 left", "1 left"]);

        let start = || accounts.start_authenticator(me(), who.id, session, None);
        if name == "sam" {
            // Staff add a passkey first, or ask support.
            assert_eq!(off, LAST);
            assert_eq!(code(&start().await), USED);
            continue;
        }
        assert_eq!(off, "ok");
        // Straight on to the new phone.
        let setup = start().await.unwrap();
        let app = Phone::scan(setup.secret.expose());
        let id = setup.setup_state_id;
        let done = accounts
            .finish_authenticator(me(), who.id, session, id, &app.shows(0))
            .await;
        let new = on(done).recovery_codes[0].expose().to_string();
        // Nothing from the old one works, and email entry takes the new codes.
        for old in [three, phone.shows(1)] {
            assert_eq!(next(&sign_in(old).await), WRONG);
        }
        let sent = send(&world, &accounts, &mail, &address).await;
        let entered = sent
            .enter_with(&accounts, Some(&new), &Answers::default())
            .await;
        assert_eq!(code(&entered), "ok");
        accounts.finish_sending().await;
        assert_eq!(
            mail.warned(&address).await[2..],
            ["removed Authenticator", "9 left"]
        );
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_secret_is_never_stored_logged_or_printed_in_the_clear() {
    let world = World::new().await;
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["member"]).await;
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

    let setup = accounts.start_authenticator(me(), robin.id, session, None);
    let setup = setup.await.unwrap();
    let secret = setup.secret.expose().to_string();
    let mut seen = everything(world.pool()).await + &format!("{setup:?}");
    assert!(seen.contains("enc:v1:"));
    let app = Phone::scan(&secret);
    let finish = |typed: String| {
        let (accounts, id) = (accounts.clone(), setup.setup_state_id);
        async move {
            accounts
                .finish_authenticator(me(), robin.id, session, id, &typed)
                .await
        }
    };
    seen += &format!("{:?}", finish(wrong(&app.shows(0))).await);
    let done = on(finish(app.shows(0)).await);
    seen += &format!("{done:?}");
    let recovery: Vec<String> = done
        .recovery_codes
        .iter()
        .map(|code| code.expose().to_string())
        .collect();
    let raised = accounts
        .raise_by_authenticator(me(), robin.id, session, &recovery[0])
        .await;
    seen += &format!("{raised:?}");
    let again = accounts
        .raise_by_authenticator(me(), robin.id, session, &recovery[0])
        .await;
    seen += &format!("{again:?}");
    accounts.finish_sending().await;
    drop(listening);
    seen += &everything(world.pool()).await;
    let logged = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("authenticator_code_wrong"), "{logged}");
    seen += &logged;
    for hidden in recovery.iter().chain([&secret]) {
        assert!(!seen.contains(hidden.as_str()));
        assert!(!seen.contains(&hidden.replace('-', "")));
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn stored_secrets_are_encrypted_once_and_only_with_the_right_key() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    let mut people = Vec::new();
    for n in 0..4 {
        let who = member(&world, &format!("p{n}"), &["member"]).await;
        let phone = Phone::add(&world, who.id).await;
        people.push((who.id, phone, world.sign_in(&who).await.session));
    }
    let store = |id: Uuid, text: String| {
        exec(
            pool,
            format!("UPDATE auth.credential SET secret_encrypted = '{text}' WHERE id = '{id}'"),
        )
    };
    let stored = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT secret_encrypted FROM auth.credential WHERE type = 'totp' ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    };
    // The first is encrypted already. The rest are not, in both forms older code used.
    store(people[1].1.id, people[1].1.base32()).await;
    store(people[2].1.id, format!("plain:{}", people[2].1.base32())).await;
    store(people[3].1.id, people[3].1.base32()).await;
    let before = stored().await;
    let raise = |n: usize| {
        let (account, phone, session) = &people[n];
        let (accounts, typed) = (accounts.clone(), phone.shows(0));
        async move {
            accounts
                .raise_by_authenticator(me(), *account, *session, &typed)
                .await
        }
    };
    for n in 1..4 {
        unavailable(raise(n).await);
    }

    // No key, a wrong key, and something that is no secret at all. Nothing is touched, and
    // the error names the row but not what is in it.
    unavailable(world.accounts.encrypt_authenticator_secrets().await);
    let start = world
        .accounts
        .start_authenticator(me(), people[0].0, people[0].2, None);
    assert_eq!(code(&start.await), PROVE);
    let other = SecretCipher::from_key_string("KEY", &SecretCipher::generate_key()).unwrap();
    let wrong_key = accounts
        .clone()
        .with_authenticator(TotpService::new(None), other.with_plain_migration(true));
    let said = unavailable(wrong_key.encrypt_authenticator_secrets().await);
    assert!(said.contains("this key does not open"), "{said}");
    assert!(said.contains(&people[0].1.id.to_string()), "{said}");
    unavailable(
        wrong_key
            .raise_by_authenticator(me(), people[0].0, people[0].2, &people[0].1.shows(0))
            .await,
    );
    // A cipher that would read plain text is not let.
    let (account, phone, session) = &people[2];
    let typed = phone.shows(0);
    let read = wrong_key.raise_by_authenticator(me(), *account, *session, &typed);
    unavailable(read.await);
    store(people[3].1.id, "hunter2!".into()).await;
    let said = unavailable(accounts.encrypt_authenticator_secrets().await);
    assert!(!said.contains("hunter2"), "{said}");
    assert_eq!(stored().await[..3], before[..3]);
    store(people[3].1.id, people[3].1.base32()).await;

    // It stops partway. Then it runs again, twice at once.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION auth.acme_stop() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
             RAISE EXCEPTION 'stopped'; END $$;
         CREATE TRIGGER acme_stop BEFORE UPDATE ON auth.credential FOR EACH ROW
             WHEN (OLD.id = '{}') EXECUTE FUNCTION auth.acme_stop();",
        people[2].1.id
    )))
    .execute(pool)
    .await
    .unwrap();
    unavailable(accounts.encrypt_authenticator_secrets().await);
    exec(pool, "DROP TRIGGER acme_stop ON auth.credential".into()).await;
    let halfway = stored().await;
    assert!(halfway[1].starts_with("enc:v1:"));
    assert_eq!(halfway[2..], before[2..]);
    let unfinished = member(&world, "unfinished", &["member"]).await.id;
    world.add_method(unfinished, "totp").await;
    let sql = "UPDATE auth.credential SET verified = FALSE WHERE type = 'totp' AND user_id = ";
    exec(pool, format!("{sql}'{unfinished}'")).await;
    let (a, b) = tokio::join!(
        accounts.encrypt_authenticator_secrets(),
        accounts.encrypt_authenticator_secrets()
    );
    assert_eq!(a.unwrap() + b.unwrap(), 2);
    let moved = format!("auth.removed_credential WHERE user_id = '{unfinished}' AND NOT verified");
    assert_eq!(count(pool, &moved).await, 1, "kept as evidence, once");
    let after = stored().await;
    assert_eq!(after.len(), 4);
    assert!(after.iter().all(|text| text.starts_with("enc:v1:")));
    assert_eq!(after[..2], halfway[..2]);
    assert_eq!(accounts.encrypt_authenticator_secrets().await.unwrap(), 0);
    assert_eq!(stored().await, after);

    // Everyone's app still works.
    next_hour(&world).await;
    for n in 0..4 {
        assert_eq!(code(&raise(n).await), "ok");
    }
    world.done().await;
}
