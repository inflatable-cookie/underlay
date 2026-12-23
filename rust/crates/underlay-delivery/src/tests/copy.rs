//! Stops in two places, and getting them back after a restore.

use chrono::{DateTime, TimeDelta, Utc};
use underlay_email::{EmailAddress, ProviderStop, ProviderStopReason, ProviderStops};
use uuid::Uuid;

use super::held;
use super::product::{address, bench, bench_with, committed, started, Acme, Bench, ANN, BO};
use super::stops::suppress;
use crate::{
    AddressProof, Agreeing, Channel, CopiedStops, DeliveryAlert, OldStop, Purpose, PurposeList,
    PurposeRule, PurposeShape, ReleaseReason, Stop, StopCheck, StopOwner, Subject, SubjectAddress,
    SuppressionSource, UnreadStops,
};

const INBOX: &str = "inbox@example.com";

fn ago(minutes: i64) -> DateTime<Utc> {
    Utc::now() - TimeDelta::minutes(minutes)
}

fn off(owner: StopOwner) -> Stop {
    off_at(INBOX, owner)
}

fn off_at(to: &str, owner: StopOwner) -> Stop {
    Stop::unsubscribed(address(to), "newsletter", owner, SuppressionSource::Link)
}

fn counts(copied: CopiedStops) -> [u64; 4] {
    [copied.added, copied.merged, copied.lifted, copied.already]
}

async fn copy(bench: &Bench, old: &[OldStop]) -> [u64; 4] {
    counts(bench.delivery.copy_stops(old).await.unwrap())
}

