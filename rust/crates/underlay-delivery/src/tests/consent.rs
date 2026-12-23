//! Agreeing, turning off and coming back, on real Postgres.

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use underlay_email::ProviderStops;
use uuid::Uuid;

use super::choices::{choice, choice_at, import};
use super::erasure::Holds;
use super::held;
use super::product::{
    address, bench, committed, event, purposes, settings, started, started_with, Acme, Bench, ANN,
    BO,
};
use super::stops::suppress;
use crate::{
    AddressProof, AgreedBy, Build, Channel, ConsentChange, ConsentEntry, Decision, Delivery,
    DeliveryResult, EraseKind, EventKind, Purpose, PurposeList, PurposeRule, PurposeShape,
    Recipient, Released, Stop, StopCheck, StopOwner, Subject, SubjectAddress, SuppressionSource,
    WithdrawnBy, Wording, WordingRef,
};

const INBOX: &str = "inbox@example.com";
const STAFF: Uuid = Uuid::from_u128(0x57aff);

/// Consent rows refuse a plain delete, so a test that starts over goes round it.
pub(super) const FORGET_CONSENT: &str = "
    SELECT set_config('session_replication_role', 'replica', TRUE);
    DELETE FROM delivery.unsubscribe_token; DELETE FROM delivery.consent_record";

fn who(person: Option<Uuid>, to: &str) -> Recipient {
    match person {
        Some(person) => Recipient::person(person, Some(address(to))),
        None => Recipient::contact(address(to)),
    }
}

fn ago(minutes: i64) -> DateTime<Utc> {
    Utc::now() - TimeDelta::minutes(minutes)
}

pub(super) fn words(key: &str, version: i32) -> Wording {
    Wording {
        name: WordingRef::new(key, version, "en"),
        text: format!("Send me {key}, version {version}"),
    }
}

pub(super) async fn publish(bench: &Bench, key: &str, version: i32) {
    let words = words(key, version);
    committed!(bench, |conn| bench.delivery.publish_wording(conn, &words)).unwrap();
}

pub(super) fn agreeing(
    person: Option<Uuid>,
    to: &str,
    purpose: &str,
    proved: Option<DateTime<Utc>>,
) -> ConsentChange {
    let by = AgreedBy::Ticked;
    let change = ConsentChange::agree(who(person, to), purpose, 1, "en", by, "web:sign_up");
    match proved {
        Some(proved_at) => change.proved(AddressProof {
            address: address(to),
            proved_at,
        }),
        None => change,
    }
}

pub(super) async fn record(bench: &Bench, change: &ConsentChange) -> DeliveryResult<Released> {
    committed!(bench, |conn| bench.delivery.record_consent(conn, change))
}

pub(super) async fn agree(
    bench: &Bench,
    person: Option<Uuid>,
    to: &str,
    purpose: &str,
    proved: Option<DateTime<Utc>>,
) -> DeliveryResult<Released> {
    record(bench, &agreeing(person, to, purpose, proved)).await
}

/// For a test with no old table of stops to follow.
pub(super) async fn agreed(
    bench: &Bench,
    person: Option<Uuid>,
    to: &str,
    purpose: &str,
    proved: Option<DateTime<Utc>>,
) {
    drop(agree(bench, person, to, purpose, proved).await.unwrap());
}

pub(super) async fn withdraw(
    bench: &Bench,
    person: Option<Uuid>,
    to: &str,
    purpose: &str,
) -> DeliveryResult<()> {
    let by = WithdrawnBy::SwitchedOff;
    let change = ConsentChange::withdraw(who(person, to), purpose, by, "web:preferences");
    record(bench, &change).await.map(drop)
}

pub(super) async fn history(bench: &Bench, person: Option<Uuid>, to: &str) -> Vec<ConsentEntry> {
    let who = who(person, to);
    committed!(bench, |conn| bench.delivery.consent_history(conn, &who)).unwrap()
}

