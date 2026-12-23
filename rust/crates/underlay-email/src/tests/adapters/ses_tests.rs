use super::*;
use crate::types::EmailAddress;

#[test]
fn test_build_content_text_only() {
    let email = Email::builder()
        .from(EmailAddress::new("sender@example.com").unwrap())
        .to(EmailAddress::new("recipient@example.com").unwrap())
        .subject("Test Subject")
        .header("X-Trace", "ses-test")
        .text_body("Hello, World!")
        .build()
        .unwrap();

    let content = SesAdapter::build_content(&email).unwrap();
    let headers = content.simple().unwrap().headers();
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0].name(), "X-Trace");
    assert_eq!(headers[0].value(), "ses-test");
}

#[test]
fn test_build_content_html_only() {
    let email = Email::builder()
        .from(EmailAddress::new("sender@example.com").unwrap())
        .to(EmailAddress::new("recipient@example.com").unwrap())
        .subject("Test Subject")
        .html_body("<h1>Hello, World!</h1>")
        .build()
        .unwrap();

    let content = SesAdapter::build_content(&email).unwrap();
    assert!(content.simple().is_some());
}

#[test]
fn test_build_content_multipart() {
    let email = Email::builder()
        .from(EmailAddress::new("sender@example.com").unwrap())
        .to(EmailAddress::new("recipient@example.com").unwrap())
        .subject("Test Subject")
        .text_body("Hello, World!")
        .html_body("<h1>Hello, World!</h1>")
        .build()
        .unwrap();

    let content = SesAdapter::build_content(&email).unwrap();
    assert!(content.simple().is_some());
}

#[test]
fn test_build_destination() {
    let email = Email::builder()
        .from(EmailAddress::new("sender@example.com").unwrap())
        .to(EmailAddress::new("to1@example.com").unwrap())
        .to(EmailAddress::new("to2@example.com").unwrap())
        .cc(EmailAddress::new("cc@example.com").unwrap())
        .bcc(EmailAddress::new("bcc@example.com").unwrap())
        .subject("Test")
        .text_body("Hello")
        .build()
        .unwrap();

    let destination = SesAdapter::build_destination(&email);
    assert_eq!(destination.to_addresses().len(), 2);
    assert_eq!(destination.cc_addresses().len(), 1);
    assert_eq!(destination.bcc_addresses().len(), 1);
}

#[test]
fn test_build_content_rejects_missing_text_and_html_bodies() {
    let mut email = Email::builder()
        .from(EmailAddress::new("sender@example.com").unwrap())
        .to(EmailAddress::new("recipient@example.com").unwrap())
        .subject("Test Subject")
        .text_body("placeholder")
        .build()
        .unwrap();
    email.text_body = None;
    email.html_body = None;

    assert!(matches!(
        SesAdapter::build_content(&email),
        Err(EmailError::MissingField("text_body or html_body"))
    ));
}

mod deliver {
    //! Error names and statuses are those in the SES v2 `SendEmail` reference
    //! and its shared errors.

    use serde_json::json;
    use underlay_core::aws::AwsConfig;

    use super::super::*;
    use crate::tests_support::{
        body, closed_port, optional_mail, provider, sender, service_mail, Play, Seen, RECIPIENT,
    };

    async fn adapter(url: &str) -> SesAdapter {
        let config = AwsConfig::new("eu-west-2")
            .with_endpoint(url)
            .with_static_credentials("AKIAEXAMPLE", "secret-example")
            .load()
            .await;
        SesAdapter::from_aws_config(&config, Some("codes".into()))
    }

    async fn deliver(play: Play) -> (DeliveryOutcome, Seen) {
        let (url, seen) = provider(play).await;
        let outcome = adapter(&url)
            .await
            .deliver(&sender(), &service_mail())
            .await;
        (outcome, seen)
    }

