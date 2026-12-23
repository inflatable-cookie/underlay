//! Replies are the examples and error codes in Postmark's own docs, with
//! addresses replaced:
//! <https://postmarkapp.com/developer/api/overview#error-codes>,
//! <https://postmarkapp.com/developer/api/email-api>,
//! <https://postmarkapp.com/developer/api/server-api> and
//! <https://postmarkapp.com/developer/api/messages-api>.

use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::tests_support::{
    body, closed_port, optional_mail, provider, sender, service_mail, Play, Seen, RECIPIENT,
    SECRET_CODE,
};
use crate::{AccountCheck, EmailManager, MailStream, MailStreams};

const TOKEN: &str = "super-secret-postmark-token";
const ACCEPTED: &str = r#"{
  "To": "receiver@example.com",
  "SubmittedAt": "2014-02-17T07:25:01.4178645-05:00",
  "MessageID": "0a129aee-e1cd-480d-b08d-4f48548ff48d",
  "ErrorCode": 0,
  "Message": "OK"
}"#;

fn config(url: &str, stream: &str) -> PostmarkConfig {
    PostmarkConfig::new(TOKEN, stream).with_base_url(url)
}

fn adapter(url: &str) -> PostmarkAdapter {
    PostmarkAdapter::new(&config(url, "outbound")).unwrap()
}

fn refusal(code: i64) -> String {
    json!({ "ErrorCode": code, "Message": format!("Refused for {RECIPIENT}") }).to_string()
}

async fn deliver(play: Play) -> (DeliveryOutcome, Seen) {
    let (url, seen) = provider(play).await;
    let outcome = adapter(&url).deliver(&sender(), &service_mail()).await;
    (outcome, seen)
}

#[tokio::test]
async fn an_accepted_message_carries_our_id_stream_and_headers() {
    let (url, seen) = provider(Play::Reply(200, ACCEPTED.into())).await;
    let message = optional_mail();
    let outcome = adapter(&url).deliver(&sender(), &message).await;
    assert_eq!(
        outcome,
        DeliveryOutcome::Accepted {
            provider_message_id: Some("0a129aee-e1cd-480d-b08d-4f48548ff48d".into())
        }
    );

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let mut sent = body(&seen[0]);
    let mut headers = sent["Headers"].take();
    headers
        .as_array_mut()
        .unwrap()
        .sort_by_key(|header| header["Name"].to_string());
    assert_eq!(
        headers,
        json!([
            { "Name": "List-Unsubscribe", "Value": "<https://app.example.com/u/token-2342>" },
            { "Name": "List-Unsubscribe-Post", "Value": "List-Unsubscribe=One-Click" },
        ])
    );
    assert_eq!(
        sent,
        json!({
            "From": "Acme <sender@example.com>",
            "To": RECIPIENT,
            "Subject": "Hello",
            "TextBody": SECRET_CODE,
            "HtmlBody": format!("<p>{SECRET_CODE}</p>"),
            "Headers": null,
            "MessageStream": "outbound",
            "Metadata": { "underlay-message-id": message.message_id().to_string() },
            "TrackOpens": false,
            "TrackLinks": "None",
        })
    );
    assert!(MESSAGE_ID_FIELD.len() <= 20, "Postmark's limit on a name");
}

