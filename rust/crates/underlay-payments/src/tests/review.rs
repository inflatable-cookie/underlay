//! Attacks that cross the steps: catch-up, live events, holds, staff and
//! deletion at once, and a whole database put back.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde_json::{json, Value};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, PgConnection};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::main_account;
use super::objects::{dispute, intent, invoice, refund, session, with};
use super::shop::{expected, flags, gbp, kept, order, paid_session, restored, staff, Shop};
use crate::testing::Play;
use crate::{
    AmountRule, ErasureId, ErasureReceipt, PaymentError, PaymentId, PaymentResult, PaymentStatus,
    PaymentView,
};

/// Long enough for anything that does not wait to have finished.
const PAUSE: Duration = Duration::from_millis(500);

async fn forget(shop: &Shop, id: ErasureId, person: Uuid) -> PaymentResult<ErasureReceipt> {
    let mut tx = shop.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM product.person WHERE id = $1")
        .bind(person)
        .execute(&mut *tx)
        .await
        .unwrap();
    let receipt = shop.payments.forget_person(&mut tx, id, person).await?;
    tx.commit().await.unwrap();
    Ok(receipt)
}

/// Have one worker take the next job, and stop once Stripe has answered a path
/// that starts like `path`. A worker reads once to learn which payment it is
/// about, and again with a ticket. It is the second reading that stops.
async fn pause(shop: &Shop, path: &str) -> (Arc<Notify>, JoinHandle<()>) {
    let first = shop.stripe.hold(path);
    let runner = shop.runner();
    let slow = tokio::spawn(async move {
        assert!(runner.run_once().await.unwrap());
    });
    shop.stripe.until_held().await;
    let second = shop.stripe.hold(path);
    first.notify_one();
    let held = tokio::time::timeout(PAUSE * 20, shop.stripe.until_held()).await;
    held.expect("it read only once");
    (second, slow)
}

async fn loose(shop: &Shop) -> Vec<PaymentView> {
    let mut all = shop.all().await;
    all.retain(|view| view.record.is_none());
    all
}

async fn give(shop: &Shop, id: PaymentId, to: &str, person: Option<Uuid>) -> PaymentResult<()> {
    let amount = gbp(5000, AmountRule::Exact);
    shop.payments
        .match_record(id, order(to), amount, person, staff(), "their receipt")
        .await
}

/// A copy of the whole database, made and put back by Postgres itself, so that
/// keys, sequences and jobs come back as they were.
struct Backup {
    server: PgConnection,
    name: String,
}

impl Backup {
    async fn take(shop: &Shop) -> Self {
        let options = PgConnectOptions::clone(&shop.pool().connect_options());
        let server = options.database("postgres").connect().await.unwrap();
        let name = shop.db.database_name().to_owned();
        let mut backup = Self { server, name };
        let (from, to) = (backup.name.clone(), backup.copy());
        backup.cut_off().await;
        backup
            .run(format!("CREATE DATABASE {to} TEMPLATE {from}"))
            .await;
        backup
    }

    fn copy(&self) -> String {
        format!("{}_kept", self.name)
    }

    /// Everything since the backup is gone. The account counts as last caught up
    /// when it was made, a day ago.
    async fn put_back(mut self, shop: &mut Shop) {
        let (name, copy) = (self.name.clone(), self.copy());
        self.run(format!("DROP DATABASE {name} WITH (FORCE)")).await;
        self.run(format!("ALTER DATABASE {copy} RENAME TO {name}"))
            .await;
        self.server.close().await.unwrap();
        shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '1 day'")
            .await;
        let settings = restored(shop.settings());
        shop.restart_with(settings).await;
        shop.alerts.take();
    }

    /// Postgres copies only a database that nobody is using.
    async fn cut_off(&mut self) {
        sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1")
            .bind(&self.name)
            .execute(&mut self.server)
            .await
            .unwrap();
    }

    async fn run(&mut self, sql: String) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut self.server)
            .await
            .unwrap();
    }
}

