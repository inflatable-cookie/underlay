//! Nothing about a customer reaches a table, a log, an alert or an error.

use std::io::Write;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tracing_subscriber::fmt::MakeWriter;
use underlay_jobs::postgres::JobRepository;
use underlay_jobs::JobConfig;

use super::{
    database, everything_stored, main_account, start, Alerts, Bench, PRODUCT_TABLES, TABLES,
};
use crate::testing::{EventSigner, ScriptedStripe};
use crate::{HookError, PaymentChange, PaymentProduct, Told};

/// Every value in `events.json` that must not be kept has one of these in it.
/// Numbers are long, so a timing or an ID cannot match by chance. The last is in
/// the scripted Stripe's own account reply.
const MARKERS: [&str; 6] = [
    "leak",
    "zephyrine",
    "7700900918",
    "209318273645",
    "918273645",
    "owner@example.com",
];

fn assert_clean(what: &str, text: &str) {
    let lower = text.to_lowercase();
    for marker in MARKERS {
        if let Some(at) = lower.find(marker) {
            let from = at.saturating_sub(200);
            panic!(
                "{what} holds {marker}: …{}",
                lower.get(from..at + 40).unwrap_or(&lower)
            );
        }
    }
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

/// The same event, broken so that a careless error would quote it.
fn broken(event: &Value) -> Vec<Value> {
    let change = |key: &str, value: Value| {
        let mut event = event.clone();
        event[key] = value;
        event
    };
    vec![
        change("id", json!("zephyrine.LEAK@example.com")),
        change("type", json!("Zephyrine LEAK")),
        change("livemode", json!("Zephyrine LEAK")),
        change("livemode", json!(true)),
        change("created", json!("Zephyrine LEAK")),
        change("account", json!("acct_LEAK")),
        change("account", json!(["Zephyrine LEAK"])),
        change("data", json!("Zephyrine LEAK")),
        change(
            "data",
            json!({ "object": { "id": "zephyrine.LEAK@example.com" } }),
        ),
        change("data", json!({ "object": { "id": ["Zephyrine LEAK"] } })),
    ]
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn no_personal_or_card_data_reaches_a_table_log_alert_or_error() {
    // With one subscriber alive, tracing asks only the thread that reaches a log
    // call first, and another test's thread would switch it off for good.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::TRACE)
        .with_ansi(false)
        .with_writer(log.clone())
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);

    let db = database(&[
        PRODUCT_TABLES,
        TABLES,
        include_str!("../../../underlay-jobs/migrations/0001_create_job_tables.sql"),
        include_str!("../../../underlay-jobs/migrations/0002_add_job_notify.sql"),
        include_str!("../../../underlay-jobs/migrations/0004_add_job_dead_letters.sql"),
        include_str!("../../../underlay-jobs/migrations/0005_add_shutdown_resolution.sql"),
        include_str!("../../../underlay-jobs/migrations/0006_add_job_scheduled_task.sql"),
    ])
    .await;
    // So the job table is known to be in what is searched.
    JobRepository::new(db.pool().clone())
        .create("a_job", json!({}), &JobConfig::default())
        .await
        .unwrap();
    let stripe = ScriptedStripe::start().await;
    let alerts = Arc::new(Alerts::default());
    let settings = stripe.settings(main_account());
    let key = settings.api_key.clone();
    let payments = start(&db, &alerts, vec![settings]).await.unwrap();

    let recorded: Vec<Value> = serde_json::from_str(include_str!("events.json")).unwrap();
    let mut errors = String::new();
    let mut sent = 0;
    for event in &recorded {
        // First refused because nobody can find it, then taken.
        for known in [false, true] {
            if known {
                stripe.add_event(event.clone());
            }
            let mut bodies = vec![event.to_string().into_bytes()];
            bodies.extend(
                broken(event)
                    .iter()
                    .map(|event| event.to_string().into_bytes()),
            );
            bodies.push(event.to_string().into_bytes()[..200].to_vec());
            for body in bodies {
                let right = stripe.signer().sign(&body);
                let debugging = format!("{right},secret={},payload=LEAK", stripe.signing_secret());
                let wrong = EventSigner::new("LEAK_signing_secret").sign(&body);
                for signature in [&right, &debugging, &wrong] {
                    let result = payments.receive(&main_account(), signature, &body).await;
                    if let Err(error) = result {
                        errors += &format!("{error} {error:?}\n");
                    }
                    sent += 1;
                }
            }
        }
    }
    assert!(sent > 300, "{sent}");
    for code in [
        "signature_refused",
        "event_unreadable",
        "event_wrong_mode",
        "event_wrong_account",
        "event_not_ours",
    ] {
        assert!(errors.contains(code), "no {code} error was seen");
    }
    assert_clean("an error", &errors);
    assert_clean("an alert", &format!("{:?}", alerts.0.lock().unwrap()));

    let stored = everything_stored(db.pool()).await;
    let has = |table: &str| stored.iter().any(|row| row.starts_with(table));
    assert!(has("payment.provider_event") && has("platform.job") && has("product.audit_log"));
    assert_eq!(super::count(db.pool(), "payment.provider_event").await, 5);
    assert_clean("a table", &stored.join("\n"));

    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("provider_event"), "the log was not captured");
    assert_clean("the log", &log);
    for text in [&stored.join("\n"), &log, &errors] {
        assert!(!text.contains(&key), "the API key was printed");
        assert!(
            !text.contains(stripe.signing_secret()),
            "the signing secret was printed"
        );
    }
    db.cleanup().await.unwrap();
}

