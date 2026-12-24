//! Postgres tests for linking, showing and removing a Google account. `#[ignore]`d by
//! default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::google_link_tests::
//! ```

use underlay_core::Uuid;

use super::address_change_tests::updated_at;
use super::code_tests::*;
use super::email_entry_tests::*;
use super::google_support::*;
use super::google_tests::link;
use super::password_change_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_race_tests::{hold, make, waiting, CHANGES};
use super::session_tests::*;
use super::*;

const ROBIN: &str = "robin@acme.example";
const GONE: &str = "auth.challenge_invalid";
const TAKEN: &str = "auth.oauth_already_connected";
const LAST: &str = "auth.sign_in_method.last_method";
const STALE: &str = "authenticated_at = now() - interval '16 minutes'";
const ADD: &Purpose = &Purpose::GoogleAdd;
const REMOVE: &Purpose = &Purpose::GoogleRemove;

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_link_takes_the_browser_and_the_session_that_started_it() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    let robin = member(&world, "robin", &["learner"]).await;
    let sam = member(&world, "sam", &["learner"]).await;
    let mine = world.sign_in(&robin).await.session;
    let my_other = world.sign_in(&robin).await.session;
    let sams = world.sign_in(&sam).await.session;
    // Its address need not be the account's.
    let who = elsewhere("robin", "home@mail.example");
    let begin = async || {
        let start = accounts.add_google_start(robin.id, mine, None, None).await;
        google.agree_start(&start.unwrap(), &who)
    };
    let end = async |account, session, back: &Back| {
        let result = accounts
            .add_google_finish(me(), account, session, &back.callback())
            .await;
        code(&result)
    };

    assert_eq!(accounts.google_status(robin.id).await.unwrap(), None);
    let back = begin().await;
    // A link someone was sent: their own session, another of the same person's, or no
    // cookie. Nor does one kind of start pass for the other.
    let bare = Back {
        cookie: None,
        ..back.clone()
    };
    assert_eq!(end(sam.id, sams, &back).await, GONE);
    assert_eq!(end(robin.id, my_other, &back).await, GONE);
    assert_eq!(end(sam.id, mine, &back).await, GONE);
    assert_eq!(end(robin.id, mine, &bare).await, GONE);
    assert_eq!(code(&finish(&accounts, &back).await), GONE);
    let to_sign_in = google.visit(&accounts, &who).await;
    assert_eq!(end(robin.id, mine, &to_sign_in).await, GONE);
    assert_eq!(*google.asked.lock().unwrap(), [] as [&str; 0]);

    // None of that used it up. It verifies nothing, ends nothing and puts nothing out of
    // date, and the person is told at the account's own address.
    let (from, seen) = (so_far(&world), updated_at(&world, robin.id).await);
    assert_eq!(end(robin.id, mine, &back).await, "ok");
    assert_eq!(end(robin.id, mine, &back).await, GONE);
    accounts.finish_sending().await;
    assert_eq!(mail.added(ROBIN).await, [Method::Google]);
    assert_eq!(heard(&world, robin.id, from), ["MethodAdded(Google)"]);
    assert_eq!(world.version(robin.id).await, 0);
    assert_eq!(world.live(robin.id).await.len(), 2);
    assert!(updated_at(&world, robin.id).await > seen);
    let status = accounts.google_status(robin.id).await.unwrap().unwrap();
    assert_eq!(status.address.as_deref(), Some("home@mail.example"));
    let signed_in = done(google.sign_in(&accounts, &who).await);
    assert_eq!(signed_in.account, robin.id);

    // One link for an account, and one account for a Google account.
    let again = accounts.add_google_start(robin.id, mine, None, None).await;
    assert_eq!(code(&again), TAKEN);
    let start = accounts.add_google_start(sam.id, sams, None, None).await;
    let back = google.agree_start(&start.unwrap(), &who);
    assert_eq!(end(sam.id, sams, &back).await, TAKEN);
    assert_eq!(
        count(pool, "auth.credential WHERE type = 'oauth_google'").await,
        1
    );

    // Google says no, and the session ends while Google is asked.
    let start = accounts.add_google_start(sam.id, sams, None, None).await;
    let mut back = google.agree_start(&start.unwrap(), &elsewhere("sam", "sam@mail.example"));
    back.error = Some("access_denied".into());
    assert_eq!(end(sam.id, sams, &back).await, "auth.oauth_access_denied");
    let start = accounts.add_google_start(sam.id, sams, None, None).await;
    let back = google.agree_start(&start.unwrap(), &elsewhere("sam", "sam@mail.example"));
    google.hold("/userinfo");
    let (ended, ()) = tokio::join!(end(sam.id, sams, &back), async {
        google.asked_for("/userinfo").await;
        accounts.end_session(me(), sam.id, sams).await.unwrap();
        google.let_go();
    });
    assert_eq!(ended, "auth.session_revoked");
    let refused = accounts.add_google_start(sam.id, sams, None, None).await;
    assert_eq!(code(&refused), "auth.session_revoked");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn linking_needs_a_verified_address_and_a_fresh_sign_in_or_proof() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    let robin = world.person("robin", &["ForAreas/Never"]).await;
    set_password(&world, robin.id, PASSWORD).await;
    let session = world.sign_in(&robin).await.session;
    let start = async |proof| {
        accounts
            .add_google_start(robin.id, session, proof, None)
            .await
    };
    let role = |role: &str| format!("UPDATE auth.acme_role SET role = '{role}'");

    assert_eq!(code(&start(None).await), "auth.email_not_verified");
    verify(&world, robin.id).await;
    exec(pool, role("no entry")).await;
    assert_eq!(code(&start(None).await), "auth.forbidden");
    exec(pool, role("ForAreas/Never")).await;
    world.set(session, STALE).await;
    assert_eq!(code(&start(None).await), "auth.recent_sign_in_required");

    // A proof for something else, one that works, and the same again.
    let to_add = action(robin.id, session, ADD);
    let to_remove = action(robin.id, session, REMOVE);
    let by = Method::Password;
    let other = prove(&world, &accounts, &mail, &to_remove, by, None).await;
    assert_eq!(code(&start(other.ok()).await), PROOF);
    let proof = prove(&world, &accounts, &mail, &to_add, by, None)
        .await
        .ok();
    let started = start(proof).await.unwrap();
    assert_eq!(code(&start(proof).await), PROOF);

    // A second factor is added before it finishes. A password no longer counts.
    let phone = Phone::add(&world, robin.id).await;
    let back = google.agree_start(&started, &workspace("robin", ROBIN));
    let end = async |back: &Back| {
        let result = accounts
            .add_google_finish(me(), robin.id, session, &back.callback())
            .await;
        code(&result)
    };
    assert_eq!(end(&back).await, "auth.mfa_required");
    assert_eq!(code(&start(None).await), "auth.mfa_required");
    let weak = prove(&world, &accounts, &mail, &to_add, by, None).await;
    assert_eq!(code(&weak), "auth.forbidden");
    let typed = phone.next(&world).await;
    accounts
        .raise_by_authenticator(me(), robin.id, session, &typed)
        .await
        .unwrap();
    let started = start(None).await.unwrap();
    assert_eq!(
        end(&google.agree_start(&started, &workspace("robin", ROBIN))).await,
        "ok"
    );

    // The same where a second factor is asked for at sign-in, not in areas.
    let sam = member(&world, "sam", &["WhenEnrolled/Never"]).await;
    let session = world.sign_in(&sam).await.session;
    let started = accounts.add_google_start(sam.id, session, None, None).await;
    Phone::add(&world, sam.id).await;
    let back = google.agree_start(&started.unwrap(), &workspace("sam", "sam@acme.example"));
    let ended = accounts
        .add_google_finish(me(), sam.id, session, &back.callback())
        .await;
    assert_eq!(code(&ended), "auth.mfa_required");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_to_the_account_stops_a_link_that_was_started() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _, google) = with_google(&world).await;
    for (n, change) in CHANGES.into_iter().enumerate() {
        for while_asked in [false, true] {
            let name = format!("p{n}{while_asked}");
            let who = member(&world, &name, &["learner"]).await;
            let session = world.sign_in(&who).await.session;
            let started = accounts.add_google_start(who.id, session, None, None).await;
            let person = workspace(&name, "home@acme.example");
            let back = google.agree_start(&started.unwrap(), &person);
            let change_it = async || {
                let mut tx = pool.begin().await.unwrap();
                make(&accounts, &mut tx, who.id, change).await;
                tx.commit().await.unwrap();
            };
            let callback = back.callback();
            let end = accounts.add_google_finish(me(), who.id, session, &callback);
            let ended = if while_asked {
                google.hold("/token");
                let (ended, ()) = tokio::join!(end, async {
                    google.asked_for("/token").await;
                    change_it().await;
                    google.let_go();
                });
                ended
            } else {
                change_it().await;
                end.await
            };
            assert_ne!(code(&ended), "ok", "{change:?} {while_asked}");
            assert_eq!(accounts.google_status(who.id).await.unwrap(), None);
        }
    }

    // Two people link one Google account at the same moment. The first stops before it
    // commits, and the second waits for it.
    let mut finishes = Vec::new();
    for name in ["sam", "kim"] {
        let who = member(&world, name, &["learner"]).await;
        let session = world.sign_in(&who).await.session;
        let started = accounts.add_google_start(who.id, session, None, None).await;
        let back = google.agree_start(&started.unwrap(), &workspace("shared", "home@acme.example"));
        finishes.push((who.id, session, back));
    }
    let held = hold(pool, "acme_audit").await;
    let end = async |(account, session, back): &(Uuid, Uuid, Back)| {
        let result = accounts
            .add_google_finish(me(), *account, *session, &back.callback())
            .await;
        code(&result)
    };
    let (a, b, ()) = tokio::join!(end(&finishes[0]), end(&finishes[1]), async {
        waiting(pool, 2).await;
        held.commit().await.unwrap();
    });
    let mut results = [a, b];
    results.sort_unstable();
    assert_eq!(results, [TAKEN, "ok"]);
    let links = "auth.credential WHERE metadata ->> 'google_user_id' = 'shared'";
    assert_eq!(count(pool, links).await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn removing_the_link_leaves_a_way_in_and_tells_the_person() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail, google) = with_google(&world).await;
    let robin = member(&world, "robin", &["googler"]).await;
    let person = workspace("robin", ROBIN);
    let mine = done(google.sign_in(&accounts, &person).await).session;
    let to_remove = action(robin.id, mine, REMOVE);
    let remove = async |proof| accounts.remove_google(me(), robin.id, mine, proof).await;
    let by = Method::EmailCode;
    let proof = prove(&world, &accounts, &mail, &to_remove, by, None);
    let proof = proof.await.unwrap();

    // It is the only way in: nothing changes, and the proof still works.
    let password = "UPDATE auth.credential SET verified = FALSE WHERE type = 'password'";
    exec(pool, password.into()).await;
    let from = so_far(&world);
    assert_eq!(code(&remove(proof).await), LAST);
    assert_eq!(heard(&world, robin.id, from), [] as [&str; 0]);
    exec(pool, password.replace("FALSE", "TRUE")).await;
    let to_add = action(robin.id, mine, ADD);
    let other = prove(&world, &accounts, &mail, &to_add, by, None).await;
    assert_eq!(code(&remove(other.unwrap()).await), PROOF);

    // The product's step fails, and nothing is left behind.
    *world.acme.broken.lock().unwrap() = true;
    let failed = remove(proof).await;
    assert!(matches!(failed, Err(FlowError::Unavailable(_))));
    *world.acme.broken.lock().unwrap() = false;
    assert!(accounts.google_status(robin.id).await.unwrap().is_some());

    let from = so_far(&world);
    let (version, seen) = (
        world.version(robin.id).await,
        updated_at(&world, robin.id).await,
    );
    remove(proof).await.unwrap();
    accounts.finish_sending().await;
    assert_eq!(mail.warned(ROBIN).await, ["removed Google"]);
    assert_eq!(heard(&world, robin.id, from), ["MethodRemoved(Google)"]);
    assert_eq!(world.version(robin.id).await, version + 1);
    assert!(updated_at(&world, robin.id).await > seen);
    assert_eq!(world.live(robin.id).await, [mine]);
    assert_eq!(accounts.google_status(robin.id).await.unwrap(), None);
    let kept = "auth.users WHERE provider_verified_email IS NOT NULL";
    assert_eq!(count(pool, kept).await, 0);
    let moved = "auth.removed_credential WHERE type = 'oauth_google' AND reason = 'removed' \
                 AND metadata ->> 'google_user_id' = 'robin'";
    assert_eq!(count(pool, moved).await, 1);

    // There is nothing to remove now, and that leaves a proof usable.
    let proof = prove(&world, &accounts, &mail, &to_remove, by, None);
    let proof = proof.await.unwrap();
    for _ in 0..2 {
        assert_eq!(code(&remove(proof).await), "auth.oauth_not_connected");
    }

    // Two removals at once, with that proof: one is told of, and one is refused.
    link(&world, robin.id, "robin").await;
    let held = hold(pool, "acme_audit").await;
    let (a, b, ()) = tokio::join!(remove(proof), remove(proof), async {
        waiting(pool, 2).await;
        held.commit().await.unwrap();
    });
    let mut results = [code(&a), code(&b)];
    results.sort_unstable();
    assert_eq!(results, ["auth.oauth_not_connected", "ok"]);
    world.done().await;
}