/// Staff hear of an open invoice that nobody knows. The money comes later.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn money_on_something_already_unmatched_alerts_again() {
    let shop = Shop::open().await;
    shop.happen("invoice.finalized", invoice("in_1", "open", None))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.alerts.take(), ["payments.unmatched"]);
    // More news and still no money.
    shop.happen("invoice.updated", invoice("in_1", "open", None))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.alerts.take(), [""; 0]);

    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.stripe
        .put(super::objects::applied("in_1", "pi_1", "paid"));
    shop.happen("invoice.paid", invoice("in_1", "paid", None))
        .await;
    shop.run_jobs().await;
    assert_eq!(kept(&loose(&shop).await[0]), 5000);
    assert_eq!(shop.alerts.take(), ["payments.unmatched"]);
    shop.happen("invoice.updated", invoice("in_1", "paid", None))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.close().await;
}

/// The person was deleted before anyone was asked. A guest who buys the same
/// thing must not be given their payment.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_guest_is_not_given_the_payment_of_someone_deleted() {
    let shop = Shop::open().await;
    for (name, was_asked) in [("o1", false), ("o2", true)] {
        let person = shop.new_person().await;
        let mut new = expected(name, 5000);
        new.person = Some(person);
        let theirs = shop.try_expect(new).await.unwrap();
        if was_asked {
            shop.payments.may_ask(theirs).await.unwrap();
        }
        forget(&shop, ErasureId(Uuid::now_v7()), person)
            .await
            .unwrap();
        let guest = shop.try_expect(expected(name, 5000)).await;
        if was_asked {
            // Someone could still pay it.
            assert!(matches!(guest, Err(PaymentError::ExpectedDiffers)));
            continue;
        }
        let guest = guest.unwrap();
        assert_ne!(guest, theirs);
        assert_eq!(shop.view(theirs).await.status, PaymentStatus::Ended);
        shop.payments.may_ask(guest).await.unwrap();
        assert_eq!(shop.expect(name).await, guest);
    }
    shop.close().await;
}

/// Too many requests is not an answer. Nothing is believed, lost or given up.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn running_out_of_stripes_limit_loses_nothing() {
    let shop = Shop::open_long().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    let paid = paid_session("cs_1", &id, "pi_1");
    let limited = || Play::Reply(429, "{}".into());
    let paths = [
        "/v1/checkout/sessions/cs_1",
        "/v1/payment_intents/pi_1?expand[]=latest_charge",
    ];
    for path in paths {
        shop.stripe.play(path, limited());
    }
    // The endpoint takes events all the same.
    assert_eq!(shop.happen("checkout.session.completed", paid).await, 200);
    shop.sql("UPDATE payment.provider_event SET received_at = now() - interval '3 days'")
        .await;
    for _ in 0..15 {
        shop.run_later().await;
    }
    let event = &shop.events().await[0];
    assert_eq!((event.status.as_str(), event.attempts), ("received", 0));
    assert_eq!(event.reason.as_deref(), Some("stripe_unclear"));
    let look = shop.payments.find_asked(id).await;
    assert!(matches!(look, Err(PaymentError::StripeUnclear)), "{look:?}");
    assert_eq!(shop.view(id).await.status, PaymentStatus::Open);
    // One slow object does not hold up another order.
    let two = shop.checkout("o2", "cs_2").await;
    shop.pay(two, "cs_2", "pi_2").await;
    assert_eq!(shop.order("o2").await, (true, 1));

    let seen = shop.stripe.seen();
    assert!(seen.iter().any(|seen| paths.contains(&seen.as_str())));
    for path in paths {
        shop.stripe.allow(path);
    }
    shop.run_later().await;
    assert_eq!(shop.order("o1").await, (true, 1));
    shop.assert_settled().await;
    shop.close().await;
}

