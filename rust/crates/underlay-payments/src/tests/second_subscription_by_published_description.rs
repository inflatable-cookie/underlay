//! One ask that made two subscriptions. The second is matched to nothing, and a
//! deletion must still see it.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use uuid::Uuid;

use super::club::{expected, flags, plan, Member};
use super::objects::{refund, with};
use super::review::{pause, PAUSE};
use super::shop::{staff, Shop};
use crate::testing::Play;
use crate::{
    Asked, ErasureId, ErasureReceipt, PaymentError, PaymentResult, PersonPayments, SubscriptionId,
    SubscriptionStatus, SubscriptionView,
};

const BOTH: [&str; 2] = ["person_deleted", "unmatched"];

async fn forget(shop: &Shop, person: Uuid) -> PaymentResult<ErasureReceipt> {
    let mut tx = shop.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM product.person WHERE id = $1")
        .bind(person)
        .execute(&mut *tx)
        .await
        .unwrap();
    let id = ErasureId(Uuid::now_v7());
    let receipt = shop.payments.forget_person(&mut tx, id, person).await?;
    tx.commit().await.unwrap();
    Ok(receipt)
}

fn refused<T: std::fmt::Debug>(result: PaymentResult<T>) {
    assert!(
        matches!(result, Err(PaymentError::SubscriptionLive)),
        "{result:?}"
    );
}

async fn export(shop: &Shop, person: Uuid) -> PersonPayments {
    let mut conn = shop.pool().acquire().await.unwrap();
    let export = shop.payments.export_person(&mut conn, person).await;
    export.unwrap()
}

/// Another subscription that carries the same ID of ours.
fn second(of: &Member, name: &str) -> Member {
    Member {
        name: name.into(),
        id: of.id,
    }
}

impl Shop {
    /// Someone joins, with an account.
    async fn join_as(&self, name: &str, person: Uuid) -> Member {
        let member = self.invite(name, Some(person)).await;
        member.joined(self).await;
        member
    }

    /// Stripe has it, and says so once. Nothing is read yet.
    async fn starts(&self, member: &Member, plan: Value) {
        member.pays(self, 0);
        self.happen("customer.subscription.created", plan).await;
    }

    async fn renews(&self, member: &Member, month: i64) {
        member.pays(self, month);
        self.happen("invoice.paid", member.bill("paid", month))
            .await;
        self.run_jobs().await;
    }

    async fn cancels(&self, member: &Member, month: i64) {
        let gone = member.plan("canceled", month);
        self.happen("customer.subscription.deleted", gone).await;
        self.run_jobs().await;
    }

    /// Our row for what Stripe calls it.
    async fn made(&self, member: &Member) -> SubscriptionView {
        let mut all = self.subs().await;
        all.retain(|view| view.provider_id.as_ref() == Some(&member.sub()));
        assert_eq!(all.len(), 1, "{}", member.name);
        all.remove(0)
    }

