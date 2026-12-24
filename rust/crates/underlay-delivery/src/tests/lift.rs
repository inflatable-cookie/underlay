//! Lifting one's own stop on everything, and what it follows and never brings back.
//! On real Postgres.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::consent::{agree, agreed, history, publish, with_tips, withdraw};
use super::erasure::export;
use super::groups;
use super::product::{address, app_bench, bench, committed, event, Bench, ANN, BO};
use super::stops::suppress;
use crate::{
    AddressProof, AgreedBy, ConsentChange, Decision, Delivery, DeliveryError, DeliveryResult,
    EventKind, OptionalMail, Recipient, ReleaseReason, Released, Stop, StopCheck, StopLift,
    StopOwner, Subject, SuppressionSource, WithdrawnBy,
};

const OLD: &str = "ann@example.com";
const NEW: &str = "new@example.com";
const NEWS: &str = "newsletter";

fn all_off(to: &str, owner: StopOwner, source: SuppressionSource) -> Stop {
    Stop::unsubscribed_from_all(address(to), owner, source)
}

fn anns(to: &str) -> Stop {
    all_off(to, StopOwner::Person(ANN), SuppressionSource::Preferences)
}

pub(super) fn lifting(person: Option<Uuid>, to: &str, proved: Option<DateTime<Utc>>) -> StopLift {
    let who = match person {
        Some(person) => Recipient::person(person, Some(address(to))),
        None => Recipient::contact(address(to)),
    };
    let lift = StopLift::new(who, 1, "en", AgreedBy::SwitchedOn, "web:preferences");
    match proved {
        Some(proved_at) => lift.proved(AddressProof {
            address: address(to),
            proved_at,
        }),
        None => lift,
    }
}

pub(super) async fn lift(bench: &Bench, lift: &StopLift) -> DeliveryResult<Released> {
    committed!(bench, |conn| bench.delivery.lift_own_stop(conn, lift))
}

async fn anns_lift(bench: &Bench, to: &str) -> Released {
    lift(bench, &lifting(Some(ANN), to, None)).await.unwrap()
}

/// The database's clock may be a little ahead of ours, and a test reads both.
async fn earlier(bench: &Bench) {
    bench
        .run("UPDATE delivery.suppression SET stopped_at = stopped_at - interval '1 minute'")
        .await;
}

async fn check_by(delivery: &Delivery, bench: &Bench, to: &str, purpose: &str) -> StopCheck {
    let who = Recipient::person(ANN, Some(address(to)));
    committed!(bench, |conn| delivery.check_stops(conn, &who, purpose)).unwrap()
}

/// Until another connection waits for a lock.
async fn until_waiting(pool: &PgPool) {
    loop {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waits {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Someone who refused everything is not mailed again because their address changed.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_no_to_everything_follows_the_person_to_a_new_address() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), OLD, NEWS, None).await;
    agreed(&bench, Some(BO), "bo@example.com", NEWS, None).await;
    suppress(&bench, anns(OLD)).await.unwrap();
    bench
        .run("UPDATE auth.users SET email = 'new@example.com' WHERE email = 'ann@example.com'")
        .await;
    assert_eq!(bench.check(Some(ANN), NEW, NEWS).await, StopCheck::Stopped);
    groups::queue(&bench, &[Recipient::person(ANN, None)]).await;
    bench.work().await;
    assert_eq!(bench.provider.sent(), 0);

    // Their codes still go, and so does what somebody else asked for elsewhere.
    let code = bench.check(Some(ANN), NEW, "sign_in").await;
    assert_eq!(code, StopCheck::Clear);
    let bos = bench.check(Some(BO), "bo@example.com", NEWS).await;
    assert_eq!(bos, StopCheck::Clear);
    // At the address where it was made it stops others, as before.
    agreed(&bench, Some(BO), OLD, NEWS, None).await;
    assert_eq!(bench.check(Some(BO), OLD, NEWS).await, StopCheck::Stopped);

    // One purpose that needs no yes, turned off with no answer on record, follows too.
    let tips = with_tips(&bench).await;
    let old = Stop::unsubscribed(
        address("bo@example.com"),
        "tips",
        StopOwner::Person(BO),
        SuppressionSource::Import,
    );
    let who = Recipient::person(BO, Some(address(NEW)));
    let check = || async { committed!(bench, |conn| tips.check_stops(conn, &who, "tips")) };
    assert_eq!(check().await.unwrap(), StopCheck::Clear);
    committed!(bench, |conn| tips.suppress(conn, &old)).unwrap();
    assert_eq!(check().await.unwrap(), StopCheck::Stopped);
    bench.done().await;
}