/// Staff lift the hold and someone is deleted while a worker is part-way
/// through reading what they paid.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lift_and_a_deletion_meet_a_paused_read() {
    let shop = Shop::open_long().await;
    let person = shop.new_person().await;
    let mut new = expected("o1", 5000);
    new.person = Some(person);
    let id = shop.try_expect(new.clone()).await.unwrap();
    // The ask was forgotten, and the event was missed.
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    let paid = with(
        paid_session("cs_1", &id, "pi_1"),
        json!({ "created": Utc::now().timestamp() }),
    );
    let late = shop.miss("checkout.session.completed", paid, 5400);
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '90 minutes'")
        .await;
    shop.look().await;
    assert!(shop.is_held().await);

    let (let_go, slow) = pause(&shop, "/v1/payment_intents/pi_1").await;
    // Stripe delivers it too, staff are in a hurry, and the person leaves.
    assert_eq!(shop.deliver(&late).await, 200);
    shop.lift().await.unwrap();
    assert!(!shop.is_held().await);
    let dearer = {
        new.amount = gbp(6000, AmountRule::Exact);
        shop.try_expect(new).await
    };
    assert!(matches!(dearer, Err(PaymentError::ExpectedDiffers)));
    forget(&shop, ErasureId(Uuid::now_v7()), person)
        .await
        .unwrap();
    assert!(matches!(
        shop.payments.may_ask(id).await,
        Err(PaymentError::PersonErased)
    ));
    let_go.notify_one();
    slow.await.unwrap();
    shop.run_later().await;
    shop.catch_up().await;

    let view = shop.view(id).await;
    assert_eq!((view.status, kept(&view)), (PaymentStatus::Paid, 5000));
    assert_eq!(view.person, None);
    assert_eq!(shop.order("o1").await, (true, 1));
    let told = shop.told().await;
    assert_eq!(told.len(), 1);
    assert!(told[0].1["person"].is_null());
    let again = shop.try_expect(expected("o1", 5000)).await;
    assert!(matches!(again, Err(PaymentError::AlreadyPaid)));
    shop.assert_settled().await;
    assert!(!shop.is_held().await);
    shop.close().await;
}

/// Two tabs at the very same moment: the first has not committed when the
/// second asks.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_second_tab_waits_for_the_first() {
    let shop = Arc::new(Shop::open().await);
    let mut first = shop.pool().begin().await.unwrap();
    let id = shop.payments.expect(&mut first, expected("o1", 5000)).await;
    let second = {
        let shop = shop.clone();
        tokio::spawn(async move { shop.try_expect(expected("o1", 5000)).await })
    };
    tokio::time::sleep(PAUSE).await;
    assert!(!second.is_finished(), "it did not wait");
    first.commit().await.unwrap();
    assert_eq!(second.await.unwrap().unwrap(), id.unwrap());
    assert_eq!(shop.all().await.len(), 1);
}

/// Someone buys while their deletion is not committed yet, and the other way
/// round.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_purchase_and_a_deletion_wait_for_each_other() {
    let shop = Arc::new(Shop::open().await);
    let buy = |name: &str, person| {
        let mut new = expected(name, 5000);
        new.person = Some(person);
        new
    };
    let person = shop.new_person().await;
    let mut leaving = shop.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM product.person")
        .execute(&mut *leaving)
        .await
        .unwrap();
    let id = ErasureId(Uuid::now_v7());
    let receipt = shop.payments.forget_person(&mut leaving, id, person).await;
    assert!(receipt.unwrap().payments.is_empty());
    let buying = {
        let (shop, new) = (shop.clone(), buy("o1", person));
        tokio::spawn(async move { shop.try_expect(new).await })
    };
    tokio::time::sleep(PAUSE).await;
    leaving.commit().await.unwrap();
    let bought = buying.await.unwrap();
    assert!(
        matches!(bought, Err(PaymentError::PersonErased)),
        "{bought:?}"
    );

    let person = shop.new_person().await;
    let mut buying = shop.pool().begin().await.unwrap();
    let bought = shop.payments.expect(&mut buying, buy("o2", person)).await;
    let leaving = {
        let shop = shop.clone();
        tokio::spawn(async move { forget(&shop, ErasureId(Uuid::now_v7()), person).await })
    };
    tokio::time::sleep(PAUSE).await;
    buying.commit().await.unwrap();
    let receipt = leaving.await.unwrap().unwrap();
    let bought = bought.unwrap();
    assert_eq!(receipt.payments, [bought]);
    assert_eq!(shop.view(bought).await.person, None);
}

