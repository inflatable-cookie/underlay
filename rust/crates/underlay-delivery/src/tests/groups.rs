//! Campaigns: one message each, none after a no, none after cancelling, and nothing
//! urgent kept waiting. On real Postgres.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{json, Value};
use tokio::sync::Notify;
use underlay_email::{AccountCheck, DeliveryOutcome, MailStream, MailStreams, OutcomeReason};
use uuid::Uuid;

use super::consent::{agreed, withdraw, FORGET_CONSENT};
use super::held;
use super::product::{
    accepted, address, bench, committed, settings, started_with, Act, Bench, ANN, BO, LINK,
};
use super::send::{clear, code, not_ready, receipt, refused, try_later, unknown};
use super::stops::suppress;
use crate::{
    CodeOutcome, Delivery, DeliveryError, DeliveryResult, GroupCounts, GroupMessage, GroupQueued,
    LeftOut, MessageKind, MessageStatus, Recipient, Stop, StopOwner, Subject, SuppressionSource,
    Template,
};

pub(super) const NEWS: &str = "newsletter";
const ANNS: &str = "ann@example.com";
pub(super) const GROUP: Uuid = Uuid::from_u128(0x90);

pub(super) fn news_with(inputs: Value) -> GroupMessage {
    GroupMessage::new(NEWS, Utc::now(), Template::new("receipt", "1", inputs))
}

pub(super) fn news() -> GroupMessage {
    news_with(json!({}))
}

fn ann() -> Recipient {
    Recipient::person(ANN, None)
}

/// People with no account who agreed to the newsletter.
async fn readers(bench: &Bench, count: usize) -> Vec<Recipient> {
    let mut all = Vec::new();
    for number in 0..count {
        let to = format!("reader{number}@example.com");
        agreed(bench, None, &to, NEWS, Some(Utc::now())).await;
        all.push(Recipient::contact(address(&to)));
    }
    all
}

pub(super) async fn queue_by(
    bench: &Bench,
    delivery: &Delivery,
    group: Uuid,
    message: &GroupMessage,
    who: &[Recipient],
) -> DeliveryResult<GroupQueued> {
    committed!(bench, |conn| delivery
        .queue_group(conn, group, message, who))
}

pub(super) async fn queue(bench: &Bench, who: &[Recipient]) -> GroupQueued {
    queue_by(bench, &bench.delivery, GROUP, &news(), who)
        .await
        .unwrap()
}

pub(super) async fn cancel(bench: &Bench) -> u64 {
    committed!(bench, |conn| bench.delivery.cancel_group(conn, GROUP)).unwrap()
}

pub(super) async fn counts(bench: &Bench) -> GroupCounts {
    committed!(bench, |conn| bench.delivery.group_counts(conn, GROUP)).unwrap()
}

pub(super) async fn left_out(bench: &Bench, after: Option<Uuid>) -> Vec<LeftOut> {
    committed!(bench, |conn| bench
        .delivery
        .group_left_out(conn, GROUP, after))
    .unwrap()
}

/// The status and reason of the only message.
async fn only(bench: &Bench) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, reason FROM delivery.message")
        .fetch_one(bench.pool())
        .await
        .unwrap()
}

/// Everyone the provider was called for, in order.
pub(super) fn called(bench: &Bench) -> Vec<String> {
    let calls = bench.provider.calls.lock().unwrap();
    calls.iter().map(|(_, to, _)| to.clone()).collect()
}

fn hold(bench: &Bench, then: DeliveryOutcome) -> Arc<Notify> {
    let gate = Arc::new(Notify::new());
    let mut script = bench.provider.script.lock().unwrap();
    script.push_back(Act::Hold(gate.clone(), then));
    gate
}

