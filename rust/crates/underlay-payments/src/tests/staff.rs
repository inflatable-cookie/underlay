//! Staff reads: the events of one payment, and refunds by day.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use uuid::Uuid;

use super::cleanup::{account_id, insert_event, insert_payment};
use super::main_account;
use super::shop::Shop;
use crate::{EventFilter, EventId, EventStatus, PaymentError, PaymentId, RefundDay};

fn at(when: &str) -> DateTime<Utc> {
    when.parse().unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn events_of_one_payment() {
    let shop = Shop::open().await;
    let first = insert_payment(
        &shop,
        "paid",
        at("2026-03-01T08:00:00Z"),
        Some(at("2026-03-01T08:00:00Z")),
        &[],
    )
    .await;
    let second = insert_payment(
        &shop,
        "paid",
        at("2026-03-01T08:00:00Z"),
        Some(at("2026-03-01T08:00:00Z")),
        &[],
    )
    .await;
    let applied_first = insert_event(
        &shop,
        "evt_first_applied",
        "checkout.session.completed",
        "applied",
        Some(first),
        at("2026-03-01T09:00:00Z"),
        Some(at("2026-03-01T09:00:00Z")),
    )
    .await;
    let received_first = insert_event(
        &shop,
        "evt_first_received",
        "payment_intent.succeeded",
        "received",
        Some(first),
        at("2026-03-01T10:00:00Z"),
        None,
    )
    .await;
    let applied_second = insert_event(
        &shop,
        "evt_second_applied",
        "checkout.session.completed",
        "applied",
        Some(second),
        at("2026-03-01T11:00:00Z"),
        Some(at("2026-03-01T11:00:00Z")),
    )
    .await;
    insert_event(
        &shop,
        "evt_no_payment",
        "payout.paid",
        "ignored",
        None,
        at("2026-03-01T12:00:00Z"),
        None,
    )
    .await;

    let list = |filter: EventFilter| {
        let payments = shop.payments.clone();
        async move { payments.list_events(&filter, 50, 0).await.unwrap() }
    };

    let of_first = list(EventFilter {
        payment: Some(PaymentId(first)),
        ..Default::default()
    })
    .await;
    assert_eq!(of_first.total, 2);
    assert_eq!(
        of_first
            .events
            .iter()
            .map(|event| event.id)
            .collect::<Vec<_>>(),
        [EventId(received_first), EventId(applied_first)]
    );
    assert!(of_first
        .events
        .iter()
        .all(|event| event.payment_id == Some(first)));

    let applied = list(EventFilter {
        payment: Some(PaymentId(first)),
        status: Some(EventStatus::Applied),
        ..Default::default()
    })
    .await;
    assert_eq!(applied.total, 1);
    assert_eq!(
        applied
            .events
            .iter()
            .map(|event| event.id)
            .collect::<Vec<_>>(),
        [EventId(applied_first)]
    );

    let of_second = list(EventFilter {
        payment: Some(PaymentId(second)),
        ..Default::default()
    })
    .await;
    assert_eq!(of_second.total, 1);
    assert_eq!(of_second.events[0].id, EventId(applied_second));

    // The event naming no payment is stored, and the filter leaves it out.
    assert_eq!(list(EventFilter::default()).await.total, 4);
    shop.close().await;
}

struct Refund {
    provider_id: &'static str,
    amount: i64,
    currency: &'static str,
    status: &'static str,
    requested_at: DateTime<Utc>,
}

fn row(
    provider_id: &'static str,
    amount: i64,
    currency: &'static str,
    status: &'static str,
    requested_at: DateTime<Utc>,
) -> Refund {
    Refund {
        provider_id,
        amount,
        currency,
        status,
        requested_at,
    }
}

async fn refund(shop: &Shop, account: Uuid, payment: Uuid, refund: Refund) {
    sqlx::query(
        "INSERT INTO payment.refund
             (id, account_id, payment_id, provider_refund_id, amount, currency, status,
              requested_at, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $8)",
    )
    .bind(Uuid::now_v7())
    .bind(account)
    .bind(payment)
    .bind(refund.provider_id)
    .bind(refund.amount)
    .bind(refund.currency)
    .bind(refund.status)
    .bind(refund.requested_at)
    .execute(shop.pool())
    .await
    .unwrap();
}

fn day(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, day).unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn refunds_by_day_counts_each_utc_day_and_currency() {
    let shop = Shop::open().await;
    let main = account_id(&shop).await;
    let payment = insert_payment(
        &shop,
        "paid",
        at("2026-02-01T08:00:00Z"),
        Some(at("2026-02-01T08:00:00Z")),
        &[],
    )
    .await;

    // Another account, with a payment and a refund on 1 March.
    let other = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO payment.account
             (id, name, provider_account_id, mode, api_key_fingerprint, checked_at, caught_up_to)
         VALUES ($1, 'other', 'acct_other', 'test', '\\x00'::bytea, now(), now())",
    )
    .bind(other)
    .execute(shop.pool())
    .await
    .unwrap();
    let other_payment = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO payment.payment (id, account_id, source, status, currency, paid_at)
         VALUES ($1, $2, 'found', 'paid', 'gbp', now())",
    )
    .bind(other_payment)
    .bind(other)
    .execute(shop.pool())
    .await
    .unwrap();

    // Exactly at the start counts.
    refund(
        &shop,
        main,
        payment,
        row(
            "re_start",
            100,
            "gbp",
            "succeeded",
            at("2026-03-01T00:00:00Z"),
        ),
    )
    .await;
    refund(
        &shop,
        main,
        payment,
        row(
            "re_pending",
            250,
            "gbp",
            "pending",
            at("2026-03-01T12:00:00Z"),
        ),
    )
    .await;
    // Either side of midnight UTC belongs to its own day.
    refund(
        &shop,
        main,
        payment,
        row(
            "re_late",
            70,
            "eur",
            "succeeded",
            at("2026-03-01T23:59:59Z"),
        ),
    )
    .await;
    refund(
        &shop,
        main,
        payment,
        row(
            "re_midnight",
            400,
            "gbp",
            "succeeded",
            at("2026-03-02T00:00:00Z"),
        ),
    )
    .await;
    // Neither a failed nor a cancelled refund counts.
    refund(
        &shop,
        main,
        payment,
        row(
            "re_failed",
            999,
            "gbp",
            "failed",
            at("2026-03-02T01:00:00Z"),
        ),
    )
    .await;
    refund(
        &shop,
        main,
        payment,
        row(
            "re_cancelled",
            555,
            "eur",
            "cancelled",
            at("2026-03-02T02:00:00Z"),
        ),
    )
    .await;
    // Before the start, and exactly at the end, do not count.
    refund(
        &shop,
        main,
        payment,
        row(
            "re_before",
            222,
            "gbp",
            "succeeded",
            at("2026-02-28T23:59:59Z"),
        ),
    )
    .await;
    refund(
        &shop,
        main,
        payment,
        row(
            "re_end",
            111,
            "gbp",
            "succeeded",
            at("2026-03-04T00:00:00Z"),
        ),
    )
    .await;
    refund(
        &shop,
        other,
        other_payment,
        row(
            "re_other",
            10_000,
            "gbp",
            "succeeded",
            at("2026-03-01T06:00:00Z"),
        ),
    )
    .await;

    let days = shop
        .payments
        .refunds_by_day(
            &main_account(),
            at("2026-03-01T00:00:00Z"),
            at("2026-03-04T00:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(
        days,
        [
            RefundDay {
                day: day(1),
                currency: "eur".to_owned(),
                count: 1,
                total: 70
            },
            RefundDay {
                day: day(1),
                currency: "gbp".to_owned(),
                count: 2,
                total: 350
            },
            RefundDay {
                day: day(2),
                currency: "gbp".to_owned(),
                count: 1,
                total: 400
            },
        ]
    );

    // An equal start and end is an empty range, and 400 days exactly is allowed.
    let empty = at("2026-03-01T00:00:00Z");
    assert_eq!(
        shop.payments
            .refunds_by_day(&main_account(), empty, empty)
            .await
            .unwrap(),
        []
    );
    let start = at("2020-01-01T00:00:00Z");
    assert_eq!(
        shop.payments
            .refunds_by_day(&main_account(), start, start + Duration::days(400))
            .await
            .unwrap(),
        []
    );
    shop.close().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn refunds_by_day_refuses_bad_ranges() {
    let shop = Shop::open().await;
    let start = at("2026-03-01T00:00:00Z");
    let refused = |result: crate::PaymentResult<Vec<RefundDay>>| {
        let error = result.unwrap_err();
        assert!(matches!(error, PaymentError::Invalid(_)), "{error:?}");
        assert_eq!(error.code(), "payments.invalid");
    };

    refused(
        shop.payments
            .refunds_by_day(&main_account(), start, start - Duration::seconds(1))
            .await,
    );
    refused(
        shop.payments
            .refunds_by_day(
                &main_account(),
                start,
                start + Duration::days(400) + Duration::seconds(1),
            )
            .await,
    );
    refused(
        shop.payments
            .refunds_by_day(&main_account(), start, start + Duration::days(401))
            .await,
    );

    let unknown = shop
        .payments
        .refunds_by_day(
            &crate::AccountName::new("other").unwrap(),
            start,
            start + Duration::days(1),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(unknown, PaymentError::AccountUnknown),
        "{unknown:?}"
    );
    shop.close().await;
}