/// Staff read a payment again, and the answer that its dispute was won is slow
/// to come. Meanwhile it is lost. With no event of its own, only the ticket says
/// that this answer is old.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_slow_refresh_cannot_give_disputed_money_back() {
    let shop = Arc::new(Shop::open().await);
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    shop.happen(
        "charge.dispute.closed",
        dispute("dp_1", "pi_1", 5000, "won"),
    )
    .await;
    shop.run_jobs().await;
    let let_go = shop.stripe.hold("/v1/disputes?");
    let slow = {
        let shop = shop.clone();
        tokio::spawn(async move { shop.payments.refresh(id, staff(), "they rang").await })
    };
    shop.stripe.until_held().await;
    let lost = dispute("dp_1", "pi_1", 5000, "lost");
    shop.happen("charge.dispute.updated", lost).await;
    shop.run_jobs().await;
    assert_eq!(shop.order("o1").await, (false, 1));
    let told = shop.told().await.len();
    let_go.notify_one();
    assert_eq!(kept(&slow.await.unwrap().unwrap()), 0);
    assert_eq!(shop.order("o1").await, (false, 1));
    let told = shop.told().await.split_off(told);
    assert!(told.is_empty(), "old news was told: {told:?}");
    shop.assert_settled().await;
}

/// The same news arrives while the old answer is on its way, and no other
/// worker is free. The slow read must not count it as dealt with.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn news_that_arrives_during_a_read_is_read_after_it() {
    let shop = Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    shop.happen(
        "charge.dispute.closed",
        dispute("dp_1", "pi_1", 5000, "won"),
    )
    .await;
    let (let_go, slow) = pause(&shop, "/v1/disputes?").await;
    let lost = dispute("dp_1", "pi_1", 5000, "lost");
    shop.happen("charge.dispute.updated", lost).await;
    let_go.notify_one();
    slow.await.unwrap();
    assert_eq!(kept(&shop.view(id).await), 5000);
    shop.run_jobs().await;
    assert_eq!(kept(&shop.view(id).await), 0);
    assert_eq!(shop.order("o1").await, (false, 1));
    shop.assert_settled().await;
    shop.close().await;
}

/// Staff accept what is left over and lift. The lost checkout is then paid.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_lost_checkout_that_is_paid_after_the_lift_alerts() {
    let mut shop = Shop::open_long().await;
    let backup = Backup::take(&shop).await;
    let lost = shop.checkout("o1", "cs_1").await;
    shop.stripe.put(with(
        session("cs_1", Some(&lost.to_string())),
        json!({ "created": Utc::now().timestamp() }),
    ));
    backup.put_back(&mut shop).await;
    shop.run_jobs().await;
    assert_eq!(shop.alerts.take().len(), 2);
    shop.lift().await.unwrap();
    shop.pay(lost, "cs_1", "pi_1").await;
    let found = loose(&shop).await;
    assert_eq!((found.len(), kept(&found[0])), (1, 5000));
    let alerts = shop.alerts.take();
    assert!(alerts.contains(&"payments.unmatched"), "{alerts:?}");
    shop.close().await;
}

