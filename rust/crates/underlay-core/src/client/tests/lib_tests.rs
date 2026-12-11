use std::time::Duration;

use super::{ExternalHttpClient, HttpClient, DEFAULT_CONNECT_TIMEOUT, DEFAULT_TIMEOUT};

#[test]
fn default_client_builds_requests() {
    let client = HttpClient::new();
    client
        .inner()
        .get("https://example.com")
        .build()
        .expect("request should build");
}

#[test]
fn custom_user_agent_client_builds_requests() {
    let client = HttpClient::with_user_agent("test-agent/1.0");
    client
        .inner()
        .get("https://example.com")
        .build()
        .expect("request should build");
}

#[test]
fn try_new_builds_requests() {
    let client = HttpClient::try_new().expect("client should build");
    client
        .inner()
        .get("https://example.com")
        .build()
        .expect("request should build");
}

#[test]
fn try_with_user_agent_builds_requests() {
    let client = HttpClient::try_with_user_agent("try-agent/1.0").expect("client should build");
    client
        .inner()
        .get("https://example.com")
        .build()
        .expect("request should build");
}

#[test]
fn try_with_user_agent_rejects_invalid_header_value() {
    let error = HttpClient::try_with_user_agent("invalid\nuser-agent")
        .expect_err("invalid user-agent should fail the fallible constructor");
    assert!(error.is_builder(), "expected a builder error, got: {error}");
}

#[test]
fn default_matches_new() {
    HttpClient::default()
        .inner()
        .get("https://example.com")
        .build()
        .expect("request should build");
    HttpClient::new()
        .inner()
        .get("https://example.com")
        .build()
        .expect("request should build");
}

#[test]
fn deref_and_inner_reference_same_client() {
    let client = HttpClient::with_user_agent("deref-test/1.0");
    assert!(std::ptr::eq(client.inner(), &*client));
}

#[test]
fn into_inner_exposes_reqwest_client() {
    let client = HttpClient::with_user_agent("deref-test/1.0");

    client
        .get("https://example.com")
        .build()
        .expect("request should build via deref");

    let inner = client.into_inner();
    inner
        .get("https://example.com")
        .build()
        .expect("request should build");
}

#[test]
fn external_client_builds() {
    let client = super::HttpClient::external().expect("external client should build");
    client
        .get("https://example.com")
        .expect("public domain should be accepted")
        .build()
        .expect("request should build");
}

#[test]
fn validate_external_url_rejects_private_and_metadata_targets() {
    use super::{validate_external_url, HttpClientError};

    for blocked in [
        "http://127.0.0.1/",
        "http://localhost/",                        // resolves to loopback
        "http://169.254.169.254/latest/meta-data/", // cloud metadata
        "http://10.0.0.5/",
        "http://192.168.1.1/",
        "http://172.16.0.1/",
        "http://[::1]/",
        "http://0.0.0.0/",
        "http://100.64.0.1/", // CGNAT
    ] {
        let err = validate_external_url(blocked).expect_err(blocked);
        assert!(
            matches!(
                err,
                HttpClientError::BlockedTarget(_) | HttpClientError::InvalidUrl(_)
            ),
            "{blocked} -> {err:?}"
        );
    }
}

#[test]
fn validate_external_url_rejects_non_http_schemes() {
    use super::{validate_external_url, HttpClientError};
    let err = validate_external_url("file:///etc/passwd").expect_err("file scheme");
    assert!(matches!(err, HttpClientError::InvalidUrl(_)));
    let err = validate_external_url("gopher://example.com/").expect_err("gopher scheme");
    assert!(matches!(err, HttpClientError::InvalidUrl(_)));
}

