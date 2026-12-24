//! Each notice and the change it reports, committed together or not at all. `#[ignore]`d by
//! default, like the other Postgres tests:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::notice_tests::
//! ```

use underlay_core::Uuid;

use super::address_change_tests::{address_of, updated_at};
use super::code_tests::*;
use super::email_entry_tests::*;
use super::password_change_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_tests::*;
use super::*;
use crate::AuthError;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    AddressVerified,
    MethodAdded,
    MethodRemoved,
    PasswordChanged,
    AddressChanged,
    AddressTaken,
    RecoveryCodeUsed,
    SecondFactorReset,
    AddressMovedBySupport,
}
use Kind::*;

/// One change with everything it needs already proved.
struct Ready {
    kind: Kind,
    who: Person,
    session: Uuid,
    /// A proof, or the open address change.
    id: Uuid,
    typed: String,
}

const TAKEN: &str = "sam@acme.example";

async fn prepare(
    world: &World,
    accounts: &Accounts<Acme>,
    mail: &Mailbox,
    n: usize,
    kind: Kind,
) -> Ready {
    let name = format!("p{n}");
    if kind == MethodAdded {
        let (who, session) = passwordless(world, &name, &["learner"]).await;
        let (id, typed) = (Uuid::new_v7(), String::new());
        return Ready {
            kind,
            who,
            session,
            id,
            typed,
        };
    }
    let who = member(world, &name, &["learner"]).await;
    let session = world.sign_in(&who).await.session;
    let (mut id, mut typed) = (Uuid::new_v7(), String::new());
    match kind {
        AddressVerified => {
            let unverify = "UPDATE auth.users SET email_verified_at = NULL WHERE id";
            exec(world.pool(), format!("{unverify} = '{}'", who.id)).await;
            let sent = accounts.verify_email_start(me(), who.id, session).await;
            sent.unwrap();
            typed = mail.code(&who.emailed().address);
        }
        MethodRemoved | RecoveryCodeUsed | SecondFactorReset => {
            let phone = Phone::add(world, who.id).await;
            typed.clone_from(&phone.recovery[0]);
            let action = action(who.id, session, &Purpose::AuthenticatorRemove);
            let by = Method::Authenticator;
            let proof = prove(world, accounts, mail, &action, by, Some(&phone)).await;
            id = proof.unwrap();
        }
        AddressChanged => {
            let to = format!("new{n}@acme.example");
            let started =
                super::address_change_tests::start(world, accounts, who.id, session, &to).await;
            (id, typed) = (started.challenge_id, mail.code(&to));
        }
        AddressTaken => {
            let action = action(who.id, session, &Purpose::EmailChange);
            let by = Method::Password;
            let proof = prove(world, accounts, mail, &action, by, None).await;
            id = proof.unwrap();
        }
        PasswordChanged | AddressMovedBySupport | MethodAdded => {}
    }
    Ready {
        kind,
        who,
        session,
        id,
        typed,
    }
}