/// The same product with one more purpose, which needs no yes.
async fn with_tips(bench: &Bench) -> Delivery {
    let mut acme = Acme::new(false);
    let rule = PurposeShape::optional(PurposeRule::AllowedUntilStopped, &[Channel::Email]);
    let needs = || PurposeShape::optional(PurposeRule::NeedsConsent, &[Channel::Email]);
    acme.list = PurposeList::new(
        2,
        vec![
            Purpose::new("sign_in", PurposeShape::service(&[Channel::Email])),
            Purpose::new("newsletter", needs()).asking_with("news"),
            Purpose::new("offers", needs()).asking_with("offers"),
            Purpose::new("tips", rule).asking_with("news"),
        ],
    );
    let none = ProviderStops::NotSupported;
    started(bench.pool(), held(None), Arc::new(acme), none)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn no_answer_means_no_unless_the_purpose_may_be_sent_until_stopped() {
    let bench = bench().await;
    let mail = |purpose| bench.check(Some(ANN), INBOX, purpose);
    assert_eq!(mail("newsletter").await, StopCheck::NoConsent);
    assert_eq!(mail("sign_in").await, StopCheck::Clear);
    agreed(&bench, Some(ANN), INBOX, "newsletter", None).await;
    assert_eq!(mail("newsletter").await, StopCheck::Clear);
    assert_eq!(mail("offers").await, StopCheck::NoConsent, "only that one");
    let bo = bench.check(Some(BO), INBOX, "newsletter").await;
    assert_eq!(bo, StopCheck::NoConsent, "and only her");
    assert_eq!(
        bench.check(None, INBOX, "newsletter").await,
        StopCheck::NoConsent
    );
    withdraw(&bench, Some(ANN), INBOX, "newsletter")
        .await
        .unwrap();
    assert_eq!(mail("newsletter").await, StopCheck::Stopped);
    // Her answer holds at an address the stop does not cover.
    let elsewhere = bench
        .check(Some(ANN), "new@example.com", "newsletter")
        .await;
    assert_eq!(elsewhere, StopCheck::NoConsent);
    let again = agree(&bench, Some(ANN), INBOX, "newsletter", None).await;
    assert_eq!(again.unwrap().stops.len(), 1);
    assert_eq!(mail("newsletter").await, StopCheck::Clear);

    let new = with_tips(&bench).await;
    let bench = Bench {
        delivery: new,
        ..bench
    };
    assert_eq!(
        bench.check(Some(ANN), INBOX, "tips").await,
        StopCheck::Clear
    );
    withdraw(&bench, Some(ANN), INBOX, "tips").await.unwrap();
    bench.run("DELETE FROM delivery.suppression").await;
    assert_eq!(
        bench.check(Some(ANN), INBOX, "tips").await,
        StopCheck::NoConsent,
        "a no is a no without its stop"
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_record_shows_the_words_that_were_on_the_screen() {
    let bench = bench().await;
    publish(&bench, "news", 2).await;
    publish(&bench, "news", 2).await;
    publish(&bench, "news", 1).await;
    let mut other = words("news", 2);
    other.text = "Send me everything".into();
    let error = committed!(bench, |conn| bench.delivery.publish_wording(conn, &other));
    assert_eq!(error.unwrap_err().code(), "delivery.wording_differs");
    let shown = committed!(bench, |conn| bench.delivery.current_wording(
        conn,
        "newsletter",
        "en"
    ));
    assert_eq!(shown.unwrap(), Some(words("news", 2)));

    let yes = |purpose, version, locale: &str| {
        let by = AgreedBy::SwitchedOn;
        ConsentChange::agree(who(Some(ANN), INBOX), purpose, version, locale, by, "app")
    };
    for (change, code) in [
        (yes("newsletter", 1, "en"), "delivery.wording_out_of_date"),
        (yes("newsletter", 3, "en"), "delivery.wording_out_of_date"),
        (yes("newsletter", 2, "fr"), "delivery.wording_out_of_date"),
        (yes("newsletter", 2, "e\0"), "delivery.wording_out_of_date"),
        (yes("sign_in", 2, "en"), "delivery.not_optional"),
        (yes("nothing", 2, "en"), "delivery.purpose_unknown"),
    ] {
        assert_eq!(record(&bench, &change).await.unwrap_err().code(), code);
    }
    assert!(history(&bench, Some(ANN), INBOX).await.is_empty());
    let _ = record(&bench, &yes("newsletter", 2, "en")).await.unwrap();

    // Turning it off is never refused for the words, and claims none it cannot prove.
    let no = |version| {
        let by = WithdrawnBy::Staff(STAFF);
        ConsentChange::withdraw(who(Some(ANN), INBOX), "newsletter", by, "support")
            .showing(version, "en")
    };
    let odd = no(1).showing(1, "e\0n");
    let _ = record(&bench, &odd).await.unwrap();
    let _ = record(&bench, &no(9)).await.unwrap();
    let _ = record(&bench, &yes("newsletter", 2, "en")).await.unwrap();
    let _ = record(&bench, &no(1)).await.unwrap();
    let all = history(&bench, Some(ANN), INBOX).await;
    let shown: Vec<_> = all
        .iter()
        .map(|entry| (entry.decision, entry.wording.clone(), entry.current))
        .collect();
    use Decision::{Granted, Withdrawn};
    assert_eq!(
        shown,
        [
            (Withdrawn, Some(words("news", 1)), true),
            (Granted, Some(words("news", 2)), false),
            (Withdrawn, None, false),
            (Withdrawn, None, false),
            (Granted, Some(words("news", 2)), false),
        ]
    );
    let (no, yes) = (&all[0], &all[1]);
    assert_eq!((no.actor, no.action.as_str()), (Some(STAFF), "operator"));
    assert_eq!((yes.actor, yes.action.as_str()), (None, "switched_on"));
    assert_eq!((yes.place.as_str(), yes.imported), ("app", false));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_contact_agrees_only_with_a_fresh_proof_of_the_address() {
    let bench = bench().await;
    let try_with = |proved| agree(&bench, None, INBOX, "newsletter", proved);
    let tomorrow = Utc::now() + TimeDelta::days(1);
    for proof in [None, Some(ago(16)), Some(tomorrow)] {
        let error = try_with(proof).await.unwrap_err();
        assert_eq!(error.code(), "delivery.address_not_proved");
    }
    let stranger = agreeing(None, INBOX, "newsletter", None).proved(AddressProof {
        address: address("other@example.com"),
        proved_at: ago(0),
    });
    let error = record(&bench, &stranger).await.unwrap_err();
    assert_eq!(error.code(), "delivery.address_not_proved");
    assert_eq!(bench.count("delivery.consent_record").await, 0);
    let _ = try_with(Some(ago(1))).await.unwrap();
    assert_eq!(
        bench.check(None, INBOX, "newsletter").await,
        StopCheck::Clear
    );

    // Anyone may stop it. Then a proof from before that is not enough, and neither is
    // one from before a no whose stop support has lifted.
    withdraw(&bench, None, INBOX, "newsletter").await.unwrap();
    let old = ago(1);
    assert!(try_with(Some(old)).await.is_err());
    bench
        .run(
            "UPDATE delivery.suppression SET released_at = now(), release_reason = 'asked',
                 released_by = gen_random_uuid()",
        )
        .await;
    assert!(try_with(Some(old)).await.is_err());
    assert_eq!(bench.count("delivery.consent_record").await, 2);
    assert_eq!(
        bench.check(None, INBOX, "newsletter").await,
        StopCheck::NoConsent
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let _ = try_with(Some(Utc::now())).await.unwrap();
    assert_eq!(
        bench.check(None, INBOX, "newsletter").await,
        StopCheck::Clear
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_exact_repeat_adds_nothing_and_anything_new_does() {
    let bench = bench().await;
    let rows = || bench.count("delivery.consent_record");
    let yes = |to: &'static str, proved| agree(&bench, Some(ANN), to, "newsletter", proved);
    let (old, new) = (ago(60), ago(30));
    for (to, proved, expected) in [
        (INBOX, None, 1),
        (INBOX, None, 1),
        (INBOX, Some(old), 2),
        (INBOX, Some(old), 2),
        (INBOX, None, 2),
        (INBOX, Some(new), 3),
        ("new@example.com", Some(new), 4),
    ] {
        let _ = yes(to, proved).await.unwrap();
        assert_eq!(rows().await, expected);
    }
    let no = || withdraw(&bench, Some(ANN), INBOX, "newsletter");
    no().await.unwrap();
    let first = bench.rows("suppression").await.remove(0);
    no().await.unwrap();
    let second = bench.rows("suppression").await.remove(0);
    assert_eq!(rows().await, 6, "a no is always written down");
    assert_eq!(first["id"], second["id"]);
    assert!(first["stopped_at"].as_str() < second["stopped_at"].as_str());

    // A stop that came alone is lifted by a yes, and the yes is written down.
    let _ = yes(INBOX, Some(new)).await.unwrap();
    let source = SuppressionSource::Preferences;
    let off = Stop::unsubscribed(address(INBOX), "newsletter", StopOwner::Person(ANN), source);
    suppress(&bench, off).await.unwrap();
    let _ = yes(INBOX, Some(new)).await.unwrap();
    assert_eq!(rows().await, 8);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_no_wins_over_a_yes_from_the_same_moment_and_a_clock_set_back_reorders_nothing() {
    let bench = bench().await;
    use Decision::{Granted, Withdrawn};
    let at = ago(5);
    for (person, first, second) in [(ANN, Granted, Withdrawn), (BO, Withdrawn, Granted)] {
        for (n, decision) in [first, second].into_iter().enumerate() {
            let key = format!("{person}-{n}");
            let old = choice_at(&key, Some(person), "newsletter", decision, at);
            import(&bench, &old).await.unwrap();
        }
        bench.run("DELETE FROM delivery.suppression").await;
        let check = bench.check(Some(person), INBOX, "newsletter").await;
        assert_eq!(check, StopCheck::NoConsent);
    }

    // The clock was an hour ahead when she agreed, and is right again.
    agreed(&bench, Some(ANN), INBOX, "newsletter", None).await;
    bench
        .run(
            "SELECT set_config('session_replication_role', 'replica', TRUE);
             UPDATE delivery.consent_record SET decided_at = now() + interval '1 hour'
             WHERE NOT imported",
        )
        .await;
    withdraw(&bench, Some(ANN), INBOX, "newsletter")
        .await
        .unwrap();
    bench.run("DELETE FROM delivery.suppression").await;
    let check = bench.check(Some(ANN), INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::NoConsent);
    agreed(&bench, Some(ANN), INBOX, "newsletter", None).await;
    let check = bench.check(Some(ANN), INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::Clear);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn two_people_at_one_address_each_keep_their_own_no() {
    let bench = bench().await;
    for person in [ANN, BO] {
        withdraw(&bench, Some(person), INBOX, "newsletter")
            .await
            .unwrap();
    }
    let lifted = agree(&bench, Some(ANN), INBOX, "newsletter", Some(ago(0)))
        .await
        .unwrap();
    assert_eq!(lifted.stops.len(), 1);
    for person in [ANN, BO] {
        let check = bench.check(Some(person), INBOX, "newsletter").await;
        assert_eq!(check, StopCheck::Stopped, "a live person's stop holds");
    }
    // Ann's own answer lets her have it anywhere else.
    let elsewhere = bench
        .check(Some(ANN), "ann@example.com", "newsletter")
        .await;
    assert_eq!(elsewhere, StopCheck::Clear);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_who_comes_back_needs_a_clear_yes_and_a_newer_proof() {
    let bench = bench().await;
    // Bo stopped it at the shared inbox and was then deleted.
    withdraw(&bench, Some(BO), INBOX, "newsletter")
        .await
        .unwrap();
    let bo = Subject::person(BO).with_address(address(INBOX));
    let id = Uuid::from_u128(1);
    let forget = committed!(bench, |conn| bench
        .delivery
        .forget_person(conn, id, &bo, None));
    let _ = forget.unwrap();
    bench
        .run(
            "UPDATE delivery.suppression SET stopped_at = now() - interval '20 minutes';
             UPDATE delivery.erasure SET started_at = now() - interval '10 minutes'",
        )
        .await;
    let ann = || bench.check(Some(ANN), INBOX, "newsletter");

    // Proved after the stop and before the erasure is still too old.
    for (proof, passes) in [
        (None, false),
        (Some(ago(30)), false),
        (Some(ago(15)), false),
        (Some(ago(5)), true),
    ] {
        let reply = agree(&bench, Some(ANN), INBOX, "newsletter", proof).await;
        assert_eq!(reply.unwrap(), Released::default(), "it says the same");
        let expected = if passes {
            StopCheck::Clear
        } else {
            StopCheck::Stopped
        };
        assert_eq!(ann().await, expected, "{proof:?}");
    }
    assert_eq!(
        bench.check(None, INBOX, "newsletter").await,
        StopCheck::Stopped
    );
    // Only for that purpose, and that address.
    agreed(
        &bench,
        Some(ANN),
        "x@example.com",
        "newsletter",
        Some(ago(0)),
    )
    .await;
    assert_eq!(ann().await, StopCheck::Stopped);
    agreed(&bench, Some(ANN), INBOX, "newsletter", Some(ago(4))).await;
    assert_eq!(ann().await, StopCheck::Clear);

    // A yes that was copied, or that staff gave, is not theirs to come back with.
    for old in [
        choice("copied", Some(ANN), "newsletter", Decision::Granted, 0),
        choice("staff", Some(ANN), "newsletter", Decision::Granted, 0).by(STAFF),
    ] {
        bench.run(FORGET_CONSENT).await;
        let old = old.proved_at(ago(1));
        import(&bench, &old).await.unwrap();
        assert_eq!(ann().await, StopCheck::Stopped);
    }
    // Nothing else is ever passed over.
    for wider in [
        Stop::complaint(address(INBOX)),
        Stop::operator_block(address(INBOX), false),
        Stop::unsubscribed_from_all(address(INBOX), StopOwner::Contact, SuppressionSource::Link),
    ] {
        bench
            .run("DELETE FROM delivery.suppression WHERE scope = 'optional'")
            .await;
        suppress(&bench, wider).await.unwrap();
        bench
            .run(
                "UPDATE delivery.suppression SET stopped_at = now() - interval '20 minutes'
                 WHERE scope = 'optional'",
            )
            .await;
        agreed(&bench, Some(ANN), INBOX, "newsletter", Some(ago(0))).await;
        assert_eq!(ann().await, StopCheck::Stopped);
    }
    bench
        .run("DELETE FROM delivery.suppression WHERE scope = 'optional'")
        .await;
    assert_eq!(ann().await, StopCheck::Clear);

    // Someone uses a link in an old email of Bo's: a newer proof is needed again.
    let source = SuppressionSource::Link;
    let owner = StopOwner::Erasure(id);
    let late = Stop::unsubscribed(address(INBOX), "newsletter", owner, source);
    suppress(&bench, late).await.unwrap();
    assert_eq!(ann().await, StopCheck::Stopped);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_no_without_a_stop_outlives_the_person_as_one() {
    let bench = bench().await;
    let bench = Bench {
        delivery: with_tips(&bench).await,
        ..bench
    };
    let home = "home@example.com";
    withdraw(&bench, Some(ANN), home, "tips").await.unwrap();
    agreed(&bench, Some(ANN), INBOX, "newsletter", None).await;
    bench.run("DELETE FROM delivery.suppression").await;
    let ann = Subject::person(ANN).with_address(address(INBOX));
    let id = Uuid::from_u128(1);
    let started = committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &ann)).unwrap();
    let table = |name| started.tables.iter().find(|t| t.table == name).unwrap();
    assert_eq!(table("suppression").added.len(), 2, "at both addresses");
    assert_eq!(table("consent_record").marked.len(), 2);
    let hashed = "delivery.suppression WHERE address IS NULL AND person_id IS NULL
        AND source = 'erasure' AND erasure_id IS NOT NULL AND scope = 'purpose:tips'";
    assert_eq!(bench.count(hashed).await, 2);

    // Held: her yes answers for nobody, she cannot agree, and a no is only a stop.
    let check = bench.check(Some(ANN), INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::Erased);
    let check = bench.check(Some(BO), INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::NoConsent);
    let error = agree(&bench, Some(ANN), INBOX, "newsletter", Some(ago(0))).await;
    assert_eq!(error.unwrap_err().code(), "delivery.person_erased");
    withdraw(&bench, Some(ANN), "late@example.com", "newsletter")
        .await
        .unwrap();
    assert_eq!(bench.count("delivery.consent_record").await, 2);
    let named = "delivery.suppression WHERE address IS NOT NULL OR person_id IS NOT NULL";
    assert_eq!(bench.count(named).await, 0);

    let kind = EraseKind::Consent { keep_until: None };
    let receipt = committed!(bench, |conn| bench.delivery.erase(conn, id, kind)).unwrap();
    assert_eq!(receipt.tables[0].deleted, table("consent_record").marked);
    assert_eq!(bench.count("delivery.consent_record").await, 0);
    for to in [home, INBOX] {
        assert_eq!(bench.check(None, to, "tips").await, StopCheck::Stopped);
    }
    let check = bench.check(None, "late@example.com", "newsletter").await;
    assert_eq!(check, StopCheck::Stopped);
    // A contact who may be her adds a stop here, and nothing about them.
    withdraw(&bench, None, INBOX, "newsletter").await.unwrap();
    assert_eq!(bench.count("delivery.consent_record").await, 0);
    assert_eq!(bench.count(named).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_record_kept_as_evidence_names_nobody_answers_nothing_and_goes_on_its_date() {
    let mut bench = bench().await;
    agreed(&bench, None, INBOX, "newsletter", Some(ago(0))).await;
    let day = TimeDelta::days(1);
    let theirs = SubjectAddress::new(address(INBOX)).theirs(ago(5), Utc::now() + day);
    let contact = Subject::contact(theirs);
    let (id, until) = (Uuid::from_u128(1), Utc::now() + day);
    let forget = committed!(bench, |conn| bench.delivery.forget_person(
        conn,
        id,
        &contact,
        Some(until)
    ));
    assert_eq!(forget.unwrap()[3].tables[0].cleared.len(), 1);
    let row = bench.rows("consent_record").await.remove(0);
    for column in ["person_id", "address", "actor", "evidence", "import_key"] {
        assert!(row[column].is_null(), "{column}");
    }
    assert_eq!(
        (&row["decision"], &row["place"]),
        (&"granted".into(), &"web:sign_up".into())
    );
    let check = bench.check(None, INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::NoConsent);

    bench.delivery.sweep().await.unwrap();
    assert_eq!(bench.count("delivery.consent_record").await, 1);
    bench
        .run(
            "SELECT set_config('session_replication_role', 'replica', TRUE);
             UPDATE delivery.consent_record SET keep_until = now()",
        )
        .await;
    // Its owner is not known any more, so anyone's hold keeps it.
    for (held_class, left) in [("delivery.consent", 1), ("delivery.stops", 0)] {
        let mut settings = settings(Build::Switch, 0);
        settings.delete_guard = Some(Arc::new(Holds(held_class, vec![])));
        let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
        let started = started_with(bench.pool(), held(None), acme, provider, settings).await;
        bench.delivery = started.unwrap();
        bench.delivery.sweep().await.unwrap();
        assert_eq!(bench.count("delivery.consent_record").await, left);
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_proof_from_a_fast_clock_is_no_newer_than_the_answer() {
    let bench = bench().await;
    // The database's clock is ten minutes behind ours.
    bench
        .run(
            "CREATE FUNCTION public.clock_timestamp() RETURNS timestamptz LANGUAGE sql AS
             $$ SELECT pg_catalog.clock_timestamp() - interval '10 minutes' $$",
        )
        .await;
    let change = agreeing(Some(ANN), INBOX, "newsletter", Some(ago(0)));
    let mut tx = bench.pool().begin().await.unwrap();
    sqlx::query("SET LOCAL search_path = public, pg_catalog")
        .execute(&mut *tx)
        .await
        .unwrap();
    let _ = bench
        .delivery
        .record_consent(&mut tx, &change)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let entry = history(&bench, Some(ANN), INBOX).await.remove(0);
    assert!(entry.decided_at < ago(9), "the slow clock was used");
    assert_eq!(entry.address_proved_at, Some(entry.decided_at));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_complaint_about_an_optional_message_is_a_no_to_its_purpose() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), INBOX, "newsletter", None).await;
    for (n, (kind, purpose, rows)) in [
        (EventKind::HardBounce, "newsletter", 1),
        (EventKind::Complaint, "sign_in", 1),
        (EventKind::Complaint, "newsletter", 2),
        (EventKind::Unsubscribed, "newsletter", 3),
        (EventKind::Unsubscribed, "offers", 4),
    ]
    .into_iter()
    .enumerate()
    {
        let message = bench.message(Some(ANN), INBOX, purpose, "sent").await;
        let news = event(kind, &format!("e{n}"), Some(message), INBOX);
        bench.delivery.record_event(&news).await.unwrap();
        bench.delivery.record_event(&news).await.unwrap();
        assert_eq!(bench.count("delivery.consent_record").await, rows, "{n}");
    }
    let last = &history(&bench, Some(ANN), INBOX).await[2];
    assert_eq!(last.decision, Decision::Withdrawn);
    assert_eq!(last.place, "email:complaint");
    // Support lifting the stop does not make it a yes.
    bench.run("DELETE FROM delivery.suppression").await;
    let check = bench.check(Some(ANN), INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::NoConsent);

    let _ = committed!(bench, |conn| bench.delivery.start_erasure(
        conn,
        Uuid::from_u128(1),
        &Subject::person(ANN).with_address(address(INBOX))
    ))
    .unwrap();
    let message = bench.message(Some(ANN), INBOX, "offers", "sent").await;
    bench
        .run("UPDATE delivery.message SET erasure_id = (SELECT id FROM delivery.erasure)")
        .await;
    let late = event(EventKind::Complaint, "late", Some(message), INBOX);
    bench.delivery.record_event(&late).await.unwrap();
    assert_eq!(bench.count("delivery.consent_record").await, 4);

    // Bo has an account, so the deleted one at the same address is not theirs.
    let message = bench.message(Some(BO), INBOX, "offers", "sent").await;
    let bo = event(EventKind::Unsubscribed, "bo", Some(message), INBOX);
    bench.delivery.record_event(&bo).await.unwrap();
    assert_eq!(history(&bench, Some(BO), INBOX).await.len(), 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_yes_and_a_no_at_once_leave_one_answer_with_its_stop() {
    let bench = bench().await;
    for round in 0..20 {
        let (yes, no) = tokio::join!(
            agree(&bench, Some(ANN), INBOX, "newsletter", None),
            withdraw(&bench, Some(ANN), INBOX, "newsletter"),
        );
        let _ = (yes.unwrap(), no.unwrap());
        let said = history(&bench, Some(ANN), INBOX).await[0].decision;
        let expected = match said {
            Decision::Granted => StopCheck::Clear,
            Decision::Withdrawn => StopCheck::Stopped,
        };
        let check = bench.check(Some(ANN), INBOX, "newsletter").await;
        assert_eq!(check, expected, "round {round}");
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_answer_holds_under_every_name_of_its_purpose() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), INBOX, "newsletter", None).await;
    let at = ago(5);
    let imported = |purpose| choice_at("old", Some(ANN), purpose, Decision::Granted, at);
    assert!(import(&bench, &imported("newsletter")).await.unwrap());
    let mut acme = Acme::new(false);
    let needs = || PurposeShape::optional(PurposeRule::NeedsConsent, &[Channel::Email]);
    acme.list = PurposeList::new(
        2,
        vec![
            Purpose::new("sign_in", PurposeShape::service(&[Channel::Email])),
            Purpose::new("letters", needs()).replacing("newsletter"),
            Purpose::new("offers", needs()),
        ],
    );
    let none = ProviderStops::NotSupported;
    let new = started(bench.pool(), held(None), Arc::new(acme), none).await;
    let old = started(
        bench.pool(),
        held(None),
        Arc::new(Acme {
            list: purposes(1),
            ..Acme::new(false)
        }),
        ProviderStops::NotSupported,
    )
    .await
    .unwrap();
    let new = Bench {
        delivery: new.unwrap(),
        ..bench
    };
    let check = new.check(Some(ANN), INBOX, "letters").await;
    assert_eq!(check, StopCheck::Clear);
    let again = import(&new, &imported("letters")).await.unwrap();
    assert!(!again, "it is there under its old name");
    withdraw(&new, Some(ANN), INBOX, "letters").await.unwrap();
    let all = history(&new, Some(ANN), INBOX).await;
    assert_eq!(all.iter().filter(|entry| entry.current).count(), 1);
    new.run("DELETE FROM delivery.suppression").await;
    let old = Bench {
        delivery: old,
        ..new
    };
    let check = old.check(Some(ANN), INBOX, "newsletter").await;
    assert_eq!(check, StopCheck::NoConsent);
    old.done().await;
}

#[test]
fn nothing_about_consent_prints_a_person() {
    let change = agreeing(Some(ANN), "secret@example.com", "newsletter", Some(ago(0)));
    let old = choice("key-of-ann", Some(ANN), "newsletter", Decision::Granted, 1);
    let text = format!("{change:?} {old:?}");
    for hidden in ["example.com", &ANN.to_string(), "key-of-ann"] {
        assert!(!text.contains(hidden), "{text}");
    }
}
