//! What catch-up finds, and what holds the account until it is read.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use super::objects::{dispute, intent, refund, session, with};
use super::shop::{expected, flags, gbp, kept, order, paid_session, restored, staff, Shop};
use super::{count, main_account};
use crate::catch_up::{CatchUpJob, SLICE};
use crate::{
    Asked, LeftOver, ObjectKind, PaymentError, PaymentId, PaymentResult, PaymentStatus,
    PaymentView, Payments, StripeObject,
};

const DAY: i64 = 86_400;

fn now() -> i64 {
    Utc::now().timestamp()
}

impl Shop {
    /// A shop that has been open for months.
    pub(super) async fn open_long() -> Self {
        let mut shop = Self::open().await;
        shop.run_for_months();
        shop.sql("UPDATE payment.account SET created_at = now() - interval '100 days'")
            .await;
        shop
    }

    /// Pretend that this process started long ago, so that its own start does
    /// not hold the account.
    pub(super) fn run_for_months(&mut self) {
        let inner = Arc::get_mut(&mut self.payments.inner).unwrap();
        inner.started -= chrono::Duration::days(90);
    }

    /// Stripe has an event that never reaches us, from this long ago.
    pub(super) fn miss(&self, kind: &str, object: Value, ago: i64) -> Vec<u8> {
        self.stripe.put(object.clone());
        let mut event: Value =
            serde_json::from_slice(&self.stripe.make_event(kind, object)).unwrap();
        event["created"] = json!(now() - ago);
        self.stripe.add_event(event)
    }

    /// They paid, and we did not hear.
    pub(super) fn miss_payment(&self, id: PaymentId, n: &str, ago: i64) -> Vec<u8> {
        let (session, pi) = (format!("cs_{n}"), format!("pi_{n}"));
        self.stripe.put(intent(&pi, "succeeded", 5000));
        let paid = with(
            paid_session(&session, &id, &pi),
            json!({ "created": now() - ago }),
        );
        self.miss("checkout.session.completed", paid, ago)
    }