    async fn erasure_of(&self, id: SubscriptionId) -> Option<Uuid> {
        sqlx::query_scalar("SELECT erasure_id FROM payment.subscription WHERE id = $1")
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// No row of ours names them.
    async fn assert_gone(&self, person: Uuid) {
        for row in super::everything_stored(self.pool()).await {
            let is_ours = row.starts_with("payment.");
            assert!(!is_ours || !row.contains(&person.to_string()), "{row}");
        }
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deletion_refuses_until_both_are_cancelled() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let ann = shop.join_as("ann", person).await;
    assert_eq!(shop.alerts.take(), [""; 0]);
    let twin = second(&ann, "twin");
    twin.joined(&shop).await;

    // It still belongs to no record, and gives nobody anything.
    let view = shop.made(&twin).await;
    assert_eq!((view.record.as_ref(), view.person), (None, Some(person)));
    assert_eq!(flags(&view), ["unmatched"]);
    assert_eq!(view.latest_payment.unwrap().person, Some(person));
    assert_eq!(shop.alerts.take(), ["payments.unmatched"; 2]);
    assert_eq!(shop.plan("ann").await, (true, 1));
    for (_, facts) in shop.plan_told().await {
        let is_matched = !facts["record"].is_null();
        assert_eq!(facts["person"].is_string(), is_matched);
        let lent = &facts["latest_payment"]["person"];
        assert_eq!(lent.is_string(), is_matched);
    }
    let told = shop.told().await;
    let loose: Vec<_> = (told.iter())
        .filter(|(_, facts)| facts["record"].is_null())
        .collect();
    assert_eq!(loose.len(), 1);
    assert!(loose[0].1["person"].is_null());

    let theirs = export(&shop, person).await;
    assert_eq!((theirs.subscriptions.len(), theirs.payments.len()), (2, 2));
    refused(forget(&shop, person).await);
    // The one they know of is over. The other goes on charging them.
    shop.cancels(&ann, 0).await;
    refused(forget(&shop, person).await);
    shop.renews(&twin, 1).await;
    assert_eq!(shop.alerts.take(), ["payments.unmatched"]);
    refused(forget(&shop, person).await);

    shop.cancels(&twin, 1).await;
    let receipt = forget(&shop, person).await.unwrap();
    assert_eq!(receipt.subscriptions.len(), 2);
    assert_eq!(receipt.payments.len(), 3);
    shop.assert_gone(person).await;
    // It ended before they left, so a refund says nothing of a deleted account.
    let back = refund("re_1", &twin.intent_id(1), 100, "succeeded");
    shop.happen("refund.created", back).await;
    shop.run_jobs().await;
    assert_eq!(flags(&shop.made(&twin).await), ["unmatched"]);
    assert_eq!(shop.alerts.take(), [""; 0]);
    shop.assert_gone(person).await;
    shop.close().await;
}

/// The deletion has cleared everyone's rows and not committed when the news of
/// the second one is applied.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_that_arrives_during_a_deletion_finds_them_gone() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let ann = shop.join_as("ann", person).await;
    shop.cancels(&ann, 0).await;
    let twin = second(&ann, "twin");
    shop.starts(&twin, twin.plan("active", 0)).await;
    shop.alerts.take();

    let mut leaving = shop.pool().begin().await.unwrap();
    let id = ErasureId(Uuid::now_v7());
    let receipt = shop.payments.forget_person(&mut leaving, id, person).await;
    assert_eq!(receipt.unwrap().subscriptions, [ann.id.unwrap()]);
    let runner = shop.runner();
    let reading = tokio::spawn(async move { runner.run_once().await.unwrap() });
    tokio::time::sleep(PAUSE).await;
    assert!(!reading.is_finished(), "it did not wait for the deletion");
    leaving.commit().await.unwrap();
    assert!(reading.await.unwrap());
    shop.run_jobs().await;

    let view = shop.made(&twin).await;
    assert_eq!(
        (view.person, &flags(&view)[..]),
        (None, &BOTH.map(String::from)[..])
    );
    assert_eq!(shop.erasure_of(view.id).await, Some(id.0));
    let sorted = || {
        let mut alerts = shop.alerts.take();
        alerts.sort_unstable();
        alerts
    };
    // About the subscription, and about its first payment.
    let of_both = ["payments.person_deleted", "payments.unmatched"];
    let twice = of_both.iter().flat_map(|code| [*code; 2]);
    assert_eq!(sorted(), twice.collect::<Vec<_>>());
    shop.assert_gone(person).await;

    // Every renewal says so, until staff cancel it.
    for month in 1..3 {
        shop.renews(&twin, month).await;
        assert_eq!(sorted(), of_both);
        shop.assert_gone(person).await;
    }
    // So does money for a bill that was already flagged while it was owed.
    twin.pays(&shop, 3);
    for owed in [
        twin.money("requires_payment_method", 3),
        twin.applied("open", 3),
        twin.bill("open", 3),
    ] {
        shop.stripe.put(owed);
    }
    let news = twin.bill("open", 3);
    shop.happen("invoice.finalized", news).await;
    shop.run_jobs().await;
    assert_eq!(sorted(), of_both);
    shop.renews(&twin, 3).await;
    assert_eq!(sorted(), of_both);
    // Giving it a record would only quiet the alerts.
    let give = |person| {
        let payments = &shop.payments;
        payments.match_subscription(view.id, plan("ann"), person, staff(), "they rang")
    };
    let other = shop.new_person().await;
    for whose in [None, Some(other)] {
        assert!(matches!(give(whose).await, Err(PaymentError::PersonErased)));
    }
    shop.cancels(&twin, 3).await;
    let over = shop.made(&twin).await;
    assert_eq!(flags(&over), ["unmatched"]);
    assert_eq!(
        over.latest_payment.unwrap().flags,
        [crate::Attention::Unmatched]
    );
    assert!(matches!(
        give(Some(other)).await,
        Err(PaymentError::PersonErased)
    ));
    give(None).await.unwrap();
    assert_eq!(flags(&shop.made(&twin).await), [""; 0]);
    assert!(!shop.plan("ann").await.0);
    shop.assert_gone(person).await;
    shop.close().await;
}

/// The news of the second one is applied and not committed when the deletion
/// begins, so its first look cannot see it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deletion_that_begins_during_its_arrival_refuses() {
    let shop = Arc::new(Shop::open().await);
    let person = shop.new_person().await;
    let ann = shop.join_as("ann", person).await;
    shop.cancels(&ann, 0).await;
    let twin = second(&ann, "twin");
    shop.starts(&twin, twin.plan("active", 0)).await;