/// The guide's restore, on a database that Postgres copied and put back, with
/// everything that was done since the backup forgotten.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_whole_database_put_back_loses_no_money_and_no_deletion() {
    let mut shop = Shop::open_long().await;
    let (leaver, stays) = (shop.new_person().await, shop.new_person().await);
    let paid_by = |name: &str, person| {
        let mut new = expected(name, 5000);
        new.person = Some(person);
        new
    };
    let old = shop.try_expect(paid_by("old", leaver)).await.unwrap();
    shop.payments.may_ask(old).await.unwrap();
    shop.stripe.put(session("cs_old", Some(&old.to_string())));
    shop.pay(old, "cs_old", "pi_old").await;
    let tab = shop.try_expect(paid_by("tab", stays)).await.unwrap();
    shop.happen(
        "payment_intent.succeeded",
        intent("pi_x", "succeeded", 5000),
    )
    .await;
    shop.run_jobs().await;
    let x = loose(&shop).await[0].id;
    let backup = Backup::take(&shop).await;

    // Asked, paid, refunded, matched and deleted: all after the backup.
    let now = json!({ "created": Utc::now().timestamp() });
    shop.payments.may_ask(tab).await.unwrap();
    shop.stripe.put(intent("pi_tab", "succeeded", 5000));
    let paid = with(paid_session("cs_tab", &tab, "pi_tab"), now.clone());
    shop.happen("checkout.session.completed", paid).await;
    let back = with(refund("re_1", "pi_old", 5000, "succeeded"), now.clone());
    shop.happen("refund.created", back).await;
    shop.run_jobs().await;
    give(&shop, x, "matched", None).await.unwrap();
    forget(&shop, ErasureId(Uuid::now_v7()), leaver)
        .await
        .unwrap();
    let new = shop.checkout("new", "cs_new").await;
    shop.stripe.put(intent("pi_new", "succeeded", 5000));
    let paid = with(paid_session("cs_new", &new, "pi_new"), now);
    shop.happen("checkout.session.completed", paid).await;
    shop.run_jobs().await;
    assert_eq!(shop.order("new").await, (true, 1));

    backup.put_back(&mut shop).await;
    assert!(shop.is_held().await);
    assert!(matches!(shop.lift().await, Err(PaymentError::CatchUpFirst)));
    shop.run_jobs().await;
    // The money is back, with nobody charged or thanked again.
    assert_eq!(shop.order("tab").await, (true, 0));
    assert_eq!(shop.order("old").await, (false, 1));
    assert!(matches!(
        shop.payments.may_ask(tab).await,
        Err(PaymentError::Held)
    ));
    // The deletion is run again, with a new ID.
    assert_eq!(shop.view(old).await.person, Some(leaver));
    let receipt = forget(&shop, ErasureId(Uuid::now_v7()), leaver).await;
    assert_eq!(receipt.unwrap().payments, [old]);
    assert_eq!(shop.view(old).await.person, None);
    let to_leaver = give(&shop, x, "matched", Some(leaver)).await;
    assert!(matches!(to_leaver, Err(PaymentError::PersonErased)));

    // The payment that has no row is left over. The match that staff made is
    // forgotten too, and only the list of unmatched payments shows it.
    let left = shop.left_over().await.payments;
    let found = loose(&shop).await;
    assert_eq!((left.len(), found.len()), (1, 2));
    assert!(!left.contains(&x) && flags(&shop.view(x).await) == ["unmatched"]);
    give(&shop, x, "matched", None).await.unwrap();
    give(&shop, left[0], "new", None).await.unwrap();
    assert!(shop.left_over().await.payments.is_empty());
    shop.lift().await.unwrap();
    for name in ["old", "tab", "matched", "new"] {
        let mut again = expected(name, 5000);
        again.person = (name == "tab").then_some(stays);
        let again = shop.try_expect(again).await;
        assert!(matches!(again, Err(PaymentError::AlreadyPaid)), "{name}");
    }
    let again = shop.payments.may_ask(tab).await;
    assert!(matches!(again, Err(PaymentError::AlreadyPaid)));

    // Nobody deleted is anywhere but in the product's own notes.
    for row in super::everything_stored(shop.pool()).await {
        assert!(
            !row.contains(&leaver.to_string()) || row.starts_with("product.told"),
            "{row}"
        );
    }
    // New rows still get in: the sequences came back with their tables.
    let after = shop.checkout("after", "cs_after").await;
    shop.pay(after, "cs_after", "pi_after").await;
    assert_eq!(shop.order("after").await, (true, 1));
    shop.assert_settled().await;
    shop.close().await;
}

type Audited = (String, Option<Uuid>, Uuid, Value);

async fn audited(shop: &Shop) -> Vec<Audited> {
    sqlx::query_as(
        "SELECT action, user_id, resource_id, details FROM product.audit_log
         WHERE action NOT LIKE 'payments.account_%' ORDER BY occurred_at, id",
    )
    .fetch_all(shop.pool())
    .await
    .unwrap()
}