    async fn account_id(&self) -> Uuid {
        let sql = "SELECT id FROM payment.account WHERE name = 'main'";
        sqlx::query_scalar(sql)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// Read every list and store what is found, but read none of it yet.
    pub(super) async fn try_look(&self) -> PaymentResult<()> {
        let account = self.account_id().await;
        let job = CatchUpJob { account, run: None };
        self.payments.run_catch_up(job, SLICE).await
    }

    pub(super) async fn look(&self) {
        self.try_look().await.unwrap();
    }

    pub(super) async fn catch_up(&self) {
        self.look().await;
        self.run_jobs().await;
    }

    pub(super) async fn is_held(&self) -> bool {
        self.payments.is_held(&main_account()).await.unwrap()
    }

    pub(super) async fn left_over(&self) -> LeftOver {
        self.payments.left_over(&main_account()).await.unwrap()
    }

    pub(super) async fn lift(&self) -> PaymentResult<()> {
        self.payments
            .lift_hold(&main_account(), staff(), "all read")
            .await
    }

    /// Keep a copy of every table, as a backup does.
    pub(super) async fn back_up(&self) {
        self.sql("DROP SCHEMA IF EXISTS backup CASCADE").await;
        self.sql("CREATE SCHEMA backup").await;
        self.for_each_table("CREATE TABLE backup.%1$s_%2$s AS TABLE %1$I.%2$I")
            .await;
    }

    /// Put the backup back, from this long ago, and start again.
    pub(super) async fn put_back(&mut self, raised: bool, minutes: i32) {
        self.for_each_table(
            "SET LOCAL session_replication_role = replica;
             DELETE FROM %1$I.%2$I;
             INSERT INTO %1$I.%2$I OVERRIDING SYSTEM VALUE SELECT * FROM backup.%1$s_%2$s",
        )
        .await;
        sqlx::query("UPDATE payment.account SET caught_up_to = now() - make_interval(mins => $1)")
            .bind(minutes)
            .execute(self.pool())
            .await
            .unwrap();
        let settings = if raised {
            restored(self.settings())
        } else {
            self.settings()
        };
        self.restart_with(settings).await;
        self.alerts.take();
    }

    async fn for_each_table(&self, sql: &str) {
        let sql = format!(
            "DO $do$ DECLARE t RECORD; BEGIN
                 FOR t IN SELECT schemaname, tablename FROM pg_tables
                     WHERE schemaname IN ('payment', 'product', 'platform')
                 LOOP EXECUTE format($sql${sql}$sql$, t.schemaname, t.tablename); END LOOP;
             END $do$"
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(self.pool())
            .await
            .unwrap();
    }

    pub(super) async fn marker(&self) -> chrono::DateTime<Utc> {
        self.left_over().await.caught_up_to
    }

    async fn restart(&mut self) {
        self.restart_with(self.settings()).await;
        self.alerts.take();
    }

    async fn found(&self) -> Vec<PaymentView> {
        let mut all = self.all().await;
        all.retain(|view| view.record.is_none());
        all
    }

    async fn is_asked_at_new_price(&self, id: &str) -> &'static str {
        self.try_expect(expected(id, 6000))
            .await
            .map_or_else(|error| error.code(), |_| "asked")
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_missed_payment_is_found_once_and_its_receipt_sent() {
    let shop = Shop::open_long().await;
    let id = shop.checkout("o1", "cs_1").await;
    let marker = shop.marker().await;
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '90 minutes'")
        .await;
    let late = shop.miss_payment(id, "1", 5400);
    assert!(!shop.is_held().await);

    // Stored and not read: a crash here must not lose the hold.
    shop.look().await;
    assert_eq!(shop.alerts.take(), ["payments.events_missed"]);
    assert!(shop.is_held().await && shop.marker().await > marker);
    assert_eq!(shop.left_over().await.events.len(), 1);
    assert_eq!(shop.view(id).await.status, PaymentStatus::Open);
    let refused = shop.try_expect(expected("o2", 5000)).await;
    assert!(matches!(refused, Err(PaymentError::Held)));

    // It lifts by itself.
    shop.run_jobs().await;
    assert!(!shop.is_held().await && shop.left_over().await.events.is_empty());
    assert_eq!(shop.order("o1").await, (true, 1));
    assert_eq!(shop.told().await.last().unwrap().0, "CatchUp");

    // Stripe delivers it in the end, and later runs find it again.
    let told = shop.told().await.len();
    assert_eq!(shop.deliver(&late).await, 200);
    shop.catch_up().await;
    assert_eq!(shop.told().await.len(), told);
    assert_eq!(shop.events().await.len(), 1);
    assert!(!shop.is_held().await);
    assert!(shop.alerts.take().is_empty());
    shop.close().await;
}

/// Lists come in pages of one, so each event is the last of some page.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn both_ends_of_the_gap_and_every_page_are_read() {
    let shop = Shop::open_long().await;
    let mut ids = Vec::new();
    for n in ["1", "2", "3"] {
        ids.push(shop.checkout(&format!("o{n}"), &format!("cs_{n}")).await);
    }
    shop.stripe.set_page(1);
    // A run begins an hour before the marker, and one was in that very second.
    let marker = now() - 5000;
    sqlx::query("UPDATE payment.account SET caught_up_to = to_timestamp($1::float8 + 0.9)")
        .bind(marker as f64)
        .execute(shop.pool())
        .await
        .unwrap();
    shop.miss_payment(ids[0], "1", now() - (marker - 3600));
    shop.miss_payment(ids[1], "2", now() - marker);
    shop.miss_payment(ids[2], "3", 0);
    shop.catch_up().await;
    for (n, id) in ids.iter().enumerate() {
        assert_eq!(shop.view(*id).await.status, PaymentStatus::Paid, "{n}");
        assert_eq!(shop.order(&format!("o{}", n + 1)).await, (true, 1));
    }
    assert!(!shop.is_held().await);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_happens_while_a_run_reads_is_applied_once() {
    let shop = Shop::open_long().await;
    let one = shop.checkout("o1", "cs_1").await;
    let two = shop.checkout("o2", "cs_2").await;
    let slow = shop.miss_payment(one, "1", 0);
    let let_go = shop.stripe.hold("/v1/events?");
    let looking = async { shop.look().await };
    let paying = async {
        shop.stripe.until_held().await;
        // One that is on the list being read, and one too late for it.
        assert_eq!(shop.deliver(&slow).await, 200);
        shop.pay(two, "cs_2", "pi_2").await;
        assert_eq!(shop.order("o1").await, (true, 1));
        assert_eq!(shop.order("o2").await, (true, 1));
        let_go.notify_one();
    };
    tokio::join!(looking, paying);
    shop.run_jobs().await;
    shop.catch_up().await;
    assert_eq!(shop.events().await.len(), 2);
    let told = shop.told().await;
    let paid = told.iter().filter(|(_, facts)| facts["status"] == "paid");
    assert_eq!(paid.count(), 2);
    assert!(!shop.is_held().await);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn runs_and_live_events_meet_on_the_same_payments() {
    let shop = Shop::open_long().await;
    let mut late = Vec::new();
    for n in 0..12 {
        let id = shop.checkout(&format!("o{n}"), &format!("cs_{n}")).await;
        late.push(shop.miss_payment(id, &n.to_string(), 0));
        let money = intent(&format!("pi_{n}"), "succeeded", 5000);
        late.push(shop.miss("payment_intent.succeeded", money, 0));
    }
    let deliver = async {
        for body in &late {
            assert_eq!(shop.deliver(body).await, 200);
        }
    };
    tokio::join!(
        deliver,
        shop.catch_up(),
        shop.catch_up(),
        shop.run_jobs(),
        shop.run_jobs()
    );
    shop.run_later().await;
    shop.sweep().await;
    for n in 0..12 {
        let paid: Vec<_> = shop.all().await;
        let view = paid
            .iter()
            .find(|view| view.record == Some(order(&format!("o{n}"))));
        let view = view.unwrap();
        assert_eq!((kept(view), view.objects.len()), (5000, 2));
        assert_eq!(shop.order(&format!("o{n}")).await.1, 1, "one receipt");
    }
    assert_eq!(shop.events().await.len(), late.len());
    shop.assert_settled().await;
    assert!(!shop.is_held().await);
    shop.close().await;
}

/// Each job reads one page here, so a crash can fall between any two.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_marker_stays_until_every_list_was_read() {
    let shop = Shop::open_long().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '90 minutes'")
        .await;
    let marker = shop.marker().await;
    shop.miss_payment(id, "1", 5400);
    let account = shop.account_id().await;
    let mut job = CatchUpJob { account, run: None };
    for _ in 0..4 {
        shop.payments
            .run_catch_up(job, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(shop.marker().await, marker);
        let next: Value = sqlx::query_scalar(
            "DELETE FROM platform.job WHERE job_type = 'payments.catch_up' RETURNING payload",
        )
        .fetch_one(shop.pool())
        .await
        .unwrap();
        job = serde_json::from_value(next).unwrap();
    }
    // The rest of that run is lost. What it stored still holds the account.
    assert!(shop.is_held().await);
    shop.sweep().await;
    assert!(shop.marker().await > marker && !shop.is_held().await);
    assert_eq!(shop.order("o1").await, (true, 1));

    // An older database is put back while a run goes on.
    shop.payments
        .run_catch_up(job, Duration::ZERO)
        .await
        .unwrap();
    let account = shop.account_id().await;
    let job = CatchUpJob { account, run: None };
    shop.payments
        .run_catch_up(job, Duration::ZERO)
        .await
        .unwrap();
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '100 minutes'")
        .await;
    let marker = shop.marker().await;
    shop.run_jobs().await;
    assert_eq!(shop.marker().await, marker);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_slow_or_failing_stripe_moves_nothing_and_blocks_no_event() {
    let shop = Shop::open_long().await;
    let id = shop.checkout("o1", "cs_1").await;
    let marker = shop.marker().await;
    // A slow run gives way after each page, and the event goes first.
    let account = shop.account_id().await;
    let job = CatchUpJob { account, run: None };
    shop.payments
        .run_catch_up(job, Duration::ZERO)
        .await
        .unwrap();
    let paid = paid_session("cs_1", &id, "pi_1");
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.happen("checkout.session.completed", paid).await;
    assert!(shop.runner().run_once().await.unwrap());
    assert_eq!(shop.order("o1").await, (true, 1));
    assert_eq!(shop.marker().await, marker);
    shop.run_jobs().await;

    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '3 hours'")
        .await;
    let marker = shop.marker().await;
    shop.stripe.set_down(true);
    for alerts in [vec!["payments.catch_up_late"], vec![]] {
        let failed = shop.try_look().await;
        assert!(matches!(failed, Err(PaymentError::StripeUnclear)));
        assert_eq!(shop.alerts.take(), alerts);
    }
    assert_eq!(shop.marker().await, marker);
    assert!(shop.is_held().await && !shop.left_over().await.is_caught_up);
    // Staff cannot lift it blindly.
    assert!(matches!(shop.lift().await, Err(PaymentError::CatchUpFirst)));
    shop.stripe.set_down(false);
    shop.catch_up().await;
    assert!(!shop.is_held().await);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_start_holds_the_account_until_a_run_finishes() {
    let mut shop = Shop::open_long().await;
    let id = shop.checkout("o1", "cs_1").await;
    let told = count(shop.pool(), "product.told").await;
    shop.restart().await;
    assert!(shop.is_held().await);
    assert!(matches!(
        shop.payments.may_ask(id).await,
        Err(PaymentError::Held)
    ));
    shop.run_jobs().await;
    assert!(!shop.is_held().await);
    assert_eq!(count(shop.pool(), "product.told").await, told);
    shop.run_for_months();

    // From then on the sweep starts one an hour, and never two at once.
    let runs = "SELECT count(*) FROM platform.job
        WHERE job_type = 'payments.catch_up' AND status = 'pending'";
    for (age, expected) in [("50 minutes", 0), ("61 minutes", 1), ("61 minutes", 1)] {
        let sql = "UPDATE payment.account SET caught_up_to = now() - $1::interval";
        sqlx::query(sql)
            .bind(age)
            .execute(shop.pool())
            .await
            .unwrap();
        shop.payments.sweep().await.unwrap();
        let waiting: i64 = sqlx::query_scalar(runs)
            .fetch_one(shop.pool())
            .await
            .unwrap();
        assert_eq!(waiting, expected, "{age}");
    }
    assert!(!shop.is_held().await);
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '121 minutes'")
        .await;
    assert!(shop.is_held().await);
    shop.close().await;
}

/// The whole of a restore, as the guide gives it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_with_the_number_raised_finds_everything_and_asks_nobody_twice() {
    for minutes in [60 * 24, 60 * 24 * 40] {
        let mut shop = Shop::open_long().await;
        let given_back = shop.checkout("refunded", "cs_r").await;
        shop.pay(given_back, "cs_r", "pi_r").await;
        let paid = shop.checkout("paid", "cs_p").await;
        let open = shop.expect("open").await;
        shop.back_up().await;

        // None of this is in the backup.
        shop.pay(paid, "cs_p", "pi_p").await;
        let back = with(
            refund("re_1", "pi_r", 5000, "succeeded"),
            json!({ "created": now() }),
        );
        shop.happen("refund.created", back).await;
        shop.stripe.put(with(
            session("cs_o", Some(&open.to_string())),
            json!({ "created": now() }),
        ));
        let lost = [Uuid::now_v7(), Uuid::now_v7()].map(PaymentId);
        shop.stripe.put(with(
            session("cs_l", Some(&lost[0].to_string())),
            json!({ "created": now() }),
        ));
        shop.miss_payment(lost[1], "m", 0);

        shop.put_back(true, minutes).await;
        shop.run_jobs().await;
        assert_eq!(kept(&shop.view(paid).await), 5000);
        assert_eq!(kept(&shop.view(given_back).await), 0);
        assert_eq!(shop.order("refunded").await, (false, 1));
        // Its receipt may have gone out before.
        assert_eq!(shop.order("paid").await, (true, 0));
        assert!(shop.told().await.iter().any(|(why, _)| why == "Restore"));

        // Both without a row are left over, and still are on the next run.
        for _ in 0..2 {
            let left = shop.left_over().await;
            assert!(left.is_caught_up && left.events.is_empty());
            assert_eq!(left.payments.len(), 2, "{minutes}");
            assert!(shop.is_held().await);
            shop.catch_up().await;
        }
        assert_eq!(shop.found().await.len(), 2);
        for view in shop.found().await {
            assert_eq!(flags(&view), ["lost_row", "unmatched"]);
        }
        assert!(matches!(
            shop.payments.may_ask(open).await,
            Err(PaymentError::Held)
        ));
        let mut tx = shop.pool().begin().await.unwrap();
        let refused = shop.payments.cancel_expected(&mut tx, open).await;
        assert!(matches!(refused, Err(PaymentError::LookFirst)));
        drop(tx);

        // Staff match the paid one, and close the open one.
        let found = shop.found().await;
        let (took, waits): (Vec<_>, Vec<_>) = found
            .iter()
            .partition(|view| view.status == PaymentStatus::Paid);
        let whose = order("matched");
        shop.payments
            .match_record(
                took[0].id,
                whose,
                gbp(5000, crate::AmountRule::Exact),
                None,
                staff(),
                "their receipt",
            )
            .await
            .unwrap();
        assert_eq!(waits[0].status, PaymentStatus::Open);
        let closed = with(
            session("cs_l", Some(&lost[0].to_string())),
            json!({ "status": "expired" }),
        );
        shop.happen("checkout.session.expired", closed).await;
        shop.run_jobs().await;
        assert!(shop.left_over().await.payments.is_empty());
        assert!(shop.is_held().await, "only staff lift it");
        shop.lift().await.unwrap();
        assert!(!shop.is_held().await);
        for (id, refusal) in [
            ("open", "payments.expected_differs"),
            ("paid", "payments.already_paid"),
            ("matched", "payments.already_paid"),
        ] {
            assert_eq!(shop.is_asked_at_new_price(id).await, refusal, "{id}");
        }
        let object = StripeObject::new(ObjectKind::CheckoutSession, "cs_o").unwrap();
        assert_eq!(shop.find_asked(open).await, Asked::Live(object));
        shop.close().await;
    }
}

/// Nobody said that this is an old database.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restore_that_nobody_announced_holds_until_it_is_read() {
    for (minutes, case) in [
        (60 * 24, "paid"),
        (10, "paid"),
        (10, "delivered just before"),
        (10, "row lost"),
        (10, "row lost and delivered just before"),
        (10, "row lost and read just before"),
        (10, "open"),
        (10, "open and lost"),
    ] {
        let mut shop = Shop::open_long().await;
        let mut id = shop.expect("o1").await;
        shop.back_up().await;
        let is_lost = case.contains("lost");
        if is_lost {
            id = PaymentId(Uuid::now_v7());
        }
        let mut event = Vec::new();
        if case.starts_with("open") {
            shop.stripe.put(with(
                session("cs_1", Some(&id.to_string())),
                json!({ "created": now() }),
            ));
        } else {
            event = shop.miss_payment(id, "1", 0);
        }
        shop.put_back(false, minutes).await;
        assert!(shop.is_held().await, "{case}: at once");
        if case.contains("just before") {
            assert_eq!(shop.deliver(&event).await, 200);
        }
        if case.contains("read") {
            // The start queued a run, and the event goes before it.
            assert!(shop.runner().run_once().await.unwrap());
            assert_eq!(shop.found().await.len(), 1);
        }
        // Between storing and reading, the marker is new and the hold is on.
        shop.look().await;
        assert!(shop.left_over().await.is_caught_up);
        assert!(shop.is_held().await, "{case}: before it is read");

        shop.run_jobs().await;
        assert_eq!(shop.is_held().await, is_lost, "{case}: once read");
        if is_lost {
            assert_eq!(shop.left_over().await.payments.len(), 1, "{case}");
            shop.lift().await.unwrap();
        } else if case == "open" {
            assert_eq!(
                shop.is_asked_at_new_price("o1").await,
                "payments.expected_differs"
            );
        } else {
            assert_eq!(shop.order("o1").await, (true, 1), "{case}");
            assert_eq!(
                shop.is_asked_at_new_price("o1").await,
                "payments.already_paid"
            );
        }
        assert!(!shop.is_held().await);

        // What staff accepted blocks neither a start nor a later hold.
        shop.restart().await;
        shop.run_jobs().await;
        assert!(!shop.is_held().await, "{case}: after another start");
        shop.run_for_months();
        let later = shop.checkout("later", "cs_9").await;
        shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '90 minutes'")
            .await;
        shop.miss_payment(later, "9", 5400);
        shop.look().await;
        assert!(shop.is_held().await);
        shop.run_jobs().await;
        assert!(!shop.is_held().await, "{case}: a later hold");
        shop.close().await;
    }
}

/// Stripe has forgotten the events, so what they were about is read instead.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn after_a_long_gap_the_objects_are_read() {
    let shop = Shop::open_long().await;
    let mut ids = Vec::new();
    for n in ["old", "won", "bounced", "waits", "new"] {
        let id = shop.checkout(n, &format!("cs_{n}")).await;
        ids.push(id);
        if n != "waits" && n != "new" {
            shop.pay(id, &format!("cs_{n}"), &format!("pi_{n}")).await;
        }
    }
    let gone = json!({ "status": "expired" });
    let lost = dispute("dp_1", "pi_won", 5000, "lost");
    shop.happen("charge.dispute.closed", lost).await;
    shop.happen(
        "refund.created",
        refund("re_1", "pi_bounced", 5000, "pending"),
    )
    .await;
    shop.run_jobs().await;
    assert_eq!(kept(&shop.view(ids[1]).await), 0);
    assert_eq!(kept(&shop.view(ids[2]).await), 0);

    // Forty days in which nothing reached us.
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '40 days'")
        .await;
    let made = json!({ "created": now() - 35 * DAY });
    shop.stripe.put(with(
        refund("re_2", "pi_old", 2000, "succeeded"),
        made.clone(),
    ));
    shop.stripe.put(dispute("dp_1", "pi_won", 5000, "won"));
    shop.stripe
        .put(refund("re_1", "pi_bounced", 5000, "failed"));
    let expired = session("cs_waits", Some(&ids[3].to_string()));
    shop.stripe.put(with(expired, gone));
    shop.stripe.put(intent("pi_new", "succeeded", 5000));
    shop.stripe.put(paid_session("cs_new", &ids[4], "pi_new"));
    let link = with(
        session("cs_link", None),
        json!({ "status": "complete",
        "payment_status": "paid", "payment_intent": "pi_link", "created": now() - 35 * DAY }),
    );
    shop.stripe
        .put(with(intent("pi_link", "succeeded", 5000), made));
    shop.stripe.put(link);

    shop.alerts.take();
    shop.look().await;
    assert_eq!(shop.alerts.take(), ["payments.long_gap"]);
    assert!(shop.is_held().await);
    shop.run_jobs().await;
    let mut kept_now = Vec::new();
    for id in &ids {
        kept_now.push(kept(&shop.view(*id).await));
    }
    assert_eq!(kept_now, [3000, 5000, 5000, 0, 5000]);
    assert_eq!(shop.view(ids[3]).await.status, PaymentStatus::Ended);
    assert_eq!(shop.found().await.len(), 1);
    assert_eq!(shop.order("new").await, (true, 1));
    assert!(!shop.is_held().await && shop.left_over().await.events.is_empty());
    shop.close().await;
}

/// What cannot be read holds the account, staff are told, and they can decide.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_cannot_be_read_holds_until_staff_accept_it() {
    let shop = Shop::open_long().await;
    shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '40 days'")
        .await;
    let broken = json!({ "id": "pi_1", "object": "payment_intent", "created": now() - 35 * DAY });
    shop.stripe.put(broken);
    shop.catch_up().await;
    shop.alerts.take();
    assert!(shop.is_held().await);
    shop.sql(
        "UPDATE payment.provider_event SET attempts = 11,
             received_at = received_at - interval '25 hours'",
    )
    .await;
    shop.sql("UPDATE payment.account SET held_since = held_since - interval '25 hours'")
        .await;
    shop.run_later().await;
    assert_eq!(shop.alerts.take(), ["payments.event_stuck"]);
    shop.catch_up().await;
    assert!(shop.is_held().await && shop.left_over().await.events.len() == 1);
    shop.lift().await.unwrap();
    shop.catch_up().await;
    assert!(!shop.is_held().await);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_is_older_than_the_account_holds_nothing() {
    let shop = Shop::open().await;
    shop.stripe.put(intent("pi_1", "succeeded", 5000));
    shop.miss(
        "payment_intent.succeeded",
        intent("pi_1", "succeeded", 5000),
        1800,
    );
    shop.look().await;
    assert!(!shop.is_held().await && shop.alerts.take().is_empty());
    shop.run_jobs().await;
    assert_eq!(shop.found().await.len(), 1);
    shop.close().await;
}

/// `attach` never ran, so only its metadata says whose the checkout is.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_checkout_that_was_never_attached_is_linked() {
    let shop = Shop::open_long().await;
    let id = shop.expect("o1").await;
    shop.payments.may_ask(id).await.unwrap();
    let made = json!({ "created": now() });
    shop.stripe
        .put(with(session("cs_1", Some(&id.to_string())), made));
    shop.look().await;
    // We remember asking, so nobody can be asked twice, and nothing is held.
    assert!(!shop.is_held().await);
    shop.run_jobs().await;
    assert_eq!(shop.view(id).await.objects.len(), 1);
    shop.close().await;
}

/// `is_held_on` answers like `is_held` in each hold state, and does it on a
/// one-connection pool whose only connection the caller already has. A second
/// acquire would wait out the pool timeout and fail.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn is_held_on_matches_is_held_in_every_hold_state() {
    let account = main_account();
    for case in ["clear", "catch_up_hold", "restore_hold"] {
        let mut shop = Shop::open_long().await;
        let id = shop.checkout("o1", "cs_1").await;
        match case {
            "clear" => shop.catch_up().await,
            "catch_up_hold" => {
                shop.sql("UPDATE payment.account SET caught_up_to = now() - interval '90 minutes'")
                    .await;
                shop.miss_payment(id, "1", 5400);
                shop.look().await;
            }
            _ => {
                shop.restart_with(restored(shop.settings())).await;
                shop.run_jobs().await;
            }
        }
        let want = case != "clear";
        assert_eq!(
            shop.payments.is_held(&account).await.unwrap(),
            want,
            "{case}"
        );

        let solo_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy_with((*shop.pool().connect_options()).clone());
        let settings = if case == "restore_hold" {
            restored(shop.settings())
        } else {
            shop.settings()
        };
        let mut solo = Payments::start(solo_pool.clone(), settings, shop.alerts.clone())
            .await
            .unwrap();
        // Same process start as the shop, so only the data decides the hold.
        Arc::get_mut(&mut solo.inner).unwrap().started = shop.payments.inner.started;
        let mut conn = solo_pool.begin().await.unwrap();
        let on_caller = solo.is_held_on(&mut conn, &account).await.unwrap();
        conn.rollback().await.unwrap();
        assert_eq!(on_caller, want, "{case}: is_held_on");
        assert_eq!(
            solo.is_held(&account).await.unwrap(),
            want,
            "{case}: is_held"
        );
        drop(solo);
        solo_pool.close().await;
        shop.close().await;
    }
}
