//! Moving from a product's own outbox, with the previous build beside the new one.

use std::time::Duration;

use chrono::{TimeDelta, Utc};
use uuid::Uuid;

use super::held;
use super::product::{
    address, bench, committed, event, settings, started_with, unmoved, Acme, Bench, ANN,
};
use super::send::{queue, receipt, try_later};
use super::stops::suppress;
use crate::{
    Build, Delivery, DeliveryError, DeliveryResult, EventKind, MessageKind, OldCheck, OldSend,
    OldState, Queued, Recipient, ServiceMessage, StartError, Stop, Subject, SubjectAddress,
    Template,
};

const TO: &str = "ann@example.com";

fn old(key: &str, state: OldState) -> OldSend {
    let who = Recipient::person(ANN, Some(address(TO)));
    OldSend::new(key, "sign_in", who, Utc::now(), state)
}

async fn record(bench: &Bench, delivery: &Delivery, old: &OldSend) -> DeliveryResult<Queued> {
    committed!(bench, |conn| delivery.record_old_send(conn, old))
}

async fn may_send(bench: &Bench, delivery: &Delivery, key: &str) -> OldCheck {
    let old = old(key, OldState::Refused);
    let mut tx = bench.pool().begin().await.unwrap();
    lock_old(&mut tx, delivery, key).await;
    let check = delivery.check_old_send(&mut tx, &old).await.unwrap();
    tx.commit().await.unwrap();
    check
}

/// As a product must, before it reads its own row.
async fn lock_old(conn: &mut sqlx::PgConnection, delivery: &Delivery, key: &str) {
    let who = [Recipient::person(ANN, Some(address(TO)))];
    delivery.lock_recipients(conn, &who).await.unwrap();
    sqlx::query("SELECT FROM public.acme_outbox WHERE key = $1 FOR UPDATE")
        .bind(key)
        .execute(conn)
        .await
        .unwrap();
}

async fn copy_now(delivery: &Delivery, old: &[OldSend]) -> DeliveryResult<()> {
    let copy = || delivery.copy_old_sends(old);
    delivery.finish_copy_after(Duration::ZERO, copy).await
}

