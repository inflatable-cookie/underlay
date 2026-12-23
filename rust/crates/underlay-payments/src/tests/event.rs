//! What is taken from an event, and what is refused.

use serde_json::{json, Value};

use crate::event::{is_ours, is_plain_id, read, Unreadable};

fn event() -> Value {
    json!({
        "id": "evt_1", "object": "event", "type": "invoice.paid", "livemode": false,
        "created": 1_798_000_000, "data": { "object": { "id": "in_1", "customer": "cus_1" } },
    })
}

fn changed(change: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut event = event();
    change(&mut event);
    event.to_string().into_bytes()
}

#[test]
fn only_a_few_fields_are_taken() {
    let facts = read(&changed(|event| event["account"] = json!("acct_9")))
        .ok()
        .unwrap();
    assert_eq!(
        (&*facts.id, &*facts.kind, facts.live),
        ("evt_1", "invoice.paid", false)
    );
    assert_eq!(facts.account.as_deref(), Some("acct_9"));
    assert_eq!(facts.object_id.as_deref(), Some("in_1"));
    assert_eq!(facts.occurred_at.timestamp(), 1_798_000_000);
}

#[test]
fn a_missing_object_id_matters_only_for_a_kind_we_use() {
    for object in [
        json!({}),
        json!({ "id": null }),
        json!({ "id": 7 }),
        json!({ "id": "a b" }),
    ] {
        let ours = changed(|event| event["data"]["object"] = object.clone());
        assert!(read(&ours).is_err(), "{object}");
        let other = changed(|event| {
            event["type"] = json!("balance.available");
            event["data"]["object"] = object.clone();
        });
        assert_eq!(read(&other).ok().unwrap().object_id, None, "{object}");
    }
}

#[test]
fn an_unreadable_event_gives_its_id_and_nothing_else() {
    let known = |change: fn(&mut Value)| {
        assert_eq!(
            read(&changed(change)).err(),
            Some(Unreadable {
                event_id: Some("evt_1".into())
            })
        );
    };
    known(|event| event["livemode"] = json!("person@example.com"));
    known(|event| event["livemode"] = Value::Null);
    known(|event| event["created"] = json!("yesterday"));
    known(|event| event["created"] = json!(i64::MAX));
    known(|event| event["object"] = json!("v2.core.event"));
    known(|event| event["type"] = json!("Person Name"));
    known(|event| event["type"] = json!(""));
    known(|event| event["account"] = json!({ "id": "acct_1" }));
    known(|event| {
        event.as_object_mut().unwrap().remove("data");
    });

    for body in [
        changed(|event| event["id"] = json!("person@example.com")),
        changed(|event| event["id"] = json!("../balance")),
        changed(|event| event["id"] = json!("e".repeat(256))),
        changed(|event| event["id"] = json!(1)),
        b"not json person@example.com".to_vec(),
        b"[]".to_vec(),
        Vec::new(),
    ] {
        assert_eq!(read(&body).err(), Some(Unreadable { event_id: None }));
    }
}

#[test]
fn the_list_of_kinds_covers_payments_and_subscriptions_and_nothing_about_a_customer() {
    for kind in [
        "checkout.session.completed",
        "payment_intent.succeeded",
        "invoice.paid",
        "invoice_payment.paid",
        "charge.refunded",
        "charge.dispute.created",
        "refund.updated",
        "credit_note.created",
        "customer.subscription.deleted",
    ] {
        assert!(is_ours(kind), "{kind}");
    }
    for kind in [
        "",
        "customer.created",
        "customer.updated",
        "customer.source.expiring",
        "invoice.upcoming",
        "balance.available",
        "payout.paid",
        "invoice",
        "invoice.paid.",
    ] {
        assert!(!is_ours(kind), "{kind}");
    }
    assert!(is_plain_id("evt_1") && !is_plain_id("") && !is_plain_id("evt-1"));
}
