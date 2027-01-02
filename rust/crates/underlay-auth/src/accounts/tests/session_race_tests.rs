//! Two things at once on one account. `#[ignore]`d by default, like the other
//! Postgres tests.
//!
//! Orders are forced, not hoped for: a test holds a lock the first flow needs
//! after it has taken its own, and lets go once the second is waiting.

use std::time::Duration;

use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use underlay_core::Uuid;

use super::postgres_tests::{count, exec};
use super::session_tests::*;
use super::*;
use crate::session::SessionServiceConfig;

/// Wait until `n` other connections are waiting for a lock.
pub(super) async fn waiting(pool: &PgPool, n: i64) {
    for _ in 0..500 {
        let blocked = count(
            pool,
            "pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .await;
        if blocked == n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{n} flows never waited for a lock");
}

/// Stop every flow at the product's step that touches this table.
pub(super) async fn hold<'a>(pool: &'a PgPool, table: &str) -> Transaction<'a, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    let lock = format!("LOCK TABLE auth.{table} IN ACCESS EXCLUSIVE MODE");
    sqlx::raw_sql(sqlx::AssertSqlSafe(lock))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// The changes of the contract's table, as a product's own code makes them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Change {
    Password,
    Suspended,
    Roles,
    PasskeyRemoved,
    SignedOutEverywhere,
    /// By its owner, so the sessions stay. Not in [`CHANGES`], which end or lower them.
    Address,
}

pub(super) const CHANGES: [Change; 5] = [
    Change::Password,
    Change::Suspended,
    Change::Roles,
    Change::PasskeyRemoved,
    Change::SignedOutEverywhere,
];

