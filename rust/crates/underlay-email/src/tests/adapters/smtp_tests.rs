use super::*;

#[test]
fn test_smtp_config_builder() {
    let default_config = SmtpConfig::new("smtp.example.com");
    assert_eq!(default_config.timeout(), std::time::Duration::from_secs(30));

    let config = SmtpConfig::new("smtp.example.com")
        .with_port(587)
        .with_credentials("user", "pass")
        .with_tls_mode(TlsMode::Required)
        .with_timeout(std::time::Duration::from_secs(12));

    assert_eq!(config.host(), "smtp.example.com");
    assert_eq!(config.port(), 587);
    assert_eq!(config.username(), Some("user"));
    assert_eq!(config.password(), Some("pass"));
    assert_eq!(config.timeout(), std::time::Duration::from_secs(12));
}

#[test]
fn test_to_mailbox() {
    let addr = EmailAddress::new("user@example.com").unwrap();
    let mailbox = SmtpAdapter::to_mailbox(&addr).unwrap();
    assert_eq!(mailbox.email.to_string(), "user@example.com");
    assert!(mailbox.name.is_none());

    let addr_with_name = EmailAddress::with_name("user@example.com", "John Doe").unwrap();
    let mailbox_with_name = SmtpAdapter::to_mailbox(&addr_with_name).unwrap();
    assert_eq!(mailbox_with_name.name, Some("John Doe".to_string()));
}

#[test]
fn test_build_message_text_only() {
    let email = Email::builder()
        .from(EmailAddress::new("sender@example.com").unwrap())
        .to(EmailAddress::new("recipient@example.com").unwrap())
        .subject("Test Subject")
        .header("X-Trace", "smtp-test")
        .text_body("Hello, World!")
        .build()
        .unwrap();

    let message = SmtpAdapter::build_message(&email, false).unwrap();
    assert_eq!(message.headers().get_raw("X-Trace"), Some("smtp-test"));
}

#[test]
fn test_build_message_multipart() {
    let email = Email::builder()
        .from(EmailAddress::new("sender@example.com").unwrap())
        .to(EmailAddress::new("recipient@example.com").unwrap())
        .subject("Test Subject")
        .text_body("Hello, World!")
        .html_body("<h1>Hello, World!</h1>")
        .build()
        .unwrap();

    let message = SmtpAdapter::build_message(&email, false).unwrap();
    assert!(message.headers().get_raw("Subject").is_some());
}

#[tokio::test]
async fn smtp_timeout_bounds_send_and_health_check_when_server_stalls_after_connect() {
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    // Accept TCP connections and hold them open without sending an SMTP greeting.
    let server = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
        }
    });

    let config = SmtpConfig::new("127.0.0.1")
        .with_port(port)
        .with_tls_mode(TlsMode::None)
        .with_timeout(Duration::from_millis(100));
    let adapter = SmtpAdapter::new(&config).unwrap();

    let email = Email::builder()
        .from(EmailAddress::new("sender@example.com").unwrap())
        .to(EmailAddress::new("recipient@example.com").unwrap())
        .subject("Timeout Test")
        .text_body("Body")
        .build()
        .unwrap();

    let send_result = tokio::time::timeout(Duration::from_secs(2), adapter.send(&email))
        .await
        .expect("send must not hang past configured timeout");
    assert!(
        matches!(send_result, Err(EmailError::ConnectionFailed(ref msg)) if msg.contains("timed out")),
        "expected ConnectionFailed timeout error, got {send_result:?}"
    );

    let health_result = tokio::time::timeout(Duration::from_secs(2), adapter.health_check())
        .await
        .expect("health_check must not hang past configured timeout");
    assert!(
        matches!(health_result, Err(EmailError::ConnectionFailed(ref msg)) if msg.contains("timed out")),
        "expected ConnectionFailed timeout error, got {health_result:?}"
    );

    server.abort();
}

mod deliver {
    //! Replies follow RFC 5321 and the enhanced codes of RFC 3463 and RFC 4954.

    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::super::*;
    use crate::tests_support::{closed_port, optional_mail, sender, service_mail, RECIPIENT};
    use crate::{EmailContent, MessageKind};

    /// What a scripted server does when it reaches a step.
    #[derive(Clone, Copy, PartialEq)]
    enum Then {
        Say(&'static str),
        Hang,
        Close,
    }