/// Turning something off needs no proof, so the answer must not tell a stranger about the
/// address.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn turning_a_purpose_off_says_nothing_about_an_unproved_address() {
    let bench = bench().await;
    let by = || WithdrawnBy::SwitchedOff;
    let off = |who| ConsentChange::withdraw(who, NEWS, by(), "web:form");
    let answer = async |who| {
        let change = off(who);
        committed!(bench, |conn| bench.delivery.record_consent(conn, &change)).unwrap()
    };
    let contact = || Recipient::contact(address(OLD));
    let fresh = answer(contact()).await;
    suppress(&bench, anns(OLD)).await.unwrap();
    suppress(
        &bench,
        all_off(OLD, StopOwner::Contact, SuppressionSource::Link),
    )
    .await
    .unwrap();
    assert_eq!(answer(contact()).await, fresh);
    let signed_in = answer(Recipient::person(ANN, Some(address(OLD)))).await;
    assert_eq!(signed_in.optional, OptionalMail::StoppedByThem);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lift_covers_ones_own_stops_everywhere_and_nothing_else() {
    let bench = bench().await;
    let (staff, by_event) = (SuppressionSource::Staff, SuppressionSource::Event);
    suppress(&bench, anns(OLD)).await.unwrap();
    // Support did it for her, so it is hers.
    let for_her = all_off("older@example.com", StopOwner::Person(ANN), staff);
    suppress(&bench, for_her).await.unwrap();
    let one = Stop::unsubscribed(address(NEW), NEWS, StopOwner::Person(ANN), staff);
    suppress(&bench, one).await.unwrap();
    let gone = Uuid::from_u128(7);
    let _ = committed!(bench, |conn| bench.delivery.forget_person(
        conn,
        gone,
        &Subject::person(Uuid::from_u128(0xdead)).with_address(address("gone@example.com")),
        None
    ))
    .unwrap();
    for stop in [
        Stop::complaint(address(NEW)),
        Stop::operator_block(address(NEW), false),
        Stop::hard_bounce(address("bounced@example.com")),
        all_off(NEW, StopOwner::Person(BO), staff),
        all_off(NEW, StopOwner::Contact, by_event),
        all_off(NEW, StopOwner::Erasure(gone), by_event),
    ] {
        suppress(&bench, stop).await.unwrap();
    }

    let lifted = anns_lift(&bench, NEW).await;
    assert_eq!(lifted.stops.len(), 2);
    assert_eq!(lifted.optional, OptionalMail::Stopped);
    let left = "delivery.suppression WHERE released_at IS NULL";
    assert_eq!(bench.count(left).await, 7);
    // At an address with nothing else, nothing else is in the way.
    let again = anns_lift(&bench, OLD).await;
    assert_eq!(again, Released::default());
    let bounced = anns_lift(&bench, "bounced@example.com").await;
    assert_eq!(bounced.optional, OptionalMail::Stopped);

    // Her history has the one lift that did something, with the words she saw.
    let said = history(&bench, Some(ANN), NEW).await;
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].purpose, None);
    assert_eq!(said[0].decision, Decision::Granted);
    assert!(!said[0].current, "it is no answer to any purpose");
    let words = said[0].wording.as_ref().unwrap();
    assert_eq!(words.text, "Send me all, version 1");
    assert_eq!(said[0].action, "switched_on");
    assert_eq!(said[0].place, "web:preferences");
    assert!(history(&bench, Some(BO), NEW).await.is_empty());
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn nobody_else_can_lift_it_and_the_words_must_be_current() {
    let bench = bench().await;
    suppress(&bench, anns(OLD)).await.unwrap();
    let to = address(OLD);
    let stop = committed!(bench, |conn| bench.delivery.stops_at(conn, &to)).unwrap()[0].id;
    let proof = AddressProof {
        address: to.clone(),
        proved_at: Utc::now(),
    };
    let staff = Uuid::from_u128(0x57aff);
    let by_support = committed!(bench, |conn| bench.delivery.release(
        conn,
        &to,
        stop,
        staff,
        ReleaseReason::Asked,
        Some(&proof)
    ));
    assert_eq!(by_support.unwrap_err().code(), "delivery.stop_has_owner");
    let bos = lift(&bench, &lifting(Some(BO), OLD, None)).await.unwrap();
    assert!(bos.stops.is_empty());
    assert_eq!(bos.optional, OptionalMail::Stopped);

    // Somebody else at the address cannot, even with a proof of it.
    let contact = lift(&bench, &lifting(None, OLD, Some(Utc::now()))).await;
    assert!(contact.unwrap().stops.is_empty());

    // Agreeing to one purpose leaves it, and says that it is there and theirs.
    let yes = agree(&bench, Some(ANN), NEW, NEWS, None).await.unwrap();
    assert_eq!(
        (yes.stops.len(), yes.optional),
        (0, OptionalMail::StoppedByThem)
    );
    assert_eq!(bench.check(Some(ANN), NEW, NEWS).await, StopCheck::Stopped);

    publish(&bench, "all", 2).await;
    let old = lift(&bench, &lifting(Some(ANN), OLD, None)).await;
    assert_eq!(old.unwrap_err().code(), "delivery.wording_out_of_date");
    let current = committed!(bench, |conn| bench
        .delivery
        .current_lift_wording(conn, "en"));
    assert_eq!(current.unwrap().unwrap().name.version, 2);

    let _ = committed!(bench, |conn| bench.delivery.start_erasure(
        conn,
        Uuid::from_u128(1),
        &Subject::person(ANN)
    ))
    .unwrap();
    let erased = lift(&bench, &lifting(Some(ANN), OLD, None)).await;
    assert!(matches!(erased, Err(DeliveryError::PersonErased)));
    let lifted = "delivery.suppression WHERE released_at IS NOT NULL";
    assert_eq!(bench.count(lifted).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_preference_page_can_read_optional_mail_without_waiting_or_leaking_a_stop() {
    let bench = bench().await;
    let who = Recipient::person(ANN, Some(address(NEW)));
    let mut sending = bench.pool().begin().await.unwrap();
    bench
        .delivery
        .lock_recipients(&mut sending, std::slice::from_ref(&who))
        .await
        .unwrap();
    let initial = tokio::time::timeout(Duration::from_secs(4), async {
        committed!(bench, |conn| bench.delivery.optional_mail(conn, &who))
    })
    .await
    .expect("the read waited behind a send")
    .unwrap();
    assert_eq!(initial, OptionalMail::NotStopped);
    sending.rollback().await.unwrap();

    // This stop was made at her earlier address, but follows her to the one she uses now.
    suppress(&bench, anns(OLD)).await.unwrap();
    let read = committed!(bench, |conn| bench.delivery.optional_mail(conn, &who)).unwrap();
    assert_eq!(read, OptionalMail::StoppedByThem);

    // A contact has no proof in this read, so neither their own stop nor another stop is
    // disclosed by address.
    let contact = Recipient::contact(address(OLD));
    let private = committed!(bench, |conn| bench.delivery.optional_mail(conn, &contact)).unwrap();
    assert_eq!(private, OptionalMail::NotStopped);

    let lifted = lift(&bench, &lifting(Some(ANN), NEW, None)).await.unwrap();
    assert_eq!(lifted.stops.len(), 1);
    let read = committed!(bench, |conn| bench.delivery.optional_mail(conn, &who)).unwrap();
    assert_eq!(read, lifted.optional);
    assert_eq!(read, OptionalMail::NotStopped);

    suppress(&bench, Stop::complaint(address(NEW)))
        .await
        .unwrap();
    let blocked = committed!(bench, |conn| bench.delivery.optional_mail(conn, &who)).unwrap();
    assert_eq!(blocked, OptionalMail::Stopped);
    let contact = Recipient::contact(address(NEW));
    let private = committed!(bench, |conn| bench.delivery.optional_mail(conn, &contact)).unwrap();
    assert_eq!(private, OptionalMail::NotStopped);

    let still_blocked = lift(&bench, &lifting(Some(ANN), NEW, None)).await.unwrap();
    assert!(still_blocked.stops.is_empty());
    let read = committed!(bench, |conn| bench.delivery.optional_mail(conn, &who)).unwrap();
    assert_eq!(read, still_blocked.optional);
    assert_eq!(read, OptionalMail::Stopped);

    let subject = Subject::person(ANN);
    let _ = committed!(bench, |conn| bench.delivery.start_erasure(
        conn,
        Uuid::from_u128(9),
        &subject
    ))
    .unwrap();
    let erased = committed!(bench, |conn| bench.delivery.optional_mail(conn, &who));
    assert!(matches!(erased, Err(DeliveryError::PersonErased)));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lift_starts_nothing_until_there_is_a_newer_yes() {
    let bench = bench().await;
    let tips = with_tips(&bench).await;
    for purpose in [NEWS, "offers"] {
        agreed(&bench, Some(ANN), OLD, purpose, None).await;
    }
    assert_eq!(check_by(&tips, &bench, OLD, "tips").await, StopCheck::Clear);
    suppress(&bench, anns(OLD)).await.unwrap();
    // A yes while it is in force counts once it is lifted, even in the same words.
    agreed(&bench, Some(ANN), OLD, "offers", None).await;
    assert_eq!(
        bench.check(Some(ANN), OLD, "offers").await,
        StopCheck::Stopped
    );

    assert_eq!(
        anns_lift(&bench, OLD).await.optional,
        OptionalMail::NotStopped
    );
    for (purpose, expected) in [
        (NEWS, StopCheck::NoConsent),
        ("offers", StopCheck::Clear),
        // This one may be sent without asking, but not to someone who once said no to it.
        ("tips", StopCheck::NoConsent),
        ("sign_in", StopCheck::Clear),
    ] {
        for to in [OLD, NEW] {
            let found = check_by(&tips, &bench, to, purpose).await;
            assert_eq!(found, expected, "{purpose} to {to}");
        }
    }
    groups::queue(&bench, &[Recipient::person(ANN, None)]).await;
    bench.work().await;
    assert_eq!(bench.provider.sent(), 0);

    // The same yes again is a new one now.
    agreed(&bench, Some(ANN), OLD, NEWS, None).await;
    assert_eq!(bench.check(Some(ANN), OLD, NEWS).await, StopCheck::Clear);

    // A second stop needs a second lift, and a yes from after it.
    suppress(&bench, anns(NEW)).await.unwrap();
    assert_eq!(bench.check(Some(ANN), OLD, NEWS).await, StopCheck::Stopped);
    assert_eq!(anns_lift(&bench, OLD).await.stops.len(), 1);
    for purpose in [NEWS, "offers"] {
        let found = bench.check(Some(ANN), OLD, purpose).await;
        assert_eq!(found, StopCheck::NoConsent);
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_app_and_email_follow_the_same_rule() {
    use super::in_app::{message, queue, row};
    let bench = app_bench().await;
    publish(&bench, "all", 1).await;
    agreed(&bench, Some(ANN), OLD, "offers", None).await;
    for (step, reason, check) in [
        ("stop", Some("suppressed"), StopCheck::Stopped),
        ("lift", Some("no_consent"), StopCheck::NoConsent),
        ("agree", None, StopCheck::Clear),
    ] {
        match step {
            "stop" => suppress(&bench, anns(NEW)).await.unwrap(),
            "lift" => drop(anns_lift(&bench, OLD).await),
            _ => agreed(&bench, Some(ANN), OLD, "offers", None).await,
        }
        let id = queue(&bench, message(step, "offers", ANN)).await;
        bench.work().await;
        let status = if reason.is_none() { "sent" } else { "skipped" };
        let expected = (status.to_owned(), reason.map(str::to_owned));
        assert_eq!(row(&bench, id).await, expected, "{step}");
        assert_eq!(bench.check(Some(ANN), OLD, "offers").await, check, "{step}");
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_contact_lifts_only_what_was_stopped_there_with_a_newer_proof() {
    let bench = bench().await;
    let minutes = |minutes| Some(Utc::now() + TimeDelta::minutes(minutes));
    let contact = |source| all_off(OLD, StopOwner::Contact, source);
    agreed(&bench, None, OLD, NEWS, minutes(0)).await;
    suppress(&bench, contact(SuppressionSource::Link))
        .await
        .unwrap();
    suppress(&bench, anns(OLD)).await.unwrap();
    earlier(&bench).await;
    // None, one from before the stop, a stale one and one still to come.
    for proved in [None, minutes(-5), minutes(-20), minutes(5)] {
        let refused = lift(&bench, &lifting(None, OLD, proved)).await;
        assert_eq!(refused.unwrap_err().code(), "delivery.address_not_proved");
    }
    let lifts = "delivery.consent_record WHERE purpose IS NULL";
    assert_eq!(bench.count(lifts).await, 0);

    let lifted = lift(&bench, &lifting(None, OLD, minutes(0))).await.unwrap();
    assert_eq!(lifted.stops.len(), 1);
    // Ann's own is still there, and so is the need for a newer yes.
    assert_eq!(lifted.optional, OptionalMail::Stopped);
    assert_eq!(
        anns_lift(&bench, OLD).await.optional,
        OptionalMail::NotStopped
    );
    bench
        .run("UPDATE delivery.suppression SET stopped_at = stopped_at + interval '1 minute'")
        .await;
    assert_eq!(bench.check(None, OLD, NEWS).await, StopCheck::NoConsent);
    agreed(&bench, None, OLD, NEWS, minutes(0)).await;
    assert_eq!(bench.check(None, OLD, NEWS).await, StopCheck::Clear);

    // One that support added or an import brought names nobody, and is for support.
    for source in [SuppressionSource::Staff, SuppressionSource::Import] {
        bench.run("DELETE FROM delivery.suppression").await;
        suppress(&bench, contact(source)).await.unwrap();
        earlier(&bench).await;
        let left = lift(&bench, &lifting(None, OLD, minutes(0))).await.unwrap();
        assert!(left.stops.is_empty());
        assert_eq!(left.optional, OptionalMail::Stopped);
    }
    bench.done().await;
}

/// The lift asks for what she saw. A stop that commits while it waits is newer.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lift_that_meets_a_new_stop_does_not_cancel_it() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), OLD, NEWS, None).await;
    // Made again at the same address, or at another.
    for (round, to) in [OLD, NEW].into_iter().enumerate() {
        bench.run("DELETE FROM delivery.suppression").await;
        suppress(&bench, anns(OLD)).await.unwrap();
        let mut first = bench.pool().begin().await.unwrap();
        bench
            .delivery
            .suppress(&mut first, &anns(to))
            .await
            .unwrap();
        let (lifted, ()) = tokio::join!(anns_lift(&bench, OLD), async {
            until_waiting(bench.pool()).await;
            first.commit().await.unwrap();
        });
        assert_eq!(lifted.stops.len(), round, "only the one that was there");
        assert_eq!(lifted.optional, OptionalMail::StoppedByThem);
        assert_eq!(bench.check(Some(ANN), OLD, NEWS).await, StopCheck::Stopped);
    }

    // A provider's news of one about a message to her is a stop like any other.
    bench.run("DELETE FROM delivery.suppression").await;
    let message = bench.message(Some(ANN), OLD, "sign_in", "sent").await;
    for round in 0..20 {
        suppress(&bench, anns(OLD)).await.unwrap();
        let before: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(bench.pool())
            .await
            .unwrap();
        let news = event(
            EventKind::Unsubscribed,
            &format!("e{round}"),
            Some(message),
            OLD,
        );
        let (_, told) = tokio::join!(anns_lift(&bench, OLD), bench.delivery.record_event(&news));
        told.unwrap();
        // Whichever came first, the stop is there unless the lift began after it.
        let lost: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (SELECT FROM delivery.suppression WHERE released_at IS NULL)
                 AND EXISTS (SELECT FROM delivery.suppression
                     WHERE stopped_at > $1 AND released_at < stopped_at)",
        )
        .bind(before)
        .fetch_one(bench.pool())
        .await
        .unwrap();
        assert!(!lost, "round {round}");
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_older_stop_imported_after_the_lift_is_covered_by_it() {
    let bench = bench().await;
    suppress(&bench, anns(OLD)).await.unwrap();
    bench
        .run(
            "UPDATE delivery.suppression
             SET created_at = now() - interval '1 hour', stopped_at = now() - interval '1 hour'",
        )
        .await;
    agreed(&bench, Some(ANN), OLD, NEWS, None).await;
    bench
        .run(
            "SELECT set_config('session_replication_role', 'replica', TRUE);
             UPDATE delivery.consent_record SET decided_at = now() - interval '30 minutes'",
        )
        .await;
    anns_lift(&bench, OLD).await;
    assert_eq!(bench.check(Some(ANN), OLD, NEWS).await, StopCheck::Clear);

    let import = |minutes, to: &'static str| {
        let (stop, at) = (anns(to), Utc::now() - TimeDelta::minutes(minutes));
        let bench = &bench;
        async move { committed!(bench, |conn| bench.delivery.import_stop(conn, &stop, at)) }
    };
    // From before the lift, though made elsewhere and after that yes.
    import(10, NEW).await.unwrap();
    let live = "delivery.suppression WHERE released_at IS NULL";
    assert_eq!(bench.count(live).await, 0);
    assert_eq!(
        bench.check(Some(ANN), OLD, NEWS).await,
        StopCheck::NoConsent
    );
    // From after it.
    import(0, NEW).await.unwrap();
    assert_eq!(bench.count(live).await, 1);
    assert_eq!(bench.check(Some(ANN), OLD, NEWS).await, StopCheck::Stopped);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lift_is_exported_and_goes_with_the_person() {
    let bench = bench().await;
    suppress(&bench, anns(OLD)).await.unwrap();
    withdraw(&bench, Some(ANN), OLD, "offers").await.unwrap();
    anns_lift(&bench, OLD).await;
    suppress(&bench, anns(NEW)).await.unwrap();

    let ann = Subject::person(ANN);
    let found = export(&bench, &ann).await;
    let of = |table: &str| {
        let rows = found.rows.iter().filter(|row| row.table == table);
        rows.map(|row| &row.values).collect::<Vec<_>>()
    };
    let lifts: Vec<_> = of("consent_record")
        .into_iter()
        .filter(|row| row["purpose"].is_null())
        .collect();
    assert_eq!(lifts.len(), 1);
    assert_eq!(lifts[0]["wording_text"], "Send me all, version 1");
    let released = |row: &&_| -> bool {
        let row: &serde_json::Map<_, serde_json::Value> = row;
        row["release_reason"] == "allowed_again"
    };
    assert_eq!(
        of("suppression").iter().filter(|row| released(row)).count(),
        1
    );
    assert!(export(&bench, &Subject::person(BO)).await.rows.is_empty());

    let _ = committed!(bench, |conn| bench.delivery.forget_person(
        conn,
        Uuid::from_u128(1),
        &ann,
        None
    ))
    .unwrap();
    assert_eq!(bench.count("delivery.consent_record").await, 0);
    // What is left is what she still refused, as hashes that name nobody.
    let left: Vec<(String, bool)> = sqlx::query_as(
        "SELECT scope, address IS NULL AND person_id IS NULL AND message_id IS NULL
         FROM delivery.suppression ORDER BY scope",
    )
    .fetch_all(bench.pool())
    .await
    .unwrap();
    let expected = [("optional", true), ("purpose:offers", true)];
    assert_eq!(left, expected.map(|(scope, hash)| (scope.to_owned(), hash)));
    assert_eq!(bench.check(None, OLD, NEWS).await, StopCheck::NoConsent);
    assert_eq!(bench.check(None, NEW, NEWS).await, StopCheck::Stopped);
    bench.done().await;
}

#[test]
fn a_lift_prints_nobody() {
    let shown = format!("{:?}", lifting(Some(ANN), OLD, Some(Utc::now())));
    assert_eq!(shown, r#"StopLift { place: "web:preferences", .. }"#);
}