    // The hook runs in the transaction that applies it.
    let before = shop.plan_told().await.len();
    shop.hook.takes_ms.store(1500, Ordering::Relaxed);
    let runner = shop.runner();
    let reading = tokio::spawn(async move { runner.run_once().await.unwrap() });
    until_hook(&shop).await;
    let leaving = {
        let shop = shop.clone();
        tokio::spawn(async move { forget(&shop, person).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        shop.plan_told().await.len(),
        before,
        "it committed too soon"
    );
    assert!(!leaving.is_finished(), "the deletion did not wait");
    assert!(reading.await.unwrap());
    refused(leaving.await.unwrap());
    assert_eq!(shop.made(&twin).await.person, Some(person));
}

/// Until the product's hook is asleep in an open transaction.
async fn until_hook(shop: &Shop) {
    let mut conn = shop.pool().acquire().await.unwrap();
    let sleeps = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
        WHERE datname = current_database() AND state = 'idle in transaction'
            AND query LIKE 'INSERT INTO product.told%')";
    for _ in 0..2000 {
        let is_asleep = sqlx::query_scalar::<_, bool>(sleeps);
        if is_asleep.fetch_one(&mut *conn).await.unwrap() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the hook was never called");
}

/// A worker holds Stripe's answer about the second one while they leave.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_read_that_is_paused_over_a_deletion_finds_them_gone() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let ann = shop.join_as("ann", person).await;
    shop.cancels(&ann, 0).await;
    let twin = second(&ann, "twin");
    shop.starts(&twin, twin.plan("active", 0)).await;
    // The last thing it asks is who pays for the first.
    let let_go = shop.stripe.hold("/v1/subscriptions/sub_ann");
    let runner = shop.runner();
    let slow = tokio::spawn(async move { runner.run_once().await.unwrap() });
    shop.stripe.until_held().await;
    forget(&shop, person).await.unwrap();
    let_go.notify_one();
    assert!(slow.await.unwrap());
    let view = shop.made(&twin).await;
    assert_eq!(
        (view.person, flags(&view)),
        (None, BOTH.map(String::from).to_vec())
    );
    shop.assert_gone(person).await;

    // The same for a renewal of one that they had, and that had ended.
    let person = shop.new_person().await;
    let bob = shop.join_as("bob", person).await;
    let other = second(&bob, "other");
    other.joined(&shop).await;
    shop.cancels(&bob, 0).await;
    shop.send("customer.subscription.updated", other.plan("active", 0))
        .await;
    let (let_go, slow) = pause(&shop, "/v1/subscriptions/sub_other").await;
    shop.stripe.put(other.plan("canceled", 0));
    let id = shop.made(&other).await.id;
    shop.payments
        .refresh_subscription(id, staff(), "they are leaving")
        .await
        .unwrap();
    forget(&shop, person).await.unwrap();
    let_go.notify_one();
    slow.await.unwrap();
    shop.run_later().await;
    let view = shop.made(&other).await;
    assert_eq!(view.status, SubscriptionStatus::Canceled);
    shop.assert_gone(person).await;
    shop.close().await;
}

/// Both want the same rows, at every distance from each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn whoever_comes_first_nobody_is_charged_unseen() {
    let shop = Arc::new(Shop::open().await);
    let (mut stopped, mut late) = (0, 0);
    for round in 0..24_u64 {
        let person = shop.new_person().await;
        let ann = shop.join_as(&format!("ann{round}x"), person).await;
        shop.cancels(&ann, 0).await;
        let twin = second(&ann, &format!("twin{round}x"));
        shop.starts(&twin, twin.plan("active", 0)).await;
        let runner = shop.runner();
        let reading = tokio::spawn(async move { while runner.run_once().await.unwrap() {} });
        tokio::time::sleep(Duration::from_millis(round * 5)).await;
        let left = forget(&shop, person).await;
        reading.await.unwrap();
        shop.run_later().await;
        let view = shop.made(&twin).await;
        match left {
            Ok(_) => {
                late += 1;
                assert_eq!(view.person, None, "round {round}");
                assert_eq!(flags(&view), BOTH, "round {round}");
                shop.assert_gone(person).await;
            }
            Err(PaymentError::SubscriptionLive) => {
                stopped += 1;
                assert_eq!(view.person, Some(person), "round {round}");
            }
            Err(error) => panic!("round {round}: {error}"),
        }
    }
    assert!(stopped > 0 && late > 0, "{stopped} stopped, {late} late");
}

