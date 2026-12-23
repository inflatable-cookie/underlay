//! Recovering provider stops after restoring a database.

use chrono::{TimeDelta, Utc};
use underlay_email::{ProviderStop, ProviderStopReason, ProviderStops};
use uuid::Uuid;

use super::held;
use super::product::{address, bench, committed, started, ANN, BO};
use super::stops::suppress;
use crate::{ReleaseReason, Stop, StopCheck, Subject, UnreadStops};

#[tokio::test]
#[ignore = "requires Postgres"]
async fn recovered_stops_are_hashes_and_one_lifted_since_stays_lifted() {
    let bench = bench().await;
    let now = Utc::now();
    let ago = |minutes| now - TimeDelta::minutes(minutes);
    let stop = |to: &str, reason, minutes| ProviderStop {
        address: address(to),
        reason,
        at: ago(minutes),
    };
    let listed = ProviderStops::Listed(vec![
        stop("a@example.com", ProviderStopReason::HardBounce, 30),
        stop("b@example.com", ProviderStopReason::Complaint, 90),
        stop("c@example.com", ProviderStopReason::Unsubscribed, 30),
        stop("lifted@example.com", ProviderStopReason::HardBounce, 30),
        stop("old@example.com", ProviderStopReason::HardBounce, 200),
    ]);
    let to = address("lifted@example.com");
    suppress(&bench, Stop::hard_bounce(to.clone()))
        .await
        .unwrap();
    let id = committed!(bench, |conn| bench.delivery.stops_at(conn, &to)).unwrap()[0].id;
    let reason = ReleaseReason::Mistake;
    let released = committed!(bench, |conn| bench
        .delivery
        .release(conn, &to, id, BO, reason, None))
    .unwrap();
    assert_eq!(released.stops, [id]);

    let delivery = started(bench.pool(), held(None), bench.acme.clone(), listed)
        .await
        .unwrap();
    let first = delivery.recover_stops(ago(60)).await.unwrap();
    assert_eq!((first.added, first.already, first.unread.len()), (3, 1, 0));
    let again = delivery.recover_stops(ago(60)).await.unwrap();
    assert_eq!((again.added, again.already), (0, 4));
    let hashes = "delivery.suppression WHERE source = 'restore'
         AND address IS NULL AND address_hash IS NOT NULL";
    assert_eq!(bench.count(hashes).await, 3);
    assert_eq!(
        bench.check(None, "a@example.com", "sign_in").await,
        StopCheck::Stopped
    );
    assert_eq!(
        bench.check(None, "b@example.com", "sign_in").await,
        StopCheck::Clear
    );
    assert_eq!(
        bench.check(None, "old@example.com", "sign_in").await,
        StopCheck::Clear
    );

    assert_eq!(
        bench.check(None, "lifted@example.com", "sign_in").await,
        StopCheck::Clear
    );

    // A provider with no list, or no answer, is named.
    for (stops, try_again) in [
        (ProviderStops::NotSupported, false),
        (ProviderStops::Unavailable, true),
    ] {
        let delivery = started(bench.pool(), held(None), bench.acme.clone(), stops)
            .await
            .unwrap();
        let unread = delivery.recover_stops(ago(60)).await.unwrap().unread;
        let (provider, stream) = ("postmark", "service".into());
        assert_eq!(
            unread,
            [UnreadStops {
                provider,
                stream,
                try_again
            }]
        );
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_recovered_unsubscribe_joins_its_erasure_and_a_complaint_stays_address_wide() {
    let bench = bench().await;
    let erased_at = Utc::now();
    let inbox = address("erased@example.com");
    let subject = Subject::person(ANN).with_address(inbox.clone());
    let erasure = Uuid::from_u128(1);
    let _ = committed!(bench, |conn| bench
        .delivery
        .forget_person(conn, erasure, &subject, None))
    .unwrap();

    let stop = |reason| ProviderStop {
        address: inbox.clone(),
        reason,
        at: erased_at - TimeDelta::minutes(10),
    };
    let listed = ProviderStops::Listed(vec![
        stop(ProviderStopReason::Unsubscribed),
        stop(ProviderStopReason::Complaint),
    ]);
    let delivery = started(bench.pool(), held(None), bench.acme.clone(), listed)
        .await
        .unwrap();
    let first = delivery.recover_stops(erased_at).await.unwrap();
    assert_eq!((first.added, first.already), (2, 0));
    let again = delivery.recover_stops(erased_at).await.unwrap();
    assert_eq!((again.added, again.already), (0, 2));
    let owners: Vec<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT reason, erasure_id FROM delivery.suppression
         WHERE source = 'restore' AND address IS NULL AND person_id IS NULL
             AND address_hash IS NOT NULL AND released_at IS NULL
         ORDER BY reason",
    )
    .fetch_all(bench.pool())
    .await
    .unwrap();
    assert_eq!(
        owners,
        [
            ("complaint".into(), None),
            ("unsubscribed".into(), Some(erasure))
        ]
    );
    bench.done().await;
}
