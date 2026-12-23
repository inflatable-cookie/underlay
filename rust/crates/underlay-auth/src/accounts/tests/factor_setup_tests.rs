//! Postgres tests for the set-up window. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::factor_setup_tests::
//! ```

use std::time::Duration;

use underlay_core::Uuid;

use super::code_tests::*;
use super::email_entry_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_tests::*;
use super::*;

const ROBIN: &str = "robin@acme.example";
const CLOSED: &str = "auth.mfa_enrolment_closed";
const USED: &str = "auth.challenge_invalid";
const PROVE: &str = "auth.mfa_required";

/// What the product's own set-up does until Underlay has one: ask, store, finish.
async fn add_in_session(
    accounts: &Accounts<Acme>,
    account: Uuid,
    session: Uuid,
    factor: NewFactor,
    proof: Option<Uuid>,
) -> Result<FactorAdded, FlowError> {
    let mut tx = accounts.begin().await?;
    accounts
        .add_factor_in_session(&mut tx, me(), account, session, factor, proof)
        .await?;
    let credential = store(&mut tx, account, factor).await;
    accounts.second_factor_added(tx, credential).await
}

async fn add_at_sign_in(
    accounts: &Accounts<Acme>,
    from: &Caller,
    setup: Uuid,
    factor: NewFactor,
) -> Result<FactorAdded, FlowError> {
    let mut tx = accounts.begin().await?;
    let account = accounts
        .add_factor_at_sign_in(&mut tx, from, setup, factor)
        .await?;
    let credential = store(&mut tx, account, factor).await;
    accounts.second_factor_added(tx, credential).await
}

async fn store(tx: &mut AccountTx, account: Uuid, factor: NewFactor) -> Uuid {
    let id = Uuid::new_v7();
    let kind = match factor {
        NewFactor::Authenticator => "totp",
        NewFactor::Passkey => "passkey",
    };
    sqlx::query(
        "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata) \
         VALUES ($1, $2, $3, 'x', jsonb_build_object('credential_id', $1::text))",
    )
    .bind(id.into_inner())
    .bind(account.into_inner())
    .bind(kind)
    .execute(&mut **tx)
    .await
    .unwrap();
    id
}

fn method(factor: NewFactor) -> Method {
    match factor {
        NewFactor::Authenticator => Method::Authenticator,
        NewFactor::Passkey => Method::Passkey,
    }
}

async fn open(world: &World, accounts: &Accounts<Acme>, account: Uuid) -> FactorSetupOpened {
    let mut tx = world.pool().begin().await.unwrap();
    let opened = accounts.open_factor_setup(&mut tx, account).await.unwrap();
    tx.commit().await.unwrap();
    opened
}

async fn time_runs_out(world: &World) {
    let end = "UPDATE auth.users SET factor_setup_until = now() - interval '1 second' \
               WHERE factor_setup_until IS NOT NULL";
    exec(world.pool(), end.into()).await;
}

/// A password and an emailed code, as far as they lead.
async fn sign_in(
    accounts: &Accounts<Acme>,
    mail: &Mailbox,
    address: &str,
) -> Result<SignIn, FlowError> {
    match accounts
        .password_sign_in(me(), address, PASSWORD, false)
        .await?
    {
        SignIn::NeedsSecondFactor(pending) if pending.choices == [Method::EmailCode] => {
            let typed = mail.code_for(&Purpose::Login).unwrap();
            accounts
                .second_factor(me(), pending.login_state_id, &typed)
                .await
        }
        other => Ok(other),
    }
}

fn setup(result: Result<SignIn, FlowError>) -> Uuid {
    match result {
        Ok(SignIn::NeedsFactorSetup(pending)) => pending.setup_state_id,
        other => panic!("{other:?}"),
    }
}

