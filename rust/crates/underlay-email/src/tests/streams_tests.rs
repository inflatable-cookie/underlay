use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::tests_support::{optional_mail, service_mail};
use crate::{Email, EmailResult, NoopAdapter, SendResult};

struct Fake {
    stream: Option<&'static str>,
    account: MailAccount,
    check: StreamCheck,
    calls: AtomicUsize,
}

impl Fake {
    fn new(stream: impl Into<Option<&'static str>>, account: MailAccount) -> Self {
        Self {
            stream: stream.into(),
            account,
            check: StreamCheck::Ready,
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl EmailAdapter for Fake {
    async fn send(&self, _email: &Email) -> EmailResult<SendResult> {
        unreachable!("streams only deliver")
    }

    fn name(&self) -> &'static str {
        "fake"
    }

    async fn deliver(&self, _from: &EmailAddress, _message: &OutgoingEmail) -> DeliveryOutcome {
        self.calls.fetch_add(1, Ordering::Relaxed);
        DeliveryOutcome::Accepted {
            provider_message_id: None,
        }
    }

    fn stream(&self) -> Option<&str> {
        self.stream
    }

    async fn account(&self) -> MailAccount {
        self.account
    }

    async fn check_stream(&self, _kind: MessageKind) -> StreamCheck {
        self.check
    }
}

/// A provider that never answers.
struct Stuck;

#[async_trait::async_trait]
impl EmailAdapter for Stuck {
    async fn send(&self, _email: &Email) -> EmailResult<SendResult> {
        unreachable!("streams only deliver")
    }

    fn name(&self) -> &'static str {
        "stuck"
    }

    async fn account(&self) -> MailAccount {
        std::future::pending().await
    }
}

fn stream(adapter: impl EmailAdapter + 'static, from: &str, account: AccountCheck) -> MailStream {
    MailStream::new(Arc::new(adapter), EmailAddress::new(from).unwrap(), account)
}

async fn start(account: MailAccount, check: AccountCheck) -> Result<StartedMail, MailSetupError> {
    MailStreams::start(
        stream(Fake::new("codes", account), "codes@example.com", check),
        None,
    )
    .await
}

#[tokio::test]
async fn every_cell_of_the_guard_table() {
    use AccountCheck::{MustBeLive, MustBeTest, NotChecked};
    use MailAccount::{Live, Test, Unknown};

    for (account, check, expected) in [
        (Test, MustBeTest, Ok(0)),
        (Test, MustBeLive, Err("mail_account_test")),
        (Test, NotChecked, Ok(0)),
        (Live, MustBeTest, Err("mail_account_live")),
        (Live, MustBeLive, Ok(0)),
        (Live, NotChecked, Ok(0)),
        (Unknown, MustBeTest, Err("mail_account_unchecked")),
        (Unknown, MustBeLive, Ok(1)),
        (Unknown, NotChecked, Ok(0)),
    ] {
        let result = start(account, check).await;
        let seen = result
            .as_ref()
            .map(|started| started.alerts.len())
            .map_err(MailSetupError::code);
        assert_eq!(seen, expected, "{account:?} {check:?}");
        if let Err(error) = result {
            let text = error.to_string();
            assert!(text.contains(error.code()), "{text}");
            assert!(text.contains("fake") && text.contains("codes"), "{text}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_provider_that_never_answers_counts_as_unknown() {
    let started = |check| MailStreams::start(stream(Stuck, "codes@example.com", check), None);
    let error = started(AccountCheck::MustBeTest).await.unwrap_err();
    assert_eq!(error.code(), "mail_account_unchecked");
    let live = started(AccountCheck::MustBeLive).await.unwrap();
    assert_eq!(live.alerts[0].problem, MailProblem::AccountUnchecked);
}

#[tokio::test]
async fn noop_is_a_test_account() {
    let noop = |check| stream(NoopAdapter, "codes@example.com", check);
    let started = MailStreams::start(noop(AccountCheck::MustBeTest), None)
        .await
        .unwrap();
    assert!(matches!(
        started.streams.deliver(&service_mail()).await,
        DeliveryOutcome::Accepted { .. }
    ));
    let error = MailStreams::start(noop(AccountCheck::MustBeLive), None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "mail_account_test");
}

#[tokio::test]
async fn service_and_optional_mail_stay_apart() {
    let fake = |name| Fake::new(name, MailAccount::Live);
    let pair = |service, optional| MailStreams::start(service, Some(optional));
    let live = AccountCheck::MustBeLive;

    let same = pair(
        stream(fake("codes"), "codes@example.com", live),
        stream(fake("codes"), "news@example.com", live),
    );
    let error = same.await.unwrap_err();
    assert_eq!(error.code(), "mail_stream_shared");
    assert!(error.to_string().contains("codes"));

    let unnamed = pair(
        stream(Fake::new(None, MailAccount::Live), "Mail@example.com", live),
        stream(Fake::new(None, MailAccount::Live), "mail@example.com", live),
    );
    assert_eq!(unnamed.await.unwrap_err().code(), "mail_sender_shared");
    // The fields are public, so an address can still hold spaces. It is compared
    // as it is sent.
    for (one, two) in [
        ("mail@example.com", " mail@example.com "),
        ("mail@b\u{fc}cher.example", "mail@xn--bcher-kva.example"),
    ] {
        let mut spaced = stream(Fake::new(None, MailAccount::Live), "mail@example.com", live);
        spaced.from.email = two.into();
        let same = pair(
            stream(Fake::new(None, MailAccount::Live), one, live),
            spaced,
        );
        assert_eq!(
            same.await.unwrap_err().code(),
            "mail_sender_shared",
            "{two}"
        );
    }

    let differ = pair(
        stream(fake("codes"), "codes@example.com", live),
        stream(fake("news"), "news@example.com", AccountCheck::NotChecked),
    );
    assert_eq!(differ.await.unwrap_err().code(), "mail_checks_differ");

    let service = Arc::new(fake("codes"));
    let optional = Arc::new(fake("news"));
    let from = |address| EmailAddress::new(address).unwrap();
    let started = MailStreams::start(
        MailStream::new(service.clone(), from("codes@example.com"), live),
        Some(MailStream::new(
            optional.clone(),
            from("news@example.com"),
            live,
        )),
    )
    .await
    .unwrap();
    started.streams.deliver(&optional_mail()).await;
    assert_eq!(service.calls.load(Ordering::Relaxed), 0);
    assert_eq!(optional.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        started.streams.names(MessageKind::Optional),
        Some(("fake", "news".to_owned()))
    );
}

#[tokio::test]
async fn optional_mail_never_falls_back_to_the_service_stream() {
    let service = Arc::new(Fake::new(None, MailAccount::Live));
    let started = MailStreams::start(
        MailStream::new(
            service.clone(),
            EmailAddress::new("codes@example.com").unwrap(),
            AccountCheck::MustBeLive,
        ),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        started.streams.deliver(&optional_mail()).await,
        DeliveryOutcome::NotReady {
            reason: OutcomeReason::NotSupported
        }
    );
    assert_eq!(service.calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        started.streams.names(MessageKind::Service),
        Some(("fake", "service".to_owned()))
    );
}

#[tokio::test]
async fn a_wrong_stream_setting_is_named() {
    let with = |check| {
        let mut fake = Fake::new("codes", MailAccount::Live);
        fake.check = check;
        MailStreams::start(
            stream(fake, "codes@example.com", AccountCheck::MustBeLive),
            None,
        )
    };
    let error = with(StreamCheck::Wrong("the set does not exist"))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "mail_stream_wrong: fake stream \"codes\": the set does not exist"
    );
    let started = with(StreamCheck::Unread).await.unwrap();
    assert_eq!(started.alerts[0].problem, MailProblem::StreamUnchecked);

    let mut bad = stream(NoopAdapter, "codes@example.com", AccountCheck::NotChecked);
    bad.from.email = "codes@example.com\r\nBcc: other@example.com".into();
    let error = MailStreams::start(bad, None).await.unwrap_err();
    assert_eq!(error.code(), "mail_sender_invalid");
}

#[test]
fn the_setting_takes_three_values_and_has_no_default() {
    for check in [
        AccountCheck::MustBeTest,
        AccountCheck::MustBeLive,
        AccountCheck::NotChecked,
    ] {
        assert_eq!(check.as_str().parse(), Ok(check));
        let json = format!("\"{}\"", check.as_str());
        assert_eq!(serde_json::from_str::<AccountCheck>(&json).unwrap(), check);
    }
    for value in ["", "live", "MUST_BE_TEST", "true"] {
        assert_eq!(value.parse::<AccountCheck>(), Err(UnknownAccountCheck));
    }
}
