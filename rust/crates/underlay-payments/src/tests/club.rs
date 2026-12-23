//! A club that people join by the month, sold by the shop. As in
//! [`objects`](super::objects), the shapes come from Stripe's published API
//! description, and no account was asked.

use serde_json::{json, Value};
use uuid::Uuid;

use super::main_account;
use super::objects::{applied, intent, invoice, session, with, MADE_AT};
use super::shop::Shop;
use crate::{
    ExpectedSubscription, PaymentResult, RecordRef, SubscriptionFilter, SubscriptionId,
    SubscriptionView,
};

pub(super) const PRICE: i64 = 900;
const MONTH: i64 = 30 * 86_400;

pub(super) fn starts(month: i64) -> i64 {
    MADE_AT + month * MONTH
}

/// Someone who joins. Every Stripe ID is made from their name: `sub_ann`,
/// `cs_ann`, and for the first month `in_ann_0` and `pi_ann_0`.
#[derive(Clone)]
pub(super) struct Member {
    pub name: String,
    /// Our ID, as Stripe carries it.
    pub id: Option<SubscriptionId>,
}

pub(super) fn plan(name: &str) -> RecordRef {
    RecordRef::new("plan", name).unwrap()
}

pub(super) fn expected(name: &str, person: Option<Uuid>) -> ExpectedSubscription {
    ExpectedSubscription {
        account: main_account(),
        record: plan(name),
        person,
    }
}

impl Member {
    /// Someone the product knows nothing of.
    pub(super) fn stranger(name: &str) -> Self {
        Self {
            name: name.into(),
            id: None,
        }
    }

    pub(super) fn sub(&self) -> String {
        format!("sub_{}", self.name)
    }

    pub(super) fn bill_id(&self, month: i64) -> String {
        format!("in_{}_{month}", self.name)
    }

    pub(super) fn intent_id(&self, month: i64) -> String {
        format!("pi_{}_{month}", self.name)
    }

    fn metadata(&self) -> Value {
        self.id
            .map_or(json!({}), |id| json!({ "underlay_subscription_id": id }))
    }

    /// The checkout, before anyone pays.
    pub(super) fn checkout(&self) -> Value {
        with(
            session(&format!("cs_{}", self.name), None),
            json!({ "mode": "subscription", "metadata": self.metadata(),
                "created": chrono::Utc::now().timestamp() }),
        )
    }

    pub(super) fn checked_out(&self) -> Value {
        with(
            self.checkout(),
            json!({ "status": "complete", "payment_status": "paid", "subscription": self.sub(),
                "invoice": self.bill_id(0),
                // The old code would give an order for it.
                "test_order": "none" }),
        )
    }

    /// The subscription in some month, with that month's invoice as its latest.
    pub(super) fn plan(&self, status: &str, month: i64) -> Value {
        let ended = (status == "canceled").then(|| starts(month) + 60);
        json!({
            "id": self.sub(), "object": "subscription", "livemode": false, "status": status,
            "collection_method": "charge_automatically", "latest_invoice": self.bill_id(month),
            "cancel_at": null, "cancel_at_period_end": false, "canceled_at": ended,
            "ended_at": ended, "created": chrono::Utc::now().timestamp(),
            "customer": "cus_LEAK", "description": "for Zephyrine LEAK",
            "metadata": self.metadata(), "test_plan": self.name,
            "items": { "object": "list", "has_more": false, "data": [self.item("a", month)] },
        })
    }

    pub(super) fn item(&self, price: &str, month: i64) -> Value {
        json!({
            "id": format!("si_{}_{price}", self.name), "object": "subscription_item",
            "price": { "id": format!("price_{price}"), "object": "price", "unit_amount": PRICE },
            "quantity": 1, "current_period_start": starts(month),
            "current_period_end": starts(month + 1), "metadata": {},
        })
    }

    pub(super) fn bill(&self, status: &str, month: i64) -> Value {
        let reason = if month == 0 {
            "subscription_create"
        } else {
            "subscription_cycle"
        };
        with(
            invoice(&self.bill_id(month), status, None),
            json!({
                "total": PRICE, "billing_reason": reason, "created": starts(month),
                "parent": { "type": "subscription_details", "subscription_details": {
                    "subscription": self.sub(), "metadata": self.metadata() } },
                "lines": { "object": "list", "has_more": false, "data": [line(month)] },
            }),
        )
    }