    fn failure(status: u16, code: &str) -> Play {
        let body = json!({ "message": format!("Refused for {RECIPIENT}") }).to_string();
        Play::Raw(format!(
            "HTTP/1.1 {status} X\r\nx-amzn-ErrorType: {code}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    }

    #[tokio::test]
    async fn an_accepted_message_carries_our_id_and_configuration_set() {
        let id = "0102018f0a1b2c3d-1a2b3c4d-0000-1111-2222-333344445555-000000";
        let reply = json!({ "MessageId": id }).to_string();
        let (url, seen) = provider(Play::Reply(200, reply)).await;
        let message = optional_mail();
        let outcome = adapter(&url).await.deliver(&sender(), &message).await;
        assert_eq!(
            outcome,
            DeliveryOutcome::Accepted {
                provider_message_id: Some(id.into())
            }
        );
        let sent = body(&seen.lock().unwrap()[0]);
        assert_eq!(sent["ConfigurationSetName"], "codes");
        assert_eq!(sent["Destination"], json!({ "ToAddresses": [RECIPIENT] }));
        assert_eq!(
            sent["EmailTags"],
            json!([{ "Name": "underlay-message-id", "Value": message.message_id().to_string() }])
        );
        let headers = sent["Content"]["Simple"]["Headers"].as_array().unwrap();
        assert_eq!(headers.len(), 2);
        assert!(headers.contains(
            &json!({ "Name": "List-Unsubscribe-Post", "Value": "List-Unsubscribe=One-Click" })
        ));
    }

    #[tokio::test]
    async fn each_documented_error_has_one_outcome_and_one_call() {
        use OutcomeReason as Why;

        for (status, code, expected) in [
            (
                429,
                "TooManyRequestsException",
                DeliveryOutcome::try_later(Why::RateLimited),
            ),
            (
                400,
                "LimitExceededException",
                DeliveryOutcome::try_later(Why::RateLimited),
            ),
            (
                400,
                "ThrottlingException",
                DeliveryOutcome::try_later(Why::RateLimited),
            ),
            (
                400,
                "MessageRejected",
                DeliveryOutcome::refused(Why::InvalidMessage),
            ),
            (
                400,
                "BadRequestException",
                DeliveryOutcome::refused(Why::InvalidMessage),
            ),
            (
                400,
                "AccountSuspendedException",
                DeliveryOutcome::not_ready(Why::Account),
            ),
            (
                400,
                "SendingPausedException",
                DeliveryOutcome::not_ready(Why::Account),
            ),
            (
                400,
                "MailFromDomainNotVerifiedException",
                DeliveryOutcome::not_ready(Why::Sender),
            ),
            (
                404,
                "NotFoundException",
                DeliveryOutcome::not_ready(Why::Settings),
            ),
            (
                403,
                "AccessDeniedException",
                DeliveryOutcome::not_ready(Why::Credentials),
            ),
            (
                403,
                "SignatureDoesNotMatch",
                DeliveryOutcome::not_ready(Why::Credentials),
            ),
            (
                500,
                "InternalFailure",
                DeliveryOutcome::unknown(Why::UnclearReply),
            ),
            (
                503,
                "ServiceUnavailable",
                DeliveryOutcome::unknown(Why::UnclearReply),
            ),
            (
                503,
                "ThrottlingException",
                DeliveryOutcome::unknown(Why::UnclearReply),
            ),
            (
                400,
                "SomethingNew",
                DeliveryOutcome::unknown(Why::UnclearReply),
            ),
        ] {
            let (outcome, seen) = deliver(failure(status, code)).await;
            assert_eq!(outcome, expected, "{status} {code}");
            assert_eq!(seen.lock().unwrap().len(), 1, "{code}: never a retry");
        }
    }

    #[tokio::test]
    async fn a_cut_or_unreadable_reply_is_unknown() {
        for play in [
            Play::CutDuring,
            Play::CutAfter,
            Play::Reply(200, "<html>".into()),
            Play::Reply(200, "{}".into()),
            Play::Raw("HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{".into()),
        ] {
            let (outcome, seen) = deliver(play).await;
            assert_eq!(outcome.as_str(), "unknown", "{outcome:?}");
            assert_eq!(seen.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn a_timeout_after_handover_is_unknown_and_never_try_later() {
        let (url, seen) = provider(Play::Silence).await;
        let mut adapter = adapter(&url).await;
        let quick = adapter
            .single_call
            .config()
            .to_builder()
            .timeout_config(
                TimeoutConfig::builder()
                    .operation_timeout(std::time::Duration::from_millis(300))
                    .build(),
            )
            .build();
        adapter.single_call = Client::from_conf(quick);
        let outcome = adapter.deliver(&sender(), &service_mail()).await;
        assert_eq!(outcome, DeliveryOutcome::unknown(OutcomeReason::TimedOut));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_real_adapter_never_retries_and_ends_inside_the_call_time() {
        let adapter = adapter("http://127.0.0.1:1").await;
        let config = adapter.single_call.config();
        let timeouts = config.timeout_config().unwrap();
        assert_eq!(timeouts.operation_timeout(), Some(PROVIDER_CALL_TIME));
        assert_eq!(timeouts.connect_timeout(), Some(PROVIDER_CALL_TIME / 2));
        assert_eq!(config.retry_config().unwrap().max_attempts(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn credentials_that_never_load_are_not_a_lost_reply() {
        #[derive(Debug)]
        struct Stuck;
        impl aws_credential_types::provider::ProvideCredentials for Stuck {
            fn provide_credentials<'a>(
                &'a self,
            ) -> aws_credential_types::provider::future::ProvideCredentials<'a>
            where
                Self: 'a,
            {
                aws_credential_types::provider::future::ProvideCredentials::new(
                    std::future::pending(),
                )
            }
        }
        let config = AwsConfig::new("eu-west-2")
            .with_endpoint("http://127.0.0.1:1")
            .load()
            .await
            .into_builder()
            .credentials_provider(
                aws_credential_types::provider::SharedCredentialsProvider::new(Stuck),
            )
            .build();
        let adapter = SesAdapter::from_aws_config(&config, Some("codes".into()));
        let outcome = adapter.deliver(&sender(), &service_mail()).await;
        assert_eq!(outcome.as_str(), "not_ready", "{outcome:?}");
    }

    #[tokio::test]
    async fn an_unverified_sender_is_a_settings_fault() {
        // In its sandbox SES says the same about a recipient.
        for (identities, reason) in [
            ("sender@example.com", OutcomeReason::Sender),
            (
                "receiver@example.com, Sender@Example.com",
                OutcomeReason::Sender,
            ),
            ("example.com", OutcomeReason::Sender),
            ("receiver@example.com", OutcomeReason::Account),
            ("another-sender@example.com", OutcomeReason::Account),
        ] {
            let text = format!(
                "Email address is not verified. The following identities failed the check in \
                 region EU-WEST-2: {identities}"
            );
            let body = json!({ "message": text }).to_string();
            let play = Play::Raw(format!(
                "HTTP/1.1 400 X\r\nx-amzn-ErrorType: MessageRejected\r\nContent-Type: \
                 application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            ));
            assert_eq!(
                deliver(play).await.0,
                DeliveryOutcome::not_ready(reason),
                "{identities}"
            );
        }
    }

    #[tokio::test]
    async fn the_accounts_list_is_read_with_its_dates_or_not_at_all() {
        let listed = |address: &str, reason: &str| json!({ "EmailAddress": address, "LastUpdateTime": 1_700_000_000, "Reason": reason });
        let page =
            |rows: serde_json::Value| json!({ "SuppressedDestinationSummaries": rows }).to_string();
        let since = "2023-11-14T00:00:00Z".parse().unwrap();
        let (url, seen) = provider(Play::Reply(
            200,
            page(json!([
                listed("bounced@example.com", "BOUNCE"),
                listed("annoyed@example.com", "COMPLAINT")
            ])),
        ))
        .await;
        let ProviderStops::Listed(stops) = adapter(&url).await.stops_since(since).await else {
            panic!("expected a list");
        };
        let found: Vec<_> = stops
            .iter()
            .map(|stop| {
                (
                    stop.address.email.as_str(),
                    stop.reason,
                    stop.at.timestamp(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                (
                    "bounced@example.com",
                    ProviderStopReason::HardBounce,
                    1_700_000_000
                ),
                (
                    "annoyed@example.com",
                    ProviderStopReason::Complaint,
                    1_700_000_000
                ),
            ]
        );
        let request = seen.lock().unwrap()[0].clone();
        assert!(request.contains("StartDate=2023-11-14"), "{request}");

        for play in [
            Play::Reply(400, "{}".into()),
            Play::Reply(200, page(json!([listed("not an address", "BOUNCE")]))),
        ] {
            let (url, _) = provider(play).await;
            assert_eq!(
                adapter(&url).await.stops_since(since).await,
                ProviderStops::Unavailable
            );
        }
    }

    /// The SDK prints whole requests at trace level.
    #[tokio::test]
    async fn trace_logs_hold_no_address_or_body() {
        #[derive(Clone, Default)]
        struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Log {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let (url, _) = provider(Play::Reply(200, "{}".into())).await;
        let adapter = adapter(&url).await;
        adapter.check_stream(MessageKind::Service).await;
        adapter.deliver(&sender(), &service_mail()).await;
        let printed = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
        assert!(
            printed.contains("transmitting request"),
            "nothing was traced"
        );
        for secret in [
            crate::tests_support::RECIPIENT,
            crate::tests_support::SECRET_CODE,
        ] {
            assert!(!printed.contains(secret));
        }
    }

    #[tokio::test]
    async fn a_connection_that_never_opened_is_try_later() {
        let adapter = adapter(&format!("http://{}", closed_port().await)).await;
        assert_eq!(
            adapter.deliver(&sender(), &service_mail()).await,
            DeliveryOutcome::try_later(OutcomeReason::ConnectFailed)
        );
    }

    #[tokio::test]
    async fn missing_credentials_and_a_missing_configuration_set_are_not_ready() {
        let (url, seen) = provider(Play::Reply(200, "{}".into())).await;
        let config = AwsConfig::new("eu-west-2")
            .with_endpoint(&url)
            .with_static_credentials("AKIAEXAMPLE", "secret-example")
            .load()
            .await;
        let no_set = SesAdapter::from_aws_config(&config, None);
        assert_eq!(
            no_set.deliver(&sender(), &service_mail()).await,
            DeliveryOutcome::not_ready(OutcomeReason::Settings)
        );
        assert!(matches!(
            no_set.check_stream(MessageKind::Service).await,
            StreamCheck::Wrong(_)
        ));

        #[derive(Debug)]
        struct Missing;
        impl aws_credential_types::provider::ProvideCredentials for Missing {
            fn provide_credentials<'a>(
                &'a self,
            ) -> aws_credential_types::provider::future::ProvideCredentials<'a>
            where
                Self: 'a,
            {
                aws_credential_types::provider::future::ProvideCredentials::ready(Err(
                    CredentialsError::not_loaded_no_source(),
                ))
            }
        }
        let config = config
            .into_builder()
            .credentials_provider(
                aws_credential_types::provider::SharedCredentialsProvider::new(Missing),
            )
            .build();
        let adapter = SesAdapter::from_aws_config(&config, Some("codes".into()));
        assert_eq!(
            adapter.deliver(&sender(), &service_mail()).await,
            DeliveryOutcome::not_ready(OutcomeReason::Credentials)
        );
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_service_configuration_set_holds_back_bounces_only() {
        let set = |options: serde_json::Value| {
            Play::Reply(
                200,
                json!({ "ConfigurationSetName": "codes", "SuppressionOptions": options })
                    .to_string(),
            )
        };
        let both = json!({ "SuppressedReasons": ["BOUNCE", "COMPLAINT"] });
        let bounces = json!({ "SuppressedReasons": ["BOUNCE"] });
        for (play, service, optional) in [
            (set(bounces), "ready", "ready"),
            (set(both), "wrong", "ready"),
            // The account's own list applies, which holds complaints by default.
            (set(json!(null)), "wrong", "ready"),
            (failure(404, "NotFoundException"), "wrong", "wrong"),
            (failure(403, "AccessDeniedException"), "unread", "unread"),
        ] {
            let (url, _) = provider(play).await;
            let adapter = adapter(&url).await;
            for (kind, expected) in [
                (MessageKind::Service, service),
                (MessageKind::Optional, optional),
            ] {
                let seen = match adapter.check_stream(kind).await {
                    StreamCheck::Ready => "ready",
                    StreamCheck::Wrong(_) => "wrong",
                    StreamCheck::Unread => "unread",
                };
                assert_eq!(seen, expected);
            }
        }
    }
}