#[tokio::test]
async fn each_documented_reply_has_one_outcome() {
    use OutcomeReason as Why;

    for (status, code, expected) in [
        (401, 10, DeliveryOutcome::not_ready(Why::Credentials)),
        (503, 100, DeliveryOutcome::try_later(Why::ProviderBusy)),
        (500, 101, DeliveryOutcome::unknown(Why::UnclearReply)),
        (422, 11, DeliveryOutcome::refused(Why::InvalidMessage)),
        (422, 300, DeliveryOutcome::refused(Why::InvalidMessage)),
        (422, 402, DeliveryOutcome::refused(Why::InvalidMessage)),
        (422, 403, DeliveryOutcome::refused(Why::InvalidMessage)),
        (422, 406, DeliveryOutcome::refused(Why::ProviderBlocked)),
        (422, 400, DeliveryOutcome::not_ready(Why::Sender)),
        (422, 412, DeliveryOutcome::not_ready(Why::Account)),
        (422, 413, DeliveryOutcome::not_ready(Why::Account)),
        (422, 422, DeliveryOutcome::not_ready(Why::Account)),
        (422, 1235, DeliveryOutcome::not_ready(Why::Settings)),
        (422, 1236, DeliveryOutcome::not_ready(Why::Settings)),
        (422, 1480, DeliveryOutcome::not_ready(Why::Settings)),
        (413, 0, DeliveryOutcome::refused(Why::TooLarge)),
        (429, 0, DeliveryOutcome::try_later(Why::RateLimited)),
        // Not a pair Postmark documents for sending.
        (200, 406, DeliveryOutcome::unknown(Why::UnclearReply)),
        (422, 9999, DeliveryOutcome::unknown(Why::UnclearReply)),
        (503, 0, DeliveryOutcome::unknown(Why::UnclearReply)),
        (404, 0, DeliveryOutcome::unknown(Why::UnclearReply)),
        (307, 0, DeliveryOutcome::unknown(Why::UnclearReply)),
    ] {
        let (outcome, seen) = deliver(Play::Reply(status, refusal(code))).await;
        assert_eq!(outcome, expected, "HTTP {status}, code {code}");
        assert_eq!(seen.lock().unwrap().len(), 1, "one call, never a retry");
        assert!(!format!("{outcome:?}").contains(RECIPIENT));
    }
}

