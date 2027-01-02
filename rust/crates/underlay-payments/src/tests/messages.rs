//! Payments and contract 061's messages in one transaction, many at once.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use sqlx::{PgConnection, PgPool};
use underlay_delivery::{
    Channel, Check, Delivery, DeliveryError, DeliveryProduct, DeliveryResult, HashKey, HashKeys,
    KeyUse, MessageLinks, MessageRef, Purpose, PurposeList, PurposeShape, Recipient, RestoreNumber,
    SendSettings, ServiceMessage, Subject, Template, DELIVERY_LIFT_SQL, DELIVERY_LIST_SQL,
    DELIVERY_RETENTION_SQL, DELIVERY_SOURCE_SQL, DELIVERY_TABLES_SQL, DELIVERY_TOTALS_SQL,
};
use underlay_email::{
    AccountCheck, EmailAddress, EmailContent, MailStream, MailStreams, NoopAdapter,
};
use underlay_jobs::ShutdownController;
use uuid::Uuid;

use super::objects::{intent, refund};
use super::shop::{expected, kept, paid_session, Shop};
use crate::{ErasureId, ObjectKind, PaymentError, PaymentId};

/// The product's messages, queued and never sent.
pub(super) struct Post(Delivery);

struct Mail;

#[async_trait]
impl DeliveryProduct for Mail {
    fn purposes(&self) -> PurposeList {
        let service = PurposeShape::service(&[Channel::Email]);
        PurposeList::new(1, vec![Purpose::new("order_changed", service)])
    }

    fn has_template(&self, _: &Template) -> bool {
        true
    }

    async fn render(&self, _: &MessageRef, _: &MessageLinks<'_>) -> DeliveryResult<EmailContent> {
        EmailContent::new("Your order", "It changed").map_err(DeliveryError::product)
    }

    async fn check(&self, _: &mut PgConnection, message: &MessageRef) -> DeliveryResult<Check> {
        let to = message.address.clone();
        Ok(to.map_or(Check::skip("no_address"), Check::send))
    }
}

fn address(person: Uuid) -> EmailAddress {
    EmailAddress::new(format!("{person}@acme.example")).unwrap()
}

impl Post {
    async fn open(pool: &PgPool) -> Self {
        for sql in [
            DELIVERY_TABLES_SQL,
            DELIVERY_LIST_SQL,
            DELIVERY_LIFT_SQL,
            DELIVERY_RETENTION_SQL,
            DELIVERY_TOTALS_SQL,
            DELIVERY_SOURCE_SQL,
        ] {
            sqlx::raw_sql(sql).execute(pool).await.unwrap();
        }
        // Which call of the hook each message came from, if any.
        sqlx::raw_sql("CREATE TABLE product.sent (message UUID PRIMARY KEY, told BIGINT UNIQUE)")
            .execute(pool)
            .await
            .unwrap();
        let keys = [
            ("address-1", KeyUse::Address, b'a'),
            ("dedupe-1", KeyUse::Dedupe, b'd'),
            ("event-1", KeyUse::Event, b'e'),
        ];
        let keys =
            keys.map(|(id, key_use, letter)| HashKey::new(id, key_use, vec![letter; 32]).unwrap());
        let from = EmailAddress::new("mail@acme.example").unwrap();
        let stream = MailStream::new(Arc::new(NoopAdapter), from, AccountCheck::NotChecked);
        let mail = MailStreams::start(stream, None).await.unwrap();
        let keys = HashKeys::new(keys.to_vec()).unwrap();
        let settings = SendSettings {
            restore: RestoreNumber::default(),
            history_days: 30,
            unsubscribe: None,
            clicks: None,
            shutdown: ShutdownController::new().receiver(),
            delete_guard: None,
        };
        let delivery = Delivery::start(pool.clone(), keys, mail.streams, Arc::new(Mail), settings);
        Self(delivery.await.unwrap())
    }