    /// A server that behaves until one step, then does something else.
    async fn server(step: &'static str, then: Then) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let lines = seen.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(talk(socket, step, then, lines.clone()));
            }
        });
        (port, seen)
    }

    async fn talk(
        socket: tokio::net::TcpStream,
        step: &'static str,
        then: Then,
        seen: Arc<Mutex<Vec<String>>>,
    ) {
        let mut socket = BufReader::new(socket);
        let mut now = "GREETING".to_owned();
        loop {
            let reply = if now == step {
                match then {
                    Then::Say(reply) => reply,
                    Then::Close => return,
                    Then::Hang => {
                        let mut rest = Vec::new();
                        let _ = socket.read_to_end(&mut rest).await;
                        return;
                    }
                }
            } else {
                match now.as_str() {
                    "GREETING" => "220 mail.example.com ESMTP",
                    "EHLO" => "250-mail.example.com\r\n250-8BITMIME\r\n250 AUTH PLAIN",
                    "AUTH" => "235 2.7.0 Authentication successful",
                    "DATA" => "354 End data with <CR><LF>.<CR><LF>",
                    "QUIT" => "221 2.0.0 Bye",
                    _ => "250 2.0.0 OK",
                }
            };
            if socket
                .write_all(format!("{reply}\r\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
            let content = now == "DATA" && reply.starts_with("354");
            let mut text = String::new();
            loop {
                match socket.read_line(&mut text).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) if !content || text.ends_with("\r\n.\r\n") => break,
                    Ok(_) => {}
                }
            }
            now = if content {
                "CONTENT".into()
            } else {
                text.split([' ', '\r']).next().unwrap().to_owned()
            };
            seen.lock().unwrap().push(text);
        }
    }

    fn adapter(port: u16) -> SmtpAdapter {
        let config = SmtpConfig::new("127.0.0.1")
            .with_port(port)
            .with_tls_mode(TlsMode::None)
            .with_credentials("mailer", "smtp-password")
            .with_timeout(Duration::from_millis(600));
        SmtpAdapter::new(&config).unwrap()
    }

    async fn deliver(step: &'static str, then: Then) -> DeliveryOutcome {
        let (port, seen) = server(step, then).await;
        let outcome = adapter(port).deliver(&sender(), &service_mail()).await;
        let handed_over = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains("Subject:"))
            .count();
        assert!(handed_over <= 1, "never a second copy");
        outcome
    }

    #[tokio::test]
    async fn an_accepted_message_carries_our_id_and_one_recipient() {
        let (port, seen) = server("", Then::Close).await;
        let message = optional_mail();
        assert_eq!(message.kind(), MessageKind::Optional);
        let outcome = adapter(port).deliver(&sender(), &message).await;
        assert_eq!(
            outcome,
            DeliveryOutcome::Accepted {
                provider_message_id: None
            }
        );
        let seen = seen.lock().unwrap();
        let recipients: Vec<_> = seen
            .iter()
            .filter(|line| line.starts_with("RCPT"))
            .collect();
        assert_eq!(recipients, [&format!("RCPT TO:<{RECIPIENT}>\r\n")]);
        let content = seen.iter().find(|line| line.contains("Subject:")).unwrap();
        for expected in [
            format!("underlay-message-id: {}", message.message_id()),
            format!("Message-ID: <{}@underlay>", message.message_id()),
            "List-Unsubscribe: <https://app.example.com/u/token-2342>".into(),
            "List-Unsubscribe-Post: List-Unsubscribe=One-Click".into(),
        ] {
            assert!(content.contains(&expected), "{expected}\n{content}");
        }
    }

    #[tokio::test]
    async fn a_repeat_to_a_server_that_refuses_duplicates_is_the_same_to_the_byte() {
        let content = EmailContent::new("Receipt", "Thank you")
            .unwrap()
            .with_html("<p>Thank you</p>");
        let to = EmailAddress::new(RECIPIENT).unwrap();
        let message = OutgoingEmail::service(uuid::Uuid::now_v7(), to, content).unwrap();
        let mut sent = Vec::new();
        for on in [true, true, false] {
            let (port, seen) = server("", Then::Close).await;
            let mut config = SmtpConfig::new("127.0.0.1")
                .with_port(port)
                .with_tls_mode(TlsMode::None)
                .with_credentials("mailer", "smtp-password");
            if on {
                config = config.with_resend_refusing_duplicates();
            }
            let adapter = SmtpAdapter::new(&config).unwrap();
            assert_eq!(adapter.supports().refuses_duplicates_for.is_some(), on);
            adapter.deliver(&sender(), &message).await;
            let content = seen
                .lock()
                .unwrap()
                .iter()
                .find(|line| line.contains("Subject:"))
                .cloned();
            sent.push(content.unwrap());
            if sent.len() == 1 {
                // The time in the header must not follow the clock.
                tokio::time::sleep(Duration::from_millis(1100)).await;
            }
        }
        let key = format!("Resend-Idempotency-Key: {}", message.message_id());
        assert!(sent[0].contains(&key), "{}", sent[0]);
        assert_eq!(sent[0], sent[1]);
        assert!(!sent[2].contains("Idempotency"), "off unless asked for");
    }

    #[tokio::test]
    async fn permanent_and_temporary_refusals_are_told_apart_at_every_step() {
        use OutcomeReason as Why;

        for (step, reply, expected) in [
            (
                "GREETING",
                "554 5.7.1 No service for you",
                DeliveryOutcome::not_ready(Why::Settings),
            ),
            (
                "GREETING",
                "421 4.3.2 Shutting down",
                DeliveryOutcome::try_later(Why::ProviderBusy),
            ),
            (
                "AUTH",
                "535 5.7.8 Authentication credentials invalid",
                DeliveryOutcome::not_ready(Why::Credentials),
            ),
            (
                "AUTH",
                "454 4.7.0 Temporary authentication failure",
                DeliveryOutcome::try_later(Why::ProviderBusy),
            ),
            (
                "MAIL",
                "550 5.7.1 Sender not allowed",
                DeliveryOutcome::not_ready(Why::Sender),
            ),
            (
                "MAIL",
                "530 5.7.0 Authentication required",
                DeliveryOutcome::not_ready(Why::Credentials),
            ),
            (
                "RCPT",
                "550 5.1.1 No such user",
                DeliveryOutcome::refused(Why::Recipient),
            ),
            (
                "RCPT",
                "450 4.2.0 Greylisted",
                DeliveryOutcome::try_later(Why::ProviderBusy),
            ),
            (
                "DATA",
                "554 5.5.1 No valid recipients",
                DeliveryOutcome::refused(Why::InvalidMessage),
            ),
            (
                "DATA",
                "250 2.0.0 OK",
                DeliveryOutcome::not_ready(Why::Settings),
            ),
            (
                "CONTENT",
                "554 5.7.1 Message refused",
                DeliveryOutcome::refused(Why::InvalidMessage),
            ),
            (
                "CONTENT",
                "552 5.3.4 Message too big",
                DeliveryOutcome::refused(Why::TooLarge),
            ),
            (
                "CONTENT",
                "451 4.3.0 Try again",
                DeliveryOutcome::try_later(Why::ProviderBusy),
            ),
            (
                "CONTENT",
                "not a reply",
                DeliveryOutcome::unknown(Why::UnclearReply),
            ),
            (
                "CONTENT",
                "354 Go on",
                DeliveryOutcome::unknown(Why::UnclearReply),
            ),
        ] {
            assert_eq!(
                deliver(step, Then::Say(reply)).await,
                expected,
                "{step}: {reply}"
            );
        }
    }

    #[tokio::test]
    async fn a_connection_lost_before_handover_is_try_later_and_after_is_unknown() {
        for step in ["GREETING", "EHLO", "AUTH", "MAIL", "RCPT", "DATA"] {
            assert_eq!(
                deliver(step, Then::Close).await,
                DeliveryOutcome::try_later(OutcomeReason::ConnectFailed),
                "{step}"
            );
        }
        // Lettre calls an empty reply unreadable.
        assert_eq!(
            deliver("CONTENT", Then::Close).await,
            DeliveryOutcome::unknown(OutcomeReason::UnclearReply)
        );
        let closed = adapter(closed_port().await.port());
        assert_eq!(
            closed.deliver(&sender(), &service_mail()).await,
            DeliveryOutcome::try_later(OutcomeReason::ConnectFailed)
        );
    }

    #[tokio::test]
    async fn a_timeout_once_connected_is_unknown_and_never_try_later() {
        for step in ["GREETING", "MAIL", "DATA", "CONTENT"] {
            assert_eq!(
                deliver(step, Then::Hang).await,
                DeliveryOutcome::unknown(OutcomeReason::TimedOut),
                "{step}"
            );
        }
    }

    #[tokio::test]
    async fn a_server_that_cannot_be_reached_is_try_later_however_many_addresses_it_has() {
        let never_opened = DeliveryOutcome::try_later(OutcomeReason::ConnectFailed);
        let unknown_name = SmtpAdapter::new(&SmtpConfig::new("mail.invalid")).unwrap();
        assert_eq!(
            unknown_name.deliver(&sender(), &service_mail()).await,
            never_opened
        );

        // Documentation addresses, where nothing answers.
        let addresses: Vec<SocketAddr> = (1..=8)
            .map(|last| SocketAddr::from(([192, 0, 2, last], 2525)))
            .collect();
        let direct = adapter(2525).direct;
        let started = std::time::Instant::now();
        assert_eq!(direct.open(&addresses).await.err(), Some(never_opened));
        assert!(started.elapsed() < direct.call_time);
    }

    #[tokio::test]
    async fn a_sender_the_server_would_not_understand_is_a_settings_fault() {
        let (port, seen) = server("", Then::Close).await;
        for address in ["büro@example.com", "a..b@example.com"] {
            let from = EmailAddress::new(address).unwrap();
            assert_eq!(
                adapter(port).deliver(&from, &service_mail()).await,
                DeliveryOutcome::not_ready(OutcomeReason::Sender),
                "{address}"
            );
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_goodbye_does_not_undo_an_accepted_message() {
        for then in [Then::Hang, Then::Close] {
            assert_eq!(deliver("QUIT", then).await.as_str(), "accepted");
        }
    }

    #[tokio::test]
    async fn a_server_without_tls_never_sees_credentials_or_the_message() {
        let (port, seen) = server("", Then::Close).await;
        let config = SmtpConfig::new("127.0.0.1")
            .with_port(port)
            .with_credentials("mailer", "smtp-password");
        let adapter = SmtpAdapter::new(&config).unwrap();
        assert_eq!(
            adapter.deliver(&sender(), &service_mail()).await,
            DeliveryOutcome::not_ready(OutcomeReason::Settings)
        );
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .all(|line| line.starts_with("EHLO") || line.starts_with("QUIT")));
    }
}