/// Anyone who can write metadata at Stripe can name any row of ours.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn metadata_that_proves_nothing_names_nobody() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let ann = shop.join_as("ann", person).await;
    let named = |name: &str, id| Member {
        name: name.into(),
        id,
    };
    // Another account has a row for the same customer and subscription.
    let foreign = Uuid::now_v7();
    shop.sql(
        "INSERT INTO payment.account (id, name, provider_account_id, mode, api_key_fingerprint,
             checked_at, caught_up_to)
         SELECT gen_random_uuid(), 'old', provider_account_id, 'live', api_key_fingerprint,
             checked_at, caught_up_to FROM payment.account",
    )
    .await;
    sqlx::query(
        "INSERT INTO payment.subscription
             (id, account_id, source, status, person_id, provider_subscription_id)
         SELECT $1, id, 'found', 'canceled', $2, 'sub_ann' FROM payment.account
         WHERE name = 'old'",
    )
    .bind(foreign)
    .bind(person)
    .execute(shop.pool())
    .await
    .unwrap();
    // Asked for, and never made: Stripe has nothing to compare.
    let idle = shop.invite("idle", Some(person)).await;
    let expired = with(idle.checkout(), json!({ "status": "expired" }));
    shop.happen("checkout.session.expired", expired).await;
    shop.run_jobs().await;
    let guest = shop.join("guest").await;

    let unknown = named("unknown", Some(SubscriptionId(Uuid::now_v7())));
    let theirs = named("theirs", Some(SubscriptionId(foreign)));
    let never = second(&idle, "never");
    let of_guest = second(&guest, "of_guest");
    let stranger = second(&ann, "stranger");
    let unsaid = second(&ann, "unsaid");
    for (member, change) in [
        (&unknown, json!({})),
        (&theirs, json!({})),
        (&never, json!({})),
        (&of_guest, json!({})),
        (&stranger, json!({ "customer": "cus_other" })),
        (&unsaid, json!({ "customer": null })),
    ] {
        shop.starts(member, with(member.plan("active", 0), change))
            .await;
        shop.run_jobs().await;
        let view = shop.made(member).await;
        assert_eq!((view.record, view.person), (None, None), "{}", member.name);
        assert_eq!(view.latest_payment.unwrap().person, None);
        assert_eq!(shop.erasure_of(view.id).await, None);
    }
    // Two that say nothing of who pays are not the same customer.
    let bare = |member: &Member| with(member.plan("active", 0), json!({ "customer": null }));
    shop.stripe.put(bare(&ann));
    shop.happen("customer.subscription.updated", bare(&unsaid))
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.made(&unsaid).await.person, None);
    // Nor does Stripe having lost the first one say whose this is.
    // Nor does one in the other mode.
    let live = with(ann.plan("active", 0), json!({ "livemode": true }));
    for (name, status, body) in [("lone", 404, json!({})), ("live", 200, live)] {
        let reply = Play::Reply(status, body.to_string());
        shop.stripe.play("/v1/subscriptions/sub_ann", reply);
        let member = second(&ann, name);
        shop.starts(&member, member.plan("active", 0)).await;
        shop.run_jobs().await;
        assert_eq!(shop.made(&member).await.person, None, "{name}");
        shop.stripe.allow("/v1/subscriptions/sub_ann");
    }
    shop.assert_settled().await;

    // So nobody can stop a deletion this way, or be told that it was theirs.
    shop.sql("DELETE FROM payment.subscription WHERE provider_subscription_id = 'sub_ann' AND source = 'found'")
        .await;
    shop.cancels(&ann, 0).await;
    shop.alerts.take();
    forget(&shop, person).await.unwrap();
    stranger.pays(&shop, 1);
    let paid = with(
        stranger.plan("active", 1),
        json!({ "customer": "cus_other" }),
    );
    shop.stripe.put(paid);
    let news = stranger.bill("paid", 1);
    shop.happen("invoice.paid", news).await;
    shop.run_jobs().await;
    let view = shop.made(&stranger).await;
    assert_eq!(
        (view.person, flags(&view)),
        (None, vec!["unmatched".into()])
    );
    assert_eq!(shop.erasure_of(view.id).await, None);
    shop.close().await;
}