    /// Queue one message for each person who has not been deleted.
    pub(super) async fn queue(
        &self,
        conn: &mut PgConnection,
        people: &[Uuid],
        told: Option<i64>,
    ) -> DeliveryResult<()> {
        let who: Vec<_> = (people.iter())
            .map(|person| Recipient::person(*person, Some(address(*person))))
            .collect();
        self.0.lock_recipients(conn, &who).await?;
        for person in people {
            let message = ServiceMessage::new(
                Uuid::now_v7().to_string(),
                "order_changed",
                Recipient::person(*person, Some(address(*person))),
                Utc::now(),
                Template::new("order_changed", "1", serde_json::json!({})),
            );
            let queued = match self.0.queue(conn, &message).await {
                Err(DeliveryError::PersonErased) => continue,
                queued => queued?,
            };
            sqlx::query("INSERT INTO product.sent VALUES ($1, $2)")
                .bind(queued.id)
                .bind(told)
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }
}

/// Why a product's transaction was undone.
#[derive(Debug)]
enum Undone {
    Payment(PaymentError),
    Message(DeliveryError),
}

impl Undone {
    /// It waited too long for a lock, so the whole of it is run again.
    fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Payment(PaymentError::Busy) | Self::Message(DeliveryError::Busy)
        )
    }
}

impl From<PaymentError> for Undone {
    fn from(error: PaymentError) -> Self {
        Self::Payment(error)
    }
}

impl From<DeliveryError> for Undone {
    fn from(error: DeliveryError) -> Self {
        Self::Message(error)
    }
}

macro_rules! until_done {
    ($run:expr) => {
        loop {
            match $run.await {
                Err(undone) if undone.is_busy() => {}
                result => break result,
            }
        }
    };
}

/// Delete someone, with payments before messages.
async fn delete(shop: &Shop, person: Uuid) -> Result<(), Undone> {
    let post = &shop.hook.post.get().unwrap().0;
    let mut tx = shop.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM product.person WHERE id = $1")
        .bind(person)
        .execute(&mut *tx)
        .await
        .unwrap();
    let erasure = ErasureId(Uuid::now_v7());
    let payments = &shop.payments;
    payments.forget_person(&mut tx, erasure, person).await?;
    // Another ID, because 061 keeps this one beside the person for a while.
    let subject = Subject::person(person).with_address(address(person));
    let receipts = post
        .forget_person(&mut tx, Uuid::now_v7(), &subject, None)
        .await?;
    assert_eq!(receipts.len(), 7);
    tx.commit().await.unwrap();
    Ok(())
}

/// Look at several payments and tell their owners something, in one transaction.
async fn tell(shop: &Shop, ids: &[PaymentId], people: &[Uuid]) -> Result<(), Undone> {
    let mut tx = shop.pool().begin().await.unwrap();
    shop.payments.lock_payments(&mut tx, ids).await?;
    let post = shop.hook.post.get().unwrap();
    post.queue(&mut tx, people, None).await?;
    tx.commit().await.unwrap();
    Ok(())
}

/// Start an order and tell them so, in one transaction.
async fn order(shop: &Shop, person: Uuid, name: &str) -> Result<(), Undone> {
    let mut new = expected(name, 100);
    new.person = Some(person);
    let mut tx = shop.pool().begin().await.unwrap();
    shop.payments.expect(&mut tx, new).await?;
    let post = shop.hook.post.get().unwrap();
    post.queue(&mut tx, &[person], None).await?;
    tx.commit().await.unwrap();
    Ok(())
}

/// One of a person's orders. Its Stripe IDs are made from this.
fn named(person: Uuid, number: usize) -> String {
    format!("{}_{number}", person.simple())
}

/// Two orders of one person's, paid.
async fn buys_two(shop: &Shop, person: Uuid) -> Vec<PaymentId> {
    let mut ids = Vec::new();
    for number in 0..2 {
        let name = named(person, number);
        let mut new = expected(&name, 5000);
        new.person = Some(person);
        let id = shop.try_expect(new).await.unwrap();
        shop.payments.may_ask(id).await.unwrap();
        let (cs, pi) = (format!("cs_{name}"), format!("pi_{name}"));
        shop.stripe.put(intent(&pi, "succeeded", 5000));
        shop.stripe.put(paid_session(&cs, &id, &pi));
        shop.attach(id, ObjectKind::CheckoutSession, &cs)
            .await
            .unwrap();
        ids.push(id);
    }
    ids
}

