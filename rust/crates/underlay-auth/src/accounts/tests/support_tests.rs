//! Postgres tests for what support may do to an account. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::support_tests::
//! ```

use sqlx::PgConnection;
use underlay_core::Uuid;

use super::address_change_tests::updated_at;
use super::address_change_tests::{address_of, start};
use super::code_tests::*;
use super::email_entry_tests::*;
use super::password_change_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_tests::*;
use super::*;

const ROBIN: &str = "robin@acme.example";
const TO: &str = "new@acme.example";
const TAKEN: &str = "auth.email_change.address_unavailable";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Help {
    Unlock,
    ResetTwoFactor,
    ChangeEmail,
    EndSessions,
    OpenSetup,
}

const HELP: [Help; 5] = [
    Help::Unlock,
    Help::ResetTwoFactor,
    Help::ChangeEmail,
    Help::EndSessions,
    Help::OpenSetup,
];

async fn give(
    accounts: &Accounts<Acme>,
    conn: &mut PgConnection,
    account: Uuid,
    help: Help,
) -> Result<(), FlowError> {
    match help {
        Help::Unlock => accounts.unlock(conn, account).await.map(drop),
        Help::ResetTwoFactor => {
            let reset = accounts.reset_two_factor(conn, account, true).await;
            reset.map(drop)
        }
        Help::ChangeEmail => accounts.change_email(conn, account, TO).await.map(drop),
        Help::EndSessions => accounts.end_sessions(conn, account, None).await.map(drop),
        Help::OpenSetup => accounts.open_factor_setup(conn, account).await.map(drop),
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn support_works_inside_the_products_transaction_or_not_at_all() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    world.sign_in(&robin).await;
    Phone::add(&world, robin.id).await;
    exec(
        pool,
        "UPDATE auth.users SET failed_login_count = 9, lockout_until = now() + interval '1 hour'"
            .into(),
    )
    .await;
    let gone = member(&world, "gone", &["learner"]).await;
    let closed = format!(
        "UPDATE auth.users SET status = 'deleted' WHERE id = '{}'",
        gone.id
    );
    exec(pool, closed).await;
    let before = everything(pool).await;
    for help in HELP {
        let mut tx = pool.begin().await.unwrap();
        give(&accounts, &mut tx, robin.id, help).await.unwrap();
        tx.rollback().await.unwrap();
        for (account, expected) in [
            (Uuid::new_v7(), "auth.user_not_found"),
            (gone.id, "auth.account_deleted"),
        ] {
            let mut tx = pool.begin().await.unwrap();
            let refused = give(&accounts, &mut tx, account, help).await;
            assert_eq!(code(&refused), expected, "{help:?}");
        }
        // Outside a transaction the lock would not last until the audit row.
        let mut conn = pool.acquire().await.unwrap();
        let outside = give(&accounts, &mut conn, robin.id, help).await;
        assert!(
            matches!(outside, Err(FlowError::Unavailable(_))),
            "{help:?}"
        );
    }
    assert_eq!(everything(pool).await, before);
    accounts.finish_sending().await;
    assert_eq!(mail.len(), 0);

    // Twice does no harm. Someone suspended can still be put right, and stays suspended.
    exec(
        pool,
        "UPDATE auth.users SET status = 'suspended' WHERE status = 'active'".into(),
    )
    .await;
    for help in HELP {
        for again in [false, true] {
            // An app's `If-Match` compares this column.
            let seen = updated_at(&world, robin.id).await;
            let mut tx = pool.begin().await.unwrap();
            let given = give(&accounts, &mut tx, robin.id, help).await;
            let expected = if help == Help::ChangeEmail && again {
                "auth.email_change.same_address"
            } else {
                "ok"
            };
            assert_eq!(code(&given), expected, "{help:?} {again}");
            tx.commit().await.unwrap();
            let moved = updated_at(&world, robin.id).await > seen;
            assert_eq!(moved, given.is_ok(), "{help:?} {again}");
        }
    }
    let suspended = "auth.users WHERE status = 'suspended'";
    assert_eq!(count(pool, suspended).await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn unlocking_and_ending_sessions_do_only_that() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    let sam = member(&world, "sam", &["learner"]).await;
    let theirs = world.sign_in(&sam).await.session;
    // Anyone can get a password wrong, so that must not fail the owner's `If-Match`.
    let seen = updated_at(&world, robin.id).await;
    let guess = accounts.password_sign_in(me(), "robin@acme.example", "wrong", false);
    assert_eq!(next(&guess.await), "auth.wrong_credentials");
    assert_eq!(updated_at(&world, robin.id).await, seen);
    let mut sessions = Vec::new();
    for _ in 0..3 {
        sessions.push(world.sign_in(&robin).await.session);
    }
    for (until, was_locked) in [("NULL", false), ("now() + interval '1 hour'", true)] {
        let failed = "UPDATE auth.users SET failed_login_count = 9, lockout_until";
        exec(pool, format!("{failed} = {until}")).await;
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(
            accounts.unlock(&mut tx, robin.id).await.unwrap(),
            was_locked
        );
        tx.commit().await.unwrap();
        let clear = "auth.users WHERE failed_login_count = 0 AND lockout_until IS NULL";
        assert_eq!(count(pool, clear).await, 1);
    }
    assert_eq!(world.version(robin.id).await, 0);
    assert_eq!(world.live(robin.id).await.len(), 3);

    let end = |only: Option<Vec<Uuid>>| {
        let accounts = accounts.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            let ended = accounts
                .end_sessions(&mut tx, robin.id, only.as_deref())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            ended
        }
    };
    let session = sessions[1];
    let proof = {
        let to_change = action(robin.id, session, &Purpose::PasswordChange);
        accounts.prove_by_password(me(), &to_change, PASSWORD).await
    };
    let ended = end(Some(vec![sessions[0], theirs])).await;
    assert_eq!(ended, [sessions[0]]);
    assert_eq!(world.live(robin.id).await.len(), 2);
    // A proof from a session that stays is out of date too.
    let with = ChangeWith::Proof(proof.unwrap().id);
    let refused = accounts.change_password(me(), robin.id, session, with, NEW);
    assert_eq!(code(&refused.await), PROOF);
    assert_eq!(end(None).await.len(), 2);
    assert_eq!(end(None).await, []);
    assert_eq!(world.live(robin.id).await, []);
    assert_eq!(world.live(sam.id).await, [theirs]);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_two_factor_reset_ends_every_session_and_leaves_set_up_closed() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let open = "auth.users WHERE factor_setup_until > clock_timestamp()";
    for (n, (passkeys, reopen)) in [(false, false), (true, false), (true, true)]
        .into_iter()
        .enumerate()
    {
        next_hour(&world).await;
        let name = format!("p{n}");
        let address = format!("{name}@acme.example");
        let who = member(&world, &name, &["staff"]).await;
        let phone = Phone::add(&world, who.id).await;
        world.add_method(who.id, "passkey").await;
        world.add_method(who.id, "passkey").await;
        let unfinished = world.add_method(who.id, "passkey").await;
        exec(
            pool,
            format!("UPDATE auth.credential SET verified = FALSE WHERE id = '{unfinished}'"),
        )
        .await;
        let window = "UPDATE auth.users SET factor_setup_until = now() + interval '1 hour'";
        exec(pool, format!("{window} WHERE id = '{}'", who.id)).await;
        // One sign-in done, and one that still waits for its code.
        let begin = || accounts.password_sign_in(me(), &address, PASSWORD, false);
        let typed = phone.next(&world).await;
        let id = challenge(begin().await);
        let session = done(accounts.second_factor(me(), id, &typed).await).session;
        let waits = challenge(begin().await);

        let mut tx = pool.begin().await.unwrap();
        let reset = accounts
            .reset_two_factor(&mut tx, who.id, passkeys)
            .await
            .unwrap();
        let opened = if reopen {
            Some(accounts.open_factor_setup(&mut tx, who.id).await.unwrap())
        } else {
            None
        };
        tx.commit().await.unwrap();
        let methods =
            |factors: &[EnrolledFactor]| factors.iter().map(|f| f.method).collect::<Vec<_>>();
        let (phone_only, keys) = ([Method::Authenticator], [Method::Passkey; 2]);
        let all = [phone_only.as_slice(), &keys].concat();
        let (removed, left) = if passkeys {
            (all, vec![])
        } else {
            (phone_only.to_vec(), keys.to_vec())
        };
        assert_eq!(methods(&reset.removed), removed);
        assert_eq!(methods(&reset.left), left);
        assert_eq!(reset.sessions_ended, [session]);
        assert_eq!(world.live(who.id).await, []);
        assert_eq!(count(pool, open).await, i64::from(reopen));
        // The unfinished one is set aside with the others.
        let gone = if passkeys { 4 } else { 1 };
        assert_eq!(moved(&world, who.id, "reset").await, gone);
        assert_eq!(count(pool, "auth.totp_credential").await, 0);

        assert_eq!(mail.told(&address), [] as [&str; 0]);
        accounts.send_notice(reset.notice.unwrap()).unwrap();
        accounts.finish_sending().await;
        let told = format!("SecondFactorReset {{ removed: {removed:?} }}");
        assert_eq!(mail.told(&address), [told]);

        let typed = phone.next(&world).await;
        let late = accounts.second_factor(me(), waits, &typed).await;
        assert_eq!(next(&late), "auth.challenge_invalid");
        let expected = match (passkeys, reopen) {
            (false, _) => "auth.2fa_required",
            (_, false) => "auth.mfa_enrolment_closed",
            _ => "[EmailCode]",
        };
        assert_eq!(next(&begin().await), expected);
        if let Some(opened) = opened {
            assert!(opened.open_until.is_some());
        }

        // Nothing left to remove: nobody is written to.
        let mut tx = pool.begin().await.unwrap();
        let again = accounts
            .reset_two_factor(&mut tx, who.id, passkeys)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(again.notice.is_none() && again.removed.is_empty());
        assert_eq!(count(pool, open).await, 0);
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn support_moves_an_account_to_an_address_nobody_has_proved() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["learner"]).await;
    member(&world, "sam", &["learner"]).await;
    let phone = Phone::add(&world, robin.id).await;
    let session = world.sign_in_two(&robin).await.session;
    let reset = reset_proof(&accounts, &mail, ROBIN).await;

    for (to, expected) in [
        ("nobody", "auth.bad_request"),
        (" ROBIN@acme.example", "auth.email_change.same_address"),
        ("Sam@acme.example", TAKEN),
    ] {
        let mut tx = pool.begin().await.unwrap();
        let refused = accounts.change_email(&mut tx, robin.id, to).await;
        assert_eq!(code(&refused), expected);
    }
    let mut tx = pool.begin().await.unwrap();
    let moved_to = accounts
        .change_email(&mut tx, robin.id, " NEW@acme.example")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!((&*moved_to.old, &*moved_to.new), (ROBIN, TO));
    assert_eq!(moved_to.sessions_ended, [session]);
    accounts.send_notice(moved_to.notice).unwrap();
    accounts.finish_sending().await;
    assert_eq!(mail.told(ROBIN), ["AddressChanged"]);
    assert_eq!(address_of(&world, robin.id).await, TO);
    assert!(!verified(&world, robin.id).await);
    assert_eq!(world.live(robin.id).await, []);
    let refused = accounts.reset_finish(me(), reset, NEW).await;
    assert_eq!(code(&refused), PROOF);

    // Whoever knows the old password and has the phone cannot take it away again.
    let entered = accounts.password_sign_in(me(), TO, PASSWORD, false).await;
    let typed = phone.next(&world).await;
    let signed_in = done(
        accounts
            .second_factor(me(), challenge(entered), &typed)
            .await,
    );
    let to_move = action(robin.id, signed_in.session, &Purpose::EmailChange);
    let typed = phone.next(&world).await;
    let proof = accounts
        .prove_by_authenticator(me(), &to_move, &typed)
        .await;
    let seen = updated_at(&world, robin.id).await;
    let (proof, session) = (proof.unwrap().id, signed_in.session);
    let away = accounts
        .change_email_start(me(), robin.id, session, proof, seen, "x@acme.example")
        .await;
    assert_eq!(code(&away), "auth.email_not_verified");

    // The owner proves the address with a code support sends, which clears the old password
    // and leaves the second factor on.
    next_hour(&world).await;
    accounts.send_reset_code(me(), robin.id).await.unwrap();
    let (typed, attempt) = mail.last(TO);
    let proof = accounts.reset_verify(me(), attempt.unwrap(), &typed).await;
    let reset = accounts.reset_finish(me(), proof.unwrap().id, NEW).await;
    let first = reset.unwrap().first_proof.unwrap();
    assert_eq!(first.removed, [Method::Password]);
    assert_eq!(first.kept, [Method::Authenticator]);
    assert!(verified(&world, robin.id).await);
    assert_eq!(world.live(robin.id).await, []);
    let old = accounts.password_sign_in(me(), TO, PASSWORD, false).await;
    assert_eq!(next(&old), "auth.wrong_credentials");
    let new = accounts.password_sign_in(me(), TO, NEW, false).await;
    assert_eq!(next(&new), "[Authenticator, EmailCode]");

    // Over the send limit, support is told.
    let mut last = Ok(());
    for _ in 0..5 {
        last = accounts.send_reset_code(me(), robin.id).await.map(drop);
    }
    assert_eq!(code(&last), "auth.rate_limited");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn staff_are_invited_with_a_reset_code_and_enrol_before_their_first_session() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    // The product makes the account, with no password, and opens the window.
    let staff = world.person("robin", &["staff"]).await;
    exec(pool, "DELETE FROM auth.credential".into()).await;
    let mut tx = pool.begin().await.unwrap();
    let opened = accounts.open_factor_setup(&mut tx, staff.id).await.unwrap();
    tx.commit().await.unwrap();
    assert!(opened.open_until.is_some());
    accounts.send_reset_code(me(), staff.id).await.unwrap();
    let (typed, attempt) = mail.last(ROBIN);
    let proof = accounts.reset_verify(me(), attempt.unwrap(), &typed).await;
    let reset = accounts.reset_finish(me(), proof.unwrap().id, NEW).await;
    let first = reset.unwrap().first_proof.unwrap();
    assert_eq!((first.removed, first.kept), (vec![], vec![]));
    assert_eq!(world.live(staff.id).await, []);

    let entered = accounts.password_sign_in(me(), ROBIN, NEW, false).await;
    assert_eq!(next(&entered), "[EmailCode]");
    let typed = mail.code_for(&Purpose::Login).unwrap();
    let waits = accounts
        .second_factor(me(), challenge(entered), &typed)
        .await;
    let Ok(SignIn::NeedsFactorSetup(waits)) = waits else {
        panic!("{waits:?}");
    };
    let id = waits.setup_state_id;
    let shown = accounts.start_authenticator_at_sign_in(me(), id).await;
    let secret = shown.unwrap().secret;
    let typed = Phone::scan(secret.expose()).shows(0);
    let on = accounts
        .finish_authenticator_at_sign_in(me(), id, &typed)
        .await;
    assert_eq!(code(&on), "ok");
    assert_eq!(world.live(staff.id).await.len(), 1);
    let closed = "auth.users WHERE factor_setup_until > clock_timestamp()";
    assert_eq!(count(pool, closed).await, 0);

    // Staff do not move their own account.
    let member = member(&world, "sam", &["learner"]).await;
    let session = world.sign_in(&member).await.session;
    let started = start(&world, &accounts, member.id, session, TO).await;
    exec(pool, "UPDATE auth.acme_role SET role = 'staff'".into()).await;
    let typed = mail.code(TO);
    let refused =
        accounts.change_email_finish(me(), member.id, session, started.challenge_id, &typed);
    assert_eq!(code(&refused.await), "auth.email_change.not_allowed");
    world.done().await;
}