    pub(super) fn money(&self, status: &str, month: i64) -> Value {
        let received = if status == "succeeded" { PRICE } else { 0 };
        intent(&self.intent_id(month), status, received)
    }

    pub(super) fn applied(&self, status: &str, month: i64) -> Value {
        applied(&self.bill_id(month), &self.intent_id(month), status)
    }

    /// Stripe takes the money for a month. No event yet.
    pub(super) fn pays(&self, shop: &Shop, month: i64) {
        shop.stripe.put(self.plan("active", month));
        shop.stripe.put(self.money("succeeded", month));
        shop.stripe.put(self.applied("paid", month));
        shop.stripe.put(self.bill("paid", month));
    }

    /// Every event of joining, once the first month is paid.
    pub(super) async fn joined(&self, shop: &Shop) {
        self.pays(shop, 0);
        let news = [
            ("checkout.session.completed", self.checked_out()),
            ("customer.subscription.created", self.plan("active", 0)),
            ("invoice.paid", self.bill("paid", 0)),
        ];
        for (kind, object) in news {
            assert_eq!(shop.happen(kind, object).await, 200, "{kind}");
        }
        shop.run_jobs().await;
    }
}

/// A line of an invoice that is for the plan itself.
pub(super) fn line(month: i64) -> Value {
    json!({
        "id": format!("il_{month}"), "object": "line_item", "description": "Zephyrine LEAK",
        "period": { "start": starts(month), "end": starts(month + 1) },
        "parent": { "type": "subscription_item_details" },
    })
}

impl Shop {
    pub(super) async fn sign_up(&self, new: ExpectedSubscription) -> PaymentResult<SubscriptionId> {
        let mut tx = self.pool().begin().await.unwrap();
        let id = self.payments.expect_subscription(&mut tx, new).await?;
        tx.commit().await.unwrap();
        Ok(id)
    }

    /// Someone is offered the plan, as the product does it.
    pub(super) async fn invite(&self, name: &str, person: Option<Uuid>) -> Member {
        let id = self.sign_up(expected(name, person)).await.unwrap();
        self.payments.may_ask_subscription(id).await.unwrap();
        let member = Member {
            name: name.into(),
            id: Some(id),
        };
        self.stripe.put(member.checkout());
        member
    }

    /// Someone joins, and the first month is paid.
    pub(super) async fn join(&self, name: &str) -> Member {
        let member = self.invite(name, None).await;
        member.joined(self).await;
        member
    }

    /// `(has_access, opened)`.
    pub(super) async fn plan(&self, id: &str) -> (bool, i32) {
        sqlx::query_as("SELECT has_access, opened FROM product.plan WHERE id = $1")
            .bind(id)
            .fetch_optional(self.pool())
            .await
            .unwrap()
            .unwrap_or_default()
    }

    pub(super) async fn sub(&self, id: SubscriptionId) -> SubscriptionView {
        let mut tx = self.pool().begin().await.unwrap();
        let views = self.payments.lock_subscriptions(&mut tx, &[id]).await;
        views.unwrap().remove(0)
    }

    pub(super) async fn member(&self, member: &Member) -> SubscriptionView {
        self.sub(member.id.unwrap()).await
    }

    pub(super) async fn subs(&self) -> Vec<SubscriptionView> {
        let filter = SubscriptionFilter::default();
        let page = self.payments.list_subscriptions(&filter, 200, 0).await;
        page.unwrap().subscriptions
    }

    /// `(why, facts)` of each call about a subscription, oldest first.
    pub(super) async fn plan_told(&self) -> Vec<(String, Value)> {
        sqlx::query_as("SELECT why, facts FROM product.plan_told ORDER BY number")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }
}

pub(super) fn flags(view: &SubscriptionView) -> Vec<String> {
    let mut flags: Vec<_> = view.flags.iter().map(ToString::to_string).collect();
    flags.sort();
    flags
}
