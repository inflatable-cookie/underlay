//! Stops on real Postgres.

use chrono::{TimeDelta, Utc};
use underlay_email::MessageKind;
use uuid::Uuid;

use super::consent::agree;
use super::product::{address, bench, committed, event, Bench, ANN, BO};
use crate::stops::blocks;
use crate::{
    AddressProof, DeliveryError, EventKind, ReleaseReason, Stop, StopCheck, StopOwner, Subject,
    SuppressionSource,
};

const BY: Uuid = Uuid::from_u128(0x57aff);
const INBOX: &str = "inbox@example.com";

pub(super) async fn suppress(bench: &Bench, stop: Stop) -> Result<(), DeliveryError> {
    committed!(bench, |conn| bench.delivery.suppress(conn, &stop))
}

pub(super) fn off(owner: StopOwner, purpose: &str) -> Stop {
    Stop::unsubscribed(
        address(INBOX),
        purpose,
        owner,
        SuppressionSource::Preferences,
    )
}

fn proof(minutes: i64) -> AddressProof {
    AddressProof {
        address: address(INBOX),
        proved_at: Utc::now() + TimeDelta::minutes(minutes),
    }
}

#[test]
fn what_this_build_does_not_know_stops_more() {
    use MessageKind::{Optional, Service};
    for (scope, reason, service, optional) in [
        ("all", "hard_bounce", true, true),
        ("all", "unsubscribed", false, true),
        ("all", "later", true, true),
        ("optional", "complaint", false, true),
        ("optional", "later", false, true),
        ("purpose:news", "unsubscribed", false, true),
        ("purpose:other", "unsubscribed", false, false),
        ("purpose:other", "later", false, true),
        ("later", "unsubscribed", true, true),
        ("purpose:", "complaint", true, true),
    ] {
        let found = [Service, Optional].map(|kind| blocks(scope, reason, kind, &["news"]));
        assert_eq!(found, [service, optional], "{scope} {reason}");
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_bounce_stops_codes_and_a_complaint_or_unsubscribe_does_not() {
    let bench = bench().await;
    suppress(&bench, Stop::complaint(address(INBOX)))
        .await
        .unwrap();
    suppress(&bench, off(StopOwner::Person(ANN), "newsletter"))
        .await
        .unwrap();
    assert_eq!(
        bench.check(Some(ANN), INBOX, "sign_in").await,
        StopCheck::Clear
    );
    assert_eq!(
        bench.check(Some(ANN), INBOX, "offers").await,
        StopCheck::Stopped
    );
    assert_eq!(
        bench.check(None, "else@example.com", "offers").await,
        StopCheck::NoConsent
    );

    // Both spellings of a domain are one address.
    suppress(&bench, Stop::hard_bounce(address("Bo@bücher.example")))
        .await
        .unwrap();
    let ascii = "bo@xn--bcher-kva.example";
    assert_eq!(
        bench.check(None, ascii, "sign_in").await,
        StopCheck::Stopped
    );

    // Without an address there is nothing to look for, so the answer is no.
    let who = crate::Recipient::person(ANN, None);
    let error = committed!(bench, |conn| bench
        .delivery
        .check_stops(conn, &who, "sign_in"));
    assert_eq!(error.unwrap_err().code(), "delivery.no_address");

    for (stop, code) in [
        (off(StopOwner::Contact, "sign_in"), "delivery.not_optional"),
        (
            off(StopOwner::Contact, "nothing"),
            "delivery.purpose_unknown",
        ),
        (
            off(StopOwner::Erasure(BO), "offers"),
            "delivery.erasure_not_started",
        ),
    ] {
        assert_eq!(suppress(&bench, stop).await.unwrap_err().code(), code);
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn asking_again_moves_one_stop_and_each_owner_keeps_their_own() {
    let bench = bench().await;
    for owner in [
        StopOwner::Person(ANN),
        StopOwner::Person(BO),
        StopOwner::Contact,
        StopOwner::Person(ANN),
    ] {
        suppress(&bench, off(owner, "newsletter")).await.unwrap();
    }
    let rows = bench.rows("suppression").await;
    assert_eq!(rows.len(), 3);
    assert!(rows[0]["stopped_at"].as_str() > rows[2]["stopped_at"].as_str());

    // One agreeing leaves the others.
    let lifted = agree(&bench, Some(ANN), INBOX, "newsletter", None).await;
    assert_eq!(lifted.unwrap().stops.len(), 1);
    assert_eq!(
        bench.check(Some(ANN), INBOX, "newsletter").await,
        StopCheck::Stopped
    );
    let live = committed!(bench, |conn| bench.delivery.stops_at(conn, &address(INBOX))).unwrap();
    let owners: Vec<_> = live.iter().map(|stop| stop.person_id).collect();
    assert_eq!(owners, [Some(BO), None]);

    // The database's clock may be a little ahead of ours.
    bench
        .run("UPDATE delivery.suppression SET stopped_at = stopped_at - interval '1 minute'")
        .await;
    // A contact needs a proof from after the stop, for this address.
    for (proof, lifts) in [(proof(-5), false), (proof(5), false), (proof(0), true)] {
        let result = agree(&bench, None, INBOX, "newsletter", Some(proof.proved_at)).await;
        assert_eq!(result.is_ok(), lifts);
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn agreeing_never_lifts_a_wider_stop() {
    let bench = bench().await;
    let all = Stop::unsubscribed_from_all(
        address(INBOX),
        StopOwner::Person(ANN),
        SuppressionSource::Link,
    );
    suppress(&bench, all).await.unwrap();
    suppress(&bench, Stop::complaint(address(INBOX)))
        .await
        .unwrap();
    suppress(&bench, Stop::operator_block(address(INBOX), false))
        .await
        .unwrap();
    let lifted = agree(&bench, Some(ANN), INBOX, "newsletter", None).await;
    assert!(lifted.unwrap().stops.is_empty());
    assert_eq!(
        bench
            .count("delivery.suppression WHERE released_at IS NULL")
            .await,
        3
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn support_lifts_facts_and_not_a_persons_own_choice() {
    let bench = bench().await;
    let inbox = address(INBOX);
    suppress(&bench, Stop::hard_bounce(inbox.clone()))
        .await
        .unwrap();
    suppress(&bench, off(StopOwner::Person(ANN), "offers"))
        .await
        .unwrap();
    suppress(&bench, off(StopOwner::Contact, "offers"))
        .await
        .unwrap();
    // The database's clock may be a little ahead of ours.
    bench
        .run("UPDATE delivery.suppression SET stopped_at = stopped_at - interval '1 minute'")
        .await;
    let stops = committed!(bench, |conn| bench.delivery.stops_at(conn, &inbox)).unwrap();
    let id = |reason: &str, person| {
        let found = |stop: &&crate::HeldStop| stop.reason == reason && stop.person_id == person;
        stops.iter().find(found).unwrap().id
    };
    let bounce = id("hard_bounce", None);
    let nobodys = id("unsubscribed", None);
    let elsewhere = address("else@example.com");
    let (old, new) = (proof(-5), proof(0));
    for (to, stop, proof, code) in [
        (&elsewhere, bounce, None, Some("delivery.stop_not_found")),
        (
            &inbox,
            id("unsubscribed", Some(ANN)),
            Some(&new),
            Some("delivery.stop_has_owner"),
        ),
        (&inbox, nobodys, None, Some("delivery.address_not_proved")),
        (
            &inbox,
            nobodys,
            Some(&old),
            Some("delivery.address_not_proved"),
        ),
        (&inbox, nobodys, Some(&new), None),
        (&inbox, bounce, None, None),
        (&inbox, bounce, None, Some("delivery.stop_not_found")),
    ] {
        let reason = ReleaseReason::Asked;
        let result = committed!(bench, |conn| bench
            .delivery
            .release(conn, to, stop, BY, reason, proof));
        assert_eq!(result.err().map(|error| error.code()), code);
    }
    assert_eq!(bench.check(None, INBOX, "sign_in").await, StopCheck::Clear);

    // A new bounce is a new stop, and the lifted one stays as history.
    suppress(&bench, Stop::hard_bounce(inbox)).await.unwrap();
    assert_eq!(
        bench.check(None, INBOX, "sign_in").await,
        StopCheck::Stopped
    );
    assert_eq!(bench.count("delivery.suppression").await, 4);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stop_is_never_missed_by_a_check_that_starts_after_it() {
    let bench = bench().await;
    // The stop is written and not committed. The check must wait for it.
    let mut first = bench.pool().begin().await.unwrap();
    bench
        .delivery
        .suppress(&mut first, &Stop::hard_bounce(address(INBOX)))
        .await
        .unwrap();
    let mut check = Box::pin(bench.check(None, INBOX, "sign_in"));
    let wait = tokio::time::timeout(std::time::Duration::from_millis(300), &mut check).await;
    assert!(wait.is_err(), "the check waits for the stop");
    first.commit().await.unwrap();
    assert_eq!(check.await, StopCheck::Stopped);

    // A hash-only stop from an event takes the same address lock.
    let bounce = event(EventKind::HardBounce, "e1", None, "gone@example.com");
    bench.delivery.record_event(&bounce).await.unwrap();
    assert_eq!(
        bench.check(None, "gone@example.com", "sign_in").await,
        StopCheck::Stopped
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_imported_stop_commits_with_the_product_and_respects_a_later_lift() {
    let bench = bench().await;
    let stop = Stop::operator_block(address(INBOX), true);
    let at = Utc::now() - TimeDelta::hours(1);
    let mut tx = bench.pool().begin().await.unwrap();
    bench
        .delivery
        .import_stop(&mut tx, &stop, at)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(bench.check(None, INBOX, "sign_in").await, StopCheck::Clear);

    for _ in 0..2 {
        committed!(bench, |conn| bench.delivery.import_stop(conn, &stop, at)).unwrap();
    }
    assert_eq!(
        bench.check(None, INBOX, "sign_in").await,
        StopCheck::Stopped
    );
    let (id, source, time): (Uuid, String, chrono::DateTime<Utc>) =
        sqlx::query_as("SELECT id, source, stopped_at FROM delivery.suppression")
            .fetch_one(bench.pool())
            .await
            .unwrap();
    assert_eq!(source, "import");
    assert_eq!(time.timestamp_micros(), at.timestamp_micros());

    let lifted = committed!(bench, |conn| bench.delivery.release(
        conn,
        &address(INBOX),
        id,
        BY,
        ReleaseReason::Mistake,
        None
    ))
    .unwrap();
    assert_eq!(lifted.stops, [id]);
    committed!(bench, |conn| bench.delivery.import_stop(conn, &stop, at)).unwrap();
    assert_eq!(bench.check(None, INBOX, "sign_in").await, StopCheck::Clear);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_imported_unsubscribe_respects_only_its_owners_lift() {
    let bench = bench().await;
    let at = Utc::now() - TimeDelta::minutes(5);
    let bo = off(StopOwner::Person(BO), "newsletter");
    suppress(&bench, bo.clone()).await.unwrap();
    let lifted = agree(&bench, Some(BO), INBOX, "newsletter", None)
        .await
        .unwrap();
    assert_eq!(lifted.stops.len(), 1);

    let ann = off(StopOwner::Person(ANN), "newsletter");
    for stop in [&bo, &ann] {
        committed!(bench, |conn| bench.delivery.import_stop(conn, stop, at)).unwrap();
    }
    let owners: Vec<(Option<Uuid>, String)> = sqlx::query_as(
        "SELECT person_id, source FROM delivery.suppression WHERE released_at IS NULL",
    )
    .fetch_all(bench.pool())
    .await
    .unwrap();
    assert_eq!(owners, [(Some(ANN), "import".into())]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_contacts_import_survives_another_persons_lift_and_keeps_only_a_hash_after_erasure() {
    let bench = bench().await;
    let at = Utc::now() - TimeDelta::minutes(5);
    suppress(&bench, off(StopOwner::Person(BO), "newsletter"))
        .await
        .unwrap();
    let lifted = agree(&bench, Some(BO), INBOX, "newsletter", None)
        .await
        .unwrap();
    assert_eq!(lifted.stops.len(), 1);

    let subject = Subject::person(ANN).with_address(address(INBOX));
    let _ = committed!(bench, |conn| bench.delivery.forget_person(
        conn,
        Uuid::from_u128(1),
        &subject,
        None
    ))
    .unwrap();
    let stop = off(StopOwner::Contact, "newsletter");
    for _ in 0..2 {
        committed!(bench, |conn| bench.delivery.import_stop(conn, &stop, at)).unwrap();
    }
    let hashes = "delivery.suppression WHERE source = 'import' AND released_at IS NULL
        AND address IS NULL AND address_hash IS NOT NULL
        AND person_id IS NULL AND erasure_id IS NULL";
    assert_eq!(bench.count(hashes).await, 1);
    assert_eq!(
        bench.check(None, INBOX, "newsletter").await,
        StopCheck::Stopped
    );
    bench.done().await;
}