async fn switch(bench: &Bench) -> Result<Delivery, StartError> {
    let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
    let how = settings(Build::Switch, 0);
    started_with(bench.pool(), held(None), acme, provider, how).await
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_old_message_is_copied_as_what_it_can_still_do() {
    let bench = unmoved(Acme::new(false), Build::Ready).await;
    let ready = &bench.delivery;
    assert!(matches!(switch(&bench).await, Err(StartError::NotCopied)));
    let ago = |days| Utc::now() - TimeDelta::days(days);
    let who = || Recipient::person(ANN, Some(address(TO)));
    let at = |key, at| OldSend::new(key, "sign_in", who(), at, OldState::Waiting);
    let theirs = old("sent", OldState::Sent).accepted_as("postmark", "pm-old");
    let rows = [
        (old("waiting", OldState::Waiting), "old_sender"),
        (old("refused", OldState::Refused), "takeover"),
        (old("unclear", OldState::Unclear), "unknown"),
        (theirs, "sent"),
        (old("over", OldState::Over), "failed"),
        (at("ancient", ago(40)), "expired"),
        (old("ended", OldState::Refused).until(ago(1)), "expired"),
    ];
    let all: Vec<_> = rows.iter().map(|(old, _)| old.clone()).collect();
    assert_eq!(ready.copy_old_sends(&all).await.unwrap(), 7);
    assert_eq!(ready.copy_old_sends(&all).await.unwrap(), 0);
    copy_now(ready, &all).await.unwrap();
    let new = switch(&bench).await.unwrap();
    for (old, status) in &rows {
        let found = record(&bench, ready, old).await.unwrap();
        assert!(!found.new);
        assert_eq!(bench.status(found.id).await, *status, "{old:?}");
    }

    // The new queue picks none of them up, except one that is certainly free.
    bench.later().await;
    new.sweep().await.unwrap();
    bench.work_as(&new).await;
    assert_eq!(bench.provider.sent(), 0);
    for (key, expected) in [
        ("waiting", false),
        ("refused", true),
        ("unclear", false),
        ("sent", false),
        ("over", false),
        ("ended", false),
    ] {
        let queued = committed!(bench, |conn| new.queue(conn, &receipt(key))).unwrap();
        assert_eq!(queued.new, expected, "{key}");
    }
    bench.work_as(&new).await;
    assert_eq!(bench.provider.sent(), 1);
    assert_eq!(may_send(&bench, &new, "refused").await, OldCheck::Close);

    // Its later bounce finds the old message, so the stop keeps the address.
    let bounce = event(EventKind::HardBounce, "b", None, TO)
        .with_provider_message_id(Some("pm-old".to_owned()));
    new.record_event(&bounce).await.unwrap();
    let whole = "delivery.suppression WHERE address IS NOT NULL AND message_id IS NOT NULL";
    assert_eq!(bench.count(whole).await, 1);

    // Nobody took this one over in time.
    record(&bench, ready, &old("left", OldState::Refused))
        .await
        .unwrap();
    bench
        .run("UPDATE delivery.message SET expires_at = now() WHERE status = 'takeover'")
        .await;
    new.sweep().await.unwrap();
    let expired = "delivery.message WHERE status = 'expired'";
    assert_eq!(bench.count(expired).await, 3);

    // Ready found something nobody had copied, so Switch has to wait again.
    new.copy_old_sends(&[old("more", OldState::Sent)])
        .await
        .unwrap();
    switch(&bench).await.unwrap();
    ready
        .copy_old_sends(&[old("missed", OldState::Sent)])
        .await
        .unwrap();
    assert!(matches!(switch(&bench).await, Err(StartError::NotCopied)));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_final_copy_fails_while_the_previous_build_still_writes() {
    let bench = unmoved(Acme::new(false), Build::Ready).await;
    let ready = &bench.delivery;
    let mut round = 0;
    let copy = || {
        round += 1;
        let row = [old(&format!("new {round}"), OldState::Sent)];
        async move { ready.copy_old_sends(&row).await }
    };
    let error = ready.finish_copy_after(Duration::ZERO, copy).await;
    assert!(matches!(
        error,
        Err(DeliveryError::CopyNotFinished { found: 1 })
    ));
    assert!(matches!(switch(&bench).await, Err(StartError::NotCopied)));
    // A stop counts too.
    let stop = crate::OldStop::new("s", Stop::hard_bounce(address(TO)), Utc::now());
    let copied = ready.copy_stops(&[stop]).await.unwrap();
    assert_eq!(copied.changed(), 1);
    copy_now(ready, &[]).await.unwrap();
    switch(&bench).await.unwrap();
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_replay_and_an_old_retry_at_one_row_send_it_once() {
    let bench = bench().await;
    let ready = bench.process(Build::Ready, 0).await;
    for round in 0..20 {
        let key = format!("both {round}");
        record(&bench, &ready, &old(&key, OldState::Waiting))
            .await
            .unwrap();
        previous_queues(&bench, &key).await;
        let refused = old(&key, OldState::Refused);
        let id = record(&bench, &ready, &refused).await.unwrap().id;
        assert_eq!(bench.status(id).await, "takeover");
        let message = receipt(&key);
        let (queued, retry) = tokio::join!(
            async { committed!(bench, |conn| bench.delivery.queue(conn, &message)) },
            may_send(&bench, &ready, &key),
        );
        let old_wins = retry == OldCheck::Send(id);
        assert_ne!(queued.unwrap().new, old_wins, "round {round}: {retry:?}");
        let status = bench.status(id).await;
        assert_eq!(status, if old_wins { "old_sender" } else { "queued" });
        // A copy that read the old row too early changes nothing.
        ready.copy_old_sends(&[refused]).await.unwrap();
        assert_eq!(bench.status(id).await, status);
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_old_sender_obeys_stops_erasure_time_and_the_restore_hold() {
    let bench = bench().await;
    let ready = bench.process(Build::Ready, 1).await;
    let delivery = &ready;
    // Held: the old queue waits, and the release closes it.
    let sent = record(&bench, &ready, &old("held", OldState::Waiting))
        .await
        .unwrap();
    assert_eq!(may_send(&bench, &ready, "held").await, OldCheck::Wait);
    let service = MessageKind::Service;
    let backup = old("not copied", OldState::Waiting);
    let closed = committed!(bench, |conn| ready
        .release_after_restore(conn, service, None))
    .unwrap();
    assert_eq!(closed, 1);
    assert_eq!(bench.status(sent.id).await, "unknown");
    assert_eq!(may_send(&bench, &ready, "held").await, OldCheck::Close);
    // So is a row the backup had and nobody had copied.
    ready.copy_old_sends(&[backup]).await.unwrap();
    assert_eq!(
        may_send(&bench, &ready, "not copied").await,
        OldCheck::Close
    );

    record(&bench, delivery, &old("stop", OldState::Waiting))
        .await
        .unwrap();
    suppress(&bench, Stop::hard_bounce(address(TO)))
        .await
        .unwrap();
    assert_eq!(may_send(&bench, delivery, "stop").await, OldCheck::Close);
    bench.run("DELETE FROM delivery.suppression").await;
    let late = old("late", OldState::Waiting).until(Utc::now() + TimeDelta::milliseconds(300));
    record(&bench, delivery, &late).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(may_send(&bench, delivery, "late").await, OldCheck::Close);

    record(&bench, delivery, &old("erased", OldState::Waiting))
        .await
        .unwrap();
    let (id, who) = (Uuid::from_u128(1), Subject::person(ANN));
    let _ = committed!(bench, |conn| delivery.start_erasure(conn, id, &who)).unwrap();
    assert_eq!(may_send(&bench, delivery, "erased").await, OldCheck::Close);
    // Held records join the erasure, and cleared ones are not brought back.
    let before = old("before", OldState::Sent);
    let sent = record(&bench, delivery, &before).await.unwrap().id;
    let joined = "delivery.message WHERE erasure_id IS NULL";
    assert_eq!(bench.count(joined).await, 0);
    assert_eq!(bench.status(sent).await, "sent");
    let kind = crate::EraseKind::Messages;
    let _ = committed!(bench, |conn| delivery.erase(conn, id, kind)).unwrap();
    let after = [old("after", OldState::Sent)];
    assert_eq!(delivery.copy_old_sends(&after).await.unwrap(), 0);
    assert_eq!(may_send(&bench, delivery, "after").await, OldCheck::Close);
    let named = "delivery.message WHERE person_id IS NOT NULL OR address IS NOT NULL";
    assert_eq!(bench.count(named).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_try_that_may_be_under_way_is_not_taken_over() {
    let bench = unmoved(Acme::new(false), Build::Ready).await;
    let ready = &bench.delivery;
    let refused = [old("a", OldState::Refused)];
    ready.copy_old_sends(&refused).await.unwrap();
    // The previous build began another, and was stopped before it wrote the result.
    copy_now(ready, &[old("a", OldState::Waiting)])
        .await
        .unwrap();
    let new = switch(&bench).await.unwrap();
    let queued = committed!(bench, |conn| new.queue(conn, &receipt("a"))).unwrap();
    assert!(!queued.new);
    assert_eq!(bench.status(queued.id).await, "old_sender");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_message_taken_over_goes_where_the_new_one_says() {
    let bench = bench().await;
    let from = address("before@example.com");
    let old = |key| {
        let who = Recipient::person(ANN, Some(from.clone()));
        OldSend::new(key, "sign_in", who, Utc::now(), OldState::Refused)
    };
    let fixed = ServiceMessage::new(
        "fixed",
        "sign_in",
        Recipient::person(ANN, Some(address("right@example.com"))),
        Utc::now(),
        Template::new("receipt", "1", serde_json::json!({})),
    );
    for (message, to) in [(fixed, "right@example.com"), (receipt("account"), TO)] {
        let key = if to == TO { "account" } else { "fixed" };
        record(&bench, &bench.delivery, &old(key)).await.unwrap();
        let queued = committed!(bench, |conn| bench.delivery.queue(conn, &message));
        assert!(queued.unwrap().new);
        bench.work().await;
        let last = bench.provider.calls.lock().unwrap().pop().unwrap();
        assert_eq!(last.1, to);
    }
    let left = "delivery.message WHERE address = 'before@example.com'";
    assert_eq!(bench.count(left).await, 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_old_message_to_a_contact_joins_an_erasure_from_after_it() {
    let bench = bench().await;
    let delivery = &bench.delivery;
    let who = || Recipient::contact(address("cy@example.com"));
    let before = Utc::now() - TimeDelta::minutes(5);
    let old = |key| OldSend::new(key, "sign_in", who(), before, OldState::Waiting);
    let hour = TimeDelta::hours(1);
    let theirs =
        SubjectAddress::new(address("cy@example.com")).theirs(before - hour, Utc::now() + hour);
    // A row that is here already is judged by its own erasure, and this one gives the
    // address with no time.
    let known = record(&bench, delivery, &old("known")).await.unwrap().id;
    let ann = Subject::person(ANN).with_address(address("cy@example.com"));
    let _ = committed!(bench, |conn| delivery.forget_person(
        conn,
        Uuid::from_u128(6),
        &ann,
        None
    ))
    .unwrap();
    let check = committed!(bench, |conn| delivery.check_old_send(conn, &old("known"))).unwrap();
    assert_eq!(check, OldCheck::Send(known));
    let sent = OldSend::new("known", "sign_in", who(), before, OldState::Sent);
    record(&bench, delivery, &sent).await.unwrap();
    assert_eq!(bench.status(known).await, "sent");

    let id = Uuid::from_u128(7);
    let subject = Subject::contact(theirs);
    let _ = committed!(bench, |conn| delivery.start_erasure(conn, id, &subject)).unwrap();

    let check = committed!(bench, |conn| delivery.check_old_send(conn, &old("held"))).unwrap();
    assert_eq!(check, OldCheck::Close);
    let message = |key, at| {
        let template = Template::new("receipt", "1", serde_json::json!({}));
        ServiceMessage::new(key, "sign_in", who(), at, template)
    };
    let replayed = message("replayed", before);
    let again = message("known", before);
    let again = committed!(bench, |conn| delivery.queue(conn, &again)).unwrap();
    assert_eq!((again.id, again.new), (known, false));
    let error = committed!(bench, |conn| delivery.queue(conn, &replayed)).unwrap_err();
    assert_eq!(error.code(), "delivery.person_erased");
    // Nor in a row that was for another address.
    let typo = Recipient::contact(address("typo@example.com"));
    let typo = OldSend::new("typo", "sign_in", typo, before, OldState::Refused);
    record(&bench, delivery, &typo).await.unwrap();
    let right = message("typo", before);
    let right = committed!(bench, |conn| delivery.queue(conn, &right)).unwrap();
    assert!(!right.new);
    assert_eq!(bench.status(right.id).await, "takeover");
    // Someone who came back is new.
    let new = message("new", Utc::now() + TimeDelta::seconds(1));
    let _ = committed!(bench, |conn| delivery.queue(conn, &new)).unwrap();

    let kind = crate::EraseKind::Messages;
    let _ = committed!(bench, |conn| delivery.erase(conn, id, kind)).unwrap();
    assert_eq!(
        bench
            .count("delivery.message WHERE address = 'cy@example.com'")
            .await,
        1
    );
    let check = committed!(bench, |conn| delivery.check_old_send(conn, &old("late"))).unwrap();
    assert_eq!(check, OldCheck::Close);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_way_back_is_closed_while_work_is_left_and_for_good_by_a_hashed_stop() {
    let bench = bench().await;
    let ready = bench.process(Build::Ready, 0).await;
    let blocked = |error| match error {
        DeliveryError::NoWayBack {
            unfinished,
            stops_to_copy,
            stops_only_here,
        } => (unfinished, stops_to_copy, stops_only_here),
        error => panic!("{error}"),
    };
    queue(&bench, "queued").await;
    let error = ready.prepare_way_back().await.unwrap_err();
    assert!(error.to_string().contains("1 messages are not finished"));
    assert_eq!(blocked(error), (1, 0, 0));
    // Ready sends what Switch queued.
    bench.work_as(&ready).await;
    assert_eq!(bench.provider.sent(), 1);
    let kept = "public.acme_outbox WHERE key = 'queued' AND state = 'sent'";
    assert_eq!(bench.count(kept).await, 1, "the old table has the key");

    suppress(&bench, Stop::complaint(address(TO)))
        .await
        .unwrap();
    let error = ready.prepare_way_back().await.unwrap_err();
    assert_eq!(blocked(error), (0, 1, 0));
    let copy = committed!(bench, |conn| ready.stops_to_copy_back(conn, Utc::now(), 10)).unwrap();
    committed!(bench, |conn| ready.stop_copied(conn, copy.add[0].id, "row")).unwrap();
    ready.prepare_way_back().await.unwrap();
    assert!(matches!(switch(&bench).await, Err(StartError::NotCopied)));

    // Q-013: a stop with no address could not be told to that build.
    let nobody = event(EventKind::HardBounce, "x", None, "gone@example.com");
    ready.record_event(&nobody).await.unwrap();
    copy_now(&ready, &[]).await.unwrap();
    let error = ready.prepare_way_back().await.unwrap_err();
    assert!(error
        .to_string()
        .contains("1 stops are kept only as a hash"));
    assert_eq!(blocked(error), (0, 0, 1));
    // From Switch to Ready is still fine.
    let again = switch(&bench).await.unwrap();
    let id = committed!(bench, |conn| again.queue(conn, &receipt("on")))
        .unwrap()
        .id;
    bench.work_as(&ready).await;
    assert_eq!(bench.status(id).await, "sent");
    bench.done().await;
}

// The product's own code, as each build has it.

/// The previous build knows nothing of the new tables.
async fn previous_queues(bench: &Bench, key: &str) {
    sqlx::query(
        "INSERT INTO public.acme_outbox (key, person_id, state) VALUES ($1, $2, 'waiting')
         ON CONFLICT DO NOTHING",
    )
    .bind(key)
    .bind(ANN)
    .execute(bench.pool())
    .await
    .unwrap();
}

/// Ready claims the key in both places at once.
async fn ready_queues(bench: &Bench, ready: &Delivery, key: &str) {
    let mut tx = bench.pool().begin().await.unwrap();
    let row = old(key, OldState::Waiting);
    if ready.record_old_send(&mut tx, &row).await.unwrap().new {
        sqlx::query(
            "INSERT INTO public.acme_outbox (key, person_id, state) VALUES ($1, $2, 'waiting')",
        )
        .bind(key)
        .bind(ANN)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

/// Send what is due in the old outbox. `None` is the previous build. A key with
/// "later" in it is refused the first time.
async fn old_code_sends(bench: &Bench, delivery: Option<&Delivery>) {
    let due: Vec<(String, String)> = sqlx::query_as(
        "SELECT key, state FROM public.acme_outbox WHERE state IN ('waiting', 'refused')
         ORDER BY key",
    )
    .fetch_all(bench.pool())
    .await
    .unwrap();
    for (key, state) in due {
        let mut tx = bench.pool().begin().await.unwrap();
        let mut id = Uuid::now_v7();
        if let Some(delivery) = delivery {
            let row = old(&key, state_of(&state));
            lock_old(&mut tx, delivery, &key).await;
            match delivery.check_old_send(&mut tx, &row).await.unwrap() {
                OldCheck::Send(ours) => id = ours,
                OldCheck::Wait => continue,
                OldCheck::Close => {
                    set_old(&mut tx, &key, "over").await;
                    tx.commit().await.unwrap();
                    continue;
                }
            }
        }
        tx.commit().await.unwrap();
        let refused = key.contains("later") && state == "waiting";
        if !refused {
            let call = (id, TO.to_owned(), key.clone());
            bench.provider.calls.lock().unwrap().push(call);
        }
        let state = if refused { "refused" } else { "sent" };
        let mut tx = bench.pool().begin().await.unwrap();
        if let Some(delivery) = delivery {
            lock_old(&mut tx, delivery, &key).await;
            let row = old(&key, state_of(state));
            delivery.record_old_send(&mut tx, &row).await.unwrap();
        }
        set_old(&mut tx, &key, state).await;
        tx.commit().await.unwrap();
    }
}

async fn set_old(conn: &mut sqlx::PgConnection, key: &str, state: &str) {
    sqlx::query("UPDATE public.acme_outbox SET state = $2 WHERE key = $1")
        .bind(key)
        .bind(state)
        .execute(conn)
        .await
        .unwrap();
}

fn state_of(word: &str) -> OldState {
    match word {
        "waiting" => OldState::Waiting,
        "refused" => OldState::Refused,
        "sent" => OldState::Sent,
        "over" => OldState::Over,
        _ => OldState::Unclear,
    }
}

async fn copy_outbox(bench: &Bench, delivery: &Delivery) -> DeliveryResult<u64> {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, state FROM public.acme_outbox")
        .fetch_all(bench.pool())
        .await?;
    let rows: Vec<_> = rows
        .iter()
        .map(|(key, state)| old(key, state_of(state)))
        .collect();
    delivery.copy_old_sends(&rows).await
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn there_and_back_and_there_and_back_again_sends_everything_once() {
    let bench = unmoved(Acme::new(false), Build::Ready).await;
    let ready = bench.delivery.clone();
    let mut keys: Vec<String> = Vec::new();
    let mut name = |key: &str| {
        keys.push(key.to_owned());
        key.to_owned()
    };

    // The previous build, with one sent, one refused and one still waiting.
    for key in ["1 sent", "1 later"] {
        previous_queues(&bench, &name(key)).await;
    }
    old_code_sends(&bench, None).await;
    previous_queues(&bench, &name("1 waiting")).await;

    // Ready, while a last process of the previous build is still up.
    copy_outbox(&bench, &ready).await.unwrap();
    ready_queues(&bench, &ready, &name("2 ready")).await;
    ready_queues(&bench, &ready, &name("2 later")).await;
    ready_queues(&bench, &ready, "1 sent").await;
    previous_queues(&bench, &name("2 previous")).await;
    old_code_sends(&bench, Some(&ready)).await;
    let copy = || copy_outbox(&bench, &ready);
    ready.finish_copy_after(Duration::ZERO, copy).await.unwrap();

    // Switch, with old work left. Every event so far is replayed.
    replay(&bench, &switch(&bench).await.unwrap()).await;
    let new = switch(&bench).await.unwrap();
    for key in ["3 new", "3 waits"] {
        let key = name(key);
        let _ = committed!(bench, |conn| new.queue(conn, &receipt(&key))).unwrap();
    }
    bench.provider.will([try_later()]);
    bench.work_as(&new).await;
    old_code_sends(&bench, Some(&new)).await;

    // Ready again, then Switch again: each finishes what the other began.
    copy_outbox(&bench, &ready).await.unwrap();
    ready_queues(&bench, &ready, &name("4 ready")).await;
    ready_queues(&bench, &ready, "3 new").await;
    bench.later().await;
    bench.work_as(&ready).await;
    let new = switch(&bench).await.unwrap();
    replay(&bench, &new).await;
    let key = name("5 new");
    let _ = committed!(bench, |conn| new.queue(conn, &receipt(&key))).unwrap();
    old_code_sends(&bench, Some(&new)).await;

    // Ready, and the previous build once nothing is left.
    let error = ready.prepare_way_back().await.unwrap_err();
    assert_eq!(error.code(), "delivery.no_way_back");
    bench.work_as(&ready).await;
    old_code_sends(&bench, Some(&ready)).await;
    ready.prepare_way_back().await.unwrap();
    for key in &keys {
        previous_queues(&bench, key).await;
    }
    old_code_sends(&bench, None).await;

    // One call for each message, and one more for the one that was refused.
    let calls = bench.provider.calls.lock().unwrap().clone();
    let unsettled = "delivery.message WHERE status <> 'sent'";
    assert_eq!(bench.count(unsettled).await, 0);
    assert_eq!(bench.count("delivery.message").await, 10);
    assert_eq!(keys.len(), 10);
    assert_eq!(calls.len(), keys.len() + 1, "{calls:#?}");
    bench.done().await;
}

/// The product handles every event it ever had again, in the new build.
async fn replay(bench: &Bench, new: &Delivery) {
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM public.acme_outbox")
        .fetch_all(bench.pool())
        .await
        .unwrap();
    for key in keys {
        committed!(bench, |conn| new.queue(conn, &receipt(&key))).unwrap();
    }
}