#[test]
fn is_public_ip_classifies_correctly() {
    use super::is_public_ip;
    use std::net::IpAddr;

    // Public
    assert!(is_public_ip("1.1.1.1".parse::<IpAddr>().unwrap()));
    assert!(is_public_ip("8.8.8.8".parse::<IpAddr>().unwrap()));
    assert!(is_public_ip(
        "2606:4700:4700::1111".parse::<IpAddr>().unwrap()
    ));

    // Non-public
    assert!(!is_public_ip("127.0.0.1".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip("10.0.0.1".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip("192.168.0.1".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip("172.16.0.1".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip("169.254.169.254".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip("::1".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip("fc00::1".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip("fe80::1".parse::<IpAddr>().unwrap()));
    // IPv4-mapped loopback must also be blocked.
    assert!(!is_public_ip("::ffff:127.0.0.1".parse::<IpAddr>().unwrap()));
    // 6to4 (2002::/16), Teredo (2001::/32), Documentation (2001:db8::/32),
    // and local-use NAT64 (64:ff9b:1::/48) must all be blocked.
    assert!(!is_public_ip(
        "2002:7f00:0001::1".parse::<IpAddr>().unwrap()
    ));
    assert!(!is_public_ip(
        "2001:0:4136:e378:8000:63bf:3fff:fdd2"
            .parse::<IpAddr>()
            .unwrap()
    ));
    assert!(!is_public_ip("2001:db8::1".parse::<IpAddr>().unwrap()));
    assert!(!is_public_ip(
        "64:ff9b:1::127.0.0.1".parse::<IpAddr>().unwrap()
    ));
}

#[tokio::test]
async fn validate_external_url_async_rejects_private_and_non_http_targets() {
    use super::{validate_external_url_async, HttpClientError};

    for blocked in [
        "http://127.0.0.1/",
        "http://localhost/",
        "http://169.254.169.254/latest/meta-data/",
        "http://[2002:7f00:1::1]/",
        "http://[2001:db8::1]/",
        "http://[64:ff9b:1::1]/",
    ] {
        let err = validate_external_url_async(blocked)
            .await
            .expect_err(blocked);
        assert!(
            matches!(
                err,
                HttpClientError::BlockedTarget(_) | HttpClientError::InvalidUrl(_)
            ),
            "{blocked} -> {err:?}"
        );
    }

    let err = validate_external_url_async("file:///etc/passwd")
        .await
        .expect_err("file scheme");
    assert!(matches!(err, HttpClientError::InvalidUrl(_)));

    let ok = validate_external_url_async("https://1.1.1.1/")
        .await
        .expect("public IP literal should pass");
    assert_eq!(ok.host_str(), Some("1.1.1.1"));
}

#[test]
fn default_timeouts_are_bounded() {
    // bounded_builder applies these to configured and fallback clients; guard
    // the values so a refactor cannot silently drop or loosen them.
    assert_eq!(DEFAULT_CONNECT_TIMEOUT, Duration::from_secs(10));
    assert_eq!(DEFAULT_TIMEOUT, Duration::from_secs(30));
}

/// A server that accepts connections, reads the first request, and then never
/// responds. It returns its address and a flag that flips once the first
/// request has been read, which tells the caller the client's connect phase is
/// complete and its connect timeout has been disarmed.
async fn stalled_server() -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let request_seen = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&request_seen);
    tokio::spawn(async move {
        let mut held = Vec::new();
        let mut first = true;
        while let Ok((mut socket, _)) = listener.accept().await {
            if first {
                first = false;
                let mut buf = [0u8; 1024];
                // A client only writes its request once the connection is
                // established, so a successful read proves reqwest's connect
                // timeout has been disarmed.
                let _ = socket.read(&mut buf).await;
                seen.store(true, Ordering::SeqCst);
            }
            held.push(socket);
        }
    });
    (addr, request_seen)
}

async fn closing_server() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
        }
    });
    (addr, server)
}

#[tokio::test]
async fn invalid_user_agent_fallback_retains_default_timeout() {
    use std::sync::atomic::Ordering;

    let (addr, request_seen) = stalled_server().await;
    let client = HttpClient::with_user_agent("invalid\nuser-agent");
    let started = tokio::time::Instant::now();

    let mut request =
        tokio::spawn(async move { client.get(format!("http://{addr}/stall")).send().await });

    // Wait in real time until the request bytes reach the server, then freeze
    // the clock. `start_paused` alone races the paused clock against the real
    // TCP handshake: auto-advance can hit the 10s connect timeout before the
    // connection exists, so the request fails at ~10s and the old assertion
    // flaked. Freezing once the request has been read leaves the 30s total
    // timeout as the only pending deadline.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !request_seen.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("server should receive the request");
    tokio::time::pause();

    // Advance to just below the default total timeout. With the connect timeout
    // disarmed, a fallback that retained only the connect timeout (or any
    // shorter total timeout) has already resolved here.
    let up_to = DEFAULT_TIMEOUT
        .saturating_sub(started.elapsed())
        .saturating_sub(Duration::from_secs(5));
    tokio::time::advance(up_to).await;
    for _ in 0..3 {
        tokio::task::yield_now().await;
    }
    assert!(
        !request.is_finished(),
        "fallback failed before the default total timeout of {DEFAULT_TIMEOUT:?}"
    );

    // Let the paused clock reach the remaining deadline and confirm it is the
    // default total timeout. The outer timeout turns an unbounded fallback into
    // a failure instead of a hang.
    let joined = tokio::time::timeout(DEFAULT_TIMEOUT, &mut request)
        .await
        .expect("fallback did not time out within twice the default total timeout");
    let err = joined
        .expect("request task should not panic")
        .expect_err("bounded fallback must time out on a stalled server");
    assert!(err.is_timeout(), "expected a timeout error, got: {err}");
    assert!(
        started.elapsed() >= DEFAULT_TIMEOUT,
        "fallback timed out before the default total timeout"
    );
    assert!(
        started.elapsed() < DEFAULT_TIMEOUT + Duration::from_secs(5),
        "fallback did not retain the default total timeout"
    );
}

#[tokio::test]
async fn timeout_fires_on_stalled_server() {
    // A server that accepts a connection, reads the request, but never
    // responds. The per-request timeout is shrunk from the 30s default so the
    // test runs fast; the mechanism exercised (reqwest total-timeout on our
    // constructed client) is the same one the default arms.
    let (addr, _request_seen) = stalled_server().await;

    let client = HttpClient::new();
    let err = client
        .get(format!("http://{addr}/stall"))
        .timeout(Duration::from_millis(300))
        .send()
        .await
        .expect_err("stalled server must not succeed");
    assert!(err.is_timeout(), "expected a timeout error, got: {err}");
}

async fn redirect_server(location: &'static str) -> std::net::SocketAddr {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    addr
}

async fn serve_responses(
    responses: Vec<String>,
) -> (ExternalHttpClient, String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for response in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let inner = reqwest::Client::builder()
        .no_proxy()
        .resolve("underlay.test", addr)
        .timeout(Duration::from_secs(5))
        .redirect(super::external_redirect_policy())
        .build()
        .unwrap();
    (
        ExternalHttpClient { inner },
        format!("http://underlay.test:{}", addr.port()),
        server,
    )
}

#[tokio::test]
async fn external_redirect_limit_allows_third_hop_and_denies_fourth() {
    for allow in [true, false] {
        let mut responses: Vec<_> = (1..=3)
            .map(|hop| format!("HTTP/1.1 302 Found\r\nLocation: /hop-{hop}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"))
            .collect();
        responses.push(if allow {
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
        } else {
            "HTTP/1.1 302 Found\r\nLocation: /hop-4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
        });
        let (client, url, server) = serve_responses(responses).await;
        let result = client.get(url).unwrap().send().await;
        if allow {
            assert_eq!(result.unwrap().url().path(), "/hop-3");
        } else {
            let super::HttpClientError::Build(error) = result.unwrap_err() else {
                panic!("expected reqwest redirect error");
            };
            assert!(error.is_redirect());
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn external_response_helpers_bound_bodies_and_omit_urls_from_errors() {
    use super::{read_bounded_body, redacted_error_for_status, ResponseBodyError};

    let (client, url, server) = serve_responses(vec![
        "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd".into(),
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nab\r\n2\r\ncd\r\n0\r\n\r\n".into(),
        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc".into(),
        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\na".into(),
    ]).await;
    let url = format!("{url}/private-path?token=private-value");
    let req = client.get(&url).unwrap().build().unwrap();
    let status = redacted_error_for_status(client.execute(req).await.unwrap()).unwrap_err();
    let super::HttpClientError::Build(error) = &status else {
        panic!("expected reqwest status error");
    };
    assert_eq!(error.status(), Some(reqwest::StatusCode::BAD_REQUEST));
    assert!(error.url().is_none());
    assert!(!format!("{status:?} {status}").contains("private-"));

    for length in [Some(4), None] {
        let response = client.get(&url).unwrap().send().await.unwrap();
        assert_eq!(response.content_length(), length);
        assert!(matches!(
            read_bounded_body(response, 3).await,
            Err(ResponseBodyError::TooLarge { limit: 3 })
        ));
    }
    let response = client.get(&url).unwrap().send().await.unwrap();
    assert_eq!(read_bounded_body(response, 3).await.unwrap(), b"abc");
    let response = client.get(&url).unwrap().send().await.unwrap();
    let error = read_bounded_body(response, 3).await.unwrap_err();
    assert!(matches!(error, ResponseBodyError::Read(_)));
    assert!(!format!("{error:?} {error}").contains("private-"));
    server.await.unwrap();
}

#[tokio::test]
async fn external_client_returns_error_on_blocked_redirect_ip() {
    let addr = redirect_server("http://169.254.169.254/latest/meta-data/").await;
    let client = HttpClient::external().expect("external client should build");

    // Use `client.inner` directly in this unit test only so the initial hop can
    // reach the loopback redirect fixture; the public API rejects 127.0.0.1.
    let err = client
        .inner
        .get(format!("http://{addr}/start"))
        .send()
        .await
        .expect_err("redirect to metadata IP must return Err, not Ok(302)");
    assert!(err.is_redirect(), "expected redirect error, got: {err}");
}

#[tokio::test]
async fn external_client_returns_error_on_blocked_redirect_hostname() {
    let addr = redirect_server("http://localhost:1/internal").await;
    let client = HttpClient::external().expect("external client should build");

    // Use `client.inner` directly in this unit test only so the initial hop can
    // reach the loopback redirect fixture; the public API rejects 127.0.0.1.
    let err = client
        .inner
        .get(format!("http://{addr}/start"))
        .send()
        .await
        .expect_err("redirect to localhost must return Err, not Ok(302)");
    assert!(
        err.is_connect() || err.is_redirect(),
        "expected connect/redirect error, got: {err}"
    );
}

#[tokio::test]
async fn external_client_blocks_loopback_hostname_at_connect_time() {
    use super::HttpClientError;

    let client = HttpClient::external().expect("external client should build");

    let err = client
        .get("http://localhost:1/")
        .expect("domain names pass synchronous URL validation and are checked by DNS resolver")
        .send()
        .await
        .expect_err("connect-time DNS resolver must reject loopback hostname");
    match err {
        HttpClientError::Build(reqwest_err) => {
            assert!(
                reqwest_err.is_connect(),
                "expected connect error, got: {reqwest_err}"
            );
        }
        other => panic!("expected HttpClientError::Build(connect), got: {other:?}"),
    }
}

#[test]
fn external_request_builder_is_opaque_and_preserves_request_options() {
    use super::ExternalRequestBuilder;

    let client = HttpClient::external().expect("external client should build");
    let builder: ExternalRequestBuilder = client
        .post("https://1.1.1.1/webhook")
        .expect("public IP literal should be accepted")
        .header("x-test", "1")
        .timeout(Duration::from_secs(5))
        .body("payload");

    let request = builder.build().expect("request should build");
    assert_eq!(request.method(), reqwest::Method::POST);
    assert_eq!(request.url().as_str(), "https://1.1.1.1/webhook");
    assert_eq!(
        request
            .headers()
            .get("x-test")
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    assert_eq!(request.timeout(), Some(&Duration::from_secs(5)));
}

#[test]
fn external_request_builder_debug_redacts_credentials_and_url() {
    let client = HttpClient::external().expect("external client should build");
    let builder = client
        .get("https://1.1.1.1/resource?api_key=query-secret-value")
        .expect("public IP literal should be accepted")
        .bearer_auth("bearer-secret-token")
        .header("x-api-key", "header-secret-value");

    let formatted = format!("{builder:?}");
    assert!(
        !formatted.contains("query-secret-value"),
        "Debug output leaked query secret: {formatted}"
    );
    assert!(
        !formatted.contains("bearer-secret-token"),
        "Debug output leaked bearer token: {formatted}"
    );
    assert!(
        !formatted.contains("header-secret-value"),
        "Debug output leaked header secret: {formatted}"
    );
    assert!(
        !formatted.contains("1.1.1.1"),
        "Debug output should not expose raw URL: {formatted}"
    );
}

#[tokio::test]
async fn external_client_rejects_ip_literal_ssrf_targets() {
    use super::HttpClientError;

    let client = HttpClient::external().expect("external client should build");

    for blocked in [
        "http://127.0.0.1/",
        "http://127.0.0.1:8080/admin",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/",
        "http://172.16.0.1/",
        "http://192.168.1.1/",
        "http://0.0.0.0/",
        "http://100.64.0.1/",
        "http://[::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://[fc00::1]/",
        "http://[fe80::1]/",
    ] {
        let err = client
            .get(blocked)
            .expect_err(&format!("GET {blocked} must be rejected"));
        assert!(
            matches!(err, HttpClientError::BlockedTarget(_)),
            "expected BlockedTarget for {blocked}, got {err:?}"
        );

        let post_err = client
            .post(blocked)
            .expect_err(&format!("POST {blocked} must be rejected"));
        assert!(
            matches!(post_err, HttpClientError::BlockedTarget(_)),
            "expected BlockedTarget for POST {blocked}, got {post_err:?}"
        );

        let raw_req = reqwest::Request::new(
            reqwest::Method::GET,
            reqwest::Url::parse(blocked).expect("valid url"),
        );
        let exec_err = client
            .execute(raw_req)
            .await
            .expect_err(&format!("execute({blocked}) must be rejected"));
        assert!(
            matches!(exec_err, HttpClientError::BlockedTarget(_)),
            "expected BlockedTarget for execute({blocked}), got {exec_err:?}"
        );
    }

    let scheme_err = client
        .get("file:///etc/passwd")
        .expect_err("file:// scheme must be rejected");
    assert!(matches!(scheme_err, HttpClientError::InvalidUrl(_)));

    client
        .get("https://1.1.1.1/")
        .expect("public IP literal should be accepted")
        .build()
        .expect("request should build");
}

#[tokio::test]
async fn reqwest_request_errors_do_not_include_query_strings() {
    use super::{HttpClient, HttpClientError};

    let (address, server) = closing_server().await;
    let client = HttpClient::external().expect("external client should build");

    let url = format!("http://{address}/reset?token=secret&email=a@b.c");
    let reqwest_error = client
        .inner
        .get(url)
        .send()
        .await
        .expect_err("the test server should close before responding");
    server.await.expect("test server should finish");
    let error = HttpClientError::from(reqwest_error);
    let diagnostic = format!("{error} {error:?}");

    assert!(
        !diagnostic.contains("secret"),
        "request token leaked through the HTTP client error: {diagnostic}"
    );
    assert!(
        !diagnostic.contains("a@b.c"),
        "request email leaked through the HTTP client error: {diagnostic}"
    );
}

#[test]
fn external_client_invalid_url_errors_preserve_reason_without_input_values() {
    let client = HttpClient::external().expect("external client should build");
    let error = client
        .get("not a URL?token=secret&email=a@b.c")
        .expect_err("invalid URL input should be rejected");
    let diagnostic = format!("{error} {error:?}");

    assert!(
        diagnostic.contains("relative URL"),
        "URL parse reason was lost: {diagnostic}"
    );
    assert!(!diagnostic.contains("secret"), "token leaked: {diagnostic}");
    assert!(!diagnostic.contains("a@b.c"), "email leaked: {diagnostic}");
}