#[tokio::test]
async fn an_unreadable_reply_is_unknown() {
    for body in [
        "<html>Bad gateway</html>".to_owned(),
        r#"{ "ErrorCode": 0, "Message": "OK" }"#.to_owned(),
        r#"{ "ErrorCode": 0, "MessageID": "" }"#.to_owned(),
        r#"{ "MessageID": "0a129aee-e1cd-480d-b08d-4f48548ff48d" }"#.to_owned(),
        format!(r#"{{ "ErrorCode": 0, "MessageID": "id for {RECIPIENT}" }}"#),
    ] {
        let (outcome, _) = deliver(Play::Reply(200, body.clone())).await;
        assert_eq!(
            outcome,
            DeliveryOutcome::unknown(OutcomeReason::UnclearReply),
            "{body}"
        );
    }
    // The reply stops half way through its body.
    let half = "HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{ \"ErrorCode\": 0,";
    let (outcome, _) = deliver(Play::Raw(half.into())).await;
    assert_eq!(
        outcome,
        DeliveryOutcome::unknown(OutcomeReason::UnclearReply)
    );
}

#[tokio::test]
async fn the_wait_comes_from_the_provider() {
    for (header, wait) in [
        ("30", Some(Duration::from_secs(30))),
        ("999999999", None),
        ("Wed, 21 Oct 2026 07:28:00 GMT", None),
    ] {
        let raw =
            format!("HTTP/1.1 429 X\r\nRetry-After: {header}\r\nContent-Length: 2\r\n\r\n{{}}");
        let (outcome, _) = deliver(Play::Raw(raw)).await;
        assert_eq!(
            outcome,
            DeliveryOutcome::TryLater {
                reason: OutcomeReason::RateLimited,
                wait
            }
        );
    }
}

#[tokio::test]
async fn a_timeout_after_handover_is_unknown_and_never_try_later() {
    let (url, seen) = provider(Play::Silence).await;
    let config = config(&url, "outbound").with_timeout(Duration::from_millis(300));
    let outcome = PostmarkAdapter::new(&config)
        .unwrap()
        .deliver(&sender(), &service_mail())
        .await;
    assert_eq!(outcome, DeliveryOutcome::unknown(OutcomeReason::TimedOut));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_connection_cut_during_or_after_handover_is_unknown() {
    for play in [Play::CutDuring, Play::CutAfter] {
        let (outcome, seen) = deliver(play).await;
        assert_eq!(
            outcome,
            DeliveryOutcome::unknown(OutcomeReason::ConnectionLost)
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_connection_that_never_opened_is_try_later() {
    let refused = format!("http://{}", closed_port().await);
    // Accepts the socket and never finishes the TLS handshake.
    let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let handshake = format!("https://{}", stalled.local_addr().unwrap());
    for url in [refused, handshake] {
        let config = config(&url, "outbound").with_timeout(Duration::from_millis(600));
        let outcome = PostmarkAdapter::new(&config)
            .unwrap()
            .deliver(&sender(), &service_mail())
            .await;
        assert_eq!(
            outcome,
            DeliveryOutcome::try_later(OutcomeReason::ConnectFailed),
            "{url}"
        );
    }
}

#[tokio::test]
async fn a_long_configured_timeout_is_held_to_the_call_time() {
    let config = config("http://127.0.0.1:1", "outbound").with_timeout(Duration::from_secs(600));
    let adapter = PostmarkAdapter::new(&config).unwrap();
    assert_eq!(adapter.call_time, PROVIDER_CALL_TIME);
}

#[tokio::test]
async fn lookup_finds_only_a_message_with_our_id() {
    let ours = Uuid::now_v7();
    let listed = |id: Uuid| {
        json!({
            "TotalCount": 1,
            "Messages": [{
                "Tag": "Invitation",
                "MessageID": "0ac29aee-e1cd-480d-b08d-4f48548ff48d",
                "MessageStream": "outbound",
                "To": [{ "Email": RECIPIENT, "Name": null }],
                "Status": "Sent",
                "Metadata": { "underlay-message-id": id.to_string() },
                "Sandboxed": false
            }]
        })
        .to_string()
    };
    let (url, seen) = provider(Play::Reply(200, listed(ours))).await;
    assert_eq!(
        adapter(&url).lookup(ours).await,
        MessageLookup::Found {
            provider_message_id: "0ac29aee-e1cd-480d-b08d-4f48548ff48d".into()
        }
    );
    let line = seen.lock().unwrap()[0].lines().next().unwrap().to_owned();
    assert_eq!(
        line,
        format!(
            "GET /messages/outbound?count=1&offset=0&messagestream=outbound\
             &metadata_underlay-message-id={ours} HTTP/1.1"
        )
    );

    for (play, expected) in [
        // As if Postmark had ignored the filter.
        (
            Play::Reply(200, listed(Uuid::now_v7())),
            MessageLookup::NotFound,
        ),
        (
            Play::Reply(200, r#"{ "TotalCount": 0, "Messages": [] }"#.into()),
            MessageLookup::NotFound,
        ),
        (Play::Reply(401, refusal(10)), MessageLookup::Unavailable),
        (Play::Reply(404, listed(ours)), MessageLookup::Unavailable),
        (Play::Reply(422, listed(ours)), MessageLookup::Unavailable),
        (
            Play::Reply(200, "<html>".into()),
            MessageLookup::Unavailable,
        ),
    ] {
        let (url, _) = provider(play).await;
        assert_eq!(adapter(&url).lookup(ours).await, expected);
    }
}

#[tokio::test]
async fn the_guard_reads_the_servers_delivery_type() {
    let server = |delivery_type: &str| {
        json!({
            "ID": 1,
            "Name": "Staging Testing",
            "ApiTokens": [TOKEN],
            "Color": "red",
            "SmtpApiActivated": true,
            "DeliveryType": delivery_type,
            "ServerLink": "https://postmarkapp.com/servers/1/streams"
        })
        .to_string()
    };
    for (play, expected) in [
        (Play::Reply(200, server("Sandbox")), MailAccount::Test),
        (Play::Reply(200, server("Live")), MailAccount::Live),
        (Play::Reply(200, server("sandbox")), MailAccount::Unknown),
        (Play::Reply(200, "{}".into()), MailAccount::Unknown),
        (Play::Reply(200, "<html>".into()), MailAccount::Unknown),
        (Play::Reply(401, server("Sandbox")), MailAccount::Unknown),
        // Only `check_stream` reads a refusal as an answer.
        (Play::Reply(404, server("Sandbox")), MailAccount::Unknown),
        (Play::Reply(422, server("Live")), MailAccount::Unknown),
        (Play::CutAfter, MailAccount::Unknown),
    ] {
        let (url, seen) = provider(play).await;
        assert_eq!(adapter(&url).account().await, expected);
        let request = seen.lock().unwrap()[0].clone();
        assert!(request.starts_with("GET /server HTTP/1.1"), "{request}");
        assert!(request.contains(&format!("{TOKEN_HEADER}: {TOKEN}")));

        let stream = MailStream::new(Arc::new(adapter(&url)), sender(), AccountCheck::MustBeTest);
        let result = MailStreams::start(stream, None).await;
        assert_eq!(result.is_ok(), expected == MailAccount::Test);
        if let Err(error) = result {
            let text = format!("{error} {error:?}");
            assert!(!text.contains(TOKEN), "{text}");
            assert!(text.contains("postmark") && text.contains("outbound"));
        }
    }
}

#[tokio::test]
async fn the_stream_must_exist_and_suit_its_mail() {
    // Recorded from <https://postmarkapp.com/developer/api/message-streams-api>.
    let stream = |kind: &str| {
        json!({
            "ID": "outbound", "ServerID": 1, "Name": "Codes", "Description": "",
            "MessageStreamType": kind, "CreatedAt": "2020-07-01T00:00:00-04:00",
            "UpdatedAt": null, "ArchivedAt": null, "ExpectedPurgeDate": null
        })
        .to_string()
    };
    for (play, service, optional) in [
        (Play::Reply(200, stream("Transactional")), "ready", "ready"),
        (Play::Reply(200, stream("Broadcasts")), "wrong", "ready"),
        (Play::Reply(200, stream("Inbound")), "wrong", "wrong"),
        (Play::Reply(422, refusal(1226)), "wrong", "wrong"),
        (Play::Reply(404, refusal(1226)), "wrong", "wrong"),
        (Play::Reply(200, stream("Later")), "unread", "unread"),
        (Play::Reply(401, refusal(10)), "unread", "unread"),
        (Play::CutAfter, "unread", "unread"),
    ] {
        let (url, seen) = provider(play).await;
        for (kind, expected) in [
            (MessageKind::Service, service),
            (MessageKind::Optional, optional),
        ] {
            let answer = match adapter(&url).check_stream(kind).await {
                StreamCheck::Ready => "ready",
                StreamCheck::Wrong(_) => "wrong",
                StreamCheck::Unread => "unread",
            };
            assert_eq!(answer, expected, "{kind}");
        }
        let request = seen.lock().unwrap()[0].clone();
        assert!(
            request.starts_with("GET /message-streams/outbound HTTP"),
            "{request}"
        );
    }
}

#[tokio::test]
async fn the_streams_list_is_read_with_its_dates_or_not_at_all() {
    // Recorded from <https://postmarkapp.com/developer/api/suppressions-api>.
    let listed = |address: &str, reason: &str, at: &str| {
        json!({
            "EmailAddress": address, "SuppressionReason": reason, "Origin": "Recipient",
            "CreatedAt": at
        })
    };
    let dump = |rows: serde_json::Value| json!({ "Suppressions": rows }).to_string();
    let since = "2019-12-17T10:00:00Z".parse().unwrap();
    let (url, seen) = provider(Play::Reply(
        200,
        dump(json!([
            listed(
                "early@example.com",
                "HardBounce",
                "2019-12-17T04:59:59-05:00"
            ),
            listed(
                "bounced@example.com",
                "HardBounce",
                "2019-12-17T05:00:00-05:00"
            ),
            listed(
                "annoyed@example.com",
                "SpamComplaint",
                "2019-12-17T08:58:33-05:00"
            ),
            listed(
                "left@example.com",
                "ManualSuppression",
                "2019-12-18T08:58:33-05:00"
            )
        ])),
    ))
    .await;
    let ProviderStops::Listed(stops) = adapter(&url).stops_since(since).await else {
        panic!("expected a list");
    };
    let found: Vec<_> = stops
        .iter()
        .map(|stop| (stop.address.email.as_str(), stop.reason))
        .collect();
    assert_eq!(
        found,
        [
            ("bounced@example.com", ProviderStopReason::HardBounce),
            ("annoyed@example.com", ProviderStopReason::Complaint),
            ("left@example.com", ProviderStopReason::Unsubscribed),
        ]
    );
    let request = seen.lock().unwrap()[0].clone();
    assert!(
        request.starts_with(
            "GET /message-streams/outbound/suppressions/dump?fromdate=2019-12-16 HTTP"
        ),
        "{request}"
    );

    for play in [
        Play::Reply(422, dump(json!([]))),
        Play::Reply(200, "{}".into()),
        Play::Reply(
            200,
            dump(json!([listed(
                "no address",
                "HardBounce",
                "2019-12-18T08:58:33-05:00"
            )])),
        ),
        Play::CutAfter,
    ] {
        let (url, _) = provider(play).await;
        assert_eq!(
            adapter(&url).stops_since(since).await,
            ProviderStops::Unavailable
        );
    }
}

#[tokio::test]
async fn a_huge_reply_is_not_read_to_the_end() {
    let huge =
        json!({ "ErrorCode": 0, "MessageID": "abc", "Padding": "x".repeat(MAX_REPLY_BYTES) });
    let (outcome, _) = deliver(Play::Reply(200, huge.to_string())).await;
    assert_eq!(
        outcome,
        DeliveryOutcome::unknown(OutcomeReason::UnclearReply)
    );
}

// `send`, which stays until the closing release of contract 061.

fn email() -> Email {
    Email::builder()
        .from(sender())
        .to(EmailAddress::new(RECIPIENT).unwrap())
        .reply_to(EmailAddress::new("office@example.com").unwrap())
        .subject("Hello")
        .text_body("Text")
        .html_body("<p>HTML</p>")
        .header("List-Unsubscribe", "<https://app.example.com/u>")
        .build()
        .unwrap()
}

async fn send(play: Play) -> EmailResult<SendResult> {
    let (url, _) = provider(play).await;
    adapter(&url).send(&email()).await
}

#[tokio::test]
async fn sends_the_message_and_returns_postmarks_message_id() {
    let (url, seen) = provider(Play::Reply(200, ACCEPTED.into())).await;
    let email = email();
    let result = adapter(&url).send(&email).await.unwrap();
    assert!(result.success);
    assert_eq!(result.email_id, email.id);
    assert_eq!(
        result.message_id.as_deref(),
        Some("0a129aee-e1cd-480d-b08d-4f48548ff48d")
    );

    let seen = seen.lock().unwrap();
    assert!(seen[0].contains(&format!("{TOKEN_HEADER}: {TOKEN}")));
    assert_eq!(
        body(&seen[0]),
        json!({
            "From": "Acme <sender@example.com>",
            "To": RECIPIENT,
            "ReplyTo": "office@example.com",
            "Subject": "Hello",
            "TextBody": "Text",
            "HtmlBody": "<p>HTML</p>",
            "Headers": [{ "Name": "List-Unsubscribe", "Value": "<https://app.example.com/u>" }],
            "MessageStream": "outbound",
        })
    );
}

#[tokio::test]
async fn each_manager_stays_on_its_own_stream() {
    let (url, seen) = provider(Play::Reply(200, ACCEPTED.into())).await;
    let manager = |stream: &str| {
        EmailManager::new(
            Arc::new(PostmarkAdapter::new(&config(&url, stream)).unwrap()),
            sender(),
        )
    };
    manager("broadcast").send(&email()).await.unwrap();
    manager("outbound")
        .send_email(
            EmailAddress::new(RECIPIENT).unwrap(),
            "Code",
            "123456",
            None,
        )
        .await
        .unwrap();

    let streams: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|request| body(request)["MessageStream"].clone())
        .collect();
    assert_eq!(streams, ["broadcast", "outbound"]);
}

#[tokio::test]
async fn postmark_errors_map_to_email_errors() {
    let reply = |status, code| Play::Reply(status, refusal(code));
    assert!(matches!(
        send(reply(401, 10)).await,
        Err(EmailError::AuthenticationFailed(_))
    ));
    assert!(matches!(
        send(reply(429, 0)).await,
        Err(EmailError::RateLimited(_))
    ));
    assert!(matches!(
        send(reply(422, 406)).await,
        Err(EmailError::Rejected(message)) if message == "Postmark error 406 (HTTP 422)"
    ));
    assert!(matches!(
        send(reply(422, 300)).await,
        Err(EmailError::Rejected(_))
    ));
    assert!(matches!(
        send(reply(422, 400)).await,
        Err(EmailError::ConfigError(_))
    ));
    assert!(matches!(
        send(reply(503, 100)).await,
        Err(EmailError::AdapterUnavailable(_))
    ));
    assert!(matches!(
        send(Play::Reply(500, "oops".into())).await,
        Err(EmailError::TransportError(_))
    ));
    assert!(matches!(
        send(Play::Reply(200, r#"{ "ErrorCode": 0 }"#.into())).await,
        Err(EmailError::TransportError(_))
    ));
}

#[tokio::test]
async fn a_slow_reply_times_out_after_one_attempt() {
    let (url, seen) = provider(Play::Silence).await;
    let config = config(&url, "outbound").with_timeout(Duration::from_millis(200));
    let error = PostmarkAdapter::new(&config)
        .unwrap()
        .send(&email())
        .await
        .unwrap_err();
    assert!(matches!(error, EmailError::TransportError(_)), "{error}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_unreachable_server_is_a_connection_failure() {
    let url = format!("http://{}", closed_port().await);
    let error = adapter(&url).send(&email()).await.unwrap_err();
    assert!(matches!(error, EmailError::ConnectionFailed(_)), "{error}");
}

#[tokio::test]
async fn the_token_never_reaches_debug_output_or_errors() {
    let config = config("http://127.0.0.1:1", "outbound");
    let adapter = PostmarkAdapter::new(&config).unwrap();
    let error = adapter.send(&email()).await.unwrap_err();
    for text in [
        format!("{config:?}"),
        format!("{adapter:?}"),
        format!("{error} {error:?}"),
    ] {
        assert!(!text.contains(TOKEN), "{text}");
    }
    assert!(format!("{config:?}").contains("[REDACTED]"));

    let unusable = PostmarkConfig::new(format!("{TOKEN}\n{TOKEN}"), "outbound");
    let error = PostmarkAdapter::new(&unusable).unwrap_err();
    assert!(!format!("{error:?}").contains(TOKEN));
    assert!(PostmarkAdapter::new(&PostmarkConfig::new(" ", "outbound")).is_err());
    assert!(PostmarkAdapter::new(&PostmarkConfig::new(TOKEN, " ")).is_err());
}

#[tokio::test]
async fn unsafe_headers_are_refused_before_any_request() {
    let (url, seen) = provider(Play::Reply(200, ACCEPTED.into())).await;
    let adapter = adapter(&url);
    for (name, value) in [
        ("X-Note", "one\r\nBcc: victim@example.com"),
        ("Bad Name", "value"),
        ("", "value"),
        ("Subject", "override"),
        ("X-PM-Message-Stream", "broadcast"),
    ] {
        let mut email = email();
        email.headers.insert(name.into(), value.into());
        assert!(
            matches!(adapter.send(&email).await, Err(EmailError::ConfigError(_))),
            "{name}"
        );
    }
    let mut duplicate = email();
    duplicate.headers.insert("X-Note".into(), "a".into());
    duplicate.headers.insert("x-note".into(), "b".into());
    assert!(adapter.send(&duplicate).await.is_err());
    let mut subject = email();
    subject.subject = "Hi\nBcc: victim@example.com".into();
    assert!(adapter.send(&subject).await.is_err());
    let mut recipient = email();
    recipient.to[0].name = Some("A\r\nB".into());
    assert!(adapter.send(&recipient).await.is_err());
    assert!(seen.lock().unwrap().is_empty());
}