/// Each thing staff can do needs a reason, and leaves one row that says who did
/// it, to what, and why. A refusal for want of a reason leaves none.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_staff_action_says_who_did_what_and_why() {
    let mut shop = Shop::open_long().await;
    let who = Uuid::now_v7();
    let by = crate::Actor::Staff(who);
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    shop.happen(
        "payment_intent.succeeded",
        intent("pi_2", "succeeded", 5000),
    )
    .await;
    shop.run_jobs().await;
    let found = loose(&shop).await[0].id;
    shop.sql(
        "UPDATE payment.provider_event SET status = 'stuck', settled_at = NULL,
             reason = 'unfinished' WHERE object_id = 'pi_2'",
    )
    .await;
    let events = shop.events().await;
    let event = events.iter().find(|event| event.status == "stuck");
    let event = event.unwrap().id;
    let settings = restored(shop.settings());
    shop.restart_with(settings).await;
    shop.catch_up().await;
    let before = audited(&shop).await.len();

    let (payments, main) = (&shop.payments, main_account());
    let amount = || gbp(5000, AmountRule::Exact);
    let new = || order("o2");
    for blank in ["", " \n"] {
        let refused = [
            payments.replay(event, by, blank).await.err(),
            payments.refresh(id, by, blank).await.err(),
            payments.tell_again(id, by, blank).await.err(),
            payments
                .match_record(found, new(), amount(), None, by, blank)
                .await
                .err(),
            payments.lift_hold(&main, by, blank).await.err(),
        ];
        for refused in refused {
            let refused = refused.unwrap();
            assert!(matches!(refused, PaymentError::ReasonMissing), "{refused}");
        }
    }
    assert_eq!(audited(&shop).await.len(), before);
    assert!(shop.is_held().await && shop.view(found).await.record.is_none());

    payments.replay(event, by, "why 1").await.unwrap();
    payments.refresh(id, by, "why 2").await.unwrap();
    payments.tell_again(id, by, "why 3").await.unwrap();
    payments
        .match_record(found, new(), amount(), None, by, "why 4")
        .await
        .unwrap();
    payments.lift_hold(&main, by, "why 5").await.unwrap();
    let rows = audited(&shop).await.split_off(before);
    let account: Uuid = sqlx::query_scalar("SELECT id FROM payment.account")
        .fetch_one(shop.pool())
        .await
        .unwrap();
    let wanted = [
        ("payments.event_replayed", event.0),
        ("payments.payment_refreshed", id.0),
        ("payments.payment_told_again", id.0),
        ("payments.payment_matched", found.0),
        ("payments.hold_lifted", account),
    ];
    assert_eq!(rows.len(), wanted.len());
    for (n, ((action, user, about, details), wanted)) in rows.iter().zip(wanted).enumerate() {
        assert_eq!((action.as_str(), *about), wanted);
        assert_eq!(*user, Some(who), "{action}");
        assert_eq!(details["reason"], format!("why {}", n + 1), "{action}");
    }

    // What changes nothing says nothing.
    payments.replay(event, by, "again").await.unwrap();
    payments.lift_hold(&main, by, "again").await.unwrap();
    let twice = payments.match_record(found, new(), amount(), None, by, "again");
    assert!(matches!(twice.await, Err(PaymentError::AlreadyMatched)));
    assert_eq!(audited(&shop).await.len(), before + wanted.len());
    shop.close().await;
}

/// Every shape and reply here is from Stripe's published description.
#[cfg(feature = "subscriptions")]
mod subscriptions_by_published_description {
    use super::super::club::{self, plan, Member};
    use super::*;
    use crate::SubscriptionStatus;