async fn factors(world: &World, account: Uuid) -> i64 {
    let rows =
        format!("auth.credential WHERE user_id = '{account}' AND type IN ('totp', 'passkey')");
    count(world.pool(), &rows).await
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn in_a_session_the_first_factor_needs_an_open_window() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    for factor in [NewFactor::Authenticator, NewFactor::Passkey] {
        let name = format!("{factor:?}").to_lowercase();
        let address = format!("{name}@acme.example");
        let who = member(&world, &name, &["officer"]).await;
        let session = world.sign_in(&who).await.session;
        let add = |proof| add_in_session(&accounts, who.id, session, factor, proof);

        assert_eq!(world.area(who.id, session).await, CLOSED);
        assert_eq!(code(&add(None).await), CLOSED);
        // An emailed code earns a proof, and that does not open the window either.
        let purpose = match factor {
            NewFactor::Authenticator => Purpose::AuthenticatorAdd,
            NewFactor::Passkey => Purpose::PasskeyAdd,
        };
        accounts
            .request_code(me(), who.id, &purpose, None)
            .await
            .unwrap();
        let action = Action {
            account: who.id,
            session,
            purpose: &purpose,
            target: None,
        };
        let proof = accounts
            .prove_by_code(me(), &action, &mail.code(&address))
            .await;
        let proof = proof.unwrap().id;
        assert_eq!(code(&add(Some(proof)).await), CLOSED);

        let opened = open(&world, &accounts, who.id).await;
        assert!(opened.open_until.is_some() && opened.enrolled.is_empty());
        time_runs_out(&world).await;
        assert_eq!(code(&add(None).await), CLOSED);
        assert_eq!(world.area(who.id, session).await, CLOSED);

        open(&world, &accounts, who.id).await;
        assert_eq!(
            world.area(who.id, session).await,
            "auth.mfa_enrolment_required"
        );
        // Two at once: one is stored.
        let (proof, refused) = match factor {
            // The first raised this session, so the second is past that check.
            NewFactor::Authenticator => (None, USED),
            NewFactor::Passkey => (Some(proof), "auth.sensitive_action.proof_invalid"),
        };
        let (a, b) = tokio::join!(add(proof), add(proof));
        let mut said = [code(&a), code(&b)];
        said.sort_unstable();
        assert_eq!(said, [refused, "ok"]);
        let added = [a, b].into_iter().find_map(Result::ok);
        assert!(matches!(added, Some(FactorAdded::Raised(_))), "{added:?}");
        accounts.finish_sending().await;
        assert_eq!(factors(&world, who.id).await, 1);
        assert_eq!(world.area(who.id, session).await, "ok");
        assert_eq!(mail.added(&address), [method(factor)]);
        let heard = format!("changed {} MethodAdded", who.id);
        let heard = |what: &&String| what.starts_with(&heard);
        assert_eq!(
            world
                .acme
                .heard
                .lock()
                .unwrap()
                .iter()
                .filter(heard)
                .count(),
            1
        );
        let still_open = format!(
            "auth.users WHERE id = '{}' AND factor_setup_until > clock_timestamp()",
            who.id
        );
        assert_eq!(count(world.pool(), &still_open).await, 0);

        // Another can be added from here, but not from a session that has not proved it.
        let basic = world.sign_in(&who).await.session;
        let other = add_in_session(&accounts, who.id, basic, factor, None).await;
        assert_eq!(code(&other), PROVE);
        if factor == NewFactor::Passkey {
            add(None).await.unwrap();
        }
        // It opens again only by the call, and not once there is a factor.
        let opened = open(&world, &accounts, who.id).await;
        assert_eq!(opened.open_until, None);
        assert_eq!(opened.enrolled.len() as i64, factors(&world, who.id).await);
        assert_eq!(opened.enrolled[0].method, method(factor));
        next_hour(&world).await;
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn at_sign_in_the_first_factor_finishes_it_while_the_window_is_open() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    // `AnyTime` does not help here.
    for (n, (role, factor)) in [
        ("staff", NewFactor::Authenticator),
        ("staff", NewFactor::Passkey),
        ("Always/Never", NewFactor::Authenticator),
    ]
    .into_iter()
    .enumerate()
    {
        next_hour(&world).await;
        let name = format!("p{n}");
        let address = format!("{name}@acme.example");
        let who = member(&world, &name, &[role]).await;
        exec(
            pool,
            "UPDATE auth.users SET email_verified_at = NULL".into(),
        )
        .await;
        let enter = || sign_in(&accounts, &mail, &address);
        assert_eq!(next(&enter().await), CLOSED);

        open(&world, &accounts, who.id).await;
        let waits = setup(enter().await);
        assert!(verified(&world, who.id).await);
        assert_eq!(
            accounts.factor_setup_account(me(), waits).await.unwrap(),
            who.id
        );
        // It belongs to one browser, and is not a second-factor challenge.
        for from in [stranger(1), stranger(2)] {
            let asked = accounts.factor_setup_account(from, waits).await;
            assert_eq!(code(&asked), USED);
            let added = add_at_sign_in(&accounts, from, waits, factor).await;
            assert_eq!(code(&added), USED);
        }
        let typed = mail.code_for(&Purpose::Login).unwrap();
        assert_eq!(
            next(&accounts.second_factor(me(), waits, &typed).await),
            USED
        );

        // Time runs out while it waits, and support opens it again.
        time_runs_out(&world).await;
        let add = |waits| add_at_sign_in(&accounts, me(), waits, factor);
        assert_eq!(code(&add(waits).await), CLOSED);
        open(&world, &accounts, who.id).await;

        // The product's step fails, or its own check of the first code does.
        *world.acme.broken.lock().unwrap() = true;
        let failed = add(waits).await;
        assert!(
            matches!(failed, Err(FlowError::Unavailable(_))),
            "{failed:?}"
        );
        *world.acme.broken.lock().unwrap() = false;
        assert_eq!(factors(&world, who.id).await, 0);
        assert_eq!(mail.added(&address), []);

        // The owner and a thief at once.
        let second = setup(enter().await);
        assert_eq!(world.live(who.id).await, []);
        let (a, b) = tokio::join!(add(waits), add(second));
        let mut said = [code(&a), code(&b)];
        said.sort_unstable();
        assert_eq!(said, [PROVE, "ok"]);
        let Some(FactorAdded::SignedIn(signed_in)) = [a, b].into_iter().find_map(Result::ok) else {
            panic!("nobody was signed in");
        };
        accounts.finish_sending().await;
        assert_eq!(factors(&world, who.id).await, 1);
        assert_eq!(world.live(who.id).await, [signed_in.session]);
        assert!(signed_in.second_factor.raised_until.is_some());
        assert_eq!(mail.added(&address), [method(factor)]);

        // From here on a code does not do.
        let expected = match factor {
            NewFactor::Authenticator => "[Authenticator]",
            NewFactor::Passkey => "auth.2fa_required",
        };
        next_hour(&world).await;
        assert_eq!(next(&enter().await), expected);
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_or_an_older_challenge_does_not_finish_set_up() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["staff"]).await;
    open(&world, &accounts, robin.id).await;
    let factor = NewFactor::Authenticator;

    let waits = setup(sign_in(&accounts, &mail, ROBIN).await);
    let mut tx = pool.begin().await.unwrap();
    security_changed(&mut tx, robin.id, SessionEffect::Keep)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let added = add_at_sign_in(&accounts, me(), waits, factor).await;
    assert_eq!(code(&added), USED);

    let waits = setup(sign_in(&accounts, &mail, ROBIN).await);
    exec(pool, "UPDATE auth.state SET expires_at = now()".into()).await;
    let added = add_at_sign_in(&accounts, me(), waits, factor).await;
    assert_eq!(code(&added), USED);

    // The window closes between the password and the code.
    let pending = accounts
        .password_sign_in(me(), ROBIN, PASSWORD, false)
        .await;
    let id = challenge(pending);
    time_runs_out(&world).await;
    let typed = mail.code(ROBIN);
    assert_eq!(
        next(&accounts.second_factor(me(), id, &typed).await),
        CLOSED
    );
    let again = accounts.second_factor_by_email(me(), id).await;
    assert_eq!(code(&again), CLOSED);

    // It cannot be finished any other way than the one that tells the person.
    open(&world, &accounts, robin.id).await;
    next_hour(&world).await;
    let waits = setup(sign_in(&accounts, &mail, ROBIN).await);
    let mut tx = accounts.begin().await.unwrap();
    accounts
        .add_factor_at_sign_in(&mut tx, me(), waits, factor)
        .await
        .unwrap();
    store(&mut tx, robin.id, factor).await;
    let version = world.version(robin.id).await;
    let started = accounts
        .start_session(tx, new_session(robin.id, version, two_step()))
        .await;
    assert!(
        matches!(started, Err(FlowError::Unavailable(_))),
        "{started:?}"
    );
    let mut tx = accounts.begin().await.unwrap();
    accounts
        .add_factor_at_sign_in(&mut tx, me(), waits, factor)
        .await
        .unwrap();
    let missing = accounts.second_factor_added(tx, Uuid::new_v7()).await;
    assert!(
        matches!(missing, Err(FlowError::Unavailable(_))),
        "{missing:?}"
    );
    let mut tx = accounts.begin().await.unwrap();
    let stored = store(&mut tx, robin.id, factor).await;
    let unasked = accounts.second_factor_added(tx, stored).await;
    assert!(
        matches!(unasked, Err(FlowError::Unavailable(_))),
        "{unasked:?}"
    );
    assert_eq!(factors(&world, robin.id).await, 0);
    assert_eq!(world.live(robin.id).await, []);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn adding_a_factor_needs_a_verified_address_and_a_fresh_proof_that_counts() {
    let world = World::new().await;
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = member(&world, "robin", &["WhenEnrolled/Never"]).await;
    let stale = "authenticated_at = now() - interval '16 minutes'";
    let session = world.sign_in(&robin).await.session;
    let add = |session, factor, proof| add_in_session(&accounts, robin.id, session, factor, proof);
    let (phone, key) = (NewFactor::Authenticator, NewFactor::Passkey);

    exec(
        world.pool(),
        "UPDATE auth.users SET email_verified_at = NULL".into(),
    )
    .await;
    assert_eq!(
        code(&add(session, phone, None).await),
        "auth.email_not_verified"
    );
    verify(&world, robin.id).await;
    world.set(session, stale).await;
    assert_eq!(
        code(&add(session, phone, None).await),
        "auth.recent_sign_in_required"
    );
    let bad = add(session, phone, Some(Uuid::new_v7())).await;
    assert_eq!(code(&bad), "auth.sensitive_action.proof_invalid");

    // A passkey is no second factor here, so it raises nothing. The person is told.
    let session = world.sign_in(&robin).await.session;
    let kept = add(session, key, None).await.unwrap();
    assert!(matches!(kept, FactorAdded::Kept), "{kept:?}");
    // There is no window under this policy.
    let raised = add(session, phone, None).await.unwrap();
    assert!(matches!(raised, FactorAdded::Raised(_)), "{raised:?}");
    accounts.finish_sending().await;
    assert_eq!(mail.added(ROBIN), [Method::Passkey, Method::Authenticator]);

    // Now only the second factor counts, and only for fifteen minutes.
    add(session, key, None).await.unwrap();
    let old = "auth_methods = jsonb_set(auth_methods, '{1,at}', \
               to_jsonb(now() - interval '16 minutes'))";
    world.set(session, old).await;
    assert_eq!(
        code(&add(session, key, None).await),
        "auth.recent_sign_in_required"
    );
    world.set(session, "auth_methods = auth_methods - 1").await;
    assert_eq!(code(&add(session, key, None).await), PROVE);

    // The policy turns passkeys off.
    let sam = member(&world, "sam", &["nothing"]).await;
    let session = world.sign_in_two(&robin).await.session;
    let sams = format!(
        "UPDATE auth.session SET user_id = '{}' WHERE id = '{session}'",
        sam.id
    );
    exec(world.pool(), sams).await;
    let refused = add_in_session(&accounts, sam.id, session, key, None).await;
    assert_eq!(code(&refused), "auth.forbidden");
    // Someone else's session.
    let theirs = add_in_session(&accounts, robin.id, session, key, None).await;
    assert_eq!(code(&theirs), "auth.session_revoked");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_window_opens_only_for_an_account_that_can_use_it() {
    let world = World::new().await;
    let pool = world.pool();
    let settings =
        AccountSettings::new().with_factor_setup_window(Duration::from_secs(2 * 60 * 60));
    let (accounts, _) = whole(world.having(settings));
    let robin = member(&world, "robin", &["staff"]).await;
    let never = "auth.users WHERE factor_setup_until IS NULL";

    // It belongs to the caller's transaction, and needs one.
    let mut conn = pool.acquire().await.unwrap();
    let alone = accounts.open_factor_setup(&mut conn, robin.id).await;
    assert!(matches!(alone, Err(FlowError::Unavailable(_))), "{alone:?}");
    drop(conn);
    let mut tx = pool.begin().await.unwrap();
    accounts.open_factor_setup(&mut tx, robin.id).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(count(pool, never).await, 1);

    let version = world.version(robin.id).await;
    open(&world, &accounts, robin.id).await;
    assert_eq!(world.version(robin.id).await, version);
    let two_hours = "auth.users WHERE factor_setup_until \
         BETWEEN now() + interval '119 minutes' AND now() + interval '121 minutes'";
    assert_eq!(count(pool, two_hours).await, 1);

    let mut tx = pool.begin().await.unwrap();
    let missing = accounts.open_factor_setup(&mut tx, Uuid::new_v7()).await;
    assert_eq!(code(&missing), "auth.user_not_found");
    drop(tx);
    exec(pool, "UPDATE auth.users SET status = 'deleted'".into()).await;
    let mut tx = pool.begin().await.unwrap();
    let deleted = accounts.open_factor_setup(&mut tx, robin.id).await;
    assert_eq!(code(&deleted), "auth.account_deleted");
    drop(tx);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_window_opens_once_for_people_already_there() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let mut expected = Vec::new();
    for (name, roles, opens) in [
        ("staff", &["staff"][..], true),
        ("officer", &["officer"], true),
        ("both", &["learner", "staff"], true),
        ("email", &["Always/Always"], true),
        ("unknown", &["no such role"], true),
        ("member", &["member"], false),
        ("learner", &["learner"], false),
        ("phone", &["staff"], false),
        ("key", &["officer"], false),
        ("before", &["staff"], false),
        ("suspended", &["staff"], false),
    ] {
        let who = member(&world, name, roles).await;
        let id = who.id;
        match name {
            "phone" => drop(world.add_method(id, "totp").await),
            "key" => drop(world.add_method(id, "passkey").await),
            "before" => {
                open(&world, &accounts, id).await;
                time_runs_out(&world).await;
            }
            "suspended" => {
                let sql = "UPDATE auth.users SET status = 'suspended' WHERE id = ";
                exec(pool, format!("{sql}'{id}'")).await;
            }
            _ => {}
        }
        if opens {
            expected.push(id);
        }
    }
    let mut opened = accounts.open_factor_setup_for_existing().await.unwrap();
    opened.sort_unstable();
    assert_eq!(opened, expected);
    let until = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT string_agg(concat(id, factor_setup_until), ',' ORDER BY id) FROM auth.users",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    };
    let first = until().await;
    assert_eq!(accounts.open_factor_setup_for_existing().await.unwrap(), []);
    assert_eq!(until().await, first);

    // Someone the older build adds in between is found by the second run.
    let late = member(&world, "late", &["staff"]).await;
    assert_eq!(
        accounts.open_factor_setup_for_existing().await.unwrap(),
        [late.id]
    );

    // Then everyone active signs in, sets up, or was told how.
    for (name, expected) in [
        ("staff", "set up"),
        ("both", "set up"),
        ("unknown", "set up"),
        ("late", "set up"),
        ("officer", "done"),
        ("email", "done"),
        ("member", "done"),
        ("learner", "done"),
        ("phone", "[Authenticator]"),
        ("before", CLOSED),
    ] {
        let address = format!("{name}@acme.example");
        let entered = sign_in(&accounts, &mail, &address).await;
        assert_eq!(next(&entered), expected, "{name}");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_thief_with_the_mailbox_gets_no_session_and_adds_nothing() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    for (n, (method, expected)) in [
        (Some("totp"), "[Authenticator]"),
        (Some("passkey"), "auth.2fa_required"),
        // Nobody opened the window.
        (None, CLOSED),
    ]
    .into_iter()
    .enumerate()
    {
        next_hour(&world).await;
        let name = format!("p{n}");
        let address = format!("{name}@acme.example");
        let who = world.person(&name, &["staff"]).await;
        if let Some(method) = method {
            world.add_method(who.id, method).await;
        }
        let before = factors(&world, who.id).await;

        // A reset, as the product's own code does it until step 8.
        let reset = accounts.reset_start(me(), &address, None).await.unwrap();
        accounts.finish_sending().await;
        let typed = mail.code(&address);
        let proof = accounts.reset_verify(me(), reset.attempt_id, &typed).await;
        let mut tx = pool.begin().await.unwrap();
        let proved = accounts
            .claim_reset_proof(&mut tx, proof.unwrap().id)
            .await
            .unwrap();
        let by = AddressProof::Reset;
        accounts
            .address_proved(&mut tx, who.id, &proved.address, by)
            .await
            .unwrap();
        let effect = SessionEffect::EndAll { reason: "reset" };
        security_changed(&mut tx, who.id, effect).await.unwrap();
        tx.commit().await.unwrap();
        world.add_method(who.id, "password").await;
        set_password(&world, who.id, PASSWORD).await;

        let sent = mail.len();
        let entered = accounts
            .password_sign_in(me(), &address, PASSWORD, false)
            .await;
        assert_eq!(next(&entered), expected);
        if let Ok(SignIn::NeedsSecondFactor(pending)) = entered {
            let swap = accounts
                .second_factor_by_email(me(), pending.login_state_id)
                .await;
            assert_eq!(code(&swap), "auth.forbidden");
        }
        assert_eq!(mail.len(), sent);
        assert_eq!(world.live(who.id).await, []);
        assert_eq!(factors(&world, who.id).await, before);
        assert_eq!(
            count(pool, "auth.users WHERE factor_setup_until IS NOT NULL").await,
            0
        );
    }
    world.done().await;
}
