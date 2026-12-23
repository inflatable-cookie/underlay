//! Underlay's own classes, on its real tables.

use uuid::Uuid;

use super::bench::{audit_table, Bench, BY};
use crate::{PrivacyAlert, Register};

const ANN: Uuid = Uuid::from_u128(0xa1);

const ROWS: &str = "
    INSERT INTO auth.users (id, email, status) VALUES (ANN, 'ann@example.com', 'active');
    INSERT INTO auth.login_attempt (user_id, success, attempted_at)
        VALUES (ANN, TRUE, now() - interval '40 days');
    INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata)
        VALUES (ANN, ANN, 'password', 'live', '{}');
    INSERT INTO auth.removed_credential (credential_id, user_id, type, secret_encrypted, metadata,
        verified, added_at, removed_at, reason)
    SELECT gen_random_uuid(), ANN, 'password', 'old', '{}', TRUE, now(), now() - age, 'replaced'
        FROM unnest(ARRAY[interval '23 hours', '25 hours']) AS age;";

/// Everything Underlay has on this branch, with Ann's rows.
async fn bench() -> Bench {
    let mut parts = super::underlay();
    parts.push(audit_table());
    parts.push(super::parts::product());
    let migrations = super::parts::migrations();
    let own = { migrations.iter() }
        .map(String::as_str)
        .filter(|sql| !sql.contains("privacy.restore_mark"));
    let rows = ROWS.replace("ANN", &format!("'{ANN}'"));
    let sql: Vec<_> = own.chain([rows.as_str()]).collect();
    Bench::with(Register::new(parts), &sql).await
}

async fn run_twice(bench: &Bench) {
    for _ in 0..2 {
        bench.privacy.run_schedule().await.unwrap();
        for run in bench.privacy.runs_to_confirm().await.unwrap() {
            bench.privacy.confirm_run(run.id, BY).await.unwrap();
        }
    }
}

const RECORDS: &str = "auth.login_attempt";
const REMOVED: &str = "auth.removed_credential";
const LIVE: &str = "auth.credential WHERE secret_encrypted = 'live'";

/// Holding one class keeps that one and lets the other go.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_sign_in_class_can_be_held_alone() {
    for (held, records, removed) in [
        (None, 0, 1),
        (Some("auth.records"), 1, 1),
        (Some("auth.methods"), 0, 2),
    ] {
        let bench = bench().await;
        if let Some(class) = held {
            bench.hold(class, Some(ANN)).await.unwrap();
        }
        run_twice(&bench).await;
        assert_eq!(bench.count(RECORDS).await, records, "{held:?}");
        assert_eq!(bench.count(REMOVED).await, removed, "{held:?}");
        // A live method has no age.
        assert_eq!(bench.count(LIVE).await, 1);
        bench.done().await;
    }
}

/// Their own jobs, or later steps, delete these.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_schedule_leaves_classes_that_other_code_deletes() {
    let bench = bench().await;
    run_twice(&bench).await;
    let others = "privacy.schedule_run WHERE class ~ '^(delivery|privacy)[.]'
        OR class IN ('auth.challenges', 'auth.limits')";
    assert_eq!(bench.count(others).await, 0);
    assert!(bench.count("privacy.schedule_run").await > 0);
    let alerts = bench.alerts();
    let dry = |alert: &PrivacyAlert| matches!(alert, PrivacyAlert::RunNeedsConfirming { .. });
    assert!(alerts.iter().all(dry), "{alerts:?}");
    bench.done().await;
}

/// Every class Underlay says can be held is one a hold can be placed on.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_class_that_can_be_held_can_be_counted_for_one_person_and_for_all() {
    let bench = bench().await;
    let can = bench.privacy.register().classes();
    let can = can.filter(|class| class.hold == crate::CanHold::Yes);
    let mut names = Vec::new();
    for class in can {
        let hold = crate::NewHold {
            future_rows: true,
            ..super::bench::new_hold(class.name, Some(ANN))
        };
        let placed = bench.privacy.place_hold(hold).await.unwrap();
        assert!(placed.covers.contains(&class.name));
        assert_eq!(
            bench.may_delete(class.name, Some(ANN)).await,
            Err("privacy.held")
        );
        names.push(class.name);
    }
    assert!(
        names.contains(&"auth.records") && names.contains(&"payment.link"),
        "{names:?}"
    );
    bench.done().await;
}