/// Breaks a rule of the product's own that is checked only at commit.
struct SamePersonTwice;

#[async_trait::async_trait]
impl PaymentProduct for SamePersonTwice {
    async fn payment_changed(
        &self,
        conn: &mut sqlx::PgConnection,
        _: &PaymentChange,
    ) -> Result<Told, HookError> {
        for _ in 0..2 {
            sqlx::query("INSERT INTO product.contacts VALUES ('zephyrine.LEAK@example.com')")
                .execute(&mut *conn)
                .await?;
        }
        Ok(Told::Done)
    }

    #[cfg(feature = "subscriptions")]
    async fn subscription_changed(
        &self,
        _: &mut sqlx::PgConnection,
        _: &crate::SubscriptionChange,
    ) -> Result<Told, HookError> {
        Ok(Told::Done)
    }

    async fn person_active(
        &self,
        _: &mut sqlx::PgConnection,
        _: uuid::Uuid,
    ) -> Result<bool, HookError> {
        Ok(true)
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_product_rule_that_fails_at_commit_is_not_quoted() {
    let mut shop = super::shop::Shop::open().await;
    let id = shop.checkout("o1", "cs_1").await;
    shop.pay(id, "cs_1", "pi_1").await;
    shop.sql(
        "CREATE TABLE product.contacts
             (email TEXT CONSTRAINT person_email UNIQUE DEFERRABLE INITIALLY DEFERRED)",
    )
    .await;
    let mut settings = shop.settings();
    settings.product = Arc::new(SamePersonTwice);
    shop.restart_with(settings).await;
    let error = shop
        .payments
        .tell_again(id, super::shop::staff(), "retry")
        .await
        .unwrap_err();
    assert_clean("an error", &format!("{error} {error:?}"));
    let crate::PaymentError::Database(database) = error else {
        panic!("expected the failed commit");
    };
    assert_eq!(database.code().as_deref(), Some("23505"));
    assert_eq!(super::count(shop.pool(), "product.contacts").await, 0);
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_database_error_never_quotes_the_row_it_refused() {
    let bench = Bench::start().await;
    let quoted = sqlx::query("SELECT ('fake_shopper_LEAK'::text)::int")
        .execute(bench.pool())
        .await
        .unwrap_err();
    assert!(quoted.to_string().contains("LEAK"));
    let error = crate::PaymentError::from(quoted);
    let printed = format!("{error} {error:?}");
    assert!(
        printed.contains("22P02") && !printed.contains("LEAK"),
        "{printed}"
    );
    let crate::PaymentError::Database(database) = error else {
        panic!("not the database's error");
    };
    assert!(database.into_source().to_string().contains("LEAK"));
    bench.db.cleanup().await.unwrap();
}