async fn until_sent(bench: &Bench, count: usize) {
    while bench.provider.sent() < count {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub(super) async fn sweep(bench: &Bench) {
    bench.later().await;
    bench.delivery.sweep().await.unwrap();
    bench.work().await;
}

const FAILED: &str = "platform.job WHERE status = 'failed'";
const JOBS: &str = "platform.job WHERE job_type = 'delivery.group' AND status = 'pending'";

#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_person_gets_a_campaign_once_however_often_anything_is_repeated() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), ANNS, NEWS, None).await;
    let mut who = readers(&bench, 11).await;
    who.push(ann());

    let mut tx = bench.pool().begin().await.unwrap();
    let message = news();
    let saved = bench.delivery.queue_group(&mut tx, GROUP, &message, &who);
    assert_eq!(saved.await.unwrap().queued, 12);
    tx.rollback().await.unwrap();
    assert_eq!(bench.count("delivery.message").await, 0);
    assert_eq!(bench.count("platform.job").await, 0);

    // Two processes hand over the list at once. It names two people twice, with another
    // address and spelling.
    let other = bench.process(0).await;
    let mut twice = who.clone();
    twice.push(Recipient::person(ANN, Some(address(ANNS))));
    twice.push(Recipient::contact(address("READER1@EXAMPLE.com")));
    let message = news();
    let (one, two) = tokio::join!(
        queue_by(&bench, &bench.delivery, GROUP, &message, &twice),
        queue_by(&bench, &other, GROUP, &message, &twice),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one.queued + two.queued, 12);
    assert_eq!(one.repeated + two.repeated, 16);
    assert_eq!(bench.count("delivery.message").await, 12);
    assert_eq!(bench.count(JOBS).await, 1, "one job for the whole group");
    let alone = "platform.job WHERE priority < 0
        AND payload = jsonb_build_object('group_id', (SELECT id FROM delivery.message_group))";
    assert_eq!(bench.count(alone).await, 1, "it holds the ID and no more");

    // Several workers, each with a job for it.
    let (delivery, job) = (&bench.delivery, Uuid::now_v7());
    let results = tokio::join!(
        bench.work(),
        bench.work_as(&other),
        delivery.send_group(GROUP, job),
        other.send_group(GROUP, job),
    );
    results.2.unwrap();
    results.3.unwrap();
    for _ in 0..3 {
        assert_eq!(queue(&bench, &who).await.repeated, 12);
        sweep(&bench).await;
    }
    let mut to = called(&bench);
    to.sort_unstable();
    to.dedup();
    assert_eq!((bench.provider.sent(), to.len()), (12, 12));
    let all = counts(&bench).await;
    assert_eq!((all.of(MessageStatus::Sent), all.total()), (12, 12));
    let streams = "delivery.attempt WHERE stream = 'optional'";
    assert_eq!(bench.count(streams).await, 12);
    assert_eq!(bench.count(JOBS).await, 0, "a finished group has no job");
    assert_eq!(bench.count(FAILED).await, 0);

    // The link in the message turns it off, for that person only.
    let calls = bench.provider.calls.lock().unwrap().clone();
    let (id, _, text) = calls.iter().find(|(_, to, _)| to == ANNS).unwrap();
    let token = text.lines().last().unwrap().strip_prefix(LINK).unwrap();
    let stored = "delivery.unsubscribe_token WHERE message_id IS NOT NULL";
    assert_eq!(bench.count(stored).await, 12);
    bench.delivery.unsubscribe(token).await.unwrap();
    let check = bench.check(Some(ANN), ANNS, NEWS).await;
    assert_eq!(check, crate::StopCheck::Stopped);
    assert_eq!(bench.status(*id).await, "sent");

    // Another campaign is another message, and she is left out of it.
    let group = Uuid::from_u128(0x91);
    let queued = queue_by(&bench, &bench.delivery, group, &news(), &who).await;
    assert_eq!(queued.unwrap().queued, 12);
    bench.work().await;
    assert_eq!(bench.provider.sent(), 23);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_crash_loses_no_campaign_and_repeats_no_message() {
    let bench = bench().await;
    let who = readers(&bench, 5).await;
    *bench.provider.watch.lock().unwrap() = Some(bench.pool().clone());

    // The job is lost, dead, or held by a worker that is gone.
    for lose in [
        "DELETE FROM platform.job",
        "UPDATE platform.job SET status = 'failed'",
        "UPDATE platform.job SET status = 'running',
             claimed_at = clock_timestamp() - interval '6 minutes'",
    ] {
        clear(&bench).await;
        queue(&bench, &who).await;
        bench.run(lose).await;
        bench.work().await;
        assert_eq!(bench.provider.sent(), 0);
        bench.delivery.sweep().await.unwrap();
        bench.delivery.sweep().await.unwrap();
        assert_eq!(bench.count(JOBS).await, 1, "the sweep adds one: {lose}");
        bench.work().await;
        assert_eq!(bench.provider.sent(), 5, "{lose}");
    }

    // One that is running is left to go on.
    clear(&bench).await;
    queue(&bench, &who).await;
    bench
        .run("UPDATE platform.job SET status = 'running', claimed_at = clock_timestamp()")
        .await;
    bench.delivery.sweep().await.unwrap();
    assert_eq!(bench.count(JOBS).await, 0);

    // The process dies in the middle of the third call. The provider has it.
    clear(&bench).await;
    queue(&bench, &who).await;
    bench.provider.will([accepted("1"), accepted("2")]);
    let _gate = hold(&bench, accepted("never heard"));
    let dying = tokio::spawn({
        let delivery = bench.delivery.clone();
        async move { delivery.send_group(GROUP, Uuid::nil()).await }
    });
    until_sent(&bench, 3).await;
    dying.abort();
    for _ in 0..3 {
        sweep(&bench).await;
        queue(&bench, &who).await;
    }
    let mut to = called(&bench);
    to.sort_unstable();
    to.dedup();
    assert_eq!((bench.provider.sent(), to.len()), (5, 5));
    let all = counts(&bench).await;
    assert_eq!(all.of(MessageStatus::Sent), 4);
    assert_eq!(all.of(MessageStatus::Unknown), 1);

    // The provider took each, and no result could be written.
    clear(&bench).await;
    queue(&bench, &who[..1]).await;
    bench.acme.fails.store(true, Ordering::Relaxed);
    bench.work().await;
    bench.acme.fails.store(false, Ordering::Relaxed);
    sweep(&bench).await;
    sweep(&bench).await;
    assert_eq!(only(&bench).await.0, "unknown");
    assert_eq!(bench.provider.sent(), 1);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn nobody_gets_a_campaign_without_a_yes_or_after_a_no() {
    let bench = bench().await;
    let to = "ann@example.com";
    let own = StopOwner::Person(ANN);
    let off = Stop::unsubscribed(address(to), NEWS, own, SuppressionSource::Preferences);
    for (which, status, reason) in [
        ("never agreed", "skipped", "no_consent"),
        ("only a no", "skipped", "unsubscribed"),
        ("turned off", "skipped", "suppressed"),
        ("a stop", "skipped", "suppressed"),
        ("a complaint", "skipped", "suppressed"),
        ("a bounce", "skipped", "suppressed"),
        ("deleted", "cancelled", "erased"),
        ("not wanted", "skipped", "has_left"),
        ("another purpose", "skipped", "no_consent"),
    ] {
        clear(&bench).await;
        bench.run(FORGET_CONSENT).await;
        match which {
            "never agreed" => {}
            "another purpose" => agreed(&bench, Some(ANN), to, "offers", None).await,
            _ => agreed(&bench, Some(ANN), to, NEWS, None).await,
        }
        // They were in the audience when it was frozen.
        assert_eq!(queue(&bench, &[ann()]).await.queued, 1);
        match which {
            "only a no" => {
                withdraw(&bench, Some(ANN), to, NEWS).await.unwrap();
                bench.run("DELETE FROM delivery.suppression").await;
            }
            "turned off" => withdraw(&bench, Some(ANN), to, NEWS).await.unwrap(),
            "a stop" => suppress(&bench, off.clone()).await.unwrap(),
            "a complaint" => suppress(&bench, Stop::complaint(address(to)))
                .await
                .unwrap(),
            "a bounce" => suppress(&bench, Stop::hard_bounce(address(to)))
                .await
                .unwrap(),
            "deleted" => {
                let (id, who) = (Uuid::from_u128(1), Subject::person(ANN));
                let _ =
                    committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who)).unwrap();
            }
            "not wanted" => *bench.acme.unwanted.lock().unwrap() = Some("has_left"),
            _ => {}
        }
        bench.work().await;
        sweep(&bench).await;
        *bench.acme.unwanted.lock().unwrap() = None;
        let found = only(&bench).await;
        assert_eq!(found, (status.into(), Some(reason.into())), "{which}");
        assert_eq!(bench.provider.sent(), 0, "{which}");
        // Nobody was sent a link either.
        assert_eq!(bench.count("delivery.unsubscribe_token").await, 0);
        if which == "deleted" {
            clear(&bench).await;
            bench.run(FORGET_CONSENT).await;
            // Deleted before it was queued, too.
            let group = Uuid::from_u128(0x92);
            let queued = queue_by(&bench, &bench.delivery, group, &news(), &[ann()]).await;
            let queued = queued.unwrap();
            assert_eq!((queued.queued, queued.erased), (0, 1));
            clear(&bench).await;
            bench
                .run("DELETE FROM delivery.erasure_kind; DELETE FROM delivery.erasure")
                .await;
        }
    }

    // A yes to one address goes to the address they have now.
    clear(&bench).await;
    bench.run(FORGET_CONSENT).await;
    agreed(&bench, Some(BO), "old@example.com", NEWS, None).await;
    queue(&bench, &[Recipient::person(BO, None)]).await;
    bench.work().await;
    assert_eq!(called(&bench), ["bo@example.com"]);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_no_or_a_cancel_that_meets_a_campaign_is_never_followed_by_a_send() {
    let bench = bench().await;
    let who = readers(&bench, 3).await;
    for round in 0..30_u32 {
        clear(&bench).await;
        bench.run(FORGET_CONSENT).await;
        bench
            .run("DELETE FROM delivery.erasure_kind; DELETE FROM delivery.erasure")
            .await;
        agreed(&bench, Some(ANN), ANNS, NEWS, None).await;
        queue(&bench, &[ann()]).await;
        let kind = round % 3;
        let change = async {
            tokio::time::sleep(Duration::from_micros(u64::from(round) * 400)).await;
            match kind {
                0 => withdraw(&bench, Some(ANN), ANNS, NEWS).await.unwrap(),
                1 => {
                    let (id, who) = (Uuid::from_u128(1), Subject::person(ANN));
                    let _ = committed!(bench, |conn| bench.delivery.start_erasure(conn, id, &who))
                        .unwrap();
                }
                _ => drop(cancel(&bench).await),
            }
            bench.provider.sent()
        };
        let (sent, before) = tokio::join!(bench.delivery.send_group(GROUP, Uuid::nil()), change);
        sent.unwrap();
        // The one message may have been on its way when the change was made.
        let open = "delivery.attempt a, (
             SELECT started_at AS at FROM delivery.erasure
             UNION ALL SELECT stopped_at FROM delivery.suppression) s
             WHERE a.started_at > s.at";
        assert_eq!(bench.count(open).await, 0, "round {round}");
        let status = only(&bench).await.0;
        let expected = match (bench.provider.sent(), kind) {
            (1, _) => "sent",
            (_, 0) => "skipped",
            _ => "cancelled",
        };
        assert_eq!(status, expected, "round {round}, {before} before");
    }

    // A list is being saved, queued and sent while it is cancelled.
    for round in 0..8_u64 {
        clear(&bench).await;
        bench.run(FORGET_CONSENT).await;
        let who = readers(&bench, 6).await;
        let message = news();
        let stop = async {
            tokio::time::sleep(Duration::from_millis(round * 2)).await;
            cancel(&bench).await
        };
        let save = async {
            let queued = queue_by(&bench, &bench.delivery, GROUP, &message, &who).await;
            bench.work().await;
            queued
        };
        let (queued, _) = tokio::join!(save, stop);
        if let Err(error) = queued {
            assert!(matches!(error, DeliveryError::GroupCancelled));
        }
        let waiting = "delivery.message WHERE status IN ('listed', 'queued', 'sending')";
        assert_eq!(bench.count(waiting).await, 0, "round {round}");
        let sent = bench.provider.sent();
        sweep(&bench).await;
        assert_eq!(bench.provider.sent(), sent);
    }
    drop(who);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn cancelling_stops_everything_that_is_not_being_sent() {
    let bench = bench().await;
    let who = readers(&bench, 6).await;

    // While the list is being saved.
    let message = news();
    let mut tx = bench.pool().begin().await.unwrap();
    let saved = bench
        .delivery
        .queue_group(&mut tx, GROUP, &message, &who[..4]);
    assert_eq!(saved.await.unwrap().queued, 4);
    let commit = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        tx.commit().await.unwrap();
    };
    let (count, ()) = tokio::join!(cancel(&bench), commit);
    assert_eq!(count, 4, "it waits for the list, and ends it");
    let again = queue_by(&bench, &bench.delivery, GROUP, &message, &who).await;
    assert_eq!(again.unwrap_err().code(), "delivery.group_cancelled");
    bench.work().await;
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 0);
    assert_eq!(counts(&bench).await.of(MessageStatus::Cancelled), 4);
    let told = bench.acme.changes.lock().unwrap().clone();
    assert_eq!(told.len(), 4);
    assert!(told.iter().all(|change| {
        change.status == Some(MessageStatus::Cancelled)
            && change.kind == MessageKind::Optional
            && change.address.is_some()
    }));
    assert_eq!(cancel(&bench).await, 0, "cancelling again changes nothing");

    // Before anything was queued.
    clear(&bench).await;
    assert_eq!(cancel(&bench).await, 0);
    let early = queue_by(&bench, &bench.delivery, GROUP, &message, &who).await;
    assert_eq!(early.unwrap_err().code(), "delivery.group_cancelled");

    // During a call, however it ends.
    for (answer, repeats, status) in [
        (try_later(), false, "cancelled"),
        (not_ready(), false, "cancelled"),
        (refused(), false, "failed"),
        (accepted("in time"), false, "sent"),
        (unknown(), false, "unknown"),
        (unknown(), true, "unknown"),
    ] {
        clear(&bench).await;
        let refuses = &bench.provider.refuses_duplicates;
        refuses.store(repeats, Ordering::Relaxed);
        queue(&bench, &who[..2]).await;
        let gate = hold(&bench, answer.clone());
        let stop = async {
            until_sent(&bench, 1).await;
            assert_eq!(cancel(&bench).await, 1, "the other one");
            gate.notify_one();
        };
        tokio::join!(bench.work(), stop);
        for _ in 0..3 {
            sweep(&bench).await;
        }
        let first = bench.provider.calls.lock().unwrap()[0].0;
        assert_eq!(bench.status(first).await, status, "{answer:?}");
        assert_eq!(bench.provider.sent(), 1, "{answer:?}");
    }

    // One that may have arrived is not called cancelled.
    clear(&bench).await;
    queue(&bench, &who[..1]).await;
    bench.provider.will([unknown()]);
    bench.work().await;
    assert_eq!(only(&bench).await.0, "queued", "it would be tried again");
    assert_eq!(cancel(&bench).await, 1);
    let ended = only(&bench).await;
    assert_eq!(ended, ("unknown".into(), Some("group_cancelled".into())));
    let told = bench.acme.changes.lock().unwrap().last().unwrap().status;
    assert_eq!(told, Some(MessageStatus::Unknown));
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_campaign_lets_a_receipt_go_first_and_slows_down_when_asked() {
    let bench = bench().await;
    let who = readers(&bench, 8).await;
    queue(&bench, &who).await;
    let gate = hold(&bench, accepted("first"));
    // One worker, busy with the campaign when the receipt comes.
    let urgent = async {
        until_sent(&bench, 1).await;
        committed!(bench, |conn| bench.delivery.queue(conn, &receipt("r"))).unwrap();
        gate.notify_one();
    };
    tokio::join!(bench.work(), urgent);
    let to = called(&bench);
    assert_eq!(to.len(), 9);
    assert_eq!(to[1], ANNS, "{to:?}");

    // A provider that is busy is left alone for as long as it says.
    for (asked, seconds) in [(None, 30.0), (Some(10), 10.0), (Some(3600), 60.0)] {
        clear(&bench).await;
        queue(&bench, &who).await;
        let slow = DeliveryOutcome::TryLater {
            reason: OutcomeReason::RateLimited,
            wait: asked.map(Duration::from_secs),
        };
        bench.provider.will([accepted("one"), slow]);
        bench.work().await;
        bench.delivery.sweep().await.unwrap();
        bench.work().await;
        assert_eq!(bench.provider.sent(), 2);
        assert_eq!(
            bench.count("platform.job WHERE status = 'pending'").await,
            1
        );
        let wait: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM scheduled_for - clock_timestamp())::float8
             FROM platform.job WHERE status = 'pending'",
        )
        .fetch_one(bench.pool())
        .await
        .unwrap();
        assert!((seconds - 5.0..=seconds).contains(&wait), "{wait}");
        sweep(&bench).await;
        assert_eq!(counts(&bench).await.of(MessageStatus::Sent), 8);
        assert_eq!(bench.provider.sent(), 9);
    }

    // One full mailbox does not hold the others back. Three in a row is the provider.
    let busy = || DeliveryOutcome::TryLater {
        reason: OutcomeReason::ProviderBusy,
        wait: None,
    };
    let fine = || accepted("fine");
    for (answers, sent) in [
        (vec![busy(), busy(), fine(), busy(), busy()], 8),
        (vec![fine(), busy(), busy(), busy()], 4),
        // Nor are messages lost to a provider that gives no clear answer.
        (vec![unknown(), unknown(), fine(), unknown()], 8),
        (vec![unknown(), busy(), unknown()], 3),
    ] {
        clear(&bench).await;
        queue(&bench, &who).await;
        bench.provider.will(answers);
        bench.delivery.send_group(GROUP, Uuid::nil()).await.unwrap();
        assert_eq!(bench.provider.sent(), sent);
    }

    // People who are skipped in between say nothing about the provider.
    clear(&bench).await;
    let mut all = who.clone();
    all.extend((0..40).map(|n| Recipient::contact(address(&format!("no{n}@example.com")))));
    queue(&bench, &all).await;
    bench.provider.will((0..8).map(|_| unknown()));
    bench.delivery.send_group(GROUP, Uuid::nil()).await.unwrap();
    assert_eq!(bench.provider.sent(), 3);
    bench.provider.script.lock().unwrap().clear();

    // It is also left alone if something urgent ended the slice.
    clear(&bench).await;
    queue(&bench, &who).await;
    committed!(bench, |conn| bench.delivery.queue(conn, &receipt("u"))).unwrap();
    bench
        .run("DELETE FROM platform.job WHERE job_type = 'delivery.group'")
        .await;
    bench.provider.will([busy()]);
    bench.delivery.send_group(GROUP, Uuid::nil()).await.unwrap();
    assert_eq!(bench.provider.sent(), 1);
    let later = "platform.job WHERE job_type = 'delivery.group'
        AND scheduled_for > clock_timestamp() + interval '20 seconds'";
    assert_eq!(bench.count(later).await, 1);

    // A broken newsletter sender stops no receipt, and gets one test a minute.
    clear(&bench).await;
    queue(&bench, &who).await;
    bench.provider.will([not_ready(), not_ready()]);
    bench.work().await;
    bench.delivery.sweep().await.unwrap();
    bench.work().await;
    assert_eq!(bench.provider.sent(), 1);
    let paid = committed!(bench, |conn| bench.delivery.queue(conn, &receipt("p"))).unwrap();
    // The receipt gets the next answer, so give it one of its own.
    bench.provider.script.lock().unwrap().clear();
    bench.work().await;
    assert_eq!(bench.status(paid.id).await, "sent");
    bench.provider.will([not_ready()]);
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 3);
    sweep(&bench).await;
    sweep(&bench).await;
    assert_eq!(counts(&bench).await.of(MessageStatus::Sent), 8);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_message_nobody_can_send_keeps_no_other_back_and_starts_no_busy_loop() {
    let bench = bench().await;
    let who = readers(&bench, 6).await;
    let message = news_with(json!({
        "broken": ["reader0@example.com", "reader1@example.com"],
        // One body lacks the unsubscribe link.
        "no_link": ["reader2@example.com", "reader3@example.com"],
    }));
    queue_by(&bench, &bench.delivery, GROUP, &message, &who)
        .await
        .unwrap();
    let started = Instant::now();
    bench.work().await;
    assert!(started.elapsed() < Duration::from_secs(20), "it ends");
    assert_eq!(bench.count("platform.job").await, 2, "one more, then none");
    assert_eq!(bench.count(FAILED).await, 0);
    let all = counts(&bench).await;
    assert_eq!(all.of(MessageStatus::Sent), 2);
    assert_eq!(all.of(MessageStatus::Queued), 4);
    assert_eq!(bench.provider.sent(), 2);
    assert_eq!(bench.count("delivery.attempt").await, 2);
    sweep(&bench).await;
    assert_eq!(bench.provider.sent(), 2);

    // Their time runs out, and that shows.
    bench
        .run("UPDATE delivery.message SET expires_at = now()")
        .await;
    bench.delivery.sweep().await.unwrap();
    assert_eq!(counts(&bench).await.of(MessageStatus::Expired), 4);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_list_that_cannot_be_sent_is_refused_whole() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), ANNS, NEWS, None).await;
    let template = || Template::new("receipt", "1", json!({}));
    let made = |purpose: &str, at: DateTime<Utc>| GroupMessage::new(purpose, at, template());
    let now = Utc::now();
    let past = now - TimeDelta::seconds(2);
    let lost = Template::new("lost", "1", json!({}));
    for (bad, code) in [
        (made("sign_in", now), "delivery.not_optional"),
        (made("nothing", now), "delivery.purpose_unknown"),
        (made(NEWS, now - TimeDelta::days(31)), "delivery.expired"),
        (made(NEWS, past).until(past), "delivery.expired"),
        (
            GroupMessage::new(NEWS, now, lost),
            "delivery.template_unknown",
        ),
    ] {
        let error = queue_by(&bench, &bench.delivery, GROUP, &bad, &[ann()]).await;
        assert_eq!(error.unwrap_err().code(), code);
    }
    assert_eq!(bench.count("delivery.message").await, 0);
    assert_eq!(bench.count("delivery.message_group").await, 0);

    // A process with nothing to put in the footer, or no stream for it.
    let mut how = settings(0);
    how.unsubscribe = None;
    let (acme, provider) = (bench.acme.clone(), bench.provider.clone());
    let bare = started_with(bench.pool(), held(None), acme, provider, how).await;
    let error = queue_by(&bench, &bare.unwrap(), GROUP, &news(), &[ann()]).await;
    let code = error.unwrap_err().code();
    assert_eq!(code, "delivery.no_unsubscribe_settings");
    let from = address("mail@acme.example");
    let service = MailStream::new(bench.provider.clone(), from, AccountCheck::NotChecked);
    let mut one = bench.delivery.clone();
    one.streams = MailStreams::start(service, None).await.unwrap().streams;
    let error = queue_by(&bench, &one, GROUP, &news(), &[ann()]).await;
    assert_eq!(error.unwrap_err().code(), "delivery.no_stream");

    // One unusable address is counted and keeps nobody else out.
    let mut unusable = address("reader@example.com");
    unusable.email = "reader@".into();
    let who = [
        Recipient::contact(unusable.clone()),
        Recipient::person(BO, Some(unusable)),
        ann(),
    ];
    let queued = queue(&bench, &who).await;
    assert_eq!((queued.queued, queued.unusable), (1, 2));
    let all = counts(&bench).await;
    let skipped = all.because(MessageStatus::Skipped, "address_unusable");
    assert_eq!((skipped, all.total()), (2, 3));
    let kept = "delivery.message WHERE address IS NOT NULL OR address_hash IS NOT NULL";
    assert_eq!(bench.count(kept).await, 0, "no deletion could find it");
    let mut out: Vec<_> = left_out(&bench, None).await;
    out.sort_by_key(|entry| entry.person_id);
    let who: Vec<_> = out.iter().map(|entry| entry.person_id).collect();
    assert_eq!(who, [None, Some(BO)]);

    // It ends after 72 hours, and after 14 days whatever is asked.
    let far = news().until(now + TimeDelta::days(60));
    let group = Uuid::from_u128(0x92);
    queue_by(&bench, &bench.delivery, group, &far, &[ann()])
        .await
        .unwrap();
    let ends: Vec<f64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM expires_at - created_at)::float8 / 3600 FROM delivery.message
         WHERE status = 'listed' ORDER BY 1",
    )
    .fetch_all(bench.pool())
    .await
    .unwrap();
    assert!(
        (ends[0] - 72.0).abs() < 0.1 && (ends[1] - 336.0).abs() < 0.1,
        "{ends:?}"
    );
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_holds_a_campaign_and_repeats_none_of_it() {
    let bench = bench().await;
    let who = readers(&bench, 3).await;
    let started = Utc::now();
    queue(&bench, &who).await;
    let restored = bench.process(1).await;
    bench.work_as(&restored).await;
    bench.later().await;
    restored.sweep().await.unwrap();
    bench.work_as(&restored).await;
    assert_eq!(bench.provider.sent(), 0);
    // Some may have gone before the restore, so cancelling cannot say that they did not.
    let ended = committed!(bench, |conn| restored.cancel_group(conn, GROUP)).unwrap();
    assert_eq!(ended, 0);
    assert_eq!(counts(&bench).await.of(MessageStatus::Listed), 3);

    let found = restored.recover_stops(started).await.unwrap();
    let kind = MessageKind::Optional;
    let closed = committed!(bench, |conn| restored.release_after_restore(
        conn,
        kind,
        Some(&found)
    ));
    let closed = closed.unwrap();
    assert_eq!((closed.closed, closed.finished), (3, true));
    assert_eq!(counts(&bench).await.of(MessageStatus::Unknown), 3);
    // The same campaign queued again, as if its rows had been lost.
    let message = GroupMessage::new(NEWS, started, Template::new("receipt", "1", json!({})));
    let group = Uuid::from_u128(0x93);
    let error = queue_by(&bench, &restored, group, &message, &who).await;
    assert_eq!(error.unwrap_err().code(), "delivery.expired");
    bench.work_as(&restored).await;
    assert_eq!(bench.provider.sent(), 0);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_list_that_waits_and_a_large_release_keep_no_code_waiting() {
    let bench = bench().await;
    agreed(&bench, Some(ANN), ANNS, NEWS, None).await;
    let who = readers(&bench, 1).await;
    let quick = Duration::from_secs(1);

    // The same list is being saved by another process, and is not committed yet.
    let who = [who[0].clone(), ann()];
    let message = news();
    let mut first = bench.pool().begin().await.unwrap();
    let saved = bench
        .delivery
        .queue_group(&mut first, GROUP, &message, &who);
    assert_eq!(saved.await.unwrap().queued, 2);
    let second = tokio::spawn({
        let (delivery, pool) = (bench.delivery.clone(), bench.pool().clone());
        async move {
            let mut tx = pool.begin().await.unwrap();
            let queued = delivery.queue_group(&mut tx, GROUP, &message, &who).await;
            tx.commit().await.unwrap();
            queued
        }
    });
    let waits = "pg_stat_activity WHERE datname = current_database()
        AND wait_event_type = 'Lock'";
    let started = Instant::now();
    while bench.count(waits).await == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "it never waited"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let started = Instant::now();
    let sent = bench.delivery.send_code(code(Some(ANN), ANNS)).await;
    assert_eq!(sent.unwrap(), CodeOutcome::Accepted);
    assert!(started.elapsed() < quick, "{:?}", started.elapsed());
    first.commit().await.unwrap();
    assert_eq!(second.await.unwrap().unwrap().repeated, 2);

    // A cancel that is not committed yet holds every message, and nobody's locks.
    let sent = bench.provider.sent();
    let mut tx = bench.pool().begin().await.unwrap();
    let ended = bench.delivery.cancel_group(&mut tx, GROUP).await;
    assert_eq!(ended.unwrap(), 2);
    let started = Instant::now();
    bench.delivery.send_group(GROUP, Uuid::nil()).await.unwrap();
    assert!(started.elapsed() < quick, "{:?}", started.elapsed());
    assert_eq!(bench.provider.sent(), sent);
    tx.rollback().await.unwrap();

    // A restore, with more waiting than one call ends.
    bench
        .run(
            "INSERT INTO delivery.message
             SELECT (jsonb_populate_record(m, jsonb_build_object(
                 'id', gen_random_uuid(), 'dedupe_hash', '\\x' || encode(sha256(n::text::bytea), 'hex')))).*
             FROM delivery.message m, generate_series(1, 400) AS n
             WHERE m.person_id IS NOT NULL AND m.kind = 'optional'",
        )
        .await;
    let restored = bench.process(1).await;
    let found = restored.recover_stops(Utc::now()).await.unwrap();
    let service = MessageKind::Service;
    let ready = committed!(bench, |conn| restored
        .release_after_restore(conn, service, None))
    .unwrap();
    assert!(ready.finished);
    let kind = MessageKind::Optional;
    let mut tx = bench.pool().begin().await.unwrap();
    let part = restored.release_after_restore(&mut tx, kind, Some(&found));
    let part = part.await.unwrap();
    assert_eq!((part.closed, part.finished), (200, false));
    let started = Instant::now();
    let sent = restored.send_code(code(Some(ANN), ANNS)).await;
    assert_eq!(sent.unwrap(), CodeOutcome::Accepted);
    assert!(started.elapsed() < quick, "{:?}", started.elapsed());
    tx.commit().await.unwrap();

    // It is held until the last call.
    let mail = bench.provider.sent();
    restored.sweep().await.unwrap();
    bench.work_as(&restored).await;
    assert_eq!(bench.provider.sent(), mail);
    let mut closed = Vec::new();
    loop {
        let part = committed!(bench, |conn| restored.release_after_restore(
            conn,
            kind,
            Some(&found)
        ))
        .unwrap();
        closed.push(part.closed);
        if part.finished {
            break;
        }
    }
    assert_eq!(closed, [200, 2]);
    restored.sweep().await.unwrap();
    bench.work_as(&restored).await;
    assert_eq!(bench.provider.sent(), mail, "none of it goes afterwards");
    bench.done().await;
}

#[test]
fn nothing_about_a_group_prints_a_person() {
    let message = news_with(json!({ "to": ANNS }));
    let out = LeftOut {
        message_id: Uuid::nil(),
        person_id: Some(ANN),
        address: Some(address(ANNS)),
        status: MessageStatus::Skipped,
        reason: None,
    };
    let printed = format!("{message:?} {out:?}");
    assert!(!printed.contains("ann@") && !printed.contains(&ANN.to_string()));
}