async fn live(bench: &Bench) -> i64 {
    bench
        .count("delivery.suppression WHERE released_at IS NULL")
        .await
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn copying_twice_adds_nothing_and_a_lift_reaches_only_its_own_stop() {
    let bench = bench().await;
    let bounce = |key: &str, at| OldStop::new(key, Stop::hard_bounce(address(INBOX)), at);
    let old = [
        bounce("1", ago(50)),
        bounce("2", ago(40)),
        OldStop::new("3", off(StopOwner::Person(ANN)), ago(30)),
        bounce("4", ago(90)).lifted(ago(80)),
    ];
    assert_eq!(copy(&bench, &old).await, [2, 1, 0, 1]);
    assert_eq!(copy(&bench, &old).await, [0, 0, 0, 4]);
    assert_eq!(live(&bench).await, 2);

    // The merged one lifted there leaves the other. An early lift is ignored.
    let old = [
        bounce("1", ago(50)).lifted(ago(45)),
        bounce("2", ago(40)).lifted(ago(10)),
    ];
    assert_eq!(copy(&bench, &old).await, [0, 0, 0, 2]);
    assert_eq!(
        bench.check(None, INBOX, "sign_in").await,
        StopCheck::Stopped
    );
    let later = [bounce("1", ago(50)).lifted(ago(5))];
    assert_eq!(copy(&bench, &later).await, [0, 0, 1, 0]);
    assert_eq!(bench.check(None, INBOX, "sign_in").await, StopCheck::Clear);

    // Its twin is still live there, so it is needed here now.
    let twin = [bounce("2", ago(40))];
    assert_eq!(copy(&bench, &twin).await, [1, 0, 0, 0]);
    assert_eq!(copy(&bench, &twin).await, [0, 0, 0, 1]);
    assert_eq!(
        bench.check(None, INBOX, "sign_in").await,
        StopCheck::Stopped
    );
    let lifted = [bounce("2", ago(40)).lifted(ago(4))];
    assert_eq!(copy(&bench, &lifted).await, [0, 0, 1, 0]);

    // The old row as it was does not bring the stop back. A new one does.
    assert_eq!(copy(&bench, &[bounce("1", ago(50))]).await, [0, 0, 0, 1]);
    assert_eq!(copy(&bench, &[bounce("1", ago(1))]).await, [1, 0, 0, 0]);
    assert_eq!(copy(&bench, &[bounce("1", ago(1))]).await, [0, 0, 0, 1]);
    assert_eq!(
        bench.check(None, INBOX, "sign_in").await,
        StopCheck::Stopped
    );

    // The row now names another address, so it is a new stop. The first one stays.
    let moved = [OldStop::new(
        "3",
        off_at("x@example.com", StopOwner::Person(ANN)),
        ago(30),
    )];
    assert_eq!(copy(&bench, &moved).await, [1, 0, 0, 0]);
    assert_eq!(copy(&bench, &moved).await, [0, 0, 0, 1]);
    assert_eq!(
        bench.check(None, "x@example.com", "newsletter").await,
        StopCheck::Stopped
    );
    assert_eq!(
        bench.check(None, INBOX, "newsletter").await,
        StopCheck::Stopped
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stop_written_to_both_places_is_known_and_lifted_in_both() {
    let bench = bench_with(Acme::new(true)).await;
    let owner = StopOwner::Person(ANN);
    suppress(&bench, off(owner)).await.unwrap();
    suppress(&bench, off(owner)).await.unwrap();
    let (key, at): (String, DateTime<Utc>) =
        sqlx::query_as("SELECT id, stopped_at FROM public.acme_stop")
            .fetch_one(bench.pool())
            .await
            .unwrap();
    assert_eq!(
        copy(&bench, &[OldStop::new(&key, off(owner), at)]).await,
        [0, 0, 0, 1]
    );
    // An older row for the same stop is merged, and lifted along with it.
    let twin = OldStop::new("twin", off(owner), ago(9));
    assert_eq!(copy(&bench, &[twin]).await, [0, 1, 0, 0]);
    let agreed = Agreeing::Person(ANN);
    let lifted = committed!(bench, |conn| bench.delivery.agreed_again(
        conn,
        &agreed,
        "newsletter"
    ))
    .unwrap();
    assert_eq!(lifted.old_keys, [key, "twin".into()]);

    // Lifted here, so the copy does not bring the merged one back.
    let twin = OldStop::new("twin", off(owner), ago(9));
    assert_eq!(copy(&bench, &[twin]).await, [0, 0, 0, 1]);

    // Rolled back, neither place has it.
    let mut tx = bench.pool().begin().await.unwrap();
    bench
        .delivery
        .suppress(&mut tx, &off(StopOwner::Person(BO)))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        (live(&bench).await, bench.count("public.acme_stop").await),
        (0, 1)
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_old_table_that_uses_a_row_again_never_loses_a_stop() {
    let mut acme = Acme::new(true);
    acme.one_row = true;
    let bench = bench_with(acme).await;
    let to = address(INBOX);
    suppress(&bench, Stop::complaint(to.clone())).await.unwrap();
    suppress(&bench, Stop::hard_bounce(to.clone()))
        .await
        .unwrap();
    assert_eq!(
        bench.check(None, INBOX, "sign_in").await,
        StopCheck::Stopped
    );
    let alerts = bench.acme.alerts.lock().unwrap().clone();
    assert!(matches!(&alerts[..], [DeliveryAlert::OldRowShared { .. }]));

    // Lifted and stopped again: the live stop takes the row over.
    let stops = committed!(bench, |conn| bench.delivery.stops_at(conn, &to)).unwrap();
    for stop in stops {
        let reason = ReleaseReason::Asked;
        let _ = committed!(bench, |conn| bench
            .delivery
            .release(conn, &to, stop.id, BO, reason, None))
        .unwrap();
    }
    suppress(&bench, Stop::hard_bounce(to.clone()))
        .await
        .unwrap();
    let named = "delivery.suppression WHERE released_at IS NULL AND import_key IS NOT NULL";
    assert_eq!(bench.count(named).await, 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_old_row_that_became_a_wider_stop_is_copied_as_one() {
    let bench = bench().await;
    let row = |stop: fn(EmailAddress) -> Stop, at| OldStop::new("1", stop(address(INBOX)), at);
    assert_eq!(
        copy(&bench, &[row(Stop::complaint, ago(9))]).await,
        [1, 0, 0, 0]
    );
    assert_eq!(
        copy(&bench, &[row(Stop::hard_bounce, ago(9))]).await,
        [1, 0, 0, 0]
    );
    assert_eq!(
        copy(&bench, &[row(Stop::hard_bounce, ago(9))]).await,
        [0, 0, 0, 1]
    );
    assert_eq!(
        bench.check(None, INBOX, "sign_in").await,
        StopCheck::Stopped
    );
    // Lifting the bounce leaves the complaint.
    let lifted = row(Stop::hard_bounce, ago(9)).lifted(ago(1));
    assert_eq!(copy(&bench, &[lifted]).await, [0, 0, 1, 0]);
    assert_eq!(bench.check(None, INBOX, "sign_in").await, StopCheck::Clear);
    assert_eq!(bench.check(None, INBOX, "offers").await, StopCheck::Stopped);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_old_row_already_merged_becomes_the_row_of_the_live_stop() {
    let bench = bench().await;
    suppress(&bench, Stop::hard_bounce(address(INBOX)))
        .await
        .unwrap();
    let old = [OldStop::new("1", Stop::hard_bounce(address(INBOX)), ago(5))];
    assert_eq!(copy(&bench, &old).await, [0, 1, 0, 0]);
    let list = || async {
        committed!(bench, |conn| bench.delivery.stops_to_copy_back(
            conn,
            ago(60),
            9
        ))
        .unwrap()
    };
    let lacks = list().await.add[0].id;
    committed!(bench, |conn| bench.delivery.stop_copied(conn, lacks, "1")).unwrap();
    assert_eq!(list().await.add.len(), 0);
    assert_eq!(copy(&bench, &old).await, [0, 0, 0, 1]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn copying_back_lists_what_the_old_table_lacks_once() {
    let bench = bench().await;
    suppress(&bench, Stop::hard_bounce(address(INBOX)))
        .await
        .unwrap();
    suppress(&bench, off(StopOwner::Contact)).await.unwrap();
    copy(
        &bench,
        &[OldStop::new("old", Stop::complaint(address(INBOX)), ago(5))],
    )
    .await;
    copy(
        &bench,
        &[OldStop::new(
            "twin",
            Stop::complaint(address(INBOX)),
            ago(5),
        )],
    )
    .await;
    let lost = super::product::event(crate::EventKind::HardBounce, "e", None, "x@example.com");
    bench.delivery.record_event(&lost).await.unwrap();

    let list = || async {
        committed!(bench, |conn| bench.delivery.stops_to_copy_back(
            conn,
            ago(60),
            100
        ))
        .unwrap()
    };
    let lacks = list().await;
    assert_eq!(
        (lacks.add.len(), lacks.lift.len(), lacks.only_here),
        (2, 0, 1)
    );
    for (number, stop) in lacks.add.iter().enumerate() {
        let key = format!("back-{number}");
        committed!(bench, |conn| bench
            .delivery
            .stop_copied(conn, stop.id, &key))
        .unwrap();
        let again = committed!(bench, |conn| bench
            .delivery
            .stop_copied(conn, stop.id, "other"));
        assert_eq!(again.unwrap_err().code(), "delivery.stop_not_found");
    }
    let bounce = lacks
        .add
        .iter()
        .find(|stop| stop.reason == "hard_bounce")
        .unwrap()
        .id;
    let reason = ReleaseReason::AddressWorks;
    let to = address(INBOX);
    let released = committed!(bench, |conn| bench
        .delivery
        .release(conn, &to, bounce, BO, reason, None));
    let lacks = list().await;
    assert_eq!(lacks.add.len(), 0);
    let lifted: Vec<_> = lacks.lift.into_iter().map(|(key, _)| key).collect();
    assert_eq!(
        lifted,
        released.unwrap().old_keys,
        "merged is never copied back"
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_copy_respects_an_erasure_and_never_loses_the_stop() {
    let bench = bench().await;
    let id = Uuid::from_u128(1);
    let who = Subject::person(ANN).with_address(address(INBOX));
    let hers = OldStop::new("hers", off(StopOwner::Person(ANN)), ago(5));
    let contacts = OldStop::new("contact", off(StopOwner::Contact), ago(5));
    let block = OldStop::new("block", Stop::operator_block(address(INBOX), true), ago(5));
    let old = [hers, contacts, block];
    let _ = committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who)).unwrap();
    // Held: hers is marked, and a lift there no longer reaches it. The block names
    // nobody and the address came with no time, so only its hash is kept.
    assert_eq!(copy(&bench, &old).await, [2, 1, 0, 0]);
    let apart = "delivery.suppression WHERE erasure_id IS NULL";
    assert_eq!(bench.count(apart).await, 1);
    let block = "delivery.suppression WHERE reason = 'operator_block' AND address IS NULL";
    assert_eq!(bench.count(block).await, 1);
    let lift = [old[0].clone().lifted(Utc::now())];
    assert_eq!(copy(&bench, &lift).await, [0, 0, 0, 1]);

    let _ = committed!(bench, |conn| bench.delivery.erase(
        conn,
        id,
        crate::EraseKind::Stops
    ))
    .unwrap();
    // Cleared: the stop stays, and no address comes back.
    for _ in 0..2 {
        assert_eq!(copy(&bench, &old).await, [0, 0, 0, 3]);
    }
    assert_eq!(
        bench
            .count("delivery.suppression WHERE address IS NOT NULL")
            .await,
        0
    );
    // Lifted by support since, so it is not brought back.
    let to = address(INBOX);
    let stops = committed!(bench, |conn| bench.delivery.stops_at(conn, &to)).unwrap();
    let block = stops.iter().find(|stop| stop.scope == "all").unwrap().id;
    let reason = ReleaseReason::Mistake;
    let _ = committed!(bench, |conn| bench
        .delivery
        .release(conn, &to, block, BO, reason, None));
    assert_eq!(copy(&bench, &old).await, [0, 0, 0, 3]);
    assert_eq!(bench.check(None, INBOX, "sign_in").await, StopCheck::Clear);
    // A stop from after the start belongs to someone who came back.
    let new = OldStop::new("new", off(StopOwner::Contact), ago(-1));
    assert_eq!(copy(&bench, &[new]).await, [1, 0, 0, 0]);
    assert_eq!(live(&bench).await, 2);
    // Which stop was made first is known, whenever it was copied.
    let copied_late = "delivery.suppression WHERE created_at > stopped_at";
    assert_eq!(bench.count(copied_late).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_contacts_stop_outlives_an_erasure_and_another_persons_lift() {
    let bench = bench().await;
    let contacts = OldStop::new("contact", off(StopOwner::Contact), ago(5));
    suppress(&bench, off(StopOwner::Person(BO))).await.unwrap();
    let again = Agreeing::Person(BO);
    let lifted = committed!(bench, |conn| bench.delivery.agreed_again(
        conn,
        &again,
        "newsletter"
    ));
    assert_eq!(lifted.unwrap().stops.len(), 1);
    let who = Subject::person(ANN).with_address(address(INBOX));
    let id = Uuid::from_u128(1);
    let _ = committed!(bench, |conn| bench.delivery.forget_person(conn, id, &who)).unwrap();

    // The contact's stop is not Ann's, and Bo lifted only his own.
    let old = [contacts];
    assert_eq!(copy(&bench, &old).await, [1, 0, 0, 0]);
    assert_eq!(copy(&bench, &old).await, [0, 0, 0, 1]);
    let named = "delivery.suppression WHERE address IS NOT NULL AND released_at IS NULL";
    assert_eq!((live(&bench).await, bench.count(named).await), (1, 0));

    // Lifted here, the old row is named, and the copy does not bring it back.
    let proof = AddressProof {
        address: address(INBOX),
        proved_at: Utc::now(),
    };
    let agreed = Agreeing::Contact(proof);
    let lifted = committed!(bench, |conn| bench.delivery.agreed_again(
        conn,
        &agreed,
        "newsletter"
    ));
    assert_eq!(lifted.unwrap().old_keys, ["contact"]);
    assert_eq!(copy(&bench, &old).await, [0, 0, 0, 1]);
    assert_eq!(live(&bench).await, 0);

    // Lifted there, it is lifted here.
    let next = OldStop::new("next", off(StopOwner::Contact), Utc::now());
    assert_eq!(
        copy(&bench, std::slice::from_ref(&next)).await,
        [1, 0, 0, 0]
    );
    assert_eq!(copy(&bench, &[next.lifted(Utc::now())]).await, [0, 0, 1, 0]);

    // Of two alike, a lift there reaches only its own.
    let block = |to: &str| Stop::operator_block(address(to), true);
    for (first, second, stop) in [
        ("a", "b", off(StopOwner::Contact)),
        ("c", "d", block(INBOX)),
    ] {
        let first = OldStop::new(first, stop.clone(), ago(3));
        let second = OldStop::new(second, stop, ago(3));
        // Both from before an erasure that has cleared its stops.
        bench
            .run(
                "DELETE FROM delivery.suppression;
                 UPDATE delivery.erasure SET started_at = clock_timestamp()",
            )
            .await;
        let both = [first.clone(), second.clone()];
        assert_eq!(copy(&bench, &both).await, [1, 1, 0, 0]);
        let one = [first.lifted(Utc::now()), second];
        assert_eq!(copy(&bench, &one).await, [1, 0, 1, 0]);
        assert_eq!(copy(&bench, &one).await, [0, 0, 0, 2]);
        assert_eq!(live(&bench).await, 1);
    }
    bench.run("DELETE FROM delivery.suppression").await;

    // What a provider gives back joins the erasure as an unsubscribe, not as a fact.
    let stop = |reason| ProviderStop {
        address: address(INBOX),
        reason,
        at: ago(1),
    };
    let listed = ProviderStops::Listed(vec![
        stop(ProviderStopReason::Unsubscribed),
        stop(ProviderStopReason::Complaint),
    ]);
    let delivery = started(bench.pool(), held(None), bench.acme.clone(), listed)
        .await
        .unwrap();
    for added in [2, 0] {
        assert_eq!(delivery.recover_stops(ago(60)).await.unwrap().added, added);
    }
    let owned = "delivery.suppression WHERE source = 'restore'
        AND (erasure_id IS NOT NULL) = (reason = 'unsubscribed')";
    assert_eq!(bench.count(owned).await, 2);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn recovered_stops_are_hashes_and_one_lifted_since_stays_lifted() {
    let bench = bench().await;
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
    let _ = committed!(bench, |conn| bench
        .delivery
        .release(conn, &to, id, BO, reason, None));

    let delivery = started(bench.pool(), held(None), bench.acme.clone(), listed)
        .await
        .unwrap();
    let first = delivery.recover_stops(ago(60)).await.unwrap();
    assert_eq!((first.added, first.already, first.unread.len()), (3, 1, 0));
    let again = delivery.recover_stops(ago(60)).await.unwrap();
    assert_eq!((again.added, again.already), (0, 4));
    let hashes = "delivery.suppression WHERE source = 'restore' AND address IS NULL";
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
async fn an_old_row_given_to_someone_else_is_their_own_stop() {
    let bench = bench().await;
    let at = ago(9);
    let row = |person| OldStop::new("1", off(StopOwner::Person(person)), at);
    copy(&bench, &[row(ANN)]).await;
    assert_eq!(copy(&bench, &[row(BO)]).await, [1, 0, 0, 0]);
    let agreed = Agreeing::Person(ANN);
    let lifted = committed!(bench, |conn| bench.delivery.agreed_again(
        conn,
        &agreed,
        "newsletter"
    ))
    .unwrap();
    assert_eq!((lifted.stops.len(), lifted.old_keys.len()), (1, 0));
    let stopped = bench.check(Some(BO), INBOX, "newsletter").await;
    assert_eq!(stopped, StopCheck::Stopped);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn duplicates_there_are_judged_by_what_is_left_and_by_the_latest_time() {
    let bench = bench().await;
    let row = |key: &str, at| OldStop::new(key, off(StopOwner::Contact), at);
    copy(&bench, &[row("1", ago(60)), row("2", ago(50))]).await;
    // Asked for again there, so an older proof is not enough.
    assert_eq!(copy(&bench, &[row("2", ago(1))]).await, [0, 0, 0, 1]);
    let agreed = Agreeing::Contact(AddressProof {
        address: address(INBOX),
        proved_at: ago(20),
    });
    let result = committed!(bench, |conn| bench.delivery.agreed_again(
        conn,
        &agreed,
        "newsletter"
    ));
    assert_eq!(result.unwrap_err().code(), "delivery.address_not_proved");

    // One pass is enough, whichever row comes first.
    let lifted = row("1", ago(60)).lifted(Utc::now());
    for both in [
        [row("2", ago(1)), lifted.clone()],
        [lifted, row("2", ago(1))],
    ] {
        copy(&bench, &both).await;
        let check = bench.check(None, INBOX, "newsletter").await;
        assert_eq!(check, StopCheck::Stopped);
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn support_lifts_a_renamed_purpose_with_its_older_rows() {
    let bench = bench().await;
    let mut acme = Acme::new(false);
    let shape = || PurposeShape::optional(PurposeRule::NeedsConsent, &[Channel::Email]);
    acme.list = PurposeList::new(
        2,
        vec![
            Purpose::new("sign_in", PurposeShape::service(&[Channel::Email])),
            Purpose::new("offers", shape()),
            Purpose::new("news", shape()).replacing("newsletter"),
        ],
    );
    let none = ProviderStops::NotSupported;
    let new = started(bench.pool(), held(None), acme.into(), none)
        .await
        .unwrap();
    let to = address(INBOX);
    let source = SuppressionSource::Link;
    let stop = Stop::unsubscribed(to.clone(), "news", StopOwner::Contact, source);
    committed!(bench, |conn| new.suppress(conn, &stop)).unwrap();
    let old = [OldStop::new("1", off(StopOwner::Contact), ago(5))];
    assert_eq!(counts(new.copy_stops(&old).await.unwrap()), [0, 1, 0, 0]);
    // The database's clock may be a little ahead of ours.
    bench
        .run("UPDATE delivery.suppression SET stopped_at = stopped_at - interval '1 minute'")
        .await;
    let id = committed!(bench, |conn| new.stops_at(conn, &to)).unwrap()[0].id;
    let proof = AddressProof {
        address: to.clone(),
        proved_at: Utc::now(),
    };
    let reason = ReleaseReason::Asked;
    let released = committed!(bench, |conn| new.release(
        conn,
        &to,
        id,
        BO,
        reason,
        Some(&proof)
    ))
    .unwrap();
    assert_eq!(released.old_keys, ["1"]);
    assert_eq!(counts(new.copy_stops(&old).await.unwrap()), [0, 0, 0, 1]);
    assert_eq!(live(&bench).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn late_news_from_the_old_code_puts_no_address_back() {
    let bench = bench_with(Acme::new(true)).await;
    let hers = SubjectAddress::new(address(INBOX)).theirs(ago(60), ago(-60));
    let who = Subject::person(ANN).with_address(hers);
    let id = Uuid::from_u128(1);
    suppress(&bench, Stop::complaint(address(INBOX)))
        .await
        .unwrap();
    let _ = committed!(bench, |conn| bench.delivery.forget_person(conn, id, &who)).unwrap();
    bench.run("DELETE FROM public.acme_stop").await;
    for stop in [Stop::complaint, Stop::hard_bounce] {
        suppress(&bench, stop(address(INBOX))).await.unwrap();
    }
    suppress(&bench, off(StopOwner::Contact)).await.unwrap();
    assert_eq!(bench.count("public.acme_stop").await, 0);
    let named = "delivery.suppression WHERE address IS NOT NULL OR import_key IS NOT NULL";
    assert_eq!((bench.count(named).await, live(&bench).await), (0, 3));
    assert_eq!(
        bench.check(None, INBOX, "sign_in").await,
        StopCheck::Stopped
    );
    bench.done().await;
}
