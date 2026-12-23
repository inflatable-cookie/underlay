use serde_json::json;

use super::*;

const PASSWORD: &str = "a-long-webhook-password-1";
const OURS: &str = "0197a1b2-0000-7000-8000-000000000001";

fn header(name: &str, password: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{name}:{password}")))
}

fn read(body: &Value) -> Result<Vec<ProviderEvent>, EventRefused> {
    PostmarkEvents::new("hooks", PASSWORD).unwrap().read(
        Some(&header("hooks", PASSWORD)),
        body.to_string().as_bytes(),
    )
}

/// From Postmark's own examples, with the address replaced.
fn bounce(record: &str, kind: &str) -> Value {
    json!({
        "RecordType": record, "MessageStream": "outbound", "ID": 4323372036854775807_i64,
        "Type": kind, "TypeCode": 1, "Name": "Hard bounce", "Tag": "Test",
        "MessageID": "883953f4-6105-42a2-a16a-77a8eac79483",
        "Metadata": { MESSAGE_ID_FIELD: OURS }, "ServerID": 23,
        "Description": "The server was unable to deliver your message",
        "Details": "Test bounce details", "Email": "person@example.com",
        "From": "sender@example.com", "BouncedAt": "2019-11-05T16:33:54.9070259Z",
        "DumpAvailable": true, "Inactive": true, "CanActivate": true, "Subject": "Hello"
    })
}

fn change(stopped: bool, reason: Option<&str>) -> Value {
    json!({
        "RecordType": "SubscriptionChange", "MessageID": "883953f4-6105-42a2-a16a-77a8eac79483",
        "ServerID": 1, "MessageStream": "news", "ChangedAt": "2020-02-01T10:53:34.416071Z",
        "Recipient": "person@example.com", "Origin": "Recipient", "SuppressSending": stopped,
        "SuppressionReason": reason, "Tag": "", "Metadata": {}
    })
}

#[test]
fn only_our_own_name_and_password_are_genuine() {
    let events = PostmarkEvents::new("hooks", PASSWORD)
        .unwrap()
        .also_accept("hooks", "a-long-webhook-password-2")
        .unwrap();
    let body = bounce("Bounce", "HardBounce").to_string();
    let read = |header: Option<&str>| events.read(header, body.as_bytes());
    assert!(read(Some(&header("hooks", PASSWORD))).is_ok());
    assert!(read(Some(&header("hooks", "a-long-webhook-password-2"))).is_ok());
    let bearer = header("hooks", PASSWORD).replace("Basic", "Bearer");
    for wrong in [
        None,
        Some(""),
        Some("Basic"),
        Some("Basic !!!"),
        Some(header("hooks", "a-long-webhook-password-3").as_str()),
        Some(header("other", PASSWORD).as_str()),
        Some(header("hooks", "").as_str()),
        Some(bearer.as_str()),
    ] {
        assert_eq!(
            read(wrong).unwrap_err(),
            EventRefused::NotGenuine,
            "{wrong:?}"
        );
    }
    // Checked before the body is looked at.
    assert_eq!(
        events.read(None, b"not json").unwrap_err(),
        EventRefused::NotGenuine
    );

    let short = PostmarkEvents::new("hooks", "short-password").unwrap_err();
    assert!(!short.to_string().contains("short-password"));
    assert!(!format!("{events:?}").contains("password"));
}

#[test]
fn each_record_is_translated_by_the_reason_given() {
    for (body, expected) in [
        (bounce("Bounce", "HardBounce"), EventKind::HardBounce),
        (bounce("Bounce", "BadEmailAddress"), EventKind::HardBounce),
        (bounce("Bounce", "SoftBounce"), EventKind::SoftBounce),
        (bounce("Bounce", "Transient"), EventKind::SoftBounce),
        (bounce("Bounce", "SomethingNew"), EventKind::SoftBounce),
        (
            bounce("Bounce", "ManuallyDeactivated"),
            EventKind::ProviderBlocked,
        ),
        (
            bounce("SpamComplaint", "SpamComplaint"),
            EventKind::Complaint,
        ),
        // Never an unsubscribe, which a person could lift.
        (change(true, Some("HardBounce")), EventKind::HardBounce),
        (change(true, Some("SpamComplaint")), EventKind::Complaint),
        (
            change(true, Some("ManualSuppression")),
            EventKind::Unsubscribed,
        ),
        (change(false, None), EventKind::ProviderUnblocked),
    ] {
        let events = read(&body).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind(), expected, "{body}");
        assert_eq!(events[0].recipient().unwrap().email, "person@example.com");
        assert!(events[0].occurred_at().is_some());
        assert_eq!(
            events[0].provider_message_id(),
            Some("883953f4-6105-42a2-a16a-77a8eac79483")
        );
    }
    let event = &read(&bounce("Bounce", "HardBounce")).unwrap()[0];
    assert_eq!(event.message_id(), Uuid::parse_str(OURS).ok());
}

#[test]
fn the_key_is_the_same_only_for_the_same_event() {
    let key = |body: &Value| read(body).unwrap()[0].key().to_owned();
    let mut other = bounce("Bounce", "HardBounce");
    assert_eq!(key(&other), key(&bounce("Bounce", "HardBounce")));
    other["ID"] = json!(7);
    assert_ne!(key(&other), key(&bounce("Bounce", "HardBounce")));

    let stopped = change(true, Some("ManualSuppression"));
    assert_ne!(key(&stopped), key(&change(false, None)));
    for (field, value) in [
        ("MessageStream", "outbound"),
        ("Recipient", "other@example.com"),
        ("ChangedAt", "2020-02-01T10:53:35Z"),
    ] {
        let mut other = stopped.clone();
        other[field] = json!(value);
        assert_ne!(key(&other), key(&stopped), "{field}");
    }
}

#[test]
fn unused_kinds_are_dropped_and_broken_ones_are_reported() {
    let delivery = json!({
        "MessageID": "883953f4-6105-42a2-a16a-77a8eac79483", "Recipient": "person@example.com",
        "DeliveredAt": "2019-11-05T16:33:54.9070259Z", "Details": "Test", "Tag": "",
        "ServerID": 23, "Metadata": {}, "RecordType": "Delivery", "MessageStream": "outbound"
    });
    let events = read(&delivery).unwrap();
    assert_eq!(events[0].kind(), EventKind::Delivered);
    assert_eq!(events[0].message_id(), None);

    assert!(read(&json!({ "RecordType": "Open" })).unwrap().is_empty());
    for broken in [
        json!({}),
        json!({ "RecordType": "Bounce", "Type": "HardBounce" }),
        json!({ "RecordType": "SubscriptionChange", "Recipient": "person@example.com" }),
        json!("text"),
    ] {
        assert_eq!(read(&broken).unwrap_err(), EventRefused::Unreadable);
    }
}