/// The product looks for what it asked for, and Stripe made two.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn looking_for_what_was_asked_finds_both() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let ann = shop.invite("ann", Some(person)).await;
    let twin = second(&ann, "twin");
    ann.pays(&shop, 0);
    twin.pays(&shop, 0);
    let found = shop.payments.find_asked_subscription(ann.id.unwrap()).await;
    assert_eq!(found.unwrap(), Asked::Now(SubscriptionStatus::Active));
    let all = shop.subs().await;
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|view| view.person == Some(person)));
    // One subscription for each record: the second does not count as another.
    let matched = all.iter().filter(|view| view.record.is_some());
    assert_eq!(matched.count(), 1);
    let again = shop.sign_up(expected("ann", Some(person))).await;
    assert!(matches!(again, Err(PaymentError::AlreadySubscribed)));
    for view in all {
        let name = view.provider_id.unwrap();
        let name = name.trim_start_matches("sub_");
        refused(forget(&shop, person).await);
        shop.cancels(&second(&ann, name), 0).await;
    }
    // Both are over, so the record is free, whoever's the second was.
    let back = shop.sign_up(expected("ann", None)).await.unwrap();
    assert_ne!(Some(back), ann.id);
    forget(&shop, person).await.unwrap();
    shop.close().await;
}

/// The second is read while the row it names has nothing at Stripe. By the time
/// that is applied, the first has taken the row.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_that_is_taken_during_the_read_is_asked_about_again() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let ann = shop.invite("ann", Some(person)).await;
    let twin = second(&ann, "twin");
    shop.starts(&twin, twin.plan("active", 0)).await;
    let (let_go, slow) = pause(&shop, "/v1/subscriptions/sub_twin").await;
    ann.pays(&shop, 0);
    // Stripe's list does not show the second yet.
    shop.happen("checkout.session.completed", ann.checked_out())
        .await;
    shop.run_jobs().await;
    assert_eq!(shop.member(&ann).await.provider_id, Some(ann.sub()));
    let_go.notify_one();
    slow.await.unwrap();
    shop.run_later().await;
    let all = shop.subs().await;
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|view| view.person == Some(person)));
    shop.close().await;
}

