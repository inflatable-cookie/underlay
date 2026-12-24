//! A reset, a change of password or address, a removal and support, two at once on one
//! account. `#[ignore]`d by default, like the other Postgres tests:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::security_race_tests::
//! ```

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use tokio::sync::Semaphore;
use underlay_core::Uuid;

use super::address_change_tests::{address_of, updated_at};
use super::code_tests::*;
use super::email_entry_tests::*;
use super::password_change_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_race_tests::{hold, waiting};
use super::session_tests::*;
use super::*;

/// One change to an account, with everything it needs already proved.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Act {
    Reset,
    ChangePassword,
    ChangeAddress,
    RemoveAuthenticator,
    SupportReset,
    SupportAddress,
    SupportEnds,
}

const ACTS: [Act; 7] = [
    Act::Reset,
    Act::ChangePassword,
    Act::ChangeAddress,
    Act::RemoveAuthenticator,
    Act::SupportReset,
    Act::SupportAddress,
    Act::SupportEnds,
];

impl Act {
    fn is_support(self) -> bool {
        matches!(
            self,
            Self::SupportReset | Self::SupportAddress | Self::SupportEnds
        )
    }
}

/// What was proved, for each act of the owner's.
#[derive(Clone)]
struct Ready {
    account: Uuid,
    name: String,
    session: Uuid,
    proof: Uuid,
    /// For an address change.
    typed: String,
}

async fn prepare(
    world: &World,
    accounts: &Accounts<Acme>,
    mail: &Mailbox,
    who: &Person,
    session: Uuid,
    act: Act,
) -> Ready {
    let mut ready = Ready {
        account: who.id,
        name: who.name.clone(),
        session,
        proof: Uuid::new_v7(),
        typed: String::new(),
    };
    match act {
        Act::Reset => {
            let address = format!("{}@acme.example", who.name);
            ready.proof = reset_proof(accounts, mail, &address).await;
        }
        Act::ChangePassword | Act::RemoveAuthenticator => {
            let purpose = if act == Act::ChangePassword {
                Purpose::PasswordChange
            } else {
                Purpose::AuthenticatorRemove
            };
            let action = action(who.id, session, &purpose);
            // The policy takes an emailed code beside the authenticator.
            let by = Method::EmailCode;
            let proof = prove(world, accounts, mail, &action, by, None).await;
            ready.proof = proof.unwrap();
        }
        Act::ChangeAddress => {
            let to_move = action(who.id, session, &Purpose::EmailChange);
            let proof = prove(world, accounts, mail, &to_move, Method::EmailCode, None).await;
            let seen = updated_at(world, who.id).await;
            let to = format!("own-{}@acme.example", who.name);
            let started = accounts
                .change_email_start(me(), who.id, session, proof.unwrap(), seen, &to)
                .await
                .unwrap();
            ready.proof = started.challenge_id;
            accounts.finish_sending().await;
            ready.typed = mail.code(&to);
        }
        _ => assert!(act.is_support()),
    }
    ready
}

async fn go(
    accounts: &Accounts<Acme>,
    pool: &PgPool,
    act: Act,
    ready: &Ready,
) -> Result<(), FlowError> {
    let Ready {
        account,
        session,
        proof,
        ..
    } = *ready;
    match act {
        Act::Reset => accounts.reset_finish(me(), proof, NEW).await.map(drop),
        Act::ChangePassword => {
            let with = ChangeWith::Proof(proof);
            accounts
                .change_password(me(), account, session, with, NEW)
                .await
        }
        Act::ChangeAddress => {
            accounts
                .change_email_finish(me(), account, session, proof, &ready.typed)
                .await
        }
        Act::RemoveAuthenticator => {
            accounts
                .remove_authenticator(me(), account, session, proof)
                .await
        }
        Act::SupportReset | Act::SupportAddress | Act::SupportEnds => {
            let mut tx = pool.begin().await.unwrap();
            match act {
                Act::SupportReset => {
                    let reset = accounts.reset_two_factor(&mut tx, account, true).await?;
                    drop(reset);
                }
                Act::SupportAddress => {
                    let to = format!("desk-{}@acme.example", ready.name);
                    accounts.change_email(&mut tx, account, &to).await?;
                }
                _ => {
                    accounts.end_sessions(&mut tx, account, None).await?;
                }
            }
            // The product's audit row.
            sqlx::query("INSERT INTO auth.acme_audit (what) VALUES ('support')")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            Ok(())
        }
    }
}

