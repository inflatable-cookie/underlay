//! Choices from an older system, on real Postgres.

use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::consent::{agreed, history, publish, withdraw};
use super::product::{address, bench, committed, Bench, ANN, BO};
use super::stops::suppress;
use crate::{
    Decision, DeliveryResult, EraseKind, OldChoice, Recipient, Stop, StopCheck, StopOwner, Subject,
    SuppressionSource, WordingRef,
};

const INBOX: &str = "inbox@example.com";

/// What somebody chose at the shared inbox, this many minutes ago.
pub(super) fn choice(
    key: &str,
    person: Option<Uuid>,
    purpose: &str,
    decision: Decision,
    minutes: i64,
) -> OldChoice {
    choice_at(
        key,
        person,
        purpose,
        decision,
        Utc::now() - TimeDelta::minutes(minutes) - TimeDelta::seconds(1),
    )
}

pub(super) fn choice_at(
    key: &str,
    person: Option<Uuid>,
    purpose: &str,
    decision: Decision,
    at: DateTime<Utc>,
) -> OldChoice {
    let who = match person {
        Some(person) => Recipient::person(person, Some(address(INBOX))),
        None => Recipient::contact(address(INBOX)),
    };
    OldChoice::new(key, who, purpose, decision, at, "old:form", "ticked")
}