async fn go(world: &World, accounts: &Accounts<Acme>, ready: &Ready) -> Result<(), FlowError> {
    let (who, session, id) = (ready.who.id, ready.session, ready.id);
    let typed = ready.typed.as_str();
    match ready.kind {
        AddressVerified => {
            accounts
                .verify_email_finish(me(), who, session, typed)
                .await
        }
        MethodAdded => accounts.set_password(me(), who, session, NEW, None).await,
        MethodRemoved => accounts.remove_authenticator(me(), who, session, id).await,
        PasswordChanged => {
            let with = ChangeWith::CurrentPassword(PASSWORD);
            accounts
                .change_password(me(), who, session, with, NEW)
                .await
        }
        AddressChanged => {
            accounts
                .change_email_finish(me(), who, session, id, typed)
                .await
        }
        AddressTaken => {
            let seen = updated_at(world, who).await;
            accounts
                .change_email_start(me(), who, session, id, seen, TAKEN)
                .await
                .map(drop)
        }
        RecoveryCodeUsed => {
            let action = action(who, session, &Purpose::PasswordChange);
            let proof = accounts.prove_by_authenticator(me(), &action, typed).await;
            proof.map(drop)
        }
        // The app's own transaction, so its commit and its errors are the app's too.
        SecondFactorReset | AddressMovedBySupport => {
            let mut tx = world.pool().begin().await.unwrap();
            if ready.kind == SecondFactorReset {
                accounts.reset_two_factor(&mut tx, who, false).await?;
            } else {
                let to = format!("moved-{}@acme.example", ready.who.name);
                accounts.change_email(&mut tx, who, &to).await?;
            }
            let done = tx.commit().await;
            done.map_err(|error| FlowError::Unavailable(AuthError::Internal(error.to_string())))
        }
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_and_its_notice_are_committed_together_or_not_at_all() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let sam = member(&world, "sam", &["learner"]).await;
    // A commit that fails: always, or once as a deadlock that the flow tries again. A
    // sequence remembers what a rolled back transaction did.
    exec(
        pool,
        "CREATE FUNCTION auth.acme_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
             IF TG_ARGV[0] = '40P01' AND nextval('auth.acme_tries') > 1 THEN RETURN NULL; END IF;
             RAISE EXCEPTION 'the commit fails' USING ERRCODE = TG_ARGV[0];
         END $$"
            .into(),
    )
    .await;
    exec(pool, "CREATE SEQUENCE auth.acme_tries".into()).await;
    let fails = |how: &str| {
        format!(
            "CREATE CONSTRAINT TRIGGER acme_fails AFTER INSERT ON auth.acme_notice
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION auth.acme_fails('{how}')"
        )
    };
    let mends = "DROP TRIGGER acme_fails ON auth.acme_notice";

    for (n, kind) in [
        AddressVerified,
        MethodAdded,
        MethodRemoved,
        PasswordChanged,
        AddressChanged,
        AddressTaken,
        RecoveryCodeUsed,
        SecondFactorReset,
        AddressMovedBySupport,
    ]
    .into_iter()
    .enumerate()
    {
        next_hour(&world).await;
        let ready = prepare(&world, &accounts, &mail, n, kind).await;
        // Codes, proofs and open changes. A right guess is still a guess.
        let used = "SELECT concat((SELECT jsonb_agg(to_jsonb(c) - 'attempts' ORDER BY id) FROM auth.email_code AS c),
                 (SELECT jsonb_agg(p ORDER BY id) FROM auth.verification_session AS p),
                 (SELECT jsonb_agg(s ORDER BY id) FROM auth.state AS s))";
        let used = || async move {
            let rows: String = sqlx::query_scalar(used).fetch_one(pool).await.unwrap();
            rows
        };
        let before = (stored(&world).await, used().await);
        let told = count(pool, "auth.acme_notice").await;

        // It cannot be saved: the change is undone.
        *mail.broken.lock().unwrap() = Some("no room");
        let refused = go(&world, &accounts, &ready).await;
        let unavailable = matches!(refused, Err(FlowError::Unavailable(_)));
        assert!(unavailable, "{kind:?}: {refused:?}");
        *mail.broken.lock().unwrap() = None;
        assert_eq!((stored(&world).await, used().await), before, "{kind:?}");

        // The change cannot be committed: nor is the notice.
        exec(pool, fails("P0001")).await;
        let failed = go(&world, &accounts, &ready).await;
        let unavailable = matches!(failed, Err(FlowError::Unavailable(_)));
        assert!(unavailable, "{kind:?}: {failed:?}");
        exec(pool, mends.into()).await;
        assert_eq!((stored(&world).await, used().await), before, "{kind:?}");

        // A second try inside the flow leaves one notice. Support's caller tries again.
        exec(pool, fails("40P01")).await;
        exec(pool, "SELECT setval('auth.acme_tries', 1, FALSE)".into()).await;
        let done = go(&world, &accounts, &ready).await;
        if matches!(kind, SecondFactorReset | AddressMovedBySupport) {
            assert!(done.is_err());
            go(&world, &accounts, &ready).await.unwrap();
        } else {
            done.unwrap();
        }
        exec(pool, mends.into()).await;
        assert_ne!((stored(&world).await, used().await), before, "{kind:?}");
        assert_eq!(count(pool, "auth.acme_notice").await, told + 1, "{kind:?}");

        let whose = if kind == AddressTaken {
            &sam
        } else {
            &ready.who
        };
        // The address it had, whatever it has now.
        let had = whose.emailed().address;
        let row = format!("auth.acme_notice WHERE account = '{}'", whose.id);
        assert_eq!(count(pool, &row).await, 1, "{kind:?}");
        assert_eq!(mail.told(&had).await.len(), 1, "{kind:?}");
        let moved = matches!(kind, AddressChanged | AddressMovedBySupport);
        assert_eq!(address_of(&world, whose.id).await != had, moved, "{kind:?}");
    }

    accounts.finish_sending().await;
    let notices: String = sqlx::query_scalar("SELECT jsonb_agg(n)::text FROM auth.acme_notice n")
        .fetch_one(pool)
        .await
        .unwrap();
    for code in mail.all_codes() {
        assert!(!notices.contains(&code), "{notices}");
    }
    world.done().await;
}