/// Staff at Stripe made a mess: one that we stored as nobody's now names a guest's
/// row, and its checkout names bob's. Bob's is made while the guest's is read.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_that_was_made_since_stripe_was_asked_is_compared_too() {
    let shop = Shop::open().await;
    let person = shop.new_person().await;
    let guest = shop.join("guest").await;
    let bob = shop.invite("bob", Some(person)).await;
    let odd = Member::stranger("odd");
    odd.joined(&shop).await;
    assert_eq!(shop.made(&odd).await.person, None);

    shop.stripe.put(second(&guest, "odd").plan("active", 0));
    let start = second(&bob, "odd").checked_out();
    shop.happen("checkout.session.completed", start).await;
    let let_go = shop.stripe.hold("/v1/subscriptions/sub_guest");
    let runner = shop.runner();
    let slow = tokio::spawn(async move { runner.run_once().await.unwrap() });
    shop.stripe.until_held().await;
    bob.pays(&shop, 0);
    let news = bob.plan("active", 0);
    shop.happen("customer.subscription.created", news).await;
    shop.run_jobs().await;
    assert_eq!(shop.member(&bob).await.provider_id, Some(bob.sub()));
    let_go.notify_one();
    assert!(slow.await.unwrap());
    // Not even one more event is needed.
    assert_eq!(shop.made(&odd).await.person, Some(person));
    refused(forget(&shop, person).await);
    shop.close().await;
}

/// Rows stored by a build that gave the second one no person.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn one_stored_with_no_person_is_put_right_by_the_sweep() {
    let mut shop = Shop::open_long().await;
    let person = shop.new_person().await;
    let ann = shop.join_as("ann", person).await;
    let twin = second(&ann, "twin");
    twin.joined(&shop).await;
    shop.renews(&twin, 1).await;
    let stranger = Member::stranger("bob");
    stranger.joined(&shop).await;
    shop.cancels(&ann, 0).await;
    for clear in [
        "UPDATE payment.subscription SET person_id = NULL WHERE record_kind IS NULL",
        "UPDATE payment.payment SET person_id = NULL WHERE record_kind IS NULL",
    ] {
        shop.sql(clear).await;
    }
    shop.alerts.take();
    let told = (shop.told().await.len(), shop.plan_told().await.len());

    // The new build starts. No news of the second one has come.
    let settings = shop.settings();
    shop.restart_with(settings).await;
    shop.sweep().await;
    let view = shop.made(&twin).await;
    assert_eq!(
        (view.person, flags(&view)),
        (Some(person), vec!["unmatched".into()])
    );
    // The month before as well, which this read had no reason to look at.
    let theirs = export(&shop, person).await;
    assert_eq!((theirs.subscriptions.len(), theirs.payments.len()), (2, 3));
    assert_eq!(shop.made(&stranger).await.person, None);
    // Nothing that the product knows of has changed.
    assert_eq!(
        (shop.told().await.len(), shop.plan_told().await.len()),
        told
    );
    assert!(!shop.alerts.take().contains(&"payments.unmatched"));
    refused(forget(&shop, person).await);

    // One that nobody can place is not asked about for ever.
    let asked = |shop: &Shop| {
        let seen = shop.stripe.seen().into_iter();
        seen.filter(|path| path == "/v1/subscriptions/sub_bob")
            .count()
    };
    let before = asked(&shop);
    shop.sweep().await;
    assert_eq!(asked(&shop), before);
    shop.close().await;
}