pub(super) async fn import(bench: &Bench, old: &OldChoice) -> DeliveryResult<bool> {
    committed!(bench, |conn| bench.delivery.import_choice(conn, old))
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_imported_choice_keeps_what_was_known_and_claims_no_more() {
    let bench = bench().await;
    let lost = WordingRef::new("news:not_known", 1, "en");
    let at = Utc::now() - TimeDelta::days(900);
    let yes = choice_at("yes", Some(ANN), "newsletter", Decision::Granted, at);
    let yes = yes.with_wording(lost.clone());
    let error = import(&bench, &yes).await.unwrap_err();
    assert_eq!(error.code(), "delivery.wording_unknown");
    publish(&bench, "news:not_known", 1).await;

    // Newest first, so the older no adds no stop.
    let latest = choice("later", Some(ANN), "newsletter", Decision::Granted, 20);
    let no = choice("no", Some(ANN), "newsletter", Decision::Withdrawn, 40);
    for (old, new) in [(&latest, true), (&no, true), (&yes, true), (&no, false)] {
        assert_eq!(import(&bench, old).await.unwrap(), new);
    }
    assert_eq!(bench.count("delivery.suppression").await, 0);
    let check = bench.check(Some(ANN), INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::Clear);
    let entries = history(&bench, Some(ANN), INBOX).await;
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().all(|entry| entry.imported));
    let first = &entries[2];
    assert_eq!(first.decided_at.timestamp(), at.timestamp());
    assert_eq!(
        (first.place.as_str(), first.action.as_str()),
        ("old:form", "ticked")
    );
    assert_eq!(first.address_proved_at, None, "nobody said it was proved");
    assert_eq!(first.wording.as_ref().unwrap().name, lost);
    assert_eq!(entries[0].wording, None);

    // One key for two choices would lose the second.
    for other in [
        choice_at("yes", Some(ANN), "offers", Decision::Granted, at),
        choice_at("yes", Some(ANN), "newsletter", Decision::Withdrawn, at),
        choice_at("yes", Some(BO), "newsletter", Decision::Granted, at),
        choice("yes", Some(ANN), "newsletter", Decision::Granted, 5),
    ] {
        let error = import(&bench, &other).await.unwrap_err();
        assert_eq!(error.code(), "delivery.choice_differs");
    }

    let ahead = choice("ahead", Some(ANN), "newsletter", Decision::Granted, -60);
    let error = import(&bench, &ahead).await.unwrap_err();
    assert_eq!(error.code(), "delivery.choice_in_future");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_import_never_restarts_mail_whatever_order_it_comes_in() {
    let bench = bench().await;
    let check = || bench.check(Some(ANN), INBOX, "newsletter");
    use Decision::{Granted, Withdrawn};

    // An old no is a stop, and an older or newer yes does not lift it.
    for (key, decision, minutes) in [
        ("no", Withdrawn, 60),
        ("a", Granted, 90),
        ("b", Granted, 30),
    ] {
        let old = choice(key, Some(ANN), "newsletter", decision, minutes);
        assert!(import(&bench, &old).await.unwrap());
        assert_eq!(check().await, StopCheck::Stopped);
    }
    let stop = bench.rows("suppression").await.remove(0);
    assert_eq!(stop["source"], "import");
    let dated = "delivery.suppression WHERE stopped_at < now() - interval '1 hour'";
    assert_eq!(bench.count(dated).await, 1);

    // She agrees here, and an old no does not undo that.
    agreed(&bench, Some(ANN), INBOX, "newsletter", None).await;
    let old = choice("old no", Some(ANN), "newsletter", Withdrawn, 10);
    assert!(import(&bench, &old).await.unwrap());
    assert_eq!(check().await, StopCheck::Clear);

    // Two noes here with a yes between them that is imported after both.
    let no = || withdraw(&bench, Some(ANN), INBOX, "newsletter");
    no().await.unwrap();
    let between = choice_at("yes", Some(ANN), "newsletter", Granted, bench.now().await);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    no().await.unwrap();
    assert!(import(&bench, &between).await.unwrap());
    let moved = bench
        .check(Some(ANN), "new@example.com", "newsletter")
        .await;
    assert_eq!(moved, StopCheck::NoConsent);

    // An old unsubscribe from everything is a stop on its own.
    let (owner, source) = (StopOwner::Contact, SuppressionSource::Import);
    let all = Stop::unsubscribed_from_all(address("bo@example.com"), owner, source);
    suppress(&bench, all).await.unwrap();
    let bo = bench.check(None, "bo@example.com", "newsletter").await;
    assert_eq!(bo, StopCheck::Stopped);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_imported_choice_of_someone_deleted_leaves_only_a_stop() {
    let bench = bench().await;
    let ann = Subject::person(ANN).with_address(address(INBOX));
    let id = Uuid::from_u128(1);
    let _ = committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &ann)).unwrap();
    for clear in [false, true] {
        if clear {
            let kind = EraseKind::Consent { keep_until: None };
            let _ = committed!(bench, |conn| bench.delivery.erase(conn, id, kind)).unwrap();
        }
        // A contact's choice from before then may be hers.
        for (person, purpose) in [(Some(ANN), "newsletter"), (None, "offers")] {
            let yes = choice("yes", person, purpose, Decision::Granted, 9);
            let error = import(&bench, &yes).await.unwrap_err();
            assert_eq!(error.code(), "delivery.person_erased");
            let no = choice("no", person, purpose, Decision::Withdrawn, 9);
            assert_eq!(import(&bench, &no).await.unwrap(), !clear);
            let check = bench.check(None, INBOX, purpose).await;
            assert_eq!(check, StopCheck::Stopped);
        }
    }
    assert_eq!(bench.count("delivery.consent_record").await, 0);
    let named = "delivery.suppression WHERE address IS NOT NULL OR person_id IS NOT NULL";
    assert_eq!(bench.count(named).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_contact_who_came_back_keeps_a_yes_that_is_newer_than_the_old_no() {
    let bench = bench().await;
    let (contact, id) = (Subject::contact(address(INBOX)), Uuid::from_u128(1));
    let _ = committed!(bench, |conn| bench
        .delivery
        .forget_person(conn, id, &contact, None))
    .unwrap();
    agreed(&bench, None, INBOX, "newsletter", Some(Utc::now())).await;
    let old = choice("old", None, "newsletter", Decision::Withdrawn, 5);
    assert!(!import(&bench, &old).await.unwrap());
    let check = bench.check(None, INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::Clear);
    bench.done().await;
}
