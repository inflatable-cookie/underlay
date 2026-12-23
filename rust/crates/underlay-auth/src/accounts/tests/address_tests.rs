//! Postgres tests for proving an address outside email entry. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::address_tests::
//! ```

use underlay_core::Uuid;

use super::code_tests::{me, next_hour, wrong};
use super::email_entry_tests::whole;
use super::postgres_tests::{count, exec};
use super::session_race_tests::waiting;
use super::session_tests::*;
use super::*;

/// The methods left on an account, by name.
async fn left(world: &World, account: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT type FROM auth.credential WHERE user_id = $1 ORDER BY type")
        .bind(account.into_inner())
        .fetch_all(world.pool())
        .await
        .unwrap()
}

/// The most guesses any open code has had.
async fn guesses(world: &World) -> i32 {
    let open = "SELECT coalesce(max(attempts), 0) FROM auth.email_code WHERE used_at IS NULL";
    sqlx::query_scalar(open)
        .fetch_one(world.pool())
        .await
        .unwrap()
}

async fn unverified(world: &World) -> i64 {
    count(world.pool(), "auth.users WHERE email_verified_at IS NULL").await
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_reset_or_google_first_proof_follows_the_table() {
    let world = World::new().await;
    let pool = world.pool();
    let accounts = &world.accounts;
    let mut made = 0;
    for second_factor in SECOND_FACTORS {
        for factor in [None, Some("totp"), Some("passkey")] {
            for way in ["reset", "join", "linked"] {
                for proved in [false, true] {
                    made += 1;
                    let case = format!("{second_factor:?} {factor:?} {way} {proved}");
                    let role = format!("{second_factor:?}/Never");
                    let who = world.person(&format!("p{made}"), &[&role]).await;
                    let address = format!("P{made}@acme.example ");
                    let google = world.add_method(who.id, "oauth_google").await;
                    if let Some(kind) = factor {
                        world.add_method(who.id, kind).await;
                    }
                    let set = format!(
                        "UPDATE auth.users SET provider_verified_email = 'g@mail.example', \
                         email_verified_at = CASE WHEN {proved} THEN now() END WHERE id = '{}'",
                        who.id
                    );
                    exec(pool, set).await;
                    let session = world.sign_in_any(&who).await;
                    let before = left(&world, who.id).await;
                    let missing = unverified(&world).await;

                    let security_version = Some(0);
                    let by = match way {
                        "reset" => AddressProof::Reset,
                        "join" => AddressProof::GoogleJoin { security_version },
                        _ => AddressProof::GoogleLinked {
                            credential: google,
                            security_version,
                        },
                    };
                    let mut tx = pool.begin().await.unwrap();
                    let result = accounts.address_proved(&mut tx, who.id, &address, by).await;
                    tx.commit().await.unwrap();

                    let is_factor = factor == Some("totp")
                        || (factor.is_some() && second_factor != SecondFactor::WhenEnrolled);
                    if way == "join" && is_factor {
                        assert_eq!(code(&result), "auth.2fa_required", "{case}");
                    }
                    if proved || (is_factor && way != "reset") {
                        // Nothing is verified or removed.
                        assert_eq!(left(&world, who.id).await, before, "{case}");
                        assert_eq!(unverified(&world).await, missing, "{case}");
                        assert_eq!(world.live(who.id).await, [session], "{case}");
                        assert_eq!(world.version(who.id).await, 0, "{case}");
                        if let Ok(result) = result {
                            assert_eq!(result.first_proof, None, "{case}");
                            assert_eq!(result.security_version, 0, "{case}");
                        }
                        continue;
                    }
                    let result = result.unwrap();
                    assert_eq!(result.sessions_ended, [session], "{case}");
                    assert_eq!(result.security_version, 1, "{case}");
                    assert_eq!(world.version(who.id).await, 1, "{case}");
                    assert_eq!(unverified(&world).await, missing - 1, "{case}");
                    assert_eq!(world.live(who.id).await, [], "{case}");
                    let mut stays: Vec<&str> = Vec::new();
                    if way == "linked" {
                        stays.push("oauth_google");
                    }
                    if is_factor {
                        stays.extend(factor);
                    }
                    assert_eq!(left(&world, who.id).await, stays, "{case}");
                    let first = result.first_proof.unwrap();
                    assert_eq!(first.kept.len(), usize::from(is_factor), "{case}");
                    assert_eq!(first.removed.len(), before.len() - stays.len(), "{case}");
                    // Kept as evidence, where nothing signs in with them.
                    let moved = format!("auth.removed_credential WHERE user_id = '{}'", who.id);
                    let gone = i64::try_from(first.removed.len()).unwrap();
                    assert_eq!(count(pool, &moved).await, gone, "{case}");
                    let shown = format!(
                        "auth.users WHERE id = '{}' AND provider_verified_email IS NOT NULL",
                        who.id
                    );
                    let kept_google = i64::from(way == "linked");
                    assert_eq!(count(pool, &shown).await, kept_google, "{case}");
                    let window = "auth.users WHERE factor_setup_until IS NOT NULL";
                    assert_eq!(count(pool, window).await, 0);
                }
            }
        }
    }
    world.done().await;
}

impl World {
    /// A session by whatever the policy takes.
    async fn sign_in_any(&self, who: &Person) -> Uuid {
        for proofs in [password(), two_step()] {
            if let Ok(signed_in) = self.try_sign_in(who, proofs).await {
                return signed_in.session;
            }
        }
        let key = self.add_method(who.id, "passkey").await;
        let proofs = SignInProofs::Passkey { credential: key };
        let session = self.try_sign_in(who, proofs).await.unwrap().session;
        exec(
            self.pool(),
            format!("DELETE FROM auth.credential WHERE id = '{key}'"),
        )
        .await;
        session
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_address_is_proved_only_for_the_account_that_has_it_now() {
    let world = World::new().await;
    let pool = world.pool();
    let accounts = &world.accounts;
    let robin = world.person("robin", &["learner"]).await;
    let google = world.add_method(robin.id, "oauth_google").await;
    let join = |security_version| AddressProof::GoogleJoin { security_version };
    let linked = |security_version| AddressProof::GoogleLinked {
        credential: google,
        security_version,
    };
    let mine = "robin@acme.example";
    for (address, by, expected) in [
        (mine, join(None), "auth.challenge_invalid"),
        (mine, join(Some(9)), "auth.challenge_invalid"),
        (mine, linked(None), "auth.challenge_invalid"),
        (mine, linked(Some(9)), "auth.challenge_invalid"),
        ("sam@acme.example", join(Some(0)), "auth.challenge_invalid"),
        (
            "sam@acme.example",
            AddressProof::Reset,
            "auth.sensitive_action.proof_invalid",
        ),
        // A Google address that differs says nothing, and the sign-in goes on.
        ("sam@acme.example", linked(Some(0)), "ok"),
    ] {
        let mut tx = pool.begin().await.unwrap();
        let result = accounts
            .address_proved(&mut tx, robin.id, address, by)
            .await;
        assert_eq!(code(&result), expected, "{address} {by:?}");
        tx.commit().await.unwrap();
    }
    assert_eq!(unverified(&world).await, 1);
    assert_eq!(left(&world, robin.id).await.len(), 2);
    let mut conn = pool.acquire().await.unwrap();
    let outside = accounts
        .address_proved(&mut conn, robin.id, mine, AddressProof::Reset)
        .await;
    assert!(matches!(outside, Err(FlowError::Unavailable(_))));
    drop(conn);
    let mut tx = pool.begin().await.unwrap();
    let nobody = accounts
        .address_proved(&mut tx, Uuid::new_v7(), mine, AddressProof::Reset)
        .await;
    assert_eq!(code(&nobody), "auth.user_not_found");
    drop(tx);

    // Two at once: the second waits, and finds that its version is old.
    let mut first = pool.begin().await.unwrap();
    accounts
        .address_proved(&mut first, robin.id, mine, linked(Some(0)))
        .await
        .unwrap();
    let (second, ()) = tokio::join!(
        async {
            let mut tx = pool.begin().await.unwrap();
            accounts
                .address_proved(&mut tx, robin.id, mine, linked(Some(0)))
                .await
        },
        async {
            waiting(pool, 1).await;
            first.commit().await.unwrap();
        }
    );
    assert_eq!(code(&second), "auth.challenge_invalid");

    // The whole of a product's Google sign-in, with the version it gives back.
    exec(
        pool,
        "UPDATE auth.users SET email_verified_at = NULL".to_string(),
    )
    .await;
    let mut tx = accounts.begin().await.unwrap();
    let proved = accounts
        .address_proved(&mut tx, robin.id, mine, linked(Some(1)))
        .await
        .unwrap();
    let proofs = SignInProofs::Google { credential: google };
    let new = new_session(robin.id, proved.security_version, proofs);
    assert_eq!(code(&accounts.start_session(tx, new).await), "ok");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn someone_signed_in_verifies_their_address_and_keeps_everything() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let robin = world.person("robin", &["member"]).await;
    let sam = world.person("sam", &["member"]).await;
    let address = "robin@acme.example";
    world.add_method(robin.id, "oauth_google").await;
    let session = world.sign_in(&robin).await.session;
    let sams = world.sign_in(&sam).await.session;

    let start = |session| accounts.verify_email_start(me(), robin.id, session);
    let finish = |session, typed: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .verify_email_finish(me(), robin.id, session, &typed)
                .await
        }
    };
    assert_eq!(code(&start(sams).await), "auth.session_revoked");
    assert_eq!(mail.len(), 0);
    start(session).await.unwrap();
    let typed = mail.code(address);
    let refused = finish(session, wrong(&typed)).await;
    assert_eq!(code(&refused), "auth.email_totp.invalid_code");
    assert_eq!(guesses(&world).await, 1);
    assert_eq!(
        code(&finish(sams, typed.clone()).await),
        "auth.session_revoked"
    );
    // Someone else's session is told before a guess is counted.
    assert_eq!(guesses(&world).await, 1);

    // A second factor turned on meanwhile has to be proved in this session. A passkey
    // is one here.
    world.add_method(robin.id, "passkey").await;
    assert_eq!(code(&start(session).await), "auth.mfa_required");
    let refused = finish(session, typed.clone()).await;
    assert_eq!(code(&refused), "auth.mfa_required");
    assert_eq!(guesses(&world).await, 1);
    assert_eq!(unverified(&world).await, 2);
    world.add_method(robin.id, "totp").await;
    world.raise(robin.id, session, AUTHENTICATOR).await.unwrap();
    let before = left(&world, robin.id).await;
    finish(session, typed.clone()).await.unwrap();
    accounts.finish_sending().await;
    assert_eq!(unverified(&world).await, 1);
    assert_eq!(left(&world, robin.id).await, before);
    assert_eq!(world.live(robin.id).await, [session]);
    assert_eq!(world.version(robin.id).await, 0);
    assert_eq!(
        mail.named(address),
        Some(vec![
            Method::Password,
            Method::Authenticator,
            Method::Passkey,
            Method::Google
        ])
    );
    let again = finish(session, typed).await;
    assert_eq!(code(&again), "auth.email_totp.no_active_code");

    // Verified already: it says yes, and nobody is told twice.
    next_hour(&world).await;
    start(session).await.unwrap();
    let sent = mail.len();
    finish(session, mail.code(address)).await.unwrap();
    accounts.finish_sending().await;
    assert_eq!(mail.len(), sent);

    // The message is about something done, so failing to send it changes nothing.
    accounts
        .verify_email_start(me(), sam.id, sams)
        .await
        .unwrap();
    let typed = mail.code("sam@acme.example");
    *mail.answer.lock().unwrap() = Err(MailError::NotSent);
    let done = accounts
        .verify_email_finish(me(), sam.id, sams, &typed)
        .await;
    assert_eq!(done, Ok(()));
    accounts.finish_sending().await;
    assert_eq!(unverified(&world).await, 0);

    // The address changed after the code was sent.
    exec(
        pool,
        "UPDATE auth.users SET email_verified_at = NULL".to_string(),
    )
    .await;
    *mail.answer.lock().unwrap() = Ok(());
    next_hour(&world).await;
    accounts
        .verify_email_start(me(), sam.id, sams)
        .await
        .unwrap();
    let typed = mail.code("sam@acme.example");
    exec(
        pool,
        "UPDATE auth.users SET email = 'x@acme.example' WHERE email LIKE 'sam@%'".to_string(),
    )
    .await;
    let late = accounts
        .verify_email_finish(me(), sam.id, sams, &typed)
        .await;
    assert_eq!(code(&late), "auth.email_totp.no_active_code");
    assert_eq!(unverified(&world).await, 2);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn whoever_was_there_first_cannot_add_a_method_as_the_address_is_proved() {
    let world = World::new().await;
    let pool = world.pool();
    let accounts = &world.accounts;
    let robin = world.person("robin", &["learner"]).await;
    let sam = world.person("sam", &["learner"]).await;
    let theirs = world.sign_in(&robin).await.session;
    let sams = world.sign_in(&sam).await.session;
    let may_add = |session| async move {
        let mut tx = pool.begin().await.unwrap();
        accounts.may_add_method(&mut tx, robin.id, session).await
    };
    assert_eq!(code(&may_add(theirs).await), "auth.email_not_verified");

    // The request arrives while the owner's proof is being recorded, and waits for it.
    let mut owner = pool.begin().await.unwrap();
    accounts
        .address_proved(
            &mut owner,
            robin.id,
            "robin@acme.example",
            AddressProof::Reset,
        )
        .await
        .unwrap();
    let (late, ()) = tokio::join!(may_add(theirs), async {
        waiting(pool, 1).await;
        owner.commit().await.unwrap();
    });
    assert_eq!(code(&late), "auth.session_revoked");

    world.add_method(robin.id, "password").await;
    let own = world.sign_in(&robin).await.session;
    assert_eq!(code(&may_add(own).await), "ok");
    assert_eq!(code(&may_add(sams).await), "auth.session_revoked");
    let mut conn = pool.acquire().await.unwrap();
    let outside = accounts.may_add_method(&mut conn, robin.id, own).await;
    assert!(matches!(outside, Err(FlowError::Unavailable(_))));
    drop(conn);
    exec(pool, "UPDATE auth.users SET status = 'suspended'".into()).await;
    assert_eq!(code(&may_add(own).await), "auth.account_suspended");
    world.done().await;
}
