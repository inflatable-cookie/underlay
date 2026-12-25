//! Postgres tests for signing in with a scripted Google. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::google_
//! ```

use serde_json::{json, Value};
use underlay_core::Uuid;

use super::code_tests::*;
use super::email_entry_tests::*;
use super::google_support::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_race_tests::{make, waiting, Change, CHANGES};
use super::session_tests::*;
use super::*;
use crate::SecretCipher;

const ROBIN: &str = "robin@acme.example";
const GONE: &str = "auth.challenge_invalid";
const FAILED: &str = "auth.oauth_error";
const MORE: &str = "auth.2fa_required";

/// Link a Google ID, as an earlier sign-in did.
pub(super) async fn link(world: &World, account: Uuid, google_id: &str) -> Uuid {
    let credential = world.add_method(account, "oauth_google").await;
    exec(
        world.pool(),
        format!(
            "UPDATE auth.credential SET metadata = '{{\"google_user_id\": \"{google_id}\"}}' \
             WHERE id = '{credential}'"
        ),
    )
    .await;
    credential
}

fn needs_code(result: &Result<SignIn, FlowError>) -> Uuid {
    match result {
        Ok(SignIn::NeedsEmailCode(pending)) => pending.attempt_id,
        other => panic!("{other:?}"),
    }
}

async fn confirm(
    accounts: &Accounts<Acme>,
    back: &Back,
    attempt: Uuid,
    typed: &str,
) -> Result<SignedIn, FlowError> {
    let answers = Answers::default();
    accounts
        .google_confirm(me(), back.cookie.as_deref(), attempt, typed, Some(&answers))
        .await
}