    /// Someone joined after the backup, and another was renewed. Their rows are
    /// gone, and Stripe goes on charging both.
    #[tokio::test]
    #[ignore = "requires Postgres"]
    async fn a_whole_database_put_back_still_finds_who_is_charged() {
        let mut shop = Shop::open_long().await;
        let (ann_is, eve_is) = (shop.new_person().await, shop.new_person().await);
        let ann = shop.invite("ann", Some(ann_is)).await;
        ann.joined(&shop).await;
        let backup = Backup::take(&shop).await;
        ann.pays(&shop, 1);
        shop.happen("invoice.paid", ann.bill("paid", 1)).await;
        let eve = shop.invite("eve", Some(eve_is)).await;
        eve.joined(&shop).await;
        assert_eq!(shop.plan("eve").await, (true, 1));

        backup.put_back(&mut shop).await;
        // A deletion that comes in before anything is read is refused.
        let erasure = ErasureId(Uuid::now_v7());
        let early = forget(&shop, erasure, ann_is).await;
        assert!(matches!(early, Err(PaymentError::SubscriptionLive)));
        shop.run_jobs().await;
        assert_eq!(
            shop.member(&ann).await.items[0].period_start.timestamp(),
            club::starts(1)
        );
        let early = forget(&shop, erasure, ann_is).await;
        assert!(matches!(early, Err(PaymentError::SubscriptionLive)));

        // Nothing says whose the lost one is, so this cannot be refused. It is
        // left over, and cannot be given to someone who is gone.
        forget(&shop, ErasureId(Uuid::now_v7()), eve_is)
            .await
            .unwrap();
        let left = shop.left_over().await.subscriptions;
        assert_eq!(left.len(), 1);
        let give = |person| {
            let payments = &shop.payments;
            payments.match_subscription(left[0], plan("eve"), person, staff(), "their receipt")
        };
        assert!(matches!(
            give(Some(eve_is)).await,
            Err(PaymentError::PersonErased)
        ));
        assert!(shop.is_held().await);
        shop.alerts.take();
        // Each renewal is heard of until someone cancels it.
        eve.pays(&shop, 1);
        shop.happen("invoice.paid", eve.bill("paid", 1)).await;
        shop.run_jobs().await;
        assert_eq!(shop.alerts.take(), ["payments.unmatched"]);
        shop.happen("customer.subscription.deleted", eve.plan("canceled", 1))
            .await;
        shop.run_jobs().await;
        give(None).await.unwrap();
        assert!(shop.left_over().await.subscriptions.is_empty());
        shop.lift().await.unwrap();
        assert!(!shop.plan("eve").await.0 && shop.plan("ann").await.0);
        shop.close().await;
    }

    /// They cancel and leave while a worker holds yesterday's answer that they
    /// are paid up.
    #[tokio::test]
    #[ignore = "requires Postgres"]
    async fn a_paused_read_cannot_bring_back_who_left() {
        let shop = Shop::open_long().await;
        let person = shop.new_person().await;
        let ann = shop.invite("ann", Some(person)).await;
        ann.joined(&shop).await;
        shop.send("customer.subscription.updated", ann.plan("active", 0))
            .await;
        let (let_go, slow) = pause(&shop, "/v1/subscriptions/sub_ann").await;

        shop.stripe.put(ann.plan("canceled", 0));
        let id = ann.id.unwrap();
        let view = shop
            .payments
            .refresh_subscription(id, staff(), "they are leaving")
            .await
            .unwrap();
        assert_eq!(view.status, SubscriptionStatus::Canceled);
        forget(&shop, ErasureId(Uuid::now_v7()), person)
            .await
            .unwrap();
        let told = shop.plan_told().await.len();
        let_go.notify_one();
        slow.await.unwrap();
        shop.run_later().await;
        let view = shop.member(&ann).await;
        assert_eq!(
            (view.status, view.person),
            (SubscriptionStatus::Canceled, None)
        );
        assert!(!shop.plan("ann").await.0);
        for (_, facts) in &shop.plan_told().await[told..] {
            assert!(facts["person"].is_null() && facts["status"] == "canceled");
        }
        shop.assert_settled().await;
        shop.close().await;
    }

