use serde_json::json;

use super::*;

const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
const OURS: &str = "0197a1b2-0000-7000-8000-000000000001";
const SIGNED_AT: i64 = 1_614_265_330;

fn sign(secret: &str, id: &str, timestamp: i64, body: &[u8]) -> String {
    let key = STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap())
        .unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).unwrap();
    mac.update(format!("{id}.{timestamp}.").as_bytes());
    mac.update(body);
    format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
}

fn read_after(
    seconds: i64,
    signature: &str,
    body: &[u8],
) -> Result<Vec<ProviderEvent>, EventRefused> {
    ResendEvents::new(SECRET).unwrap().read_at(
        Some("msg_1"),
        Some(&SIGNED_AT.to_string()),
        Some(signature),
        body,
        DateTime::from_timestamp(SIGNED_AT + seconds, 0).unwrap(),
    )
}

fn read(body: &Value) -> Result<Vec<ProviderEvent>, EventRefused> {
    let body = body.to_string();
    read_after(
        0,
        &sign(SECRET, "msg_1", SIGNED_AT, body.as_bytes()),
        body.as_bytes(),
    )
}

fn event(kind: &str, extra: Value) -> Value {
    let mut data = json!({
        "broadcast_id": null, "created_at": "2024-11-22T23:41:11.894719+00:00",
        "email_id": "56761188-7520-42d8-8898-ff6fc54ce618", "from": "Acme <sender@example.com>",
        "to": ["person@example.com"], "subject": "Hello",
    });
    data.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({ "type": kind, "created_at": "2024-02-22T23:41:12.126Z", "data": data })
}

/// The worked example in the Svix documentation, which Resend's scheme follows.
#[test]
fn the_published_example_verifies() {
    let body = br#"{"test": 2432232314}"#;
    let events = ResendEvents::new(SECRET).unwrap();
    assert!(events.genuine(
        "msg_p5jXN8AQM9LWM0D4loKWxJek",
        "1614265330",
        "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=",
        body
    ));
}

#[test]
fn a_changed_unsigned_or_old_event_is_refused() {
    let body = event("email.delivered", json!({})).to_string();
    let body = body.as_bytes();
    let good = sign(SECRET, "msg_1", SIGNED_AT, body);
    assert!(read_after(299, &good, body).is_ok());
    assert!(read_after(0, &format!("v1,AAAA v1a,BBBB {good}"), body).is_ok());
    for seconds in [301, -301, 86_400] {
        assert_eq!(
            read_after(seconds, &good, body).unwrap_err(),
            EventRefused::TooOld
        );
    }
    let other = "whsec_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    for signature in [
        "",
        "v1,",
        "v2,AAAA",
        &good.replace("v1,", ""),
        &sign(other, "msg_1", SIGNED_AT, body),
        &sign(SECRET, "msg_2", SIGNED_AT, body),
        &sign(SECRET, "msg_1", SIGNED_AT + 1, body),
        &sign(SECRET, "msg_1", SIGNED_AT, b"{}"),
    ] {
        assert_eq!(
            read_after(0, signature, body).unwrap_err(),
            EventRefused::NotGenuine,
            "{signature}"
        );
    }
    let events = ResendEvents::new(SECRET).unwrap();
    assert_eq!(
        events.read(None, None, None, body).unwrap_err(),
        EventRefused::NotGenuine
    );
    // A second secret, while the first is being replaced.
    let both = events.also_accept(other).unwrap();
    assert!(both.genuine("msg_1", "1", &sign(other, "msg_1", 1, body), body));

    for secret in [
        "",
        "whsec_",
        "MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        "whsec_c2hvcnQ=",
    ] {
        assert!(ResendEvents::new(secret).is_err(), "{secret}");
    }
}

#[test]
fn each_kind_is_translated() {
    let bounce = |kind: &str, subtype: &str| {
        event(
            "email.bounced",
            json!({ "bounce": { "message": "x", "type": kind, "subType": subtype } }),
        )
    };
    for (body, expected) in [
        (event("email.delivered", json!({})), EventKind::Delivered),
        (event("email.complained", json!({})), EventKind::Complaint),
        (
            event(
                "email.suppressed",
                json!({ "suppressed": { "type": "OnAccountSuppressionList" } }),
            ),
            EventKind::ProviderBlocked,
        ),
        (bounce("Permanent", "General"), EventKind::HardBounce),
        (
            bounce("Permanent", "Suppressed"),
            EventKind::ProviderBlocked,
        ),
        (bounce("Temporary", "General"), EventKind::SoftBounce),
    ] {
        let events = read(&body).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind(), expected, "{body}");
        assert_eq!(events[0].provider(), "smtp");
        assert_eq!(events[0].recipient().unwrap().email, "person@example.com");
        assert_eq!(events[0].message_id(), None);
    }
    assert!(read(&event("email.opened", json!({}))).unwrap().is_empty());
    assert_eq!(read(&json!({})).unwrap_err(), EventRefused::Unreadable);

    for extra in [
        json!({ "message_id": format!("<{OURS}@underlay>") }),
        json!({ "headers": [{ "name": "Underlay-Message-Id", "value": OURS }] }),
    ] {
        let events = read(&event("email.delivered", extra)).unwrap();
        assert_eq!(events[0].message_id(), Uuid::parse_str(OURS).ok());
    }
}