/// The hook queues a message while product flows, a deletion and other jobs
/// want the same payments and people.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn hooks_that_queue_messages_and_deletions_never_lock_each_other_out() {
    let shop = Arc::new(Shop::open().await);
    let post = Post::open(shop.pool()).await;
    assert!(shop.hook.post.set(post).is_ok());
    let mut stays = Vec::new();
    for round in 0..12_u64 {
        let (leaving, staying) = (shop.new_person().await, shop.new_person().await);
        let people = [leaving, staying];
        let mut ids = buys_two(&shop, leaving).await;
        ids.extend(buys_two(&shop, staying).await);
        let is_over = Arc::new(AtomicBool::new(false));

        let mut workers = Vec::new();
        for _ in 0..3 {
            let (shop, is_over) = (shop.clone(), is_over.clone());
            workers.push(tokio::spawn(async move {
                let runner = shop.runner();
                while !is_over.load(Ordering::Relaxed) {
                    if !runner.run_once().await.unwrap() {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                }
            }));
        }
        let mut flows = Vec::new();
        // Each refund changes what the hook is told, so it is called every time.
        for person in people {
            let shop = shop.clone();
            flows.push(tokio::spawn(async move {
                for (step, status) in ["pending", "failed", "pending", "succeeded"]
                    .into_iter()
                    .enumerate()
                {
                    for number in 0..2 {
                        let name = named(person, number);
                        // The second order's refund fails in the end.
                        let status = if number == 1 && step == 3 {
                            "failed"
                        } else {
                            status
                        };
                        let made =
                            refund(&format!("re_{name}"), &format!("pi_{name}"), 5000, status);
                        assert_eq!(shop.happen("refund.updated", made).await, 200);
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }));
        }
        // A product flow over both people's payments that tells them both.
        for turn in 0..2 {
            let (shop, mut ids, mut people) = (shop.clone(), ids.clone(), people);
            ids.rotate_left(turn);
            people.rotate_left(turn);
            flows.push(tokio::spawn(async move {
                for _ in 0..6 {
                    until_done!(tell(&shop, &ids, &people)).unwrap();
                }
            }));
        }
        // New orders, each with a message in the same transaction.
        for person in people {
            let shop = shop.clone();
            flows.push(tokio::spawn(async move {
                for number in 0..4 {
                    let name = named(person, number + 2);
                    let bought = until_done!(order(&shop, person, &name));
                    let is_right = match bought {
                        Ok(()) => true,
                        Err(Undone::Payment(PaymentError::PersonErased)) => person == leaving,
                        _ => false,
                    };
                    assert!(is_right, "{bought:?}");
                }
            }));
        }
        flows.push({
            let shop = shop.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(round * 20)).await;
                until_done!(delete(&shop, leaving)).unwrap();
            })
        });
        let finish = |task| async { tokio::time::timeout(Duration::from_secs(60), task).await };
        for flow in flows {
            finish(flow).await.unwrap().unwrap();
        }
        is_over.store(true, Ordering::Relaxed);
        for worker in workers {
            finish(worker).await.unwrap().unwrap();
        }
        stays.push((staying, ids, leaving));
    }
    shop.run_later().await;
    shop.sweep().await;
    shop.assert_settled().await;

    for (staying, ids, leaving) in &stays {
        for (at, person) in [leaving, leaving, staying, staying].into_iter().enumerate() {
            let view = shop.view(ids[at]).await;
            let is_refunded = at % 2 == 0;
            assert_eq!(kept(&view), if is_refunded { 0 } else { 5000 });
            assert_eq!(view.person, (person == staying).then_some(*staying));
            let (access, _) = shop.order(&named(*person, at % 2)).await;
            assert_eq!(access, !is_refunded);
        }
        // Nothing still names the one who left, and nothing will be sent.
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM payment.payment WHERE person_id = $1)
                 + (SELECT count(*) FROM delivery.message WHERE person_id = $1)",
        )
        .bind(leaving)
        .fetch_one(shop.pool())
        .await
        .unwrap();
        assert_eq!(left, 0);
    }
    // One message for each kept call of the hook about someone, and none from a
    // call that was undone.
    let (told, sent, lost, unsent): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM product.told WHERE facts->>'person' IS NOT NULL),
             (SELECT count(*) FROM product.sent s JOIN product.told t ON t.number = s.told
              JOIN delivery.message m ON m.id = s.message WHERE t.facts->>'person' IS NOT NULL),
             (SELECT count(*) FROM delivery.message
              WHERE id NOT IN (SELECT message FROM product.sent)),
             (SELECT count(*) FROM delivery.message
              WHERE (status = 'queued') = (forgotten_at IS NOT NULL))",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert_eq!((told, lost, unsent), (sent, 0, 0));
    // Every staying person (12 rounds) has two orders that must fire at least once
    // each even when intermediate refund events coalesce under load.
    assert!(told >= 24, "only {told} calls queued a message");
    // The lock order leaves Postgres no deadlock to break. It counts them a
    // moment late.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let deadlocks: i64 = sqlx::query_scalar(
        "SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
    )
    .fetch_one(shop.pool())
    .await
    .unwrap();
    assert_eq!(deadlocks, 0);
}