    #[tokio::test]
    #[ignore = "requires Postgres"]
    async fn a_second_tab_waits_for_the_first_to_sign_up() {
        let shop = Arc::new(Shop::open().await);
        let mut first = shop.pool().begin().await.unwrap();
        let new = || club::expected("ann", None);
        let id = shop.payments.expect_subscription(&mut first, new()).await;
        let second = {
            let shop = shop.clone();
            tokio::spawn(async move { shop.sign_up(club::expected("ann", None)).await })
        };
        tokio::time::sleep(PAUSE).await;
        assert!(!second.is_finished(), "it did not wait");
        first.commit().await.unwrap();
        assert_eq!(second.await.unwrap().unwrap(), id.unwrap());
        assert_eq!(shop.subs().await.len(), 1);
    }

    /// The same for a renewal that fails while the answer that they are paid up
    /// is on its way.
    #[tokio::test]
    #[ignore = "requires Postgres"]
    async fn a_slow_refresh_cannot_make_an_unpaid_one_paid_up() {
        let shop = Arc::new(Shop::open().await);
        let ann = shop.join("ann").await;
        let id = ann.id.unwrap();
        let path = "/v1/subscriptions/sub_ann";
        // It reads once to learn which payments are part of it.
        let first = shop.stripe.hold(path);
        let slow = {
            let shop = shop.clone();
            tokio::spawn(async move {
                let payments = &shop.payments;
                payments
                    .refresh_subscription(id, staff(), "they rang")
                    .await
            })
        };
        shop.stripe.until_held().await;
        let let_go = shop.stripe.hold(path);
        first.notify_one();
        shop.stripe.until_held().await;
        shop.stripe.put(ann.money("requires_payment_method", 1));
        shop.stripe.put(ann.applied("open", 1));
        shop.stripe.put(ann.bill("open", 1));
        shop.happen("customer.subscription.updated", ann.plan("past_due", 1))
            .await;
        shop.run_jobs().await;
        assert!(!shop.plan("ann").await.0);
        let told = shop.plan_told().await.len();
        let_go.notify_one();
        let view = slow.await.unwrap().unwrap();
        assert_eq!(view.status, SubscriptionStatus::PastDue);
        assert_eq!(shop.plan("ann").await, (false, 1));
        assert_eq!(shop.plan_told().await.len(), told, "old news was told");
        shop.assert_settled().await;
    }

    #[tokio::test]
    #[ignore = "requires Postgres"]
    async fn every_staff_action_on_one_says_who_did_what_and_why() {
        let shop = Shop::open().await;
        let who = Uuid::now_v7();
        let by = crate::Actor::Staff(who);
        let bare = Member::stranger("ann");
        bare.pays(&shop, 0);
        shop.happen("customer.subscription.created", bare.plan("active", 0))
            .await;
        shop.run_jobs().await;
        let id = shop.subs().await[0].id;
        let payments = &shop.payments;
        let before = audited(&shop).await.len();
        for refused in [
            payments
                .match_subscription(id, plan("ann"), None, by, " ")
                .await
                .err(),
            payments.refresh_subscription(id, by, " ").await.err(),
            payments.tell_subscription_again(id, by, " ").await.err(),
        ] {
            assert!(matches!(refused, Some(PaymentError::ReasonMissing)));
        }
        assert_eq!(audited(&shop).await.len(), before);
        payments
            .match_subscription(id, plan("ann"), None, by, "why 1")
            .await
            .unwrap();
        payments
            .refresh_subscription(id, by, "why 2")
            .await
            .unwrap();
        payments
            .tell_subscription_again(id, by, "why 3")
            .await
            .unwrap();
        let rows = audited(&shop).await.split_off(before);
        let actions: Vec<_> = rows.iter().map(|(action, ..)| action.as_str()).collect();
        assert_eq!(
            actions,
            [
                "payments.subscription_matched",
                "payments.subscription_refreshed",
                "payments.subscription_told_again"
            ]
        );
        for (n, (_, user, about, details)) in rows.iter().enumerate() {
            assert_eq!((*user, *about), (Some(who), id.0));
            assert_eq!(details["reason"], format!("why {}", n + 1));
        }
        shop.close().await;
    }
}