/// What an act leaves behind, from what the account looks like.
async fn happened(world: &World, accounts: &Accounts<Acme>, ready: &Ready) -> Vec<String> {
    let address = address_of(world, ready.account).await;
    let mut happened = Vec::new();
    if !address.starts_with(&ready.name) {
        happened.push(address.split('-').next().unwrap().to_string());
    }
    let row: (bool, i64) = sqlx::query_as(
        "SELECT EXISTS (SELECT FROM auth.credential WHERE user_id = $1 AND type = 'totp'), \
                (SELECT count(*) FROM auth.removed_credential \
                 WHERE user_id = $1 AND type = 'password' AND reason = 'replaced')",
    )
    .bind(ready.account.into_inner())
    .fetch_one(world.pool())
    .await
    .unwrap();
    if !row.0 {
        happened.push("no authenticator".to_string());
    }
    if row.1 > 0 {
        happened.push(format!("password {}", row.1));
        next_hour(world).await;
        let entered = accounts.password_sign_in(me(), &address, NEW, false).await;
        assert_ne!(next(&entered), "auth.wrong_credentials");
    }
    happened
}

fn leaves(act: Act) -> &'static [&'static str] {
    match act {
        Act::Reset | Act::ChangePassword => &["password 1"],
        Act::ChangeAddress => &["own"],
        Act::RemoveAuthenticator | Act::SupportReset => &["no authenticator"],
        Act::SupportAddress => &["desk"],
        Act::SupportEnds => &[],
    }
}

async fn someone(world: &World, name: &str) -> (Person, Uuid) {
    let who = member(world, name, &["ForAreas/Always"]).await;
    Phone::add(world, who.id).await;
    let session = world.sign_in(&who).await.session;
    world.raise(who.id, session, AUTHENTICATOR).await.unwrap();
    (who, session)
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn whichever_change_comes_second_finds_its_proof_out_of_date() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let mut n = 0;
    for first in ACTS {
        for second in ACTS {
            n += 1;
            let case = format!("{first:?} then {second:?}");
            next_hour(&world).await;
            let (who, session) = someone(&world, &format!("p{n}")).await;
            let a = prepare(&world, &accounts, &mail, &who, session, first).await;
            next_hour(&world).await;
            let b = if first == second && !matches!(first, Act::Reset) {
                a.clone()
            } else {
                prepare(&world, &accounts, &mail, &who, session, second).await
            };
            // The first has the account and stops at the product's step. The second waits
            // for the account.
            let gate = hold(pool, "acme_audit").await;
            let (one, two, ()) = tokio::join!(
                go(&accounts, pool, first, &a),
                async {
                    waiting(pool, 1).await;
                    go(&accounts, pool, second, &b).await
                },
                async {
                    waiting(pool, 2).await;
                    gate.commit().await.unwrap();
                }
            );
            assert_eq!(code(&one), "ok", "{case}");
            let mut expected: Vec<&str> = leaves(first).to_vec();
            if second.is_support() {
                if first == Act::SupportAddress && second == first {
                    assert_eq!(code(&two), "auth.email_change.same_address", "{case}");
                } else {
                    assert_eq!(code(&two), "ok", "{case}");
                    if second == Act::SupportAddress {
                        // The later address is the one it has.
                        expected.retain(|what| *what != "own");
                    }
                    expected.extend(leaves(second));
                }
                expected.dedup();
            } else {
                let refused = [
                    PROOF,
                    "auth.session_revoked",
                    "auth.email_totp.no_active_code",
                ];
                // The authenticator is gone already, which is what was asked for.
                let gone = leaves(first) == ["no authenticator"]
                    && second == Act::RemoveAuthenticator
                    && first == second;
                if !gone {
                    assert!(refused.contains(&code(&two)), "{case}: {}", code(&two));
                }
            }
            let stays = [Act::ChangeAddress, Act::RemoveAuthenticator];
            let live = if stays.contains(&first) && !second.is_support() {
                vec![session]
            } else {
                vec![]
            };
            assert_eq!(world.live(who.id).await, live, "{case}");
            expected.sort_unstable();
            let mut happened = happened(&world, &accounts, &a).await;
            happened.sort_unstable();
            assert_eq!(happened, expected, "{case}");
        }
    }
    world.done().await;
}

