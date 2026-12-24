//! Keys, purposes and calls that meet, on real Postgres.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use sqlx::Connection;
use underlay_email::{EmailContent, ProviderStops};
use uuid::Uuid;

use super::choices::{choice, import};
use super::consent::{agree, agreeing, withdraw, FORGET_CONSENT};
use super::lift::{lift, lifting};
use super::product::{
    address, app_bench, bench, committed, event, purposes, started, Acme, Bench, ANN, BO,
};
use super::send::receipt;
use super::stops::{off, suppress};
use super::{held, settings};
use crate::{
    Channel, CodeMessage, Decision, Delivery, DeliveryAlert, DeliveryError, EventKind, EventResult,
    GroupMessage, HashKey, HashKeys, InAppMessage, KeyUse, OptionalMessage, Purpose, PurposeList,
    PurposeRule, PurposeShape, Recipient, StartError, Stop, StopCheck, StopOwner, Subject,
    SuppressionSource, Template, Throttle,
};

const INBOX: &str = "inbox@example.com";

pub(super) fn next_key() -> HashKey {
    HashKey::new("address-2", KeyUse::Address, vec![b'z'; 32]).unwrap()
}

async fn start(bench: &Bench, keys: HashKeys, list: PurposeList) -> Result<Delivery, StartError> {
    let mut acme = Acme::new();
    acme.list = list;
    started(
        bench.pool(),
        keys,
        Arc::new(acme),
        ProviderStops::NotSupported,
    )
    .await
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_changed_key_keeps_every_old_stop_and_repeats_none() {
    let bench = bench().await;
    let new = start(&bench, held(Some(next_key())), purposes(1))
        .await
        .unwrap();
    suppress(&bench, Stop::hard_bounce(address(INBOX)))
        .await
        .unwrap();
    let bounce = event(EventKind::HardBounce, "e1", None, INBOX);
    bench.delivery.record_event(&bounce).await.unwrap();
    // The key is in settings only, so nothing changes yet.
    let error = new.promote_key("address-9").await.unwrap_err();
    assert_eq!(error.code(), "delivery.key_unknown");
    new.promote_key("address-2").await.unwrap();
    new.promote_key("address-2").await.unwrap();

    committed!(bench, |conn| new
        .suppress(conn, &Stop::hard_bounce(address(INBOX))))
    .unwrap();
    assert_eq!(bench.count("delivery.suppression").await, 1);
    assert_eq!(
        new.record_event(&bounce).await.unwrap(),
        EventResult::Repeated
    );
    let who = Recipient::contact(address(INBOX));
    let check = committed!(bench, |conn| new.check_stops(conn, &who, "sign_in")).unwrap();
    assert_eq!(check, StopCheck::Stopped);
    let other = Stop::hard_bounce(address("new@example.com"));
    committed!(bench, |conn| new.suppress(conn, &other)).unwrap();
    let named = "delivery.suppression WHERE address_key_id = 'address-2'";
    assert_eq!(bench.count(named).await, 1);

    // A process without the new key does nothing at all, and says so.
    let refused = suppress(&bench, other).await.unwrap_err();
    assert_eq!(refused.code(), "delivery.keys_wrong");
    let alerts = bench.acme.alerts.lock().unwrap().clone();
    assert!(matches!(&alerts[..], [DeliveryAlert::KeysWrong { .. }]));
    assert!(matches!(
        start(&bench, held(None), purposes(1)).await,
        Err(StartError::Keys(_))
    ));

    for key in ["address-1", "address-2"] {
        assert_eq!(
            new.remove_key(key).await.unwrap_err().code(),
            "delivery.key_in_use"
        );
    }
    bench
        .run("DELETE FROM delivery.suppression WHERE address_key_id = 'address-1'")
        .await;
    bench
        .run("UPDATE delivery.provider_event SET address_hash = NULL, address_key_id = NULL")
        .await;
    new.remove_key("address-1").await.unwrap();
    new.remove_key("address-1").await.unwrap();
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_stored_hash_names_a_key_made_for_its_use() {
    let bench = bench().await;
    let message = bench.message(Some(ANN), INBOX, "newsletter", "sent").await;
    for (key, message) in [("a", Some(message)), ("b", None)] {
        let one = event(EventKind::Complaint, key, message, INBOX);
        bench.delivery.record_event(&one).await.unwrap();
    }
    suppress(&bench, off(StopOwner::Contact, "offers"))
        .await
        .unwrap();
    let who = Subject::person(ANN).with_address(address(INBOX));
    let id = Uuid::from_u128(1);
    let _ = committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who)).unwrap();
    let wrong = "(SELECT address_key_id AS id, 'address' AS use FROM delivery.suppression
         UNION ALL SELECT address_key_id, 'address' FROM delivery.erasure_address
         UNION ALL SELECT address_key_id, 'address' FROM delivery.provider_event
         UNION ALL SELECT event_key_id, 'event' FROM delivery.provider_event) named
         JOIN delivery.hash_key k ON k.id = named.id AND k.use <> named.use";
    assert_eq!(bench.count(wrong).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn several_processes_start_at_once_and_agree() {
    let bench = bench().await;
    bench
        .run(
            "DELETE FROM delivery.hash_key; DELETE FROM delivery.purpose;
              DELETE FROM delivery.marker",
        )
        .await;
    // They hold two address keys. Only the first is stored.
    let one = || start(&bench, held(Some(next_key())), purposes(3));
    let all = tokio::join!(one(), one(), one(), one());
    for result in [all.0, all.1, all.2, all.3] {
        result.unwrap();
    }
    assert_eq!(bench.count("delivery.hash_key WHERE is_current").await, 3);
    assert_eq!(bench.count("delivery.hash_key").await, 3);
    assert_eq!(bench.count("delivery.marker WHERE value = '3'").await, 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn only_a_key_change_gives_way() {
    let bench = bench().await;
    let new = start(&bench, held(Some(next_key())), purposes(1))
        .await
        .unwrap();
    // Someone holds the shared lock and a person, then needs more locks while a
    // key change waits.
    let mut tx = bench.pool().begin().await.unwrap();
    let who = [
        Recipient::person(ANN, Some(address(INBOX))),
        Recipient::person(BO, None),
    ];
    new.lock_recipients(&mut tx, &who).await.unwrap();
    let promote = tokio::spawn({
        let new = new.clone();
        async move { new.promote_key("address-2").await }
    });
    tokio::time::sleep(Duration::from_millis(700)).await;
    new.suppress(&mut tx, &off(StopOwner::Person(ANN), "offers"))
        .await
        .unwrap();
    let other = Stop::complaint(address("c@example.com"));
    committed!(bench, |conn| new.suppress(conn, &other)).unwrap();
    assert!(!promote.is_finished());
    tx.commit().await.unwrap();
    promote.await.unwrap().unwrap();
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_call_refuses_the_wrong_transaction_and_restores_its_limit() {
    let bench = bench().await;
    let stop = Stop::complaint(address(INBOX));
    let mut conn = bench.pool().acquire().await.unwrap();
    let error = bench.delivery.suppress(&mut conn, &stop).await.unwrap_err();
    assert_eq!(error.code(), "delivery.no_transaction");
    let mut tx = conn
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await
        .unwrap();
    let error = bench.delivery.suppress(&mut tx, &stop).await.unwrap_err();
    assert_eq!(error.code(), "delivery.wrong_isolation");
    drop(tx);

    let mut tx = conn.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '1234ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    bench.delivery.suppress(&mut tx, &stop).await.unwrap();
    let unknown = off(StopOwner::Contact, "nothing");
    bench
        .delivery
        .suppress(&mut tx, &unknown)
        .await
        .unwrap_err();
    let limit: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(limit, "1234ms");
    // Everyone else waits for these locks, and gives up in time.
    let error = suppress(&bench, stop).await.unwrap_err();
    assert_eq!(error.code(), "delivery.busy");
    tx.rollback().await.unwrap();
    drop(conn);
    bench.done().await;
}

const CALLS: usize = 22;

/// The link in an email Ann got. The same email always has the same one.
static ANNS_LINK: OnceLock<String> = OnceLock::new();

/// Each call the crate has, for Ann and a contact at one inbox.
async fn call(bench: &Bench, which: usize, round: usize) -> Result<(), DeliveryError> {
    let delivery = &bench.delivery;
    let key = format!("{which}-{round}");
    let who = Subject::person(ANN).with_address(address(INBOX));
    match which {
        0 => suppress(bench, off(StopOwner::Person(ANN), "offers")).await,
        1 => suppress(bench, Stop::hard_bounce(address(INBOX))).await,
        2 => match agree(bench, Some(ANN), INBOX, "offers", None).await {
            Err(DeliveryError::PersonErased) => Ok(()),
            result => result.map(drop),
        },
        3 => {
            let message = sqlx::query_scalar("SELECT id FROM delivery.message ORDER BY id LIMIT 1")
                .fetch_one(bench.pool())
                .await?;
            let one = event(EventKind::Complaint, &key, Some(message), INBOX);
            delivery.record_event(&one).await.map(drop)
        }
        4 => {
            let one = event(EventKind::HardBounce, &key, None, INBOX);
            delivery.record_event(&one).await.map(drop)
        }
        5 => {
            let id = Uuid::from_u128(1);
            committed!(bench, |conn| delivery.forget_person(conn, id, &who, None)).map(drop)
        }
        6 => {
            let stop = off(StopOwner::Contact, "offers");
            let at = chrono::Utc::now();
            committed!(bench, |conn| delivery.import_stop(conn, &stop, at))
        }
        7 => {
            let who = Recipient::person(ANN, Some(address(INBOX)));
            committed!(bench, |conn| delivery.check_stops(conn, &who, "offers")).map(drop)
        }
        8 => {
            let queued = committed!(bench, |conn| delivery.queue(conn, &receipt(&key)));
            match queued {
                Ok(queued) => delivery.send_queued(queued.id).await.map(drop),
                Err(DeliveryError::PersonErased) => Ok(()),
                Err(error) => Err(error),
            }
        }
        9 => {
            let content = EmailContent::new("Your code", "1").unwrap();
            let end = chrono::Utc::now() + chrono::TimeDelta::minutes(1);
            let code = CodeMessage::new("sign_in", Some(ANN), address(INBOX), content, end);
            match delivery.send_code(code).await {
                Ok(_) | Err(DeliveryError::PersonErased) => Ok(()),
                Err(error) => Err(error),
            }
        }
        10 => delivery.sweep().await,
        11 => withdraw(bench, Some(ANN), INBOX, "offers").await,
        12 => delivery
            .unsubscribe(ANNS_LINK.get().unwrap())
            .await
            .map(drop),
        13 => {
            let who = Recipient::person(ANN, Some(address(INBOX)));
            let id = Uuid::now_v7();
            match committed!(bench, |conn| delivery
                .unsubscribe_link(conn, id, &who, "offers"))
            {
                Err(DeliveryError::PersonErased) => Ok(()),
                result => result.map(drop),
            }
        }
        14 => {
            let old = choice(&key, Some(ANN), "offers", Decision::Withdrawn, 5);
            import(bench, &old).await.map(drop)
        }
        // Both use the same few groups.
        15 => {
            let group = Uuid::from_u128(round as u128 % 2 + 1);
            let template = Template::new("receipt", "1", serde_json::json!({}));
            let who = Recipient::person(ANN, Some(address(INBOX)));
            let offer = GroupMessage::new("offers", chrono::Utc::now(), template);
            match committed!(bench, |conn| delivery.queue_group(
                conn,
                group,
                &offer,
                &[who]
            )) {
                Ok(_) => delivery.send_group(group, Uuid::now_v7()).await,
                Err(DeliveryError::GroupCancelled) => Ok(()),
                Err(error) => Err(error),
            }
        }
        16 => {
            let group = Uuid::from_u128(round as u128 % 2 + 1);
            committed!(bench, |conn| delivery.cancel_group(conn, group)).map(drop)
        }
        17 => {
            let template = Template::new("receipt", "1", serde_json::json!({}));
            let who = Recipient::person(ANN, Some(address(INBOX)));
            let offer = OptionalMessage::new("offers", who, chrono::Utc::now(), template);
            match committed!(bench, |conn| delivery.queue_optional(conn, &key, &offer)) {
                Ok(queued) => delivery.send_queued(queued.id).await.map(drop),
                Err(DeliveryError::PersonErased) => Ok(()),
                Err(error) => Err(error),
            }
        }
        18 => {
            let template = Template::new("receipt", "1", serde_json::json!({}));
            let now = chrono::Utc::now();
            let offer = InAppMessage::new(&key, "offers", ANN, now, template);
            match committed!(bench, |conn| delivery.queue_in_app(conn, &offer)) {
                Ok(queued) => delivery.send_queued(queued.id).await.map(drop),
                Err(DeliveryError::PersonErased) => Ok(()),
                Err(error) => Err(error),
            }
        }
        19 => {
            let mut conn = bench.pool().acquire().await?;
            for shown in delivery.in_app(&mut conn, ANN).await? {
                committed!(bench, |conn| delivery.mark_read(conn, ANN, shown.id))?;
            }
            Ok(())
        }
        20 => match lift(bench, &lifting(Some(ANN), INBOX, None)).await {
            Err(DeliveryError::PersonErased) => Ok(()),
            result => result.map(drop),
        },
        21 => {
            let source = SuppressionSource::Preferences;
            let owner = StopOwner::Person(ANN);
            suppress(
                bench,
                Stop::unsubscribed_from_all(address(INBOX), owner, source),
            )
            .await
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_pair_of_calls_can_meet() {
    let bench = app_bench().await;
    // Everything optional counts towards one limit.
    bench.acme.limit(Throttle::once_ever("any"));
    for first in 0..CALLS {
        for second in first..CALLS {
            bench.run(FORGET_CONSENT).await;
            bench
                .run(
                    "DELETE FROM delivery.provider_event; DELETE FROM delivery.suppression;
                      DELETE FROM delivery.throttle_claim;
                      DELETE FROM delivery.message; DELETE FROM delivery.message_group;
                      DELETE FROM delivery.erasure_kind;
                      DELETE FROM delivery.erasure_address; DELETE FROM delivery.erasure",
                )
                .await;
            bench.message(Some(ANN), INBOX, "offers", "sent").await;
            // Its lease is long over, so a sweep has something to close.
            bench.message(Some(ANN), INBOX, "sign_in", "sending").await;
            suppress(&bench, off(StopOwner::Contact, "offers"))
                .await
                .unwrap();
            let who = Recipient::person(ANN, Some(address(INBOX)));
            let link = committed!(bench, |conn| bench.delivery.unsubscribe_link(
                conn,
                Uuid::from_u128(9),
                &who,
                "offers"
            ))
            .unwrap();
            ANNS_LINK.get_or_init(|| link.token());
            for round in 0..2 {
                let results = tokio::join!(
                    call(&bench, first, round),
                    call(&bench, second, round + 10),
                    call(&bench, second, round + 20),
                );
                for result in [results.0, results.1, results.2] {
                    assert!(result.is_ok(), "{first} and {second}: {result:?}");
                }
            }
            let check = bench.check(None, INBOX, "offers").await;
            assert_eq!(
                check,
                StopCheck::Stopped,
                "{first} and {second} lost a stop"
            );
            let live = "delivery.throttle_claim WHERE state <> 'released' AND erasure_id IS NULL";
            assert!(bench.count(live).await <= 1, "{first} and {second}");
            // A no of hers has its stop, or came with a complaint that has one.
            let alone = "delivery.consent_record c WHERE c.erasure_id IS NULL
                AND c.decision = 'withdrawn' AND NOT EXISTS (
                    SELECT FROM delivery.consent_record n WHERE n.erasure_id IS NULL
                        AND (n.decided_at, n.sequence) > (c.decided_at, c.sequence))
                AND NOT EXISTS (
                    SELECT FROM delivery.suppression s WHERE s.released_at IS NULL
                        AND (s.person_id = c.person_id OR s.reason = 'complaint'))";
            assert_eq!(bench.count(alone).await, 0, "{first} and {second}");
        }
    }
    bench.done().await;
}

fn news(rule: PurposeRule) -> PurposeShape {
    PurposeShape::optional(rule, &[Channel::Email])
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_purpose_list_cannot_be_loosened_or_shortened_by_accident() {
    use PurposeRule::{AllowedUntilStopped, NeedsConsent};
    let bench = bench().await;
    let sign_in = || Purpose::new("sign_in", PurposeShape::service(&[Channel::Email]));
    let offers = || Purpose::new("offers", news(NeedsConsent));
    let with =
        |version, purpose: Purpose| PurposeList::new(version, vec![sign_in(), offers(), purpose]);
    let was = || news(NeedsConsent);
    let wider = PurposeShape::optional(NeedsConsent, &[Channel::Email, Channel::InApp]);
    for (list, problem) in [
        (with(0, Purpose::new("newsletter", was())), "at least 1"),
        (
            with(1, Purpose::new("newsletter", wider.clone())),
            "version did not",
        ),
        (
            PurposeList::new(1, vec![sign_in(), offers()]),
            "missing from the list",
        ),
        (
            PurposeList::new(2, vec![sign_in(), offers()]),
            "missing from the list",
        ),
        (
            with(2, Purpose::new("newsletter", wider)),
            "more than before",
        ),
        (
            with(2, Purpose::new("newsletter", news(AllowedUntilStopped))),
            "more than before",
        ),
        (
            with(
                2,
                Purpose::new("newsletter", PurposeShape::service(&[Channel::Email])),
            ),
            "more than before",
        ),
        // The reason given must be what it really was.
        (
            with(
                2,
                Purpose::new("newsletter", news(AllowedUntilStopped))
                    .loosened_from(was().retired()),
            ),
            "more than before",
        ),
        // Renaming is no way round it.
        (
            with(
                2,
                Purpose::new("news", news(AllowedUntilStopped)).replacing("newsletter"),
            ),
            "more than before",
        ),
        (
            with(2, Purpose::new("news", was()).replacing("nothing")),
            "missing from the list",
        ),
    ] {
        let error = start(&bench, held(None), list)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(problem), "{problem}: {error}");
    }
    // Nor is renaming twice in one version.
    let twice = |last: Purpose| {
        let first = Purpose::new("news", was()).replacing("newsletter");
        PurposeList::new(2, vec![sign_in(), offers(), last.replacing("news"), first])
    };
    let receipts = || Purpose::new("receipts", PurposeShape::service(&[Channel::Email]));
    for last in [
        receipts(),
        receipts().loosened_from(was().retired()),
        Purpose::new("receipts", news(AllowedUntilStopped)),
    ] {
        let error = start(&bench, held(None), twice(last)).await.unwrap_err();
        assert!(error.to_string().contains("\"receipts\" would allow more"));
    }
    assert_eq!(bench.count("delivery.purpose").await, 3);
    let mut tx = bench.pool().begin().await.unwrap();
    let said = twice(receipts().loosened_from(was()));
    crate::purposes::sync(&mut tx, &said).await.unwrap();
    tx.rollback().await.unwrap();

    // The old name may be retired as it is renamed. One retired before stays so.
    let retiring = |version, last: Purpose| {
        let old = Purpose::new("newsletter", was().retired());
        PurposeList::new(version, vec![sign_in(), offers(), old, last])
    };
    let new = || Purpose::new("news", was()).replacing("newsletter");
    let mut tx = bench.pool().begin().await.unwrap();
    crate::purposes::sync(&mut tx, &retiring(2, new()))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let mut tx = bench.pool().begin().await.unwrap();
    let only_retired = Purpose::new("other", was());
    crate::purposes::sync(&mut tx, &retiring(2, only_retired))
        .await
        .unwrap();
    let old = Purpose::new("newsletter", was().retired());
    let other = Purpose::new("other", was());
    let list = PurposeList::new(3, vec![sign_in(), offers(), old, other, new()]);
    let error = crate::purposes::sync(&mut tx, &list).await.unwrap_err();
    assert!(error.to_string().contains("more than before"), "{error}");
    tx.rollback().await.unwrap();

    // Renamed: a stop under either name counts for both, in old and new builds.
    suppress(&bench, off(StopOwner::Person(ANN), "newsletter"))
        .await
        .unwrap();
    let renamed = with(2, Purpose::new("news", was()).replacing("newsletter"));
    let new = start(&bench, held(None), renamed.clone()).await.unwrap();
    let who = Recipient::contact(address(INBOX));
    let check = committed!(bench, |conn| new.check_stops(conn, &who, "news")).unwrap();
    assert_eq!(check, StopCheck::Stopped);
    committed!(bench, |conn| new
        .suppress(conn, &off(StopOwner::Person(ANN), "news")))
    .unwrap();
    assert_eq!(bench.count("delivery.suppression").await, 1);
    let old = start(&bench, held(None), purposes(1)).await.unwrap();
    let check = committed!(bench, |conn| old.check_stops(conn, &who, "newsletter")).unwrap();
    assert_eq!(check, StopCheck::Stopped);
    let unknown = committed!(bench, |conn| old.check_stops(conn, &who, "news")).unwrap_err();
    assert_eq!(unknown.code(), "delivery.purpose_unknown");
    start(&bench, held(None), renamed).await.unwrap();

    let lost = with(3, Purpose::new("news", was()));
    let error = start(&bench, held(None), lost)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("no longer names"), "{error}");
    let loosened = Purpose::new("news", news(AllowedUntilStopped))
        .replacing("newsletter")
        .loosened_from(was());
    start(&bench, held(None), with(3, loosened)).await.unwrap();
    let asks = Purpose::new("news", was())
        .replacing("newsletter")
        .asking_with("news");
    let new = start(&bench, held(None), with(2, asks)).await.unwrap();
    let again = agreeing(Some(ANN), INBOX, "news", None);
    let lifted = committed!(bench, |conn| new.record_consent(conn, &again)).unwrap();
    assert_eq!(
        lifted.stops.len(),
        1,
        "agreeing under the new name lifts the old one"
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_service_purpose_made_optional_can_be_turned_off_in_an_older_build_too() {
    let bench = bench().await;
    let with = |version, purpose: Purpose| {
        let kept = |key: &str, shape| Purpose::new(key, shape);
        let service = PurposeShape::service(&[Channel::Email]);
        let optional = || news(PurposeRule::NeedsConsent);
        let mut list = vec![kept("sign_in", service)];
        list.extend(["newsletter", "offers"].map(|key| kept(key, optional())));
        list.push(purpose);
        PurposeList::new(version, list)
    };
    let service = PurposeShape::service(&[Channel::Email]);
    let before = start(&bench, held(None), with(2, Purpose::new("tips", service)))
        .await
        .unwrap();
    let advice = Purpose::new("advice", news(PurposeRule::NeedsConsent)).replacing("tips");
    let after = start(&bench, held(None), with(3, advice)).await.unwrap();
    committed!(bench, |conn| after
        .suppress(conn, &off(StopOwner::Contact, "advice")))
    .unwrap();
    let who = Recipient::contact(address(INBOX));
    let check = committed!(bench, |conn| before.check_stops(conn, &who, "tips")).unwrap();
    assert_eq!(check, StopCheck::Stopped);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn no_error_or_debug_output_holds_an_address_or_secret() {
    let bench = bench().await;
    let mut tx = bench.pool().begin().await.unwrap();
    let error: DeliveryError = sqlx::query(
        "INSERT INTO delivery.suppression (id, address, address_hash, address_key_id, scope,
             reason, source, stopped_at, released_at)
         VALUES (gen_random_uuid(), 'secret@example.com', '', 'address-1', 'all', 'x', 'x', now(),
             now())",
    )
    .execute(&mut *tx)
    .await
    .unwrap_err()
    .into();
    drop(tx);
    let stop = Stop::hard_bounce(address("secret@example.com"));
    let text = format!(
        "{error} {error:?} {stop:?} {:?} {:?} {:?} {:?}",
        bench.delivery,
        Recipient::contact(address("secret@example.com")),
        Subject::contact(address("secret@example.com")),
        event(EventKind::Delivered, "secret", None, "secret@example.com"),
    );
    assert!(error.to_string().contains("suppression_release_reason"));
    assert!(!text.contains("secret@"), "{text}");
    assert!(!text.contains(&format!("{:?}", vec![b'a'; 32])));
    assert_eq!(settings().len(), 3);
    bench.done().await;
}