async fn rows(world: &World) -> [i64; 4] {
    let pool = world.pool();
    [
        count(pool, "auth.users").await,
        count(pool, "auth.credential").await,
        count(pool, "auth.session").await,
        count(pool, "auth.users WHERE email_verified_at IS NOT NULL").await,
    ]
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn only_an_address_google_speaks_for_joins_or_creates_without_a_code() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    let who = |id: &str, address: &str, verified: Value, hd: Value| {
        GooglePerson::from_profile(
            json!({ "sub": id, "email": address, "email_verified": verified, "hd": hd }),
        )
    };
    // Whether it needs a code, for an address with an account and then one without.
    for (n, (domain, marked, hd, speaks)) in [
        ("gmail.com", json!(true), Value::Null, true),
        ("GMail.com", json!(true), Value::Null, true),
        ("acme.example", json!(true), json!("acme.example"), true),
        ("acme.example", json!(true), Value::Null, false),
        ("acme.example", json!(true), json!(""), false),
        ("notgmail.com", json!(true), Value::Null, false),
        ("gmail.com.example", json!(true), Value::Null, false),
        ("gmail.com", json!(false), Value::Null, false),
        ("gmail.com", Value::Null, Value::Null, false),
        ("acme.example", json!(false), json!("acme.example"), false),
    ]
    .into_iter()
    .enumerate()
    {
        for known in [true, false] {
            next_hour(&world).await;
            let case = format!("{domain} {marked} {hd} {known}");
            let address = format!("P{n}{known}@{domain}");
            let folded = fold_address(&address);
            if known {
                let account = super::postgres_tests::add_user(pool, &folded).await;
                exec(
                    pool,
                    format!("INSERT INTO auth.acme_role VALUES ('{account}', 'learner')"),
                )
                .await;
            }
            let person = who(&case, &address, marked.clone(), hd.clone());
            let back = google.visit(&accounts, &person).await;
            let before = rows(&world).await;
            let result = finish(&accounts, &back).await;
            let signed_in = if speaks {
                done(result)
            } else {
                let attempt = needs_code(&result);
                accounts.finish_sending().await;
                assert_eq!(rows(&world).await, before, "{case}");
                let typed = mail.code(&folded);
                let refused = confirm(&accounts, &back, attempt, &wrong(&typed)).await;
                assert_eq!(code(&refused), INVALID);
                let signed_in = confirm(&accounts, &back, attempt, &typed).await.unwrap();
                let again = confirm(&accounts, &back, attempt, &typed).await;
                assert_eq!(code(&again), INVALID, "{case}");
                signed_in
            };
            let outcome = if known {
                AuthOutcome::Signin
            } else {
                AuthOutcome::Signup
            };
            assert_eq!(signed_in.auth_outcome, outcome, "{case}");
            assert_eq!(signed_in.methods, [Method::Google]);
            assert_eq!(signed_in.first_proof.is_some(), known, "{case}");
            assert!(verified(&world, signed_in.account).await, "{case}");
            // Every join is told, and nothing else is.
            accounts.finish_sending().await;
            let told = usize::from(known);
            assert_eq!(mail.added(&folded).await.len(), told, "{case}");
            let status = accounts.google_status(signed_in.account).await.unwrap();
            assert_eq!(status.unwrap().address.as_deref(), Some(&*folded));
            // From now on the ID is enough, whatever Google says about the address.
            let person = who(&case, "other@mail.example", json!(false), Value::Null);
            let again = done(google.sign_in(&accounts, &person).await);
            assert_eq!(again.account, signed_in.account, "{case}");
        }
    }
    assert_eq!(count(pool, "auth.state").await, 0);
    let asked = world.acme.heard.lock().unwrap().join("\n");
    assert!(asked.contains("method: Google"), "{asked}");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_callback_works_once_and_only_in_the_browser_that_started() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _, google) = with_google(&world).await;
    let thief = workspace("thief", "thief@acme.example");
    let start = async |cookie: Option<&str>| accounts.google_start(me(), cookie).await.unwrap();

    let authorization = start(None).await.authorization_url;
    let url = url::Url::parse(&authorization).unwrap();
    assert!(!url.query_pairs().any(|(key, _)| key == "access_type"));

    // The victim's browser has no cookie, one of its own, or one it was never given.
    let sent = google.visit(&accounts, &thief).await;
    let theirs = start(None).await.cookie.expose().to_string();
    let none = String::new();
    for cookie in [None, Some(theirs.clone()), Some(none), Some("x".repeat(43))] {
        let followed = Back {
            cookie,
            ..sent.clone()
        };
        assert_eq!(code(&finish(&accounts, &followed).await), GONE);
    }
    // The state has to be the one it was sent with.
    for state in ["", "x", &format!("{}x", sent.state), &"é".repeat(9999)] {
        let forged = Back {
            state: state.to_string(),
            ..sent.clone()
        };
        assert_eq!(code(&finish(&accounts, &forged).await), GONE);
    }
    assert_eq!(rows(&world).await, [0; 4]);
    assert_eq!(*google.asked.lock().unwrap(), [] as [&str; 0]);
    // None of that used it up for the browser that started. Then it is used up.
    done(finish(&accounts, &sent).await);
    assert_eq!(code(&finish(&accounts, &sent).await), GONE);

    // Another code cannot be put in place of the one that belongs to this state, nor
    // does a refused one leave the state usable.
    let mine = google.visit(&accounts, &workspace("mine", ROBIN)).await;
    let other = google.visit(&accounts, &thief).await;
    let swapped = Back {
        code: other.code.clone(),
        ..mine.clone()
    };
    assert_eq!(code(&finish(&accounts, &swapped).await), FAILED);
    assert_eq!(code(&finish(&accounts, &mine).await), GONE);

    // Two tabs share the cookie, and both work. A cookie that is not ours is replaced.
    let first = start(None).await;
    let cookie = first.cookie.expose().to_string();
    let second = start(Some(&cookie)).await;
    assert_eq!(second.cookie.expose(), cookie);
    let (first, second) = (
        google.agree_start(&first, &thief),
        google.agree_start(&second, &thief),
    );
    assert_ne!(first.state, second.state);
    done(finish(&accounts, &second).await);
    done(finish(&accounts, &first).await);
    for odd in ["", "a; b", &"x".repeat(44)] {
        assert_ne!(start(Some(odd)).await.cookie.expose(), odd);
    }

    // Too late.
    let late = google.visit(&accounts, &thief).await;
    let life = "auth.state WHERE expires_at > now() + interval '15 minutes'";
    assert_eq!(count(pool, life).await, 0);
    exec(pool, "UPDATE auth.state SET expires_at = now()".into()).await;
    assert_eq!(code(&finish(&accounts, &late).await), GONE);

    // A start is counted for its IP.
    next_hour(&world).await;
    let most = world.accounts.settings.codes().guesses_per_ip;
    for _ in 0..most {
        start(None).await;
    }
    let refused = accounts.google_start(me(), None).await;
    assert_eq!(code(&refused), "auth.rate_limited");
    accounts.google_start(stranger(1), None).await.unwrap();

    // Without Google, and without the secret that hides the cookie.
    let (bare, _) = whole(world.accounts.clone());
    let refused = bare.google_start(me(), None).await;
    assert_eq!(code(&refused), "auth.bad_request");
    assert_eq!(code(&finish(&bare, &sent).await), "auth.bad_request");
    let silent = google.serves(world.accounts.clone());
    let failed = silent.google_start(me(), None).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn when_google_says_no_or_nonsense_nobody_is_signed_in() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _, google) = with_google(&world).await;
    let robin = member(&world, "robin", &["learner"]).await;
    link(&world, robin.id, "robin").await;
    let who = workspace("robin", ROBIN);
    let before = rows(&world).await;

    for (error, with_code, expected) in [
        (Some("access_denied"), false, "auth.oauth_access_denied"),
        (Some("access_denied"), true, "auth.oauth_access_denied"),
        (Some("server_error"), true, FAILED),
        (Some(""), true, FAILED),
        (None, false, FAILED),
    ] {
        let mut back = google.visit(&accounts, &who).await;
        back.error = error.map(str::to_string);
        back.code = back.code.filter(|_| with_code);
        assert_eq!(code(&finish(&accounts, &back).await), expected);
        assert_eq!(code(&finish(&accounts, &back).await), GONE);
    }
    assert_eq!(*google.asked.lock().unwrap(), [] as [&str; 0]);

    let id = |id: Value| json!({ "sub": id, "email": ROBIN, "email_verified": true }).to_string();
    let token = r#"{"access_token":"x"}"#;
    let mut replies = vec![
        ("/token", 200, String::new()),
        ("/token", 200, "<html>".into()),
        ("/token", 200, "{}".into()),
        ("/token", 200, r#"{"access_token":null}"#.into()),
        ("/token", 200, r#"{"access_token":"forged"}"#.into()),
        ("/token", 400, token.into()),
        ("/token", 302, token.into()),
        ("/token", 503, token.into()),
    ];
    for (status, reply) in [
        (200, String::new()),
        (200, "[]".into()),
        (200, "{}".into()),
        (200, id(Value::Null)),
        (200, id(json!(""))),
        (200, id(json!(7))),
        (200, id(json!("r\u{f6}bin"))),
        (200, id(json!("9".repeat(256)))),
        // A verified address is `true`, and nothing that looks like it.
        (
            200,
            json!({ "sub": "robin", "email_verified": "true" }).to_string(),
        ),
        (401, id(json!("robin"))),
        (500, id(json!("robin"))),
        // An ID that is new here, with no address to go by.
        (200, json!({ "sub": "new" }).to_string()),
        (
            200,
            json!({ "sub": "new", "email": "a@x, b@x", "email_verified": true, "hd": "x" })
                .to_string(),
        ),
        (
            200,
            json!({ "sub": "new", "email": "", "email_verified": true }).to_string(),
        ),
    ] {
        replies.push(("/userinfo", status, reply));
    }
    for (path, status, reply) in replies {
        next_hour(&world).await;
        let back = google.visit(&accounts, &who).await;
        let said = [(path, (status, reply.clone()))];
        *google.says.lock().unwrap() = said.into_iter().collect();
        let refused = finish(&accounts, &back).await;
        assert_eq!(code(&refused), FAILED, "{path} {status} {reply}");
        google.says.lock().unwrap().clear();
    }

    // Slow at each of its two answers, and then not there at all. Nothing is locked or
    // left open while it is asked.
    for path in ["/token", "/userinfo"] {
        next_hour(&world).await;
        let back = google.visit(&accounts, &who).await;
        google.hold(path);
        let (refused, ()) = tokio::join!(finish(&accounts, &back), async {
            google.asked_for(path).await;
            let open = "pg_stat_activity WHERE datname = current_database() \
                        AND state = 'idle in transaction'";
            assert_eq!(count(pool, open).await, 0);
        });
        assert_eq!(code(&refused), FAILED);
        google.let_go();
    }
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", nobody.local_addr().unwrap());
    drop(nobody);
    let back = google.visit(&accounts, &who).await;
    let mut down = google.clone();
    down.url = url;
    let refused = finish(&down.serves(accounts.clone()), &back).await;
    assert_eq!(code(&refused), FAILED);

    let [users, credentials, _, verified] = rows(&world).await;
    assert_eq!(
        [users, credentials, verified],
        [before[0], before[1], before[3]]
    );
    // The next one works.
    done(google.sign_in(&accounts, &who).await);
    // An ID that is known needs no address.
    let bare = GooglePerson::from_profile(json!({ "sub": "robin" }));
    assert_eq!(
        done(google.sign_in(&accounts, &bare).await).account,
        robin.id
    );
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_first_proof_by_google_removes_what_was_there_before() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    // Joining, joining with a code, and an ID that is linked already.
    for how in ["join", "code", "linked"] {
        next_hour(&world).await;
        let who = world.person(how, &["learner"]).await;
        let address = format!("{how}@acme.example");
        world.add_method(who.id, "passkey").await;
        let theirs = world.sign_in(&who).await;
        let mut gone = vec!["Password", "Passkey"];
        if how == "linked" {
            link(&world, who.id, how).await;
        } else {
            // Someone else's link, planted on the address.
            link(&world, who.id, &format!("thief of {how}")).await;
            gone.push("Google");
        }
        let person = if how == "code" {
            elsewhere(how, &address)
        } else {
            workspace(how, &address)
        };
        let from = world.acme.heard.lock().unwrap().len();
        let back = google.visit(&accounts, &person).await;
        let signed_in = match finish(&accounts, &back).await {
            Ok(SignIn::NeedsEmailCode(pending)) if how == "code" => {
                accounts.finish_sending().await;
                let typed = mail.code(&address);
                confirm(&accounts, &back, pending.attempt_id, &typed).await
            }
            result => Ok(done(result)),
        };
        let signed_in = signed_in.unwrap();
        assert_eq!(signed_in.account, who.id);
        let first = signed_in.first_proof.unwrap();
        assert_eq!(first.removed.len(), gone.len(), "{how}: {first:?}");
        assert_eq!(first.kept, []);
        assert!(verified(&world, who.id).await);
        assert_eq!(world.live(who.id).await, [signed_in.session], "{how}");
        let refreshed = accounts.refresh(me(), &theirs.tokens.refresh_token).await;
        assert_eq!(code(&refreshed), "auth.session_revoked");
        let left = format!(
            "auth.credential WHERE user_id = '{}' AND metadata ->> 'google_user_id' = '{how}'",
            who.id
        );
        assert_eq!(count(pool, &left).await, 1);
        let all = format!("auth.credential WHERE user_id = '{}'", who.id);
        assert_eq!(count(pool, &all).await, 1, "{how}");
        let heard = world.acme.heard.lock().unwrap()[from..].join("\n");
        for method in gone {
            let told = format!("MethodRemoved({method})");
            assert!(heard.contains(&told), "{how}: {heard}");
        }
        assert_eq!(heard.contains("MethodAdded(Google)"), how != "linked");
        // The older link does not sign in to it again.
        if how != "linked" {
            let thief = GooglePerson::from_profile(json!({ "sub": format!("thief of {how}") }));
            assert_eq!(code(&google.sign_in(&accounts, &thief).await), FAILED);
        }
        // It happens once.
        world.add_method(who.id, "password").await;
        let again = done(google.sign_in(&accounts, &person).await);
        assert_eq!(again.first_proof, None);
        assert_eq!(count(pool, &all).await, 2);
    }

    // A different address proves nothing about this one, and one that Google does not
    // speak for verifies nothing, though the ID signs in.
    let who = world.person("odd", &["learner"]).await;
    link(&world, who.id, "odd").await;
    for person in [
        workspace("odd", "even@acme.example"),
        elsewhere("odd", "odd@acme.example"),
        GooglePerson::from_profile(
            json!({ "sub": "odd", "email": "odd@acme.example", "email_verified": false,
                "hd": "acme.example" }),
        ),
    ] {
        next_hour(&world).await;
        let signed_in = done(google.sign_in(&accounts, &person).await);
        assert_eq!(signed_in.account, who.id);
        assert_eq!(signed_in.first_proof, None, "{person:?}");
        assert!(!verified(&world, who.id).await, "{person:?}");
    }
    let methods = format!("auth.credential WHERE user_id = '{}'", who.id);
    assert_eq!(count(pool, &methods).await, 2);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_second_factor_refuses_joining_and_a_linked_id_then_verifies_nothing() {
    let world = World::new().await;
    let (accounts, mail, google) = with_google(&world).await;
    let mut n = 0;
    for (role, factor, signs_in) in [
        ("ForAreas/Never", "totp", true),
        ("ForAreas/Never", "passkey", true),
        ("Always/Never", "totp", false),
        ("Always/Never", "passkey", false),
        ("WhenEnrolled/Never", "totp", false),
    ] {
        for proved in [false, true] {
            n += 1;
            next_hour(&world).await;
            let case = format!("{role} {factor} {proved}");
            let who = world.person(&format!("p{n}"), &[role]).await;
            let address = format!("p{n}@acme.example");
            world.add_method(who.id, factor).await;
            if proved {
                verify(&world, who.id).await;
            }
            let session = world.live(who.id).await;
            let before = everything_but_time(&world).await;
            let joined = google.sign_in(&accounts, &workspace(&case, &address)).await;
            assert_eq!(code(&joined), MORE, "{case}");
            // The same after a code: it is no second factor.
            let back = google.visit(&accounts, &elsewhere(&case, &address)).await;
            let attempt = needs_code(&finish(&accounts, &back).await);
            accounts.finish_sending().await;
            let joined = confirm(&accounts, &back, attempt, &mail.code(&address)).await;
            assert_eq!(code(&joined), MORE, "{case}");
            assert_eq!(everything_but_time(&world).await, before, "{case}");
            assert_eq!(world.live(who.id).await, session);

            link(&world, who.id, &case).await;
            let linked = google.sign_in(&accounts, &workspace(&case, &address)).await;
            assert_eq!(
                next(&linked),
                if signs_in { "done" } else { MORE },
                "{case}"
            );
            if let Ok(SignIn::Done(signed_in)) = linked {
                assert_eq!(signed_in.first_proof, None);
                assert_eq!(signed_in.second_factor.raised_until, None);
                assert!(signed_in.second_factor.enrolled);
            }
            assert_eq!(verified(&world, who.id).await, proved, "{case}");
            let methods = format!("auth.credential WHERE user_id = '{}'", who.id);
            assert_eq!(count(world.pool(), &methods).await, 3);
        }
    }
    accounts.finish_sending().await;
    assert_eq!(mail.added("p1@acme.example").await, []);

    // The policy does not allow Google at all, for someone new here too.
    next_hour(&world).await;
    let who = member(&world, "staff", &["no entry"]).await;
    let person = workspace("staff", "staff@acme.example");
    assert_eq!(code(&google.sign_in(&accounts, &person).await), MORE);
    link(&world, who.id, "staff").await;
    assert_eq!(code(&google.sign_in(&accounts, &person).await), MORE);
    let hired = Answers {
        role: Some("staff".into()),
        ..Answers::default()
    };
    let back = google
        .visit(&accounts, &workspace("hired", "hired@acme.example"))
        .await;
    let before = everything_but_time(&world).await;
    let refused = accounts
        .google_finish(me(), &back.callback(), Some(&hired))
        .await;
    assert_eq!(code(&refused), MORE);
    assert_eq!(everything_but_time(&world).await, before);
    world.done().await;
}

/// Accounts, methods and sessions.
async fn everything_but_time(world: &World) -> String {
    sqlx::query_scalar(
        "SELECT concat((SELECT jsonb_agg(u ORDER BY id) FROM auth.users AS u),
                       (SELECT jsonb_agg(c ORDER BY id) FROM auth.credential AS c),
                       (SELECT jsonb_agg(s ORDER BY id) FROM auth.session AS s),
                       (SELECT jsonb_agg(a) FROM auth.acme_audit AS a))",
    )
    .fetch_one(world.pool())
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_verified_address_keeps_its_methods_and_its_link() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    let robin = member(&world, "robin", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
    let person = workspace("robin", ROBIN);
    // The product's step fails: nothing is left behind, and nobody is told.
    let before = everything_but_time(&world).await;
    *world.acme.broken.lock().unwrap() = true;
    let failed = google.sign_in(&accounts, &person).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    *world.acme.broken.lock().unwrap() = false;
    assert_eq!(everything_but_time(&world).await, before);
    accounts.finish_sending().await;
    assert_eq!(mail.told(ROBIN).await, [] as [&str; 0]);

    let joined = done(google.sign_in(&accounts, &person).await);
    assert_eq!((joined.account, joined.first_proof), (robin.id, None));
    accounts.finish_sending().await;
    assert_eq!(mail.added(ROBIN).await, [Method::Google]);
    assert_eq!(world.live(robin.id).await.len(), 2);
    assert!(world.live(robin.id).await.contains(&session));
    assert_eq!(world.version(robin.id).await, 0);
    let stored = "auth.credential WHERE type = 'oauth_google' AND last_used_at IS NOT NULL \
                  AND secret_encrypted = 'oauth:no-refresh-token' \
                  AND metadata = '{\"type\": \"oauth_google\", \"scopes\": [], \
                                   \"google_user_id\": \"robin\"}'";
    assert_eq!(count(pool, stored).await, 1);

    // Another Google account for the same address does not take its place, with or
    // without a code.
    let other = google.sign_in(&accounts, &workspace("other", ROBIN)).await;
    assert_eq!(code(&other), "auth.oauth_already_connected");
    let back = google.visit(&accounts, &elsewhere("other", ROBIN)).await;
    let attempt = needs_code(&finish(&accounts, &back).await);
    accounts.finish_sending().await;
    let typed = mail.code(ROBIN);
    let refused = confirm(&accounts, &back, attempt, &typed).await;
    assert_eq!(code(&refused), INVALID);

    // An account that may not sign in, joined or linked. After a code it is not said why.
    for (status, expected) in [
        ("suspended", "auth.account_suspended"),
        ("deleted", "auth.account_deleted"),
    ] {
        next_hour(&world).await;
        exec(pool, format!("UPDATE auth.users SET status = '{status}'")).await;
        for id in ["robin", "other"] {
            let refused = google.sign_in(&accounts, &workspace(id, ROBIN)).await;
            assert_eq!(code(&refused), expected, "{id}");
        }
        let refused = confirm(&accounts, &back, attempt, &typed).await;
        assert_eq!(code(&refused), INVALID);
        exec(pool, "UPDATE auth.users SET status = 'active'".into()).await;
    }
    assert_eq!(count(pool, "auth.credential").await, 2);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn the_code_after_google_belongs_to_the_browser_and_to_its_google_account() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    let robin = member(&world, "robin", &["learner"]).await;
    // The reply is the same with and without an account, and nothing says which it is.
    let mut waiting_for = Vec::new();
    for address in [ROBIN, "new@acme.example"] {
        let back = google.visit(&accounts, &elsewhere(address, address)).await;
        let attempt = needs_code(&finish(&accounts, &back).await);
        accounts.finish_sending().await;
        waiting_for.push((back, attempt, mail.code(address)));
    }
    let anon = "auth.state WHERE user_id IS NULL AND session_id IS NULL \
                AND state_type = 'accounts.google_confirm'";
    assert_eq!(count(pool, anon).await, 2);
    let (back, attempt, typed) = &waiting_for[0];
    let (new_back, new_attempt, new_typed) = &waiting_for[1];

    // Another browser gets nowhere with the right code, however often it tries, and nor
    // does another attempt's code. The one that waits is not touched.
    let other = Back {
        cookie: new_back.cookie.clone(),
        ..back.clone()
    };
    let bare = Back {
        cookie: None,
        ..back.clone()
    };
    for _ in 0..20 {
        for browser in [&other, &bare] {
            let refused = confirm(&accounts, browser, *attempt, typed).await;
            assert_eq!(code(&refused), INVALID);
        }
    }
    let unused = "auth.email_code WHERE attempts = 0 AND used_at IS NULL";
    assert_eq!(count(pool, unused).await, 2);
    // It signs in to nothing by itself.
    for (id, typed) in [(*attempt, typed), (*new_attempt, new_typed)] {
        let entered = accounts
            .email_entry_finish(me(), id, typed, None, Some(&Answers::default()))
            .await;
        assert_eq!(code(&entered), INVALID);
    }

    // A stranger with a Google account of their own for that address starts as many as
    // the limits allow, and guesses. The person's code still works.
    for n in 1..=12 {
        let theirs = google
            .visit(&accounts, &elsewhere(&format!("s{n}"), ROBIN))
            .await;
        let result = accounts
            .google_finish(stranger(n), &theirs.callback(), None)
            .await;
        if let Ok(SignIn::NeedsEmailCode(pending)) = result {
            let guess = accounts
                .google_confirm(
                    stranger(n),
                    theirs.cookie.as_deref(),
                    pending.attempt_id,
                    typed,
                    None,
                )
                .await;
            assert_eq!(code(&guess), INVALID);
        } else {
            assert_eq!(code(&result), "auth.rate_limited");
        }
    }
    let signed_in = confirm(&accounts, back, *attempt, typed).await.unwrap();
    assert_eq!(signed_in.account, robin.id);
    accounts.finish_sending().await;
    assert_eq!(mail.added(ROBIN).await, [Method::Google]);

    // The product refuses, or fails. The code stays usable, so the person answers.
    let confirm_new = |answers: Option<Answers>| {
        let accounts = accounts.clone();
        async move {
            accounts
                .google_confirm(
                    me(),
                    new_back.cookie.as_deref(),
                    *new_attempt,
                    new_typed,
                    answers.as_ref(),
                )
                .await
        }
    };
    let refused = confirm_new(None).await;
    assert!(matches!(refused, Err(FlowError::Product(_))), "{refused:?}");
    *world.acme.broken.lock().unwrap() = true;
    let failed = confirm_new(Some(Answers::default())).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    *world.acme.broken.lock().unwrap() = false;
    assert_eq!(count(pool, "auth.users").await, 1);
    let made = confirm_new(Some(Answers::default())).await.unwrap();
    assert_eq!(made.auth_outcome, AuthOutcome::Signup);

    // Too late for what waits, though the code would do.
    next_hour(&world).await;
    let late = elsewhere("late", "late@acme.example");
    let back = google.visit(&accounts, &late).await;
    let attempt = needs_code(&finish(&accounts, &back).await);
    accounts.finish_sending().await;
    exec(pool, "UPDATE auth.state SET expires_at = now()".into()).await;
    let refused = confirm(&accounts, &back, attempt, &mail.code("late@acme.example")).await;
    assert_eq!(code(&refused), INVALID);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn two_ways_in_at_the_same_moment_make_one_account() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    let wait = "CREATE FUNCTION auth.wait() RETURNS trigger LANGUAGE plpgsql AS \
                $$ BEGIN PERFORM pg_advisory_xact_lock(7); RETURN NEW; END $$";
    exec(pool, wait.into()).await;
    let stop = "CREATE TRIGGER wait BEFORE INSERT ON auth.session \
                FOR EACH ROW EXECUTE FUNCTION auth.wait()";
    exec(pool, stop.into()).await;
    let gate = async || {
        let mut gate = pool.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(7)")
            .execute(&mut *gate)
            .await
            .unwrap();
        gate
    };

    // An emailed code and Google, in both orders. The first stops with its account stored
    // and not committed, and the second is waiting for it when it goes on.
    for google_first in [true, false] {
        next_hour(&world).await;
        let address = format!("p{google_first}@acme.example");
        let sent = send(&world, &accounts, &mail, &address).await;
        let back = google
            .visit(&accounts, &workspace(&address, &address))
            .await;
        let held = gate().await;
        let by_google = async {
            if !google_first {
                waiting(pool, 1).await;
            }
            finish(&accounts, &back).await
        };
        let by_code = async {
            if google_first {
                waiting(pool, 1).await;
            }
            sent.enter(&accounts).await
        };
        let (by_google, by_code, ()) = tokio::join!(by_google, by_code, async {
            waiting(pool, 2).await;
            held.commit().await.unwrap();
        });
        let (by_google, by_code) = (done(by_google), by_code.unwrap());
        assert_eq!(by_google.account, by_code.account);
        assert_eq!(by_google.auth_outcome == AuthOutcome::Signup, google_first);
        assert_eq!(by_code.auth_outcome == AuthOutcome::Signup, !google_first);
        assert_eq!((by_google.first_proof, by_code.first_proof), (None, None));
        let made = format!("auth.users WHERE email = '{address}'");
        assert_eq!(count(pool, &made).await, 1);
        assert_eq!(code(&sent.enter(&accounts).await), INVALID);
        // Joining an account that the code made is told. Making one is not.
        accounts.finish_sending().await;
        assert_eq!(mail.added(&address).await.is_empty(), google_first);
    }

    // One Google account in two browsers: with one address, new or known, and with two.
    for (n, known, addresses) in [(0, false, 1), (1, true, 1), (2, false, 2)] {
        next_hour(&world).await;
        let first = format!("q{n}@acme.example");
        let second = if addresses == 2 {
            format!("r{n}@acme.example")
        } else {
            first.clone()
        };
        if known {
            member(&world, &format!("q{n}"), &["learner"]).await;
        }
        let users = count(pool, "auth.users").await;
        let id = format!("id{n}");
        let one = google.visit(&accounts, &workspace(&id, &first)).await;
        let two = google.visit(&accounts, &workspace(&id, &second)).await;
        let held = gate().await;
        let (a, b, ()) = tokio::join!(finish(&accounts, &one), finish(&accounts, &two), async {
            waiting(pool, 2).await;
            held.commit().await.unwrap();
        });
        let (a, b) = (done(a), done(b));
        assert_eq!(a.account, b.account, "{n}");
        let links = format!("auth.credential WHERE metadata ->> 'google_user_id' = '{id}'");
        assert_eq!(count(pool, &links).await, 1);
        let made = i64::from(!known);
        assert_eq!(count(pool, "auth.users").await, users + made, "{n}");
        accounts.finish_sending().await;
        assert_eq!(mail.added(&first).await.len(), usize::from(known), "{n}");
    }

    // Two Google accounts for one address: one joins, and the other hears why not.
    next_hour(&world).await;
    let one = google
        .visit(&accounts, &workspace("one", "both@acme.example"))
        .await;
    let two = google
        .visit(&accounts, &workspace("two", "both@acme.example"))
        .await;
    let held = gate().await;
    let (a, b, ()) = tokio::join!(finish(&accounts, &one), finish(&accounts, &two), async {
        waiting(pool, 2).await;
        held.commit().await.unwrap();
    });
    let mut results = [next(&a), next(&b)];
    results.sort_unstable();
    assert_eq!(results, ["auth.oauth_already_connected", "done"]);
    exec(pool, "DROP TRIGGER wait ON auth.session".into()).await;

    // One callback, or one code after Google, sent twice at once.
    next_hour(&world).await;
    let back = google
        .visit(&accounts, &workspace("twice", "twice@acme.example"))
        .await;
    let (a, b) = tokio::join!(finish(&accounts, &back), finish(&accounts, &back));
    let mut results = [next(&a), next(&b)];
    results.sort_unstable();
    assert_eq!(results, [GONE, "done"]);
    let person = elsewhere("again", "again@acme.example");
    let back = google.visit(&accounts, &person).await;
    let attempt = needs_code(&finish(&accounts, &back).await);
    accounts.finish_sending().await;
    let typed = mail.code("again@acme.example");
    let (a, b) = tokio::join!(
        confirm(&accounts, &back, attempt, &typed),
        confirm(&accounts, &back, attempt, &typed)
    );
    let mut results = [code(&a), code(&b)];
    results.sort_unstable();
    assert_eq!(results, [INVALID, "ok"]);

    // Everyone at once, for one new address: two tabs, a second Google account's code and
    // an emailed code. One account, and a clear answer each.
    next_hour(&world).await;
    let address = "all@acme.example";
    let sent = send(&world, &accounts, &mail, address).await;
    let one = google.visit(&accounts, &workspace("all", address)).await;
    let two = google.visit(&accounts, &workspace("all", address)).await;
    let (a, b, c) = tokio::join!(
        finish(&accounts, &one),
        finish(&accounts, &two),
        sent.enter(&accounts)
    );
    let account = c.unwrap().account;
    assert_eq!([done(a).account, done(b).account], [account; 2]);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_while_google_signs_someone_in_wins() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    for (n, change) in CHANGES.into_iter().enumerate() {
        for how in ["linked", "join", "code"] {
            next_hour(&world).await;
            let case = format!("{change:?} {how}");
            let who = world.person(&format!("p{n}{how}"), &["learner"]).await;
            let address = format!("p{n}{how}@acme.example");
            if how == "linked" {
                link(&world, who.id, &case).await;
            }
            let person = if how == "code" {
                elsewhere(&case, &address)
            } else {
                workspace(&case, &address)
            };
            let back = google.visit(&accounts, &person).await;
            let mut tx = pool.begin().await.unwrap();
            let result = if how == "code" {
                let attempt = needs_code(&finish(&accounts, &back).await);
                accounts.finish_sending().await;
                let typed = mail.code(&address);
                make(&accounts, &mut tx, who.id, change).await;
                let (result, ()) =
                    tokio::join!(confirm(&accounts, &back, attempt, &typed), async {
                        waiting(pool, 1).await;
                        tx.commit().await.unwrap();
                    });
                code(&result).to_string()
            } else {
                make(&accounts, &mut tx, who.id, change).await;
                let (result, ()) = tokio::join!(finish(&accounts, &back), async {
                    waiting(pool, 1).await;
                    tx.commit().await.unwrap();
                });
                next(&result)
            };
            // Google has only just said who this is, so what matters is the account as it
            // is now. A code was sent before the change, and is closed by it.
            let expected = match change {
                _ if how == "code" => INVALID,
                Change::Suspended => "auth.account_suspended",
                Change::Roles => MORE,
                _ => "done",
            };
            assert_eq!(result, expected, "{case}");
            let live = world.live(who.id).await.len();
            assert_eq!(live, usize::from(expected == "done"), "{case}");
            assert_eq!(verified(&world, who.id).await, expected == "done", "{case}");
        }
    }

    // The address moves away. Joining goes to whoever has it now, which is nobody.
    let who = world.person("moving", &["learner"]).await;
    let person = workspace("moving", "moving@acme.example");
    let back = google.visit(&accounts, &person).await;
    let mut tx = pool.begin().await.unwrap();
    make(&accounts, &mut tx, who.id, Change::Address).await;
    let (result, ()) = tokio::join!(finish(&accounts, &back), async {
        waiting(pool, 1).await;
        tx.commit().await.unwrap();
    });
    let signed_in = done(result);
    assert_ne!(signed_in.account, who.id);
    assert_eq!(world.live(who.id).await, []);

    // The link goes to another Google account while its first one signs in.
    let who = member(&world, "swapped", &["learner"]).await;
    link(&world, who.id, "swapped").await;
    let person = elsewhere("swapped", "swapped@acme.example");
    let back = google.visit(&accounts, &person).await;
    let mut tx = pool.begin().await.unwrap();
    lock_accounts(&mut tx, &[who.id]).await.unwrap();
    let swap = "UPDATE auth.credential SET metadata = '{\"google_user_id\": \"new\"}' \
                WHERE metadata ->> 'google_user_id' = 'swapped'";
    sqlx::query(swap).execute(&mut *tx).await.unwrap();
    let (result, ()) = tokio::join!(finish(&accounts, &back), async {
        waiting(pool, 1).await;
        tx.commit().await.unwrap();
    });
    needs_code(&result);
    assert_eq!(world.live(who.id).await, []);

    // Two sign-ins and a change on one account, in any order: no deadlock reaches anyone.
    let who = member(&world, "busy", &["learner"]).await;
    link(&world, who.id, "busy").await;
    for _ in 0..5 {
        next_hour(&world).await;
        let person = workspace("busy", "busy@acme.example");
        let one = google.visit(&accounts, &person).await;
        let two = google.visit(&accounts, &person).await;
        let sent = send(&world, &accounts, &mail, "busy@acme.example").await;
        let (a, b, c, ()) = tokio::join!(
            finish(&accounts, &one),
            finish(&accounts, &two),
            sent.enter(&accounts),
            async {
                let mut tx = pool.begin().await.unwrap();
                make(&accounts, &mut tx, who.id, Change::SignedOutEverywhere).await;
                tx.commit().await.unwrap();
            }
        );
        assert_eq!([done(a).account, done(b).account], [who.id; 2]);
        assert!(["ok", INVALID].contains(&code(&c)));
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn nothing_of_googles_is_stored_logged_or_printed() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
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
    let mut secret = vec![
        CLIENT_SECRET.to_string(),
        "token-of-".into(),
        "id-token-of-google".into(),
        "refresh-of-google".into(),
    ];
    let mut stored = String::new();
    // Each way to be refused, and each way through.
    for (n, person) in [
        workspace("google-id-0", "zed0@acme.example"),
        elsewhere("google-id-1", "zed1@acme.example"),
        GooglePerson::from_profile(json!({ "sub": "google-id-2", "email": "zed2 @acme.example" })),
        workspace("google-id-3", "zed3@acme.example"),
    ]
    .iter()
    .enumerate()
    {
        let start = accounts.google_start(me(), None).await.unwrap();
        printed += &format!("{start:?}");
        let back = google.agree_start(&start, person);
        printed += &format!("{:?}", back.callback());
        secret.extend([
            start.cookie.expose().to_string(),
            back.state.clone(),
            back.code.clone().unwrap(),
        ]);
        let verifier = accounts.pkce_verifier(&back.state, start.cookie.expose());
        secret.push(verifier.unwrap());
        stored += &everything(pool).await;
        if n == 3 {
            google.says.lock().unwrap().insert(
                "/userinfo",
                (200, r#"{"email":"zed3@acme.example"}"#.to_string()),
            );
        }
        let result = finish(&accounts, &back).await;
        printed += &format!("{result:?}");
        // While the code is out, only the code's own row holds the address.
        let waits = "SELECT COALESCE(string_agg(state::text, ''), '') FROM auth.state";
        let waits: String = sqlx::query_scalar(waits).fetch_one(pool).await.unwrap();
        assert!(!waits.contains("zed"), "{waits}");
        stored += &everything(pool).await;
        if let Ok(SignIn::NeedsEmailCode(pending)) = &result {
            accounts.finish_sending().await;
            let typed = mail.code("zed1@acme.example");
            for typed in [wrong(&typed), typed] {
                let confirmed = confirm(&accounts, &back, pending.attempt_id, &typed).await;
                printed += &format!("{confirmed:?}");
            }
        }
    }
    stored += &everything(pool).await;
    drop(listening);
    let logged = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("was refused"), "{logged}");
    for secret in &secret {
        for (place, text) in [("log", &logged), ("print", &printed), ("table", &stored)] {
            assert!(!text.contains(secret.as_str()), "{place}: {secret}");
        }
    }
    // Who it was is in no log and nothing printed either. The tables hold the ID, and
    // nothing else of the profile that can be read.
    for person in ["zed", "google-id", "Robin Acme"] {
        assert!(!logged.contains(person), "{person}: {logged}");
        assert!(!printed.contains(person), "{person}: {printed}");
    }
    for other in ["robin-face", "pictures.example"] {
        assert!(!stored.contains(other), "{other}");
    }
    let after = everything(pool).await;
    assert!(after.contains("google-id-0") && !after.contains("Robin Acme"));
    world.done().await;
}

/// Addresses that are only Google's, so nothing else has a reason to store them.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_dump_does_not_show_the_address_of_a_linked_google_account() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _, google) = with_google(&world).await;
    let robin = member(&world, "robin", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
    let shown = async || {
        let status = accounts.google_status(robin.id).await.unwrap();
        status.unwrap().address
    };
    let hidden = async || {
        let dump = everything(pool).await.to_lowercase();
        assert!(dump.contains(ROBIN), "{dump}");
        for part in ["home-of", "work-of", "mail.example"] {
            assert!(!dump.contains(part), "{part}: {dump}");
        }
    };

    let start = accounts.add_google_start(robin.id, session, None, None);
    let person = workspace("robin", "Home-of-robin@mail.example");
    let back = google.agree_start(&start.await.unwrap(), &person);
    hidden().await;
    let callback = back.callback();
    let linked = accounts.add_google_finish(me(), robin.id, session, &callback);
    linked.await.unwrap();
    hidden().await;
    assert_eq!(shown().await.as_deref(), Some("home-of-robin@mail.example"));

    // The same address again changes nothing. Another one replaces it.
    let stored = async || -> (String, chrono::DateTime<chrono::Utc>) {
        sqlx::query_as("SELECT provider_verified_email, updated_at FROM auth.users WHERE id = $1")
            .bind(robin.id.into_inner())
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let before = stored().await;
    done(google.sign_in(&accounts, &person).await);
    assert_eq!(stored().await, before);
    let moved = workspace("robin", "work-of-robin@mail.example");
    done(google.sign_in(&accounts, &moved).await);
    assert_ne!(stored().await.0, before.0);
    hidden().await;
    assert_eq!(shown().await.as_deref(), Some("work-of-robin@mail.example"));

    // Plain text from an older build is not shown, and the next sign-in encrypts it.
    let plain = "UPDATE auth.users SET provider_verified_email = 'work-of-robin@mail.example'";
    exec(pool, plain.into()).await;
    assert_eq!(shown().await, None);
    done(google.sign_in(&accounts, &moved).await);
    hidden().await;
    assert_eq!(shown().await.as_deref(), Some("work-of-robin@mail.example"));

    // Another key is an error, not a link without an address.
    let other = SecretCipher::from_key_string("KEY", &SecretCipher::generate_key()).unwrap();
    let sealed = other.encrypt("work-of-robin@mail.example").unwrap();
    let set = format!("UPDATE auth.users SET provider_verified_email = '{sealed}'");
    exec(pool, set).await;
    let failed = accounts.google_status(robin.id).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    world.done().await;
}
