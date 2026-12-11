use super::AwsConfig;

#[test]
fn new_sets_region_and_no_endpoint() {
    let config = AwsConfig::new("us-east-1");
    assert_eq!(config.region(), "us-east-1");
    assert_eq!(config.endpoint_url(), None);
}

#[test]
fn with_endpoint_sets_endpoint_and_preserves_region() {
    let config = AwsConfig::new("eu-west-2").with_endpoint("http://localhost:4566");

    assert_eq!(config.region(), "eu-west-2");
    assert_eq!(config.endpoint_url(), Some("http://localhost:4566"));
}

#[test]
fn with_endpoint_overwrites_previous_endpoint() {
    let config = AwsConfig::new("us-west-2")
        .with_endpoint("http://first")
        .with_endpoint("http://second");

    assert_eq!(config.endpoint_url(), Some("http://second"));
}

#[test]
fn with_static_credentials_sets_credentials_and_preserves_existing_fields() {
    let config = AwsConfig::new("eu-west-1")
        .with_endpoint("http://localhost:9000")
        .with_static_credentials("minioadmin", "minioadmin");

    assert_eq!(config.region(), "eu-west-1");
    assert_eq!(config.endpoint_url(), Some("http://localhost:9000"));
    let credentials = config.static_credentials().expect("static credentials");
    assert_eq!(credentials.access_key_id, "minioadmin");
    assert_eq!(credentials.secret_access_key, "minioadmin");
    assert_eq!(credentials.session_token, None);
}

#[test]
fn debug_keeps_endpoint_origin_and_redacts_private_components() {
    for (endpoint, shown) in [
        ("https://private-user:private-password@store.test:8443/private-path?token=private-value#private-fragment", "https://store.test:8443"),
        ("https://[broken-endpoint]?token=private-value", "[REDACTED]"),
    ] {
        let config = AwsConfig::new("eu-west-2").with_endpoint(endpoint);
        let rendered = format!("{config:?}");
        assert!(rendered.contains(shown));
        assert!(!rendered.contains("private-"));
        assert_eq!(config.endpoint_url(), Some(endpoint));
    }
}

#[tokio::test]
async fn sdk_config_loads_explicit_credentials_or_uses_the_ambient_chain() {
    use aws_credential_types::provider::ProvideCredentials;

    const TEST: &str =
        "aws::tests::sdk_config_loads_explicit_credentials_or_uses_the_ambient_chain";
    const CHILD: &str = "UNDERLAY_TEST_AWS_LOAD_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let exe = std::env::current_exe().unwrap();
        let absent_profile = exe.join("no-aws-profile");
        let result = std::process::Command::new(&exe)
            .args(["--exact", TEST, "--nocapture"])
            .env_clear()
            .env(CHILD, "1")
            .env("AWS_ACCESS_KEY_ID", "ambient-id")
            .env("AWS_SECRET_ACCESS_KEY", "ambient-secret")
            .env("AWS_SESSION_TOKEN", "ambient-token")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .env("AWS_CONFIG_FILE", &absent_profile)
            .env("AWS_SHARED_CREDENTIALS_FILE", &absent_profile)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }

    const ENDPOINT: &str = "https://store.test:8443";
    struct Section;
    impl crate::AwsConfigSource for Section {
        fn aws_region(&self) -> &str {
            "eu-west-2"
        }
        fn aws_endpoint_url(&self) -> Option<&str> {
            Some(ENDPOINT)
        }
        fn aws_static_credentials(&self) -> Option<(&str, &str, Option<&str>)> {
            Some(("section-id", "section-secret", Some("section-token")))
        }
    }

    let ambient = AwsConfig::new("eu-west-2").with_endpoint(ENDPOINT);
    for (config, id, secret, token) in [
        (
            ambient
                .clone()
                .with_static_credentials("explicit-id", "explicit-secret"),
            "explicit-id",
            "explicit-secret",
            None,
        ),
        (
            AwsConfig::from_section(&Section),
            "section-id",
            "section-secret",
            Some("section-token"),
        ),
        (
            ambient,
            "ambient-id",
            "ambient-secret",
            Some("ambient-token"),
        ),
    ] {
        let sdk = config.load().await;
        assert_eq!(sdk.region().unwrap().as_ref(), "eu-west-2");
        assert_eq!(sdk.endpoint_url(), Some(ENDPOINT));
        let credentials = sdk
            .credentials_provider()
            .unwrap()
            .provide_credentials()
            .await
            .unwrap();
        assert_eq!(credentials.access_key_id(), id);
        assert_eq!(credentials.secret_access_key(), secret);
        assert_eq!(credentials.session_token(), token);
    }
}
