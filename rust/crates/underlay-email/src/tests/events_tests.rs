use super::*;

#[test]
fn an_event_never_prints_its_key_body_or_address() {
    let event = ProviderEvent::new("postmark", EventKind::Delivered, "key-1", "body-1")
        .with_recipient(EmailAddress::new("person@example.com").ok())
        .with_provider_message_id(Some("spaces are not an ID".into()));
    assert_eq!(event.provider_message_id(), None);
    let stop = ProviderStop {
        address: EmailAddress::new("person@example.com").unwrap(),
        reason: ProviderStopReason::HardBounce,
        at: Utc::now(),
    };
    let printed = format!("{event:?} {stop:?}");
    for secret in ["key-1", "body-1", "person@", "spaces"] {
        assert!(!printed.contains(secret), "{printed}");
    }
}

#[test]
fn every_kind_reads_back_and_each_refusal_has_its_status() {
    for kind in EventKind::ALL {
        assert_eq!(EventKind::parse(kind.as_str()), Some(*kind));
    }
    assert_eq!(EventKind::parse("later"), None);
    let statuses = [
        EventRefused::NotGenuine,
        EventRefused::TooOld,
        EventRefused::Unreadable,
        EventRefused::Unavailable,
    ]
    .map(EventRefused::status);
    assert_eq!(statuses, [401, 401, 200, 503]);
}
