//! Postgres tests for action proofs. `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::action_proof_tests::
//! ```

use underlay_core::Uuid;

use super::code_tests::{me, with_mailbox, Mailbox};
use super::postgres_tests::{count, exec};
use super::session_race_tests::{make, waiting, Change, CHANGES};
use super::session_tests::*;
use super::*;

const INVALID: &str = "auth.sensitive_action.proof_invalid";

async fn earn(
    accounts: &Accounts<Acme>,
    mail: &Mailbox,
    who: &Person,
    action: &Action<'_>,
) -> Result<ActionProof, FlowError> {
    accounts
        .request_code(me(), who.id, action.purpose, action.target)
        .await?;
    let typed = mail.code(&who.emailed().address);
    accounts.prove_by_code(me(), action, &typed).await
}

/// State a proof the product checked, as the account stands now.
async fn state(
    world: &World,
    action: &Action<'_>,
    proof: StatedProof,
) -> Result<ActionProof, FlowError> {
    let version = Some(world.version(action.account).await);
    let mut tx = world.pool().begin().await.unwrap();
    let given = world
        .accounts
        .give_proof(&mut tx, action, version, proof)
        .await?;
    tx.commit().await.unwrap();
    Ok(given)
}

async fn spend(
    accounts: &Accounts<Acme>,
    action: &Action<'_>,
    proof: Uuid,
) -> Result<Method, FlowError> {
    let mut tx = accounts.begin().await?;
    let method = accounts.claim_proof(&mut tx, action, proof).await?;
    tx.commit().await.unwrap();
    Ok(method)
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_proof_works_once_and_only_for_its_own_action() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let robin = world.person("robin", &[]).await;
    let sam = world.person("sam", &[]).await;
    let session = world.sign_in(&robin).await.session;
    let other_session = world.sign_in(&robin).await.session;
    let sams = world.sign_in(&sam).await.session;
    let [close, open] = ["product.close_shop", "product.open_shop"]
        .map(|name| Purpose::Product(ProductPurpose::new(name).unwrap()));
    let action = Action {
        account: robin.id,
        session,
        purpose: &close,
        target: Some("shop-1"),
    };
    let proof = earn(&accounts, &mail, &robin, &action).await.unwrap().id;

    for (what, wrong) in [
        (
            "account",
            Action {
                account: sam.id,
                ..action
            },
        ),
        (
            "account and session",
            Action {
                account: sam.id,
                session: sams,
                ..action
            },
        ),
        (
            "session",
            Action {
                session: other_session,
                ..action
            },
        ),
        (
            "purpose",
            Action {
                purpose: &open,
                ..action
            },
        ),
        (
            "built-in purpose",
            Action {
                purpose: &Purpose::PasskeyRemove,
                ..action
            },
        ),
        (
            "reset",
            Action {
                purpose: &Purpose::PasswordReset,
                target: None,
                ..action
            },
        ),
        (
            "target",
            Action {
                target: Some("shop-2"),
                ..action
            },
        ),
        (
            "no target",
            Action {
                target: None,
                ..action
            },
        ),
    ] {
        assert_eq!(
            code(&spend(&accounts, &wrong, proof).await),
            INVALID,
            "{what}"
        );
    }
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        code(&accounts.claim_reset_proof(&mut tx, proof).await),
        INVALID
    );
    drop(tx);
    let unknown = spend(&accounts, &action, Uuid::new_v7()).await;
    assert_eq!(code(&unknown), INVALID);

    // On its own the claim would commit without the action.
    let mut conn = pool.acquire().await.unwrap();
    for refused in [
        accounts.claim_proof(&mut conn, &action, proof).await.err(),
        accounts.claim_reset_proof(&mut conn, proof).await.err(),
    ] {
        assert!(matches!(refused, Some(FlowError::Unavailable(_))));
    }
    drop(conn);

    // The action failed, so the proof is given back. Then two requests bring it.
    let mut tx = pool.begin().await.unwrap();
    accounts.claim_proof(&mut tx, &action, proof).await.unwrap();
    tx.rollback().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let method = accounts.claim_proof(&mut tx, &action, proof).await.unwrap();
    assert_eq!(method, Method::EmailCode);
    let (late, ()) = tokio::join!(spend(&accounts, &action, proof), async {
        waiting(pool, 1).await;
        tx.commit().await.unwrap();
    });
    assert_eq!(code(&late), INVALID);

    // Rows that no longer count, or never said enough.
    for spoil in [
        "expires_at = now()",
        "security_version = NULL",
        "session_id = NULL",
        "method = 'future'",
        "verified_email = NULL",
        "verified_email = 'x@acme.example'",
    ] {
        exec(pool, "DELETE FROM auth.rate_limit_counters".into()).await;
        let proof = earn(&accounts, &mail, &robin, &action).await.unwrap().id;
        exec(
            pool,
            format!("UPDATE auth.verification_session SET {spoil} WHERE id = '{proof}'"),
        )
        .await;
        assert_eq!(
            code(&spend(&accounts, &action, proof).await),
            INVALID,
            "{spoil}"
        );
    }

    // Nobody earns one for a session that is over or not theirs, nor for a purpose
    // that gives none. The code is given back.
    exec(pool, "DELETE FROM auth.rate_limit_counters".into()).await;
    let proof = earn(&accounts, &mail, &robin, &action).await.unwrap().id;
    accounts
        .request_code(me(), robin.id, &close, action.target)
        .await
        .unwrap();
    let typed = mail.code("robin@acme.example");
    world
        .set(session, "is_active = FALSE, status = 'revoked'")
        .await;
    for session in [session, sams, Uuid::new_v7()] {
        let ended = Action { session, ..action };
        let refused = accounts.prove_by_code(me(), &ended, &typed).await;
        assert_eq!(code(&refused), "auth.session_revoked");
        let refused = state(&world, &ended, StatedProof::Password).await;
        assert_eq!(code(&refused), "auth.session_revoked");
    }
    // Nobody counted a guess at it: the session is checked before the code.
    let guessed = format!(
        "auth.email_code WHERE purpose = '{}' AND used_at IS NULL AND attempts > 0",
        close.as_str()
    );
    assert_eq!(count(pool, &guessed).await, 0);
    assert_eq!(code(&spend(&accounts, &action, proof).await), INVALID);
    let moved = Action {
        session: other_session,
        ..action
    };
    accounts.prove_by_code(me(), &moved, &typed).await.unwrap();
    for purpose in [
        Purpose::Login,
        Purpose::Entry,
        Purpose::ContactConfirm,
        Purpose::PasswordReset,
        Purpose::EmailVerify,
        Purpose::EmailNewAddress,
    ] {
        let none = Action {
            purpose: &purpose,
            target: None,
            ..moved
        };
        let refused = accounts.prove_by_code(me(), &none, "1").await;
        assert_eq!(code(&refused), "auth.bad_request", "{purpose:?}");
        let refused = state(&world, &none, StatedProof::Password).await;
        assert_eq!(code(&refused), "auth.bad_request", "{purpose:?}");
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_to_the_account_closes_its_proofs() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let purpose = Purpose::PasswordChange;
    for (n, change) in CHANGES.into_iter().chain([Change::Address]).enumerate() {
        let who = world.person(&format!("p{n}"), &["learner"]).await;
        world.add_method(who.id, "passkey").await;
        let action = Action {
            account: who.id,
            session: world.sign_in(&who).await.session,
            purpose: &purpose,
            target: None,
        };
        let proof = earn(&accounts, &mail, &who, &action).await.unwrap().id;
        // A code already right, about to become a proof.
        accounts
            .request_code(me(), who.id, &purpose, None)
            .await
            .unwrap();
        let typed = mail.code(&who.emailed().address);
        // A password the product checked before the change.
        let version = world.version(who.id).await;

        let mut tx = pool.begin().await.unwrap();
        make(&world.accounts, &mut tx, who.id, change).await;
        let stating = async {
            let mut conn = pool.begin().await.unwrap();
            accounts
                .give_proof(&mut conn, &action, Some(version), StatedProof::Password)
                .await
        };
        let (spent, earned, stated, ()) = tokio::join!(
            spend(&accounts, &action, proof),
            accounts.prove_by_code(me(), &action, &typed),
            stating,
            async {
                waiting(pool, 3).await;
                tx.commit().await.unwrap();
            }
        );
        let (spending, stating) = match change {
            Change::Suspended => ("auth.account_suspended", "auth.account_suspended"),
            Change::PasskeyRemoved | Change::Address => (INVALID, INVALID),
            // The session went with the change.
            _ => (INVALID, "auth.session_revoked"),
        };
        // The session and account are looked at before the code, which the change closed.
        let earning = match change {
            Change::Suspended => "auth.account_suspended",
            Change::PasskeyRemoved | Change::Address => "auth.email_totp.no_active_code",
            _ => "auth.session_revoked",
        };
        assert_eq!(
            [code(&spent), code(&earned), code(&stated)],
            [spending, earning, stating],
            "{change:?}"
        );
        let open = format!(
            "auth.verification_session WHERE user_id = '{}' AND used_at IS NULL",
            who.id
        );
        assert_eq!(count(pool, &open).await, 0);
    }

    // The action's own change comes after the claim, and closes the others.
    let who = world.person("robin", &["learner"]).await;
    let action = Action {
        account: who.id,
        session: world.sign_in(&who).await.session,
        purpose: &purpose,
        target: None,
    };
    let first = earn(&accounts, &mail, &who, &action).await.unwrap().id;
    let second = state(&world, &action, StatedProof::Password)
        .await
        .unwrap()
        .id;
    let mut tx = pool.begin().await.unwrap();
    accounts.claim_proof(&mut tx, &action, first).await.unwrap();
    security_changed(&mut tx, who.id, SessionEffect::Keep)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(code(&spend(&accounts, &action, second).await), INVALID);

    // A proof stated with no version, or for something the account does not have.
    let mut tx = pool.begin().await.unwrap();
    let missing = accounts.give_proof(&mut tx, &action, None, StatedProof::Password);
    assert_eq!(code(&missing.await), INVALID);
    drop(tx);
    for proof in [
        StatedProof::Authenticator(AuthenticatorProof::Code),
        StatedProof::Authenticator(AuthenticatorProof::RecoveryCode),
        StatedProof::Passkey {
            credential: Uuid::new_v7(),
        },
    ] {
        assert_eq!(code(&state(&world, &action, proof).await), INVALID);
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn once_there_is_a_second_factor_a_weaker_proof_does_not_change_methods() {
    let world = World::new().await;
    let (accounts, mail) = with_mailbox(world.accounts.clone());
    let own = Purpose::Product(ProductPurpose::new("product.close_shop").unwrap());

    // `WhenEnrolled`, and an emailed code does not stand in for the authenticator.
    let who = world
        .person("robin", &["WhenEnrolled/WhenNoneEnrolled"])
        .await;
    let session = world.sign_in(&who).await.session;
    let action = Action {
        account: who.id,
        session,
        purpose: &Purpose::PasswordChange,
        target: None,
    };
    let early_email = earn(&accounts, &mail, &who, &action).await.unwrap().id;
    let early_password = state(&world, &action, StatedProof::Password)
        .await
        .unwrap()
        .id;
    world.add_method(who.id, "totp").await;
    // Not to be earned, not even sent, and what was earned earlier stops counting.
    let sent = mail.len();
    let refused = earn(&accounts, &mail, &who, &action).await;
    assert_eq!((code(&refused), mail.len()), ("auth.forbidden", sent));
    let refused = state(&world, &action, StatedProof::Password).await;
    assert_eq!(code(&refused), "auth.forbidden");
    for early in [early_email, early_password] {
        assert_eq!(code(&spend(&accounts, &action, early).await), INVALID);
    }
    for proof in [AuthenticatorProof::Code, AuthenticatorProof::RecoveryCode] {
        let stated = StatedProof::Authenticator(proof);
        let given = state(&world, &action, stated).await.unwrap();
        spend(&accounts, &action, given.id).await.unwrap();
    }
    // The product decides for its own actions, from the method it is told.
    let theirs = Action {
        purpose: &own,
        ..action
    };
    let given = earn(&accounts, &mail, &who, &theirs).await.unwrap();
    assert_eq!(
        spend(&accounts, &theirs, given.id).await,
        Ok(Method::EmailCode)
    );
    let given = state(&world, &theirs, StatedProof::Password).await.unwrap();
    assert_eq!(
        spend(&accounts, &theirs, given.id).await,
        Ok(Method::Password)
    );

    // A policy that takes email as the second factor.
    let who = world.person("sam", &["WhenEnrolled/Always"]).await;
    let session = world.sign_in(&who).await.session;
    world.add_method(who.id, "totp").await;
    let action = Action {
        account: who.id,
        session,
        purpose: &Purpose::PasswordChange,
        target: None,
    };
    let given = earn(&accounts, &mail, &who, &action).await.unwrap();
    spend(&accounts, &action, given.id).await.unwrap();

    // `ForAreas`: a basic session changes nothing until it is raised, whatever the
    // proof. Once raised, the proof still has to be a strong one.
    let who = world.person("kim", &["officer"]).await;
    let session = world.sign_in(&who).await.session;
    world.add_method(who.id, "totp").await;
    let key = world.add_method(who.id, "passkey").await;
    let action = Action {
        account: who.id,
        session,
        purpose: &Purpose::PasskeyRemove,
        target: Some("key-1"),
    };
    let strong = [
        StatedProof::Authenticator(AuthenticatorProof::Code),
        StatedProof::Passkey { credential: key },
    ];
    for proof in strong {
        let refused = state(&world, &action, proof).await;
        assert_eq!(code(&refused), "auth.mfa_required");
    }
    world.raise(who.id, session, AUTHENTICATOR).await.unwrap();
    let given = state(&world, &action, strong[0]).await.unwrap();
    let later = state(&world, &action, strong[1]).await.unwrap();
    assert_eq!(
        spend(&accounts, &action, given.id).await,
        Ok(Method::Authenticator)
    );
    let refused = state(&world, &action, StatedProof::Password).await;
    assert_eq!(code(&refused), "auth.forbidden");
    // The raise lapses between earning a proof and spending it.
    world.set(session, "auth_methods = '[]'").await;
    let refused = spend(&accounts, &action, later.id).await;
    assert_eq!(code(&refused), "auth.mfa_required");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_reset_proof_sets_one_password_for_the_account_it_was_sent_to() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = with_mailbox(world.having(AccountSettings::new().with_codes(
        CodeSettings {
            reset_lifts: vec!["too_quiet".to_string()],
            ..CodeSettings::default()
        },
    )));
    let robin = world.person("robin", &[]).await;
    let session = world.sign_in(&robin).await.session;
    let prove = || async {
        exec(pool, "DELETE FROM auth.rate_limit_counters".into()).await;
        let start = accounts.reset_start(me(), "robin@acme.example", None);
        let attempt = start.await.unwrap().attempt_id;
        accounts.finish_sending().await;
        let typed = mail.code("robin@acme.example");
        accounts
            .reset_verify(me(), attempt, &typed)
            .await
            .unwrap()
            .id
    };
    let reset = |proof: Uuid| {
        let accounts = accounts.clone();
        async move {
            let mut tx = accounts.begin().await?;
            let proved = accounts.claim_reset_proof(&mut tx, proof).await?;
            let ended = SessionEffect::EndAll {
                reason: "password_reset",
            };
            security_changed(&mut tx, proved.account, ended)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            Ok::<_, FlowError>(proved)
        }
    };

    let (first, second) = (prove().await, prove().await);
    // It is no use as any other kind of proof.
    let action = Action {
        account: robin.id,
        session,
        purpose: &Purpose::PasswordChange,
        target: None,
    };
    assert_eq!(code(&spend(&accounts, &action, first).await), INVALID);
    let (a, b) = tokio::join!(reset(first), reset(first));
    assert_eq!([a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(), 1);
    let proved = a.or(b).unwrap();
    assert_eq!(
        (proved.account, proved.address.as_str()),
        (robin.id, "robin@acme.example")
    );
    assert_eq!(world.live(robin.id).await, []);
    // The reset closed the other one.
    assert_eq!(code(&reset(second).await), INVALID);

    // The account may no longer reset, or has moved.
    for (change, back, expected) in [
        (
            "status = 'suspended', suspension_reason = 'fraud'",
            "status = 'active'",
            INVALID,
        ),
        (
            "status = 'suspended', suspension_reason = 'too_quiet'",
            "status = 'active'",
            "ok",
        ),
        (
            "email = 'x@acme.example'",
            "email = 'robin@acme.example'",
            INVALID,
        ),
    ] {
        let proof = prove().await;
        for (set, expected) in [(change, Some(expected)), (back, None)] {
            exec(
                pool,
                format!("UPDATE auth.users SET {set} WHERE id = '{}'", robin.id),
            )
            .await;
            if let Some(expected) = expected {
                assert_eq!(code(&reset(proof).await), expected, "{change}");
            }
        }
    }
    world.done().await;
}