pub(super) async fn make(
    accounts: &Accounts<Acme>,
    conn: &mut PgConnection,
    account: Uuid,
    change: Change,
) {
    lock_accounts(conn, &[account]).await.unwrap();
    let id = account.into_inner();
    let sql = match change {
        Change::Password => {
            "UPDATE auth.credential SET secret_encrypted = 'y' WHERE user_id = $1 AND type = 'password'"
        }
        Change::Suspended => "UPDATE auth.users SET status = 'suspended' WHERE id = $1",
        Change::Roles => "INSERT INTO auth.acme_role VALUES ($1, 'staff')",
        Change::PasskeyRemoved => {
            "DELETE FROM auth.credential WHERE user_id = $1 AND type = 'passkey'"
        }
        Change::SignedOutEverywhere => "SELECT $1",
        Change::Address => "UPDATE auth.users SET email = 'new-' || email WHERE id = $1",
    };
    sqlx::query(sql).bind(id).execute(&mut *conn).await.unwrap();
    if change == Change::Roles {
        accounts.roles_changed(conn, account).await.unwrap();
    } else {
        let sessions = match change {
            Change::PasskeyRemoved => SessionEffect::Lower { except: None },
            Change::Address => SessionEffect::Keep,
            _ => SessionEffect::EndAll { reason: "changed" },
        };
        security_changed(conn, account, sessions).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_while_a_proof_is_being_used_starts_and_raises_nothing() {
    let world = World::new().await;
    let pool = world.pool();
    for (n, change) in CHANGES.into_iter().enumerate() {
        for (m, two) in [false, true].into_iter().enumerate() {
            let who = world.person(&format!("p{n}{m}"), &["member"]).await;
            world.add_method(who.id, "totp").await;
            let key = world.add_method(who.id, "passkey").await;
            let old = world.sign_in(&who).await;
            let proofs = if two {
                SignInProofs::Passkey { credential: key }
            } else {
                password()
            };
            // Both read the version before the change commits, then wait for it.
            let mut tx = pool.begin().await.unwrap();
            make(&world.accounts, &mut tx, who.id, change).await;
            let (sign_in, raise, ()) = tokio::join!(
                world.try_sign_in(&who, proofs),
                world.raise(who.id, old.session, RaiseProof::Passkey { credential: key }),
                async {
                    waiting(pool, 2).await;
                    tx.commit().await.unwrap();
                }
            );
            let expected = if two {
                "auth.passkey_authentication_failed"
            } else {
                "auth.wrong_credentials"
            };
            assert_eq!(code(&sign_in), expected, "{change:?}");
            let (expected, live) = match change {
                Change::Suspended => ("auth.account_suspended", vec![]),
                Change::PasskeyRemoved => ("auth.challenge_invalid", vec![old.session]),
                _ => ("auth.session_revoked", vec![]),
            };
            assert_eq!(code(&raise), expected, "{change:?}");
            assert_eq!(world.live(who.id).await, live, "{change:?}");
            for session in live {
                assert_eq!(world.area(who.id, session).await, "auth.mfa_required");
            }
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_just_after_a_sign_in_or_raise_still_takes_effect() {
    let world = World::new().await;
    let pool = world.pool();
    for (n, change) in CHANGES.into_iter().enumerate() {
        for raising in [false, true] {
            let who = world.person(&format!("p{n}{raising}"), &["member"]).await;
            world.add_method(who.id, "totp").await;
            let key = world.add_method(who.id, "passkey").await;
            let old = world.sign_in(&who).await;

            // The flow has the account and stops at the product's step.
            let gate = hold(pool, "acme_audit").await;
            let flow = async {
                if raising {
                    let proof = RaiseProof::Passkey { credential: key };
                    world
                        .raise(who.id, old.session, proof)
                        .await
                        .unwrap()
                        .session
                } else {
                    let proofs = SignInProofs::Passkey { credential: key };
                    world.try_sign_in(&who, proofs).await.unwrap().session
                }
            };
            let after = async {
                waiting(pool, 1).await;
                let mut tx = pool.begin().await.unwrap();
                make(&world.accounts, &mut tx, who.id, change).await;
                tx.commit().await.unwrap();
            };
            let release = async {
                waiting(pool, 2).await;
                gate.commit().await.unwrap();
            };
            let (session, (), ()) = tokio::join!(flow, after, release);
            if change == Change::PasskeyRemoved {
                // The session stays, without what the passkey gave it.
                assert!(world.live(who.id).await.contains(&session));
                assert_eq!(world.area(who.id, session).await, "auth.mfa_required");
            } else {
                assert!(world.live(who.id).await.is_empty(), "{change:?}");
            }
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn many_sign_ins_at_once_stay_inside_the_limit() {
    let world = World::new().await;
    let who = world.person("robin", &["limited"]).await;
    let before = world.sign_in(&who).await.session;
    let started: Vec<Uuid> = {
        let flows = (0..12).map(|_| {
            let accounts = world.accounts.clone();
            let new = new_session(who.id, 0, password());
            tokio::spawn(async move {
                let tx = accounts.begin().await.unwrap();
                accounts.start_session(tx, new).await.unwrap().session
            })
        });
        let flows: Vec<_> = flows.collect();
        let mut started = Vec::new();
        for flow in flows {
            started.push(flow.await.unwrap());
        }
        started
    };
    let live = world.live(who.id).await;
    assert_eq!(live.len(), 2);
    assert!(live.iter().all(|s| started.contains(s) && *s != before));
    assert_eq!(
        count(
            world.pool(),
            "auth.session WHERE revocation_reason = 'session_cap_exceeded' \
             AND NOT is_active AND status = 'revoked'"
        )
        .await,
        11
    );
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_refresh_in_progress_and_whatever_comes_next() {
    let world = World::new().await;
    let pool = world.pool();
    let accounts = &world.accounts;
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Next {
        Refresh,
        SignOut,
        EndSession,
        EverythingEnds,
        Limit,
        Raise,
        FactorRemoved,
    }
    for next in [
        Next::Refresh,
        Next::SignOut,
        Next::EndSession,
        Next::EverythingEnds,
        Next::Limit,
        Next::Raise,
        Next::FactorRemoved,
    ] {
        let who = world.person(&format!("{next:?}"), &["member"]).await;
        world.add_method(who.id, "totp").await;
        let start = world.sign_in_two(&who).await;
        let token = &start.tokens.refresh_token;

        // The refresh has the session and stops where it reads the roles.
        let gate = hold(pool, "acme_role").await;
        let first = async { accounts.refresh(&caller(), token).await };
        let second = async {
            waiting(pool, 1).await;
            match next {
                Next::Refresh => {
                    let again = accounts.refresh(&caller(), token).await.unwrap();
                    return Some(again.tokens.refresh_token);
                }
                Next::SignOut => {
                    accounts.sign_out(&caller(), token).await.unwrap();
                }
                Next::EndSession => accounts
                    .end_session(&caller(), who.id, start.session)
                    .await
                    .unwrap(),
                Next::EverythingEnds => {
                    let ended = accounts
                        .sign_out_everywhere(&caller(), who.id, None)
                        .await
                        .unwrap();
                    assert_eq!(ended, [start.session]);
                }
                Next::Limit => {
                    let mut tx = pool.begin().await.unwrap();
                    make(accounts, &mut tx, who.id, Change::Roles).await;
                    tx.commit().await.unwrap();
                }
                Next::Raise => {
                    let raised = world
                        .raise(who.id, start.session, AUTHENTICATOR)
                        .await
                        .unwrap();
                    return Some(raised.tokens.refresh_token);
                }
                Next::FactorRemoved => {
                    let mut tx = pool.begin().await.unwrap();
                    lock_accounts(&mut tx, &[who.id]).await.unwrap();
                    security_changed(&mut tx, who.id, SessionEffect::Lower { except: None })
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                }
            }
            None
        };
        let release = async {
            waiting(pool, 2).await;
            gate.commit().await.unwrap();
        };
        let (first, second, ()) = tokio::join!(first, second, release);
        let first = first.unwrap();
        match next {
            Next::Refresh => {
                // Both tabs hold the one current token.
                assert_eq!(second.unwrap(), first.tokens.refresh_token);
                assert_eq!(world.live(who.id).await, [start.session]);
            }
            Next::Raise => {
                assert_ne!(second.unwrap(), first.tokens.refresh_token);
                assert_eq!(world.area(who.id, start.session).await, "ok");
            }
            Next::FactorRemoved => {
                assert_eq!(world.live(who.id).await, [start.session]);
                assert_eq!(world.area(who.id, start.session).await, "auth.mfa_required");
                let again = accounts
                    .refresh(&caller(), &first.tokens.refresh_token)
                    .await
                    .unwrap();
                assert_eq!(again.second_factor.raised_until, None);
            }
            _ => {
                // The new tokens it was given are for a session that is over.
                assert!(world.live(who.id).await.is_empty(), "{next:?}");
                let access = accounts.authenticate(&first.tokens.access_token).await;
                assert_eq!(code(&access), "auth.session_revoked");
                let again = accounts
                    .refresh(&caller(), &first.tokens.refresh_token)
                    .await;
                assert_eq!(code(&again), "auth.session_revoked");
            }
        }
    }
    world.done().await;
}

/// Waiting for the account with the session locked could deadlock.
#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_refresh_never_waits_for_the_account_to_note_that_it_was_used() {
    let world = World::new().await;
    let who = world.person("robin", &["member"]).await;
    let start = world.sign_in(&who).await;
    exec(
        world.pool(),
        "UPDATE auth.users SET last_active_at = now() - interval '2 hours'".into(),
    )
    .await;
    let old = world.last_active(who.id).await;

    let mut tx = world.pool().begin().await.unwrap();
    lock_accounts(&mut tx, &[who.id]).await.unwrap();
    let token = &start.tokens.refresh_token;
    let me = caller();
    let refresh = world.accounts.refresh(&me, token);
    let refreshed = tokio::time::timeout(Duration::from_secs(10), refresh).await;
    let refreshed = refreshed.expect("it waited").unwrap();
    assert_eq!(world.last_active(who.id).await, old);
    tx.commit().await.unwrap();

    // The next one notes it.
    let token = &refreshed.tokens.refresh_token;
    world.accounts.refresh(&me, token).await.unwrap();
    assert!(world.last_active(who.id).await > old);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_refresh_that_comes_second() {
    let world = World::new().await;
    let pool = world.pool();
    let accounts = &world.accounts;
    for change in CHANGES {
        let who = world.person(&format!("{change:?}"), &["member"]).await;
        world.add_method(who.id, "totp").await;
        let start = world.sign_in_two(&who).await;
        let mut tx = pool.begin().await.unwrap();
        make(accounts, &mut tx, who.id, change).await;
        let (refresh, ()) = tokio::join!(
            async {
                accounts
                    .refresh(&caller(), &start.tokens.refresh_token)
                    .await
            },
            async {
                waiting(pool, 1).await;
                tx.commit().await.unwrap();
            }
        );
        if change == Change::PasskeyRemoved {
            // Lowered while it waited, and the refresh does not bring it back.
            assert_eq!(refresh.unwrap().second_factor.raised_until, None);
            assert_eq!(world.area(who.id, start.session).await, "auth.mfa_required");
        } else {
            assert_eq!(code(&refresh), "auth.session_revoked", "{change:?}");
            assert!(world.live(who.id).await.is_empty());
        }
    }

    // A sign-out and a raise that already have the session.
    let who = world.person("robin", &["member"]).await;
    world.add_method(who.id, "totp").await;
    let start = world.sign_in(&who).await;
    let token = &start.tokens.refresh_token;
    let gate = hold(pool, "acme_audit").await;
    let (raised, refreshed, ()) = tokio::join!(
        world.raise(who.id, start.session, AUTHENTICATOR),
        async {
            waiting(pool, 1).await;
            accounts.refresh(&caller(), token).await
        },
        async {
            waiting(pool, 2).await;
            gate.commit().await.unwrap();
        }
    );
    let (raised, refreshed) = (raised.unwrap(), refreshed.unwrap());
    assert_eq!(refreshed.tokens.refresh_token, raised.tokens.refresh_token);
    assert_eq!(refreshed.second_factor, raised.second_factor);

    let token = &raised.tokens.refresh_token;
    let gate = hold(pool, "acme_audit").await;
    let (out, refreshed, ()) = tokio::join!(
        async { accounts.sign_out(&caller(), token).await },
        async {
            waiting(pool, 1).await;
            accounts.refresh(&caller(), token).await
        },
        async {
            waiting(pool, 2).await;
            gate.commit().await.unwrap();
        }
    );
    out.unwrap();
    assert_eq!(code(&refreshed), "auth.session_revoked");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn an_old_refresh_token_ends_the_session_only_when_it_is_reuse() {
    let world = World::new().await;
    let window = |seconds| {
        AccountSettings::new().with_session(
            SessionServiceConfig::new().with_refresh_replay_window(Duration::from_secs(seconds)),
        )
    };
    let who = world.person("robin", &["member"]).await;
    world.add_method(who.id, "totp").await;

    // With no window, the loser of two at once is refused and nothing ends.
    let none = world.having(window(0));
    let start = world.sign_in(&who).await;
    let token = &start.tokens.refresh_token;
    let gate = hold(world.pool(), "acme_role").await;
    let (first, second, ()) = tokio::join!(
        async { none.refresh(&caller(), token).await },
        async {
            waiting(world.pool(), 1).await;
            none.refresh(&caller(), token).await
        },
        async {
            waiting(world.pool(), 2).await;
            gate.commit().await.unwrap();
        }
    );
    let first = first.unwrap();
    assert_eq!(code(&second), "auth.token_invalid");
    assert_eq!(world.live(who.id).await, [start.session]);
    // Sign-out with it is refused too, and ends nothing.
    let out = none.sign_out(&caller(), token).await;
    assert_eq!(code(&out), "auth.token_invalid");
    assert_eq!(world.live(who.id).await, [start.session]);
    // The same token sent again later is reuse.
    assert_eq!(
        code(&none.refresh(&caller(), token).await),
        "auth.token_invalid"
    );
    assert!(world.live(who.id).await.is_empty());
    let after = none.refresh(&caller(), &first.tokens.refresh_token).await;
    assert_eq!(code(&after), "auth.session_revoked");

    // A token copied before a raise is caught once the window is over.
    let short = world.having(window(1));
    let start = world.sign_in(&who).await;
    let raised = world
        .raise(who.id, start.session, AUTHENTICATOR)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let copied = short.refresh(&caller(), &start.tokens.refresh_token).await;
    assert_eq!(code(&copied), "auth.token_invalid");
    assert_eq!(
        world.area(who.id, start.session).await,
        "auth.session_revoked"
    );
    let owner = short.refresh(&caller(), &raised.tokens.refresh_token).await;
    assert_eq!(code(&owner), "auth.session_revoked");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_deadlock_with_other_code_is_tried_again() {
    let world = World::new().await;
    let pool = world.pool();
    let who = world.person("robin", &["member"]).await;
    let start = world.sign_in(&who).await;
    // Code that takes the locks in the wrong order: the session, then the account.
    let mut other = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM auth.session WHERE id = $1 FOR UPDATE")
        .bind(start.session.into_inner())
        .execute(&mut *other)
        .await
        .unwrap();
    let caller = caller();
    let (ended, ()) = tokio::join!(
        world.accounts.sign_out_everywhere(&caller, who.id, None),
        async {
            waiting(pool, 1).await;
            // It has waited longest, so Postgres stops it and not this.
            sqlx::query("SELECT 1 FROM auth.users WHERE id = $1 FOR NO KEY UPDATE")
                .bind(who.id.into_inner())
                .execute(&mut *other)
                .await
                .unwrap();
            other.commit().await.unwrap();
        }
    );
    assert_eq!(ended.unwrap(), [start.session]);
    assert_eq!(world.version(who.id).await, 1);
    world.done().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn every_flow_at_once_never_deadlocks() {
    let world = World::new().await;
    let mut people = Vec::new();
    for name in ["robin", "sam"] {
        let who = world.person(name, &["limited"]).await;
        world.add_method(who.id, "totp").await;
        people.push(who.id);
    }
    let mut workers = Vec::new();
    for worker in 0..8_usize {
        let accounts = world.accounts.clone();
        let pool = world.pool().clone();
        let people = people.clone();
        workers.push(tokio::spawn(async move {
            // A refusal is fine. A storage failure, which a deadlock would be, is not.
            fn settled<T>(result: Result<T, FlowError>) -> Option<T> {
                match result {
                    Ok(value) => Some(value),
                    Err(FlowError::Refused(_)) => None,
                    Err(error) => panic!("{error}"),
                }
            }
            let mut held = None;
            for turn in 0..40_usize {
                let account = people[(worker + turn) % 2];
                let version: i32 =
                    sqlx::query_scalar("SELECT security_version FROM auth.users WHERE id = $1")
                        .bind(account.into_inner())
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                match (worker * 5 + turn * 3) % 8 {
                    0 | 1 => {
                        let tx = accounts.begin().await.unwrap();
                        let new = new_session(account, version, two_step());
                        held = settled(accounts.start_session(tx, new).await)
                            .map(|s| (s.account, s.session, s.tokens))
                            .or(held);
                    }
                    2 | 3 => {
                        if let Some((_, _, tokens)) = &held {
                            let refreshed =
                                accounts.refresh(&caller(), &tokens.refresh_token).await;
                            held = settled(refreshed).map(|s| (s.account, s.session, s.tokens));
                        }
                    }
                    4 => {
                        if let Some((account, session, _)) = held.clone() {
                            let tx = accounts.begin().await.unwrap();
                            let raise = Raise {
                                caller: caller(),
                                account,
                                session,
                                security_version: Some(version),
                                proof: AUTHENTICATOR,
                            };
                            settled(accounts.raise_session(tx, raise).await);
                        }
                    }
                    5 => {
                        let keep = held.as_ref().map(|(_, session, _)| *session);
                        settled(accounts.sign_out_everywhere(&caller(), account, keep).await);
                    }
                    6 => {
                        // A product's admin work on both accounts.
                        let mut tx = pool.begin().await.unwrap();
                        lock_accounts(&mut tx, &people).await.unwrap();
                        for account in &people {
                            security_changed(
                                &mut tx,
                                *account,
                                SessionEffect::Lower { except: None },
                            )
                            .await
                            .unwrap();
                        }
                        tx.commit().await.unwrap();
                    }
                    _ => {
                        settle_ended_sessions(&pool, Duration::from_secs(1800), 10)
                            .await
                            .unwrap();
                        if let Some((account, session, _)) = &held {
                            settled(accounts.end_session(&caller(), *account, *session).await);
                        }
                    }
                }
            }
        }));
    }
    for worker in workers {
        worker.await.unwrap();
    }
    for account in people {
        assert!(world.live(account).await.len() <= 2);
    }
    exec(world.pool(), "DELETE FROM auth.acme_audit".to_string()).await;
    world.done().await;
}
