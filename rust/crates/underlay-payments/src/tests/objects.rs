//! Objects shaped like Stripe's, with made-up personal details that must never
//! be kept. The fields and their types come from Stripe's published API
//! description; no account was asked. So a test that uses `credit_note`, or
//! changes an invoice's credit or what was paid outside Stripe, is not proof of
//! what Stripe sends. Those tests have `published_description` in their names.

use serde_json::{json, Value};

/// Every object is made at this time unless a test says otherwise.
pub(super) const MADE_AT: i64 = 1_790_000_000;

/// `base` with these fields changed.
pub(super) fn with(mut base: Value, changes: Value) -> Value {
    for (key, value) in changes.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn person() -> Value {
    json!({ "name": "Zephyrine LEAK", "email": "zephyrine.LEAK@example.com",
        "phone": "+447700900918", "address": { "line1": "1 LEAK Street" } })
}

/// A checkout that is open, for one payment.
pub(super) fn session(id: &str, payment: Option<&str>) -> Value {
    let metadata = payment.map_or(json!({}), |id| json!({ "underlay_payment_id": id }));
    json!({
        "id": id, "object": "checkout.session", "livemode": false, "mode": "payment",
        "status": "open", "payment_status": "unpaid", "currency": "gbp", "created": MADE_AT,
        "payment_intent": null, "invoice": null, "subscription": null, "recovered_from": null,
        "after_expiration": null, "total_details": { "amount_discount": 0, "amount_tax": 0 },
        "client_reference_id": "LEAK", "customer_details": person(), "metadata": metadata,
    })
}

pub(super) fn intent(id: &str, status: &str, received: i64) -> Value {
    json!({
        "id": id, "object": "payment_intent", "livemode": false, "status": status,
        "amount": 5000, "amount_received": received, "currency": "gbp", "created": MADE_AT,
        "latest_charge": { "id": format!("ch_{id}"), "object": "charge", "created": MADE_AT + 60,
            "billing_details": person(),
            "payment_method_details": { "card": { "brand": "visa-LEAK", "last4": "8273",
                "fingerprint": "918273645" } } },
        "description": "for Zephyrine LEAK", "receipt_email": "zephyrine.LEAK@example.com",
        "metadata": {},
    })
}

pub(super) fn invoice(id: &str, status: &str, payment: Option<&str>) -> Value {
    let metadata = payment.map_or(json!({}), |id| json!({ "underlay_payment_id": id }));
    let paid_at = (status == "paid").then_some(MADE_AT + 90);
    json!({
        "id": id, "object": "invoice", "livemode": false, "status": status, "currency": "gbp",
        "created": MADE_AT, "total": 5000, "starting_balance": 0, "ending_balance": 0,
        "total_discount_amounts": [], "amount_paid_off_stripe": 0,
        "pre_payment_credit_notes_amount": 0, "post_payment_credit_notes_amount": 0,
        "status_transitions": { "paid_at": paid_at, "voided_at": null }, "parent": null,
        "customer_name": "Zephyrine LEAK", "customer_address": person(), "metadata": metadata,
    })
}

/// A payment intent applied to an invoice.
pub(super) fn applied(invoice: &str, intent: &str, status: &str) -> Value {
    json!({
        "id": format!("inpay_{invoice}_{intent}"), "object": "invoice_payment", "livemode": false,
        "invoice": invoice, "status": status, "created": MADE_AT,
        "payment": { "type": "payment_intent", "payment_intent": intent },
    })
}

pub(super) fn refund(id: &str, intent: &str, amount: i64, status: &str) -> Value {
    json!({
        "id": id, "object": "refund", "payment_intent": intent, "charge": format!("ch_{intent}"),
        "amount": amount, "currency": "gbp", "status": status, "created": MADE_AT + 200,
        "reason": null, "description": "Zephyrine LEAK asked", "metadata": {},
    })
}

pub(super) fn dispute(id: &str, intent: &str, amount: i64, status: &str) -> Value {
    json!({
        "id": id, "object": "dispute", "livemode": false, "payment_intent": intent,
        "charge": format!("ch_{intent}"), "amount": amount, "currency": "gbp", "status": status,
        "reason": "fraudulent", "created": MADE_AT + 300,
        "evidence_details": { "due_by": MADE_AT + 900_000 },
        "evidence": { "customer_name": "Zephyrine LEAK" }, "metadata": {},
    })
}

pub(super) fn credit_note(id: &str, invoice: &str, after_payment: i64, refunds: Value) -> Value {
    json!({
        "id": id, "object": "credit_note", "livemode": false, "invoice": invoice,
        "status": "issued", "currency": "gbp", "created": MADE_AT + 400,
        "post_payment_amount": after_payment, "pre_payment_amount": 0, "refunds": refunds,
        "memo": "for Zephyrine LEAK",
    })
}
