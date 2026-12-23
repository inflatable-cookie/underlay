use super::*;
use crate::tests_support::{content, optional_mail, service_mail, RECIPIENT, SECRET_CODE};
use crate::{Email, EmailAdapter, EmailResult, SendResult};

/// An adapter from before `deliver` existed.
struct SendOnly;

#[async_trait::async_trait]
impl EmailAdapter for SendOnly {
    async fn send(&self, _email: &Email) -> EmailResult<SendResult> {
        panic!("deliver must never wrap send");
    }

    fn name(&self) -> &'static str {
        "send-only"
    }
}

#[tokio::test]
async fn an_adapter_without_its_own_deliver_makes_no_call() {
    let from = EmailAddress::new("sender@example.com").unwrap();
    let outcome = SendOnly.deliver(&from, &service_mail()).await;
    assert_eq!(
        outcome,
        DeliveryOutcome::NotReady {
            reason: OutcomeReason::NotSupported
        }
    );
    assert_eq!(SendOnly.account().await, MailAccount::Unknown);
    assert_eq!(SendOnly.supports(), AdapterSupport::default());
}

#[test]
fn only_optional_mail_carries_unsubscribe_headers() {
    assert_eq!(service_mail().kind(), MessageKind::Service);
    assert!(service_mail().headers().is_empty());

    let optional = optional_mail();
    assert_eq!(optional.kind(), MessageKind::Optional);
    assert_eq!(
        optional.headers(),
        [
            (
                "List-Unsubscribe",
                "<https://app.example.com/u/token-2342>".to_owned()
            ),
            (
                "List-Unsubscribe-Post",
                "List-Unsubscribe=One-Click".to_owned()
            ),
        ]
    );
}

#[test]
fn a_recipient_is_one_plain_mailbox() {
    for address in [
        "first,second@example.com",
        "name<other@example.com>",
        "first;second@example.com",
        "group:other@example.com",
        "\"quoted\"@example.com",
        "note(comment)@example.com",
    ] {
        // Public fields let a caller skip the constructor's checks.
        let to = EmailAddress {
            email: address.into(),
            name: None,
        };
        let error = OutgoingEmail::service(Uuid::nil(), to, content()).unwrap_err();
        assert!(!error.to_string().contains(address), "{error}");
    }
    let injected = EmailAddress {
        email: RECIPIENT.into(),
        name: Some("A\r\nBcc: other@example.com".into()),
    };
    assert!(OutgoingEmail::service(Uuid::nil(), injected.clone(), content()).is_err());
    let to = EmailAddress::new(RECIPIENT).unwrap();
    let reply_to = content().with_reply_to(injected);
    assert!(OutgoingEmail::service(Uuid::nil(), to, reply_to).is_err());
}

#[test]
fn content_and_links_cannot_add_headers() {
    assert!(EmailContent::new("Hi\nBcc: other@example.com", "text").is_err());
    for url in [
        "http://app.example.com/u/1",
        "https://",
        "https://app.example.com/a b",
        "https://app.example.com/>,<https://other.example.com",
        "https://app.example.com/\r\nBcc: other@example.com",
        "mailto:unsubscribe@example.com",
    ] {
        let error = UnsubscribeUrl::new(url).unwrap_err().to_string();
        assert!(!error.contains(url), "{error}");
    }
    assert!(UnsubscribeUrl::new(format!("https://a.example/{}", "x".repeat(900))).is_err());
}

#[test]
fn debug_output_holds_no_address_body_or_link() {
    let printed = format!(
        "{:?} {:?} {:?}",
        optional_mail(),
        content(),
        UnsubscribeUrl::new("https://app.example.com/u/token-2342").unwrap()
    );
    for secret in [RECIPIENT, SECRET_CODE, "token-2342", "Hello"] {
        assert!(!printed.contains(secret), "{printed}");
    }
}

#[test]
fn addresses_go_out_in_the_form_stops_are_checked_under() {
    let to = EmailAddress::with_name("Person@BÜCHER.example", "Per Son").unwrap();
    let reply_to = EmailAddress::new("help@straße.example").unwrap();
    let mail = OutgoingEmail::service(Uuid::nil(), to, content().with_reply_to(reply_to)).unwrap();
    // The local part is the mailbox owner's to spell.
    assert_eq!(mail.to().email, "Person@xn--bcher-kva.example");
    assert_eq!(mail.to().name.as_deref(), Some("Per Son"));
    assert_eq!(mail.reply_to().unwrap().email, "help@xn--strae-oqa.example");
}

#[test]
fn a_bad_address_is_never_quoted() {
    for address in [
        "person.example.com",
        "a@b@example.com",
        "person@example",
        "a,b@example.com",
    ] {
        let bad = EmailAddress {
            email: address.into(),
            name: None,
        };
        let good = EmailAddress::new(RECIPIENT).unwrap();
        for error in [
            OutgoingEmail::service(Uuid::nil(), bad.clone(), content()),
            OutgoingEmail::service(Uuid::nil(), good, content().with_reply_to(bad.clone())),
        ]
        .map(Result::unwrap_err)
        {
            assert!(!format!("{error} {error:?}").contains(address), "{error}");
        }
        assert!(plain_sender(&bad).is_err());
    }
    let sender = EmailAddress::new("büro@example.com").unwrap();
    assert!(plain_sender(&sender).is_err());
}