/// Staff say whose it is, and they know better than Stripe's metadata.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn matching_it_keeps_or_replaces_the_person() {
    let shop = Shop::open().await;
    let (person, other) = (shop.new_person().await, shop.new_person().await);
    let ann = shop.join_as("ann", person).await;
    let (kept, given) = (second(&ann, "kept"), second(&ann, "given"));
    kept.joined(&shop).await;
    given.joined(&shop).await;
    shop.renews(&given, 1).await;
    let give = |id, to: &'static str, whose| {
        let payments = &shop.payments;
        async move {
            payments
                .match_subscription(id, plan(to), whose, staff(), "they rang")
                .await
        }
    };
    let (kept_id, given_id) = (shop.made(&kept).await.id, shop.made(&given).await.id);
    // Its record has one, so nobody pays for two unawares.
    let busy = give(kept_id, "ann", None).await;
    assert!(matches!(busy, Err(PaymentError::RecordBusy)));
    give(kept_id, "kept", None).await.unwrap();
    give(given_id, "given", Some(other)).await.unwrap();
    for (member, whose) in [(&kept, person), (&given, other)] {
        let view = shop.made(member).await;
        assert_eq!((view.person, flags(&view)), (Some(whose), vec![]));
        assert_eq!(view.latest_payment.unwrap().person, Some(whose));
        assert_eq!(shop.plan(&member.name).await, (true, 1));
        // Reading it again does not take it back.
        let again = member.plan("active", i64::from(whose == other));
        shop.happen("customer.subscription.updated", again).await;
        shop.run_jobs().await;
        assert_eq!(shop.made(member).await.person, Some(whose));
    }
    let of_other = export(&shop, other).await;
    assert_eq!(
        (of_other.subscriptions.len(), of_other.payments.len()),
        (1, 2)
    );

    shop.cancels(&ann, 0).await;
    refused(forget(&shop, person).await);
    refused(forget(&shop, other).await);
    shop.cancels(&kept, 0).await;
    forget(&shop, person).await.unwrap();
    assert_eq!(shop.made(&given).await.person, Some(other));
    shop.close().await;
}

/// Staff give it to someone else while the first person's deletion waits for it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_deletion_does_not_count_one_just_given_to_another() {
    let shop = Arc::new(Shop::open().await);
    let (person, other) = (shop.new_person().await, shop.new_person().await);
    let ann = shop.join_as("ann", person).await;
    let twin = second(&ann, "twin");
    twin.joined(&shop).await;
    shop.cancels(&ann, 0).await;
    let id = shop.made(&twin).await.id;
    shop.hook.takes_ms.store(400, Ordering::Relaxed);
    let matching = {
        let shop = shop.clone();
        tokio::spawn(async move {
            let payments = &shop.payments;
            payments
                .match_subscription(id, plan("twin"), Some(other), staff(), "they rang")
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    forget(&shop, person).await.unwrap();
    matching.await.unwrap().unwrap();
    assert_eq!(shop.sub(id).await.person, Some(other));
    shop.assert_gone(person).await;
}

/// The second one, and then the deletion, came after the backup.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restored_backup_finds_the_second_before_the_deletion_runs_again() {
    for minutes in [60 * 24, 60 * 24 * 40] {
        let mut shop = Shop::open_long().await;
        let person = shop.new_person().await;
        let ann = shop.join_as("ann", person).await;
        shop.back_up().await;
        shop.cancels(&ann, 0).await;
        forget(&shop, person).await.unwrap();
        let twin = second(&ann, "twin");
        twin.joined(&shop).await;
        assert_eq!(flags(&shop.made(&twin).await), BOTH);

        shop.put_back(true, minutes).await;
        shop.run_jobs().await;
        assert_eq!(shop.member(&ann).await.status, SubscriptionStatus::Canceled);
        let view = shop.made(&twin).await;
        assert_eq!(
            (view.person, flags(&view)),
            (Some(person), vec!["unmatched".into()])
        );
        // It has a row to name, so it is not lost and not left over.
        let left = shop.left_over().await;
        assert!(left.subscriptions.is_empty() && left.events.is_empty());
        refused(forget(&shop, person).await);
        shop.cancels(&twin, 0).await;
        forget(&shop, person).await.unwrap();
        shop.lift().await.unwrap();
        shop.assert_gone(person).await;
        shop.close().await;
    }
}