/// A new password is hashed with nothing locked. Whatever changes meanwhile counts.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_while_a_password_or_code_is_hashed_is_noticed() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = whole(world.accounts.clone());
    let hashing: Arc<Semaphore> = accounts.codes.as_ref().unwrap().hashing.clone();
    let places = u32::try_from(hashing.available_permits()).unwrap();
    let mut n = 0;
    for owner in ["reset", "proof", "current", "address", "set"] {
        for support in [Act::SupportReset, Act::SupportAddress, Act::SupportEnds] {
            n += 1;
            let case = format!("{owner} and {support:?}");
            next_hour(&world).await;
            let (who, session) = someone(&world, &format!("p{n}")).await;
            let purpose = match owner {
                "address" => Purpose::EmailChange,
                "set" => Purpose::PasswordSet,
                _ => Purpose::PasswordChange,
            };
            if owner == "set" {
                let gone = "DELETE FROM auth.credential WHERE type = 'password' AND user_id";
                exec(pool, format!("{gone} = '{}'", who.id)).await;
            }
            let address = format!("{}@acme.example", who.name);
            let proof = if owner == "reset" {
                reset_proof(&accounts, &mail, &address).await
            } else {
                let action = action(who.id, session, &purpose);
                let by = Method::EmailCode;
                prove(&world, &accounts, &mail, &action, by, None)
                    .await
                    .unwrap()
            };
            let seen = updated_at(&world, who.id).await;
            let sent = mail.len();
            let own =
                "auth.acme_notice WHERE content->>'kind' IN ('password_changed', 'method_added')";
            let told = count(pool, own).await;
            let ready = Ready {
                account: who.id,
                name: who.name.clone(),
                session,
                proof,
                typed: String::new(),
            };

            let held = hashing.clone().acquire_many_owned(places).await.unwrap();
            let flow = async {
                let (id, accounts) = (who.id, &accounts);
                match owner {
                    "reset" => accounts.reset_finish(me(), proof, NEW).await.map(drop),
                    "proof" | "current" => {
                        let with = if owner == "proof" {
                            ChangeWith::Proof(proof)
                        } else {
                            ChangeWith::CurrentPassword(PASSWORD)
                        };
                        accounts.change_password(me(), id, session, with, NEW).await
                    }
                    "address" => accounts
                        .change_email_start(me(), id, session, proof, seen, "x@acme.example")
                        .await
                        .map(drop),
                    _ => {
                        let proof = Some(proof);
                        accounts.set_password(me(), id, session, NEW, proof).await
                    }
                }
            };
            let change = async {
                // Until the flow has done its first check and waits for a place.
                tokio::time::sleep(Duration::from_millis(150)).await;
                go(&accounts, pool, support, &ready).await.unwrap();
                drop(held);
            };
            let (result, ()) = tokio::join!(flow, change);
            let refused = [PROOF, "auth.session_revoked"];
            assert!(
                refused.contains(&code(&result)),
                "{case}: {}",
                code(&result)
            );
            let expected = leaves(support);
            assert_eq!(
                happened(&world, &accounts, &ready).await,
                expected,
                "{case}"
            );
            assert_eq!(mail.len(), sent, "{case}");
            assert_eq!(count(pool, own).await, told, "{case}");
        }
    }
    world.done().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn everything_at_once_never_shows_a_deadlock() {
    let world = Arc::new(World::new().await);
    let (accounts, mail) = whole(world.accounts.clone());
    let who = Arc::new(member(&world, "robin", &["learner"]).await);
    let mut workers = Vec::new();
    for worker in 0..6_usize {
        let (world, accounts, mail) = (world.clone(), accounts.clone(), mail.clone());
        let who = who.clone();
        workers.push(tokio::spawn(async move {
            let pool = world.pool();
            let refused = |result: Result<(), FlowError>| match result {
                Ok(()) => 1,
                Err(FlowError::Refused(_)) => 0,
                Err(error) => panic!("{error:?}"),
            };
            let mut went = 0;
            for turn in 0..20_usize {
                if worker == 0 {
                    let clean = "DELETE FROM auth.rate_limit_counters WHERE ctid IN \
                         (SELECT ctid FROM auth.rate_limit_counters FOR UPDATE SKIP LOCKED)";
                    exec(pool, clean.into()).await;
                    let mut tx = pool.begin().await.unwrap();
                    match turn % 4 {
                        0 => drop(
                            accounts
                                .reset_two_factor(&mut tx, who.id, true)
                                .await
                                .unwrap(),
                        ),
                        1 => drop(accounts.end_sessions(&mut tx, who.id, None).await.unwrap()),
                        2 => drop(accounts.unlock(&mut tx, who.id).await.unwrap()),
                        _ => drop(accounts.open_factor_setup(&mut tx, who.id).await.unwrap()),
                    }
                    tx.commit().await.unwrap();
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    continue;
                }
                let address = address_of(&world, who.id).await;
                if worker == 1 {
                    let from = stranger(turn);
                    let Ok(started) = accounts.reset_start(from, &address, None).await else {
                        continue;
                    };
                    accounts.finish_sending().await;
                    let Some(typed) = mail.code_for(&Purpose::PasswordReset) else {
                        continue;
                    };
                    let verified = accounts
                        .reset_verify(from, started.attempt_id, &typed)
                        .await;
                    let finished = match verified {
                        Ok(proof) => accounts.reset_finish(from, proof.id, PASSWORD).await,
                        Err(error) => Err(error),
                    };
                    went += refused(finished.map(drop));
                    continue;
                }
                let version = world.version(who.id).await;
                let new = new_session(who.id, version, password());
                let tx = accounts.begin().await.unwrap();
                let session = match accounts.start_session(tx, new).await {
                    Ok(signed_in) => signed_in.session,
                    Err(error) => {
                        refused(Err(error));
                        continue;
                    }
                };
                if (worker + turn) % 2 == 0 {
                    let with = ChangeWith::CurrentPassword(PASSWORD);
                    let text = if turn % 4 < 2 { NEW } else { PASSWORD };
                    let changed = accounts.change_password(me(), who.id, session, with, text);
                    went += refused(changed.await);
                    continue;
                }
                let to_move = action(who.id, session, &Purpose::EmailChange);
                let proof = match accounts.prove_by_password(me(), &to_move, PASSWORD).await {
                    Ok(proof) => proof.id,
                    Err(error) => {
                        refused(Err(error));
                        continue;
                    }
                };
                let to = format!("w{worker}t{turn}@acme.example");
                let seen = updated_at(&world, who.id).await;
                let started = accounts
                    .change_email_start(me(), who.id, session, proof, seen, &to)
                    .await;
                let finished = match started {
                    Ok(started) => {
                        let id = started.challenge_id;
                        accounts.finish_sending().await;
                        accounts
                            .change_email_finish(me(), who.id, session, id, &mail.code(&to))
                            .await
                    }
                    Err(error) => Err(error),
                };
                went += refused(finished);
            }
            went
        }));
    }
    let mut went = 0;
    for worker in workers {
        went += worker.await.unwrap();
    }
    assert!(went > 3, "{went}");
    accounts.finish_sending().await;
    let one = format!(
        "SELECT count(*) FROM auth.credential WHERE user_id = '{}'",
        who.id
    );
    let passwords: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(one))
        .fetch_one(world.pool())
        .await
        .unwrap();
    assert_eq!(passwords, 1);
    let Ok(world) = Arc::try_unwrap(world) else {
        panic!("still in use");
    };
    world.done().await;
}
