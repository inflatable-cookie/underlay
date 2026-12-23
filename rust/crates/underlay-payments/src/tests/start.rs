//! Every row of the start-up tables, with a scripted Stripe.

use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;

use super::{count, database, everything_stored, main_account, settings, Alerts, PRODUCT_TABLES};
use crate::testing::{Play, ScriptedStripe};
use crate::{
    retire_account, AccountMustBe, AccountName, AccountSettings, Actor, PaymentError,
    PaymentSetupError, Payments, RestoreNumber, PAYMENT_TABLES_SQL,
};
use std::sync::Arc;
use underlay_db::audit::AuditTable;
use underlay_testing::TestDatabase;
use uuid::Uuid;

const KEY: &str = "scripted_key_first_hidden";
const NEW_KEY: &str = "scripted_key_second_hidden";
const SECRET: &str = "scripted_signing_secret_first_hidden";
const NEW_SECRET: &str = "scripted_signing_secret_second_hidden";

struct Desk {
    db: TestDatabase,
    alerts: Arc<Alerts>,
}

impl Desk {
    async fn new() -> Self {
        Self {
            db: database(&[PRODUCT_TABLES, PAYMENT_TABLES_SQL]).await,
            alerts: Arc::default(),
        }
    }

    fn pool(&self) -> &PgPool {
        self.db.pool()
    }

    async fn start(&self, accounts: Vec<AccountSettings>) -> Result<Payments, PaymentSetupError> {
        let result = super::start(&self.db, &self.alerts, accounts).await;
        if let Err(error) = &result {
            let printed = format!("{error} {error:?}");
            assert!(!printed.contains("hidden"), "{printed}");
            assert!(printed.starts_with(error.code()), "{printed}");
        }
        result
    }

    /// Start-up fails with this code, stores nothing and alerts nobody.
    async fn fails(&self, accounts: Vec<AccountSettings>, code: &str, case: &str) {
        let before = everything_stored(self.pool()).await;
        let error = self.start(accounts).await.expect_err(case);
        assert_eq!(error.code(), code, "{case}");
        assert_eq!(everything_stored(self.pool()).await, before, "{case}");
        assert_eq!(self.alerts.take(), Vec::<&str>::new(), "{case}");
    }

    async fn audited(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT action || ' ' || details::text FROM product.audit_log
             ORDER BY occurred_at, action",
        )
        .fetch_all(self.pool())
        .await
        .unwrap()
    }
}

/// A Stripe that knows both keys, and quick to give up on.
async fn stripe() -> ScriptedStripe {
    let stripe = ScriptedStripe::start().await;
    stripe.add_key(KEY);
    stripe.add_key(NEW_KEY);
    stripe
}

fn account(stripe: &ScriptedStripe, must_be: AccountMustBe, key: &str) -> AccountSettings {
    let mut account = stripe.settings_with(main_account(), must_be, key, &[SECRET]);
    account.call_time = Duration::from_millis(400);
    account
}

use AccountMustBe::{Live, Test};

/// Every way Stripe can give no clear answer to one read.
fn unclear(path: &str) -> Vec<(&'static str, Play)> {
    let reply = |status, body: serde_json::Value| Play::Reply(status, body.to_string());
    let mut plays = vec![
        ("an error", reply(500, json!({}))),
        ("too many requests", reply(429, json!({}))),
        ("a bad request", reply(400, json!({}))),
        ("nothing there", reply(404, json!({}))),
        ("a redirect", reply(302, json!({}))),
        ("silence", Play::Silence),
        ("a dropped connection", Play::Cut),
        ("not JSON", Play::Reply(200, "<html>".into())),
        ("an empty reply", Play::Reply(200, String::new())),
        (
            "something else",
            reply(200, json!({ "object": "charge", "id": "ch_1" })),
        ),
        (
            "a huge reply",
            Play::Reply(200, " ".repeat(2 * 1024 * 1024)),
        ),
    ];
    if path == "/v1/balance" {
        plays.extend([
            ("no livemode", reply(200, json!({ "object": "balance" }))),
            (
                "a null livemode",
                reply(200, json!({ "object": "balance", "livemode": null })),
            ),
            (
                "a worded livemode",
                reply(200, json!({ "object": "balance", "livemode": "no" })),
            ),
        ]);
    } else {
        plays.extend([
            ("no ID", reply(200, json!({ "object": "account" }))),
            (
                "an odd ID",
                reply(200, json!({ "object": "account", "id": "a@example.com" })),
            ),
        ]);
    }
    plays
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_missing_key_or_secret_fails_before_stripe_is_asked() {
    let desk = Desk::new().await;
    let stripe = stripe().await;
    for (key, secrets) in [
        ("", vec![SECRET]),
        ("  ", vec![SECRET]),
        (KEY, vec![]),
        (KEY, vec![""]),
    ] {
        let account = stripe.settings_with(main_account(), Test, key, &secrets);
        desk.fails(vec![account], "payments.secret_missing", key)
            .await;
    }
    let with = |name: &str, secrets: &[&str]| {
        stripe.settings_with(AccountName::new(name).unwrap(), Test, KEY, secrets)
    };
    for (case, accounts, code) in [
        (
            "one secret for two accounts",
            vec![with("main", &[SECRET]), with("other", &[SECRET])],
            "payments.secret_shared",
        ),
        (
            "one secret twice",
            vec![with("main", &[SECRET, SECRET])],
            "payments.secret_shared",
        ),
        (
            "a placeholder",
            vec![with("main", &["changeme"])],
            "payments.settings_invalid",
        ),
        (
            "an account twice",
            vec![with("main", &[SECRET]), with("main", &[NEW_SECRET])],
            "payments.settings_invalid",
        ),
        (
            "a key that cannot be sent",
            vec![stripe.settings_with(main_account(), Test, "hidden\nkey", &[SECRET])],
            "payments.settings_invalid",
        ),
    ] {
        desk.fails(accounts, code, case).await;
    }
    for kind in ["invoice.paid", "Payout Paid", ""] {
        let mut settings = settings(vec![with("main", &[SECRET])]);
        settings.product_kinds.push(kind.into());
        let error = Payments::start(desk.pool().clone(), settings, desk.alerts.clone())
            .await
            .unwrap_err();
        assert_eq!(error.code(), "payments.settings_invalid", "{kind}");
    }
    assert_eq!(stripe.seen(), Vec::<String>::new());

    sqlx::raw_sql("DROP TABLE payment.dispute")
        .execute(desk.pool())
        .await
        .unwrap();
    let error = desk
        .start(vec![account(&stripe, Test, KEY)])
        .await
        .unwrap_err();
    assert_eq!(error.code(), "payments.schema");
    desk.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_first_start_stores_what_stripe_says_and_a_second_changes_nothing() {
    let desk = Desk::new().await;
    let stripe = stripe().await;
    let payments = desk.start(vec![account(&stripe, Test, KEY)]).await.unwrap();
    assert!(payments.is_confirmed(&main_account()).unwrap());
    assert_eq!(desk.alerts.take(), ["payments.secret_unproved"]);
    let mut seen = stripe.seen();
    seen.sort();
    assert_eq!(seen, ["/v1/account", "/v1/balance"]);
    type Row = (String, String, Vec<u8>, i32, bool, bool, i64);
    let row: Row = sqlx::query_as(
        "SELECT provider_account_id, mode, api_key_fingerprint, restore_number,
                held_since IS NULL, caught_up_to = created_at, cardinality(proved_secrets)::bigint
         FROM payment.account",
    )
    .fetch_one(desk.pool())
    .await
    .unwrap();
    let fingerprint = underlay_core::secret::fingerprint(KEY.as_bytes()).to_vec();
    assert_eq!(
        row,
        (
            stripe.account_id(),
            "test".into(),
            fingerprint,
            0,
            true,
            true,
            0
        )
    );

    desk.start(vec![account(&stripe, Test, KEY)]).await.unwrap();
    assert_eq!(count(desk.pool(), "payment.account").await, 1);
    // Still unproved, but said once.
    assert_eq!(desk.alerts.take(), Vec::<&str>::new());
    assert_eq!(desk.audited().await.len(), 1);

    let printed = format!("{payments:?}");
    assert!(printed.contains("main") && !printed.contains("hidden"));
    desk.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_key_for_another_account_or_mode_fails() {
    let desk = Desk::new().await;
    let (stripe, other) = (stripe().await, stripe().await);
    desk.start(vec![account(&stripe, Test, KEY)]).await.unwrap();
    desk.alerts.take();
    let wrong = "payments.wrong_account";
    desk.fails(vec![account(&other, Test, KEY)], wrong, "another account")
        .await;
    // A failure wins over a read that did not answer.
    other.play("/v1/balance", Play::Reply(500, String::new()));
    desk.fails(vec![account(&other, Test, KEY)], wrong, "and no balance")
        .await;

    // The same account's live key, which gives the same account ID.
    stripe.go_live();
    for must_be in [Test, Live] {
        desk.fails(vec![account(&stripe, must_be, KEY)], wrong, "the live key")
            .await;
    }
    stripe.play("/v1/account", Play::Cut);
    desk.fails(vec![account(&stripe, Test, KEY)], wrong, "and no account")
        .await;
    desk.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_live_account_guard_works_both_ways() {
    let desk = Desk::new().await;
    let stripe = stripe().await;
    desk.fails(
        vec![account(&stripe, Live, KEY)],
        "payments.account_test",
        "new",
    )
    .await;
    stripe.go_live();
    desk.fails(
        vec![account(&stripe, Test, KEY)],
        "payments.account_live",
        "new",
    )
    .await;
    stripe.play("/v1/account", Play::Cut);
    desk.fails(
        vec![account(&stripe, Test, KEY)],
        "payments.account_live",
        "half down",
    )
    .await;

    // What is stored is known, even with Stripe down.
    let stripe = self::stripe().await;
    desk.start(vec![account(&stripe, Test, KEY)]).await.unwrap();
    desk.alerts.take();
    desk.fails(
        vec![account(&stripe, Live, KEY)],
        "payments.account_test",
        "stored",
    )
    .await;
    stripe.set_down(true);
    desk.fails(
        vec![account(&stripe, Live, KEY)],
        "payments.account_test",
        "down",
    )
    .await;
    desk.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_stored_account_must_be_retired_on_purpose_before_settings_drop_it() {
    let desk = Desk::new().await;
    let stripe = stripe().await;
    let audit = AuditTable::parse("product.audit_log").unwrap();
    let main = main_account();
    let staff = Actor::Staff(Uuid::from_u128(7));
    desk.start(vec![account(&stripe, Test, KEY)]).await.unwrap();
    desk.alerts.take();
    desk.fails(vec![], "payments.account_missing", "dropped")
        .await;

    // The same Stripe account cannot come back under a new name.
    let renamed = stripe.settings_with(AccountName::new("renamed").unwrap(), Test, KEY, &[SECRET]);
    let both = vec![
        account(&stripe, Test, KEY),
        stripe.settings_with(
            AccountName::new("renamed").unwrap(),
            Test,
            KEY,
            &[NEW_SECRET],
        ),
    ];
    desk.fails(vec![renamed.clone()], "payments.account_missing", "renamed")
        .await;
    desk.fails(both, "payments.account_shared", "two names")
        .await;

    let refused = retire_account(desk.pool(), &audit, &main, staff, " ").await;
    assert!(matches!(refused, Err(PaymentError::ReasonMissing)));
    let unknown = AccountName::new("unknown").unwrap();
    let refused = retire_account(desk.pool(), &audit, &unknown, staff, "closed").await;
    assert!(matches!(refused, Err(PaymentError::AccountUnknown)));
    sqlx::raw_sql(
        "INSERT INTO payment.payment (id, account_id, source, status)
         SELECT gen_random_uuid(), id, 'found', 'processing' FROM payment.account",
    )
    .execute(desk.pool())
    .await
    .unwrap();
    let refused = retire_account(desk.pool(), &audit, &main, staff, "closed").await;
    assert!(matches!(refused, Err(PaymentError::AccountInUse)));
    sqlx::raw_sql("UPDATE payment.payment SET status = 'ended'")
        .execute(desk.pool())
        .await
        .unwrap();

    for _ in 0..2 {
        retire_account(desk.pool(), &audit, &main, staff, "closed")
            .await
            .unwrap();
    }
    let audited = desk.audited().await;
    assert_eq!(audited.len(), 2, "{audited:?}");
    assert!(audited[1].contains("account_retired") && audited[1].contains("closed"));
    desk.start(vec![]).await.unwrap();
    assert_eq!(desk.alerts.take(), Vec::<&str>::new());
    desk.fails(vec![renamed], "payments.account_shared", "renamed after")
        .await;
    // Settings that still use it start, and say so.
    desk.start(vec![account(&stripe, Test, KEY)]).await.unwrap();
    assert_eq!(desk.alerts.take(), ["payments.account_retired"]);
    desk.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_account_closed_at_stripe_is_retired_with_its_live_payments() {
    let desk = Desk::new().await;
    let stripe = stripe().await;
    desk.start(vec![account(&stripe, Test, KEY)]).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO payment.payment (id, account_id, source, status)
         SELECT gen_random_uuid(), id, 'found', 'processing' FROM payment.account",
    )
    .execute(desk.pool())
    .await
    .unwrap();
    let (main, audit) = (
        main_account(),
        AuditTable::parse("product.audit_log").unwrap(),
    );
    let retire = |reason: &'static str| {
        crate::retire_closed_account(desk.pool(), &audit, &main, Actor::System, reason)
    };
    assert!(matches!(
        retire(" ").await,
        Err(PaymentError::ReasonMissing)
    ));
    retire("closed at Stripe").await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM payment.payment")
        .fetch_one(desk.pool())
        .await
        .unwrap();
    assert_eq!(status, "ended");
    desk.start(vec![]).await.unwrap();
    desk.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_new_key_or_secret_for_the_same_account_starts_audited_and_alerted() {
    // Named by its fingerprint, and only the new one.
    let said = |secret: &str| {
        let secret = underlay_core::secret::fingerprint(secret.as_bytes());
        let secret: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("payments.secret_unproved {{\"account\": \"main\", \"secrets\": [\"{secret}\"]}}")
    };
    let desk = Desk::new().await;
    let stripe = stripe().await;
    desk.start(vec![account(&stripe, Test, KEY)]).await.unwrap();
    desk.alerts.take();
    let changed = stripe.settings_with(main_account(), Test, NEW_KEY, &[SECRET, NEW_SECRET]);
    let payments = desk.start(vec![changed]).await.unwrap();
    assert!(payments.is_confirmed(&main_account()).unwrap());
    assert_eq!(
        desk.alerts.take(),
        ["payments.key_changed", "payments.secret_unproved"]
    );
    let stored: Vec<u8> = sqlx::query_scalar("SELECT api_key_fingerprint FROM payment.account")
        .fetch_one(desk.pool())
        .await
        .unwrap();
    assert_eq!(
        stored,
        underlay_core::secret::fingerprint(NEW_KEY.as_bytes())
    );
    assert_eq!(
        desk.audited().await,
        [
            said(SECRET),
            "payments.key_changed {\"account\": \"main\"}".to_owned(),
            said(NEW_SECRET),
        ]
    );
    desk.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_key_stripe_rejects_or_that_may_not_make_either_read_fails() {
    let desk = Desk::new().await;
    let stripe = stripe().await;
    stripe.go_live();
    let unchecked = "payments.account_unchecked";
    let unknown_key = account(&stripe, Live, "scripted_key_unknown_hidden");
    desk.fails(vec![unknown_key], unchecked, "rejected").await;
    desk.start(vec![account(&stripe, Live, KEY)]).await.unwrap();
    desk.alerts.take();
    // Even the last confirmed key fails: this is an answer, not an outage.
    for path in ["/v1/account", "/v1/balance"] {
        for status in [401, 403] {
            let stripe = self::stripe().await;
            stripe.go_live();
            stripe.play("/v1/account", confirmed_account(&desk).await);
            stripe.play(path, Play::Reply(status, "{}".into()));
            let case = format!("{path} {status}");
            desk.fails(vec![account(&stripe, Live, KEY)], unchecked, &case)
                .await;
            // And with no answer to the other read.
            let other = ["/v1/account", "/v1/balance"]
                .into_iter()
                .find(|other| *other != path)
                .unwrap();
            stripe.play(other, Play::Cut);
            desk.fails(vec![account(&stripe, Live, KEY)], unchecked, &case)
                .await;
        }
    }
    desk.db.cleanup().await.unwrap();
}

/// The stored account's own ID, from another scripted Stripe.
async fn confirmed_account(desk: &Desk) -> Play {
    let id: String = sqlx::query_scalar("SELECT provider_account_id FROM payment.account")
        .fetch_one(desk.pool())
        .await
        .unwrap();
    Play::Reply(200, json!({ "object": "account", "id": id }).to_string())
}

/// The second start-up table, for every kind of unclear answer to either read.
async fn no_clear_answer(path: &'static str) {
    let unchecked = "payments.account_unchecked";
    // A test account fails, whatever Stripe confirmed before.
    let test = Desk::new().await;
    let live = Desk::new().await;
    let (test_stripe, live_stripe) = (stripe().await, stripe().await);
    live_stripe.go_live();
    for (case, play) in unclear(path) {
        test_stripe.play(path, play.clone());
        live_stripe.play(path, play);
        let case = format!("{path}: {case}, never confirmed");
        test.fails(vec![account(&test_stripe, Test, KEY)], unchecked, &case)
            .await;
        live.fails(vec![account(&live_stripe, Live, KEY)], unchecked, &case)
            .await;
    }

    // The same again once each key has been confirmed.
    let (test_stripe, live_stripe) = (stripe().await, stripe().await);
    live_stripe.go_live();
    test.start(vec![account(&test_stripe, Test, KEY)])
        .await
        .unwrap();
    live.start(vec![account(&live_stripe, Live, KEY)])
        .await
        .unwrap();
    test.alerts.take();
    live.alerts.take();
    for (case, play) in unclear(path) {
        test_stripe.play(path, play.clone());
        live_stripe.play(path, play);
        let case = format!("{path}: {case}, confirmed");
        test.fails(vec![account(&test_stripe, Test, KEY)], unchecked, &case)
            .await;
        // Swapped while Stripe is down.
        live.fails(vec![account(&live_stripe, Live, NEW_KEY)], unchecked, &case)
            .await;
        let payments = live
            .start(vec![account(&live_stripe, Live, KEY)])
            .await
            .expect(&case);
        assert!(!payments.is_confirmed(&main_account()).unwrap(), "{case}");
        assert_eq!(live.alerts.take(), ["payments.key_unconfirmed"], "{case}");
    }
    test.db.cleanup().await.unwrap();
    live.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn no_clear_answer_about_the_account_starts_only_a_confirmed_live_key() {
    no_clear_answer("/v1/account").await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn no_clear_answer_about_the_mode_starts_only_a_confirmed_live_key() {
    no_clear_answer("/v1/balance").await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn processes_starting_together_make_one_account_each() {
    let desk = Desk::new().await;
    let (first, second) = (stripe().await, stripe().await);
    let both = || {
        let other = AccountName::new("other").unwrap();
        vec![
            second.settings_with(other, Test, KEY, &[NEW_SECRET]),
            account(&first, Test, KEY),
        ]
    };
    let (a, b, c, d) = tokio::join!(
        desk.start(both()),
        desk.start(both()),
        desk.start(both()),
        desk.start(both()),
    );
    for started in [a, b, c, d] {
        started.unwrap();
    }
    assert_eq!(count(desk.pool(), "payment.account").await, 2);
    desk.db.cleanup().await.unwrap();
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_account_made_after_a_restore_looks_back_and_is_not_released() {
    let desk = Desk::new().await;
    let stripe = stripe().await;
    let mut settings = settings(vec![account(&stripe, Test, KEY)]);
    settings.restore_number = RestoreNumber::new(2).unwrap();
    Payments::start(desk.pool().clone(), settings, desk.alerts.clone())
        .await
        .unwrap();
    assert_eq!(
        desk.alerts.take(),
        ["payments.made_after_restore", "payments.secret_unproved"]
    );
    let (days, released): (i32, i32) = sqlx::query_as(
        "SELECT extract(day FROM created_at - caught_up_to)::int, restore_number
         FROM payment.account",
    )
    .fetch_one(desk.pool())
    .await
    .unwrap();
    assert_eq!(days, 29);
    assert!(!RestoreNumber::new(2).unwrap().is_released(released));
    desk.db.cleanup().await.unwrap();
}
