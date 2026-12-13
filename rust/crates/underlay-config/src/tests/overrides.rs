//! One test per row of the override table, then precedence and the rules
//! around it.

use super::support::*;
use crate::{Environment, TrustedProxyMode};

fn expose(secret: &Option<crate::Secret>) -> Option<&str> {
    secret.as_ref().map(crate::Secret::expose)
}

#[test]
fn row_environment_and_config_dir_select_the_stack() {
    let stack = Stack::new(&[
        ("default.toml", "[server]\nport = 1\n"),
        ("uat.toml", "[server]\nport = 2\n"),
    ]);
    let dir = stack.0.to_str().expect("utf-8 temp dir");
    let loaded = crate::ConfigLoader::new()
        .env_source([("ENVIRONMENT", "uat"), ("CONFIG_DIR", dir)])
        .load::<Demo>()
        .expect("load");

    assert_eq!(loaded.env, Environment::Staging);
    assert_eq!(loaded.env_name, "uat");
    assert_eq!(loaded.shared.server.port, 2);
}

#[test]
fn row_server_variables() {
    let loaded = load_test(&[
        ("HOST", "0.0.0.0"),
        ("PORT", "4100"),
        ("SHUTDOWN_TIMEOUT_SECS", "40"),
        ("TRUSTED_PROXY", "forwarded-for"),
        ("TRUSTED_PROXY_HOPS", "2"),
    ])
    .expect("load");
    let server = loaded.shared.server;

    assert_eq!(server.host, "0.0.0.0");
    assert_eq!(server.port, 4100);
    assert_eq!(server.shutdown_timeout_secs, 40);
    assert_eq!(
        server.trusted_proxy,
        TrustedProxyMode::ForwardedFor { hops: 2 }
    );
}

#[test]
fn row_database_url() {
    let loaded = load_test(&[("DATABASE_URL", "postgres://env/db")]).expect("load");
    assert_eq!(
        expose(&loaded.shared.services.postgres.url),
        Some("postgres://env/db")
    );
}

#[test]
fn row_test_database_url_is_local_dev_only() {
    let loaded = load_test(&[("TEST_DATABASE_URL", "postgres://env/test")]).expect("load");
    assert_eq!(
        expose(&loaded.shared.services.postgres.test_url),
        Some("postgres://env/test")
    );

    let loaded =
        deployed("uat", &[], &[("TEST_DATABASE_URL", "postgres://env/test")]).expect("load");
    assert!(loaded.shared.services.postgres.test_url.is_none());
}

#[test]
fn row_web_variables_apply_everywhere_and_are_then_validated() {
    let loaded = load_test(&[
        ("CORS_ORIGINS", " https://a.test , https://b.test,"),
        ("COOKIE_DOMAIN", ".a.test"),
        ("COOKIE_SECURE", "false"),
        ("CSRF_PROTECTION", "0"),
    ])
    .expect("load");
    let web = loaded.shared.web;
    assert_eq!(
        web.cors.allowed_origins,
        ["https://a.test", "https://b.test"]
    );
    assert_eq!(web.cookies.domain.as_deref(), Some(".a.test"));
    assert!(!web.cookies.secure);
    assert!(!web.cookies.csrf_protection);

    assert_eq!(
        subjects(deployed("uat", &[], &[("COOKIE_SECURE", "false")])),
        ["web.cookies.secure"]
    );
}

#[test]
fn row_smtp_variables() {
    let loaded = load_test(&[
        ("SMTP_HOST", "mail.internal"),
        ("SMTP_PORT", "1025"),
        ("SMTP_USERNAME", "mailer"),
        ("SMTP_PASSWORD", " pa ss \n"),
    ])
    .expect("load");
    let email = loaded.shared.services.email;

    assert_eq!(email.smtp_host.as_deref(), Some("mail.internal"));
    assert_eq!(email.smtp_port, 1025);
    assert_eq!(email.smtp_username.as_deref(), Some("mailer"));
    // Only the trailing newline of a secret is removed.
    assert_eq!(expose(&email.smtp_password), Some(" pa ss "));
}

#[test]
fn row_blob_variables() {
    let loaded = load_test(&[
        ("BLOB_S3_BUCKET", "bucket"),
        ("BLOB_S3_REGION", "eu-west-2"),
        ("BLOB_S3_ENDPOINT_URL", "http://silo:9000"),
        ("BLOB_S3_PUBLIC_URL_BASE", "https://cdn.test/bucket"),
        ("BLOB_S3_PATH_STYLE", "true"),
        ("BLOB_S3_PUBLIC_READ", "1"),
        ("ALLOW_NOOP_BLOB", "TRUE"),
    ])
    .expect("load");
    let s3 = loaded.shared.services.s3;

    assert_eq!(s3.bucket.as_deref(), Some("bucket"));
    assert_eq!(s3.region, "eu-west-2");
    assert_eq!(s3.endpoint_url.as_deref(), Some("http://silo:9000"));
    assert_eq!(
        s3.public_base_url.as_deref(),
        Some("https://cdn.test/bucket")
    );
    assert!(s3.path_style && s3.public_read && s3.allow_noop);
}

#[test]
fn row_aws_credentials_replace_file_credentials_as_a_set() {
    let files = "[services.s3]\naccess_key_id = \"file-id\"\nsecret_access_key = \"file-key\"\n";

    // None set leaves the files (or, with none there, the SDK chain). A stray
    // session token is not attached to file credentials.
    let loaded = local(files)
        .load(&[("ENVIRONMENT", "test"), ("AWS_SESSION_TOKEN", "token")])
        .expect("load");
    let s3 = loaded.shared.services.s3;
    assert_eq!(expose(&s3.access_key_id), Some("file-id"));
    assert!(s3.session_token.is_none());

    let loaded = local(files)
        .load(&[
            ("ENVIRONMENT", "test"),
            ("AWS_ACCESS_KEY_ID", "env-id"),
            ("AWS_SECRET_ACCESS_KEY", "env-key"),
            ("AWS_SESSION_TOKEN", "token"),
        ])
        .expect("load");
    let s3 = loaded.shared.services.s3;
    assert_eq!(expose(&s3.access_key_id), Some("env-id"));
    assert_eq!(expose(&s3.secret_access_key), Some("env-key"));
    assert_eq!(expose(&s3.session_token), Some("token"));

    // Half a pair never borrows the other half from a file.
    let result = local(files).load(&[("ENVIRONMENT", "test"), ("AWS_ACCESS_KEY_ID", "env-id")]);
    assert_eq!(subjects(result), ["services.s3.access_key_id"]);
}

#[test]
fn row_auth_variables() {
    let loaded = load_test(&[
        ("AUTH_JWT_PRIVATE_KEY", "private"),
        ("AUTH_JWT_PUBLIC_KEY", "public"),
        ("ENCRYPTION_KEY", "encryption"),
        ("AUTH_OAUTH_SECRET_KEY", "oauth"),
        ("AUTH_GOOGLE_CLIENT_ID", "client"),
        ("AUTH_GOOGLE_CLIENT_SECRET", "google"),
        ("AUTH_GOOGLE_REDIRECT_URI", "https://api.acme.test/callback"),
    ])
    .expect("load");
    let auth = loaded.shared.auth;

    assert_eq!(expose(&auth.jwt_private_key), Some("private"));
    assert_eq!(expose(&auth.jwt_public_key), Some("public"));
    assert_eq!(expose(&auth.encryption_key), Some("encryption"));
    assert_eq!(expose(&auth.oauth_secret_key), Some("oauth"));
    assert_eq!(auth.google_client_id.as_deref(), Some("client"));
    assert_eq!(expose(&auth.google_client_secret), Some("google"));
    assert_eq!(
        auth.google_redirect_uri.as_deref(),
        Some("https://api.acme.test/callback")
    );
}

#[test]
fn row_error_tracking_variables() {
    let loaded = load_test(&[
        ("ERROR_TRACKING_ADAPTER", "otlp-http"),
        ("ERROR_TRACKING_DSN", "dsn"),
        ("ERROR_TRACKING_AUTH", "auth"),
    ])
    .expect("load");
    let tracking = loaded.shared.observability.error_tracking;

    assert_eq!(tracking.adapter.as_deref(), Some("otlp-http"));
    assert_eq!(expose(&tracking.dsn), Some("dsn"));
    assert_eq!(expose(&tracking.auth), Some("auth"));
}

#[test]
fn row_profile_urls_apply_only_to_effigy() {
    let files = "[app.urls]\nfront_url = \"https://acme.test\"\n";
    let profile = ("EFFIGY_PROFILE_FRONT_PUBLIC_URL", "https://acme-w1.test/");

    let loaded = local(files)
        .load(&[("ENVIRONMENT", "effigy"), profile])
        .expect("load");
    assert_eq!(
        loaded.shared.app.urls.front_url.as_deref(),
        Some("https://acme-w1.test")
    );

    for name in ["test", "local"] {
        let loaded = local(files)
            .load(&[("ENVIRONMENT", name), profile])
            .expect("load");
        assert_eq!(
            loaded.shared.app.urls.front_url.as_deref(),
            Some("https://acme.test"),
            "{name}"
        );
    }
}

#[test]
fn profile_urls_must_be_https_origins_and_arrive_together() {
    let stack = Stack::new(&[(
        "default.toml",
        "[app]\nprofile_roles = [\"front\", \"admin\"]\n",
    )]);
    for value in ["http://a.test", "https://a.test/path", "a.test"] {
        let result = stack.load(&[
            ("ENVIRONMENT", "effigy"),
            ("EFFIGY_PROFILE_API_PUBLIC_URL", value),
        ]);
        assert_eq!(
            subjects(result),
            ["EFFIGY_PROFILE_API_PUBLIC_URL"],
            "{value}"
        );
    }

    let result = stack.load(&[
        ("ENVIRONMENT", "effigy"),
        ("EFFIGY_PROFILE_FRONT_PUBLIC_URL", "https://a.test"),
    ]);
    assert_eq!(subjects(result), ["EFFIGY_PROFILE_ADMIN_PUBLIC_URL"]);

    // A role outside the group may arrive alone.
    stack
        .load(&[
            ("ENVIRONMENT", "effigy"),
            ("EFFIGY_PROFILE_API_PUBLIC_URL", "https://api.a.test"),
        ])
        .expect("load");
}

#[test]
fn row_profile_s3_values_arrive_together() {
    let files = "[services.s3]\nbucket = \"media\"\n";
    let loaded = local(files)
        .load(&[
            ("ENVIRONMENT", "effigy"),
            ("EFFIGY_PROFILE_S3_ENDPOINT", "http://127.0.0.1:11940/"),
            ("EFFIGY_PROFILE_S3_PUBLIC_URL", "https://s3.acme-w1.test"),
        ])
        .expect("load");
    let s3 = loaded.shared.services.s3;
    assert_eq!(s3.endpoint_url.as_deref(), Some("http://127.0.0.1:11940"));
    assert_eq!(
        s3.presign_url_base.as_deref(),
        Some("https://s3.acme-w1.test")
    );
    assert_eq!(
        s3.public_base_url.as_deref(),
        Some("https://s3.acme-w1.test/media")
    );
    assert!(s3.path_style);

    let result = local(files).load(&[
        ("ENVIRONMENT", "effigy"),
        ("EFFIGY_PROFILE_S3_PUBLIC_URL", "https://s3.acme-w1.test"),
    ]);
    assert_eq!(subjects(result), ["EFFIGY_PROFILE_S3_ENDPOINT"]);
}

#[test]
fn bridged_names_apply_with_a_deprecation_warning() {
    let loaded = local("")
        .loader(&[
            ("ACME_ENV", "test"),
            ("TRUSTED_PROXY_MODE", "cloudflare"),
            ("EMAIL_ADAPTER", "smtp"),
            ("SMTP_TLS", "none"),
            ("SES_REGION", "eu-west-1"),
            ("SES_CONFIGURATION_SET", "set"),
            ("LOG_LEVEL", "debug"),
            ("ACME_DATABASE_URL", "postgres://alias/db"),
            ("ACME_ALLOW_NOOP_BLOB", "1"),
            ("ACME_SEATS", "7"),
        ])
        .legacy_environment_var("ACME_ENV")
        .load::<Demo>()
        .expect("load");

    let shared = &loaded.shared;
    assert_eq!(shared.server.trusted_proxy, TrustedProxyMode::Cloudflare);
    assert_eq!(shared.services.email.adapter, crate::EmailAdapterKind::Smtp);
    assert_eq!(shared.services.email.smtp_tls, crate::SmtpTlsMode::None);
    assert_eq!(
        shared.services.email.ses_region.as_deref(),
        Some("eu-west-1")
    );
    assert_eq!(
        shared.services.email.ses_configuration_set.as_deref(),
        Some("set")
    );
    assert_eq!(shared.logging.level, "debug");
    assert_eq!(
        expose(&shared.services.postgres.url),
        Some("postgres://alias/db")
    );
    assert!(shared.services.s3.allow_noop);
    assert_eq!(loaded.app.seats, 7);

    let warnings = loaded.warnings().join("\n");
    for name in [
        "ACME_ENV",
        "TRUSTED_PROXY_MODE",
        "EMAIL_ADAPTER",
        "SMTP_TLS",
        "SES_REGION",
        "SES_CONFIGURATION_SET",
        "LOG_LEVEL",
        "ACME_DATABASE_URL",
        "ACME_ALLOW_NOOP_BLOB",
        "ACME_SEATS",
    ] {
        assert!(warnings.contains(name), "no warning for {name}");
    }
    assert!(!warnings.contains("postgres://"));
}

#[test]
fn retired_public_url_parts_do_not_override_config() {
    let host = ["PUBLIC", "HOST"].join("_");
    let port = ["PUBLIC", "PORT"].join("_");
    let scheme = ["PUBLIC", "SCHEME"].join("_");
    let loaded = local("[app.urls]\napi_base_url = \"https://configured.test/path\"\n")
        .load(&[
            ("ENVIRONMENT", "test"),
            (host.as_str(), "ignored.test"),
            (port.as_str(), "invalid"),
            (scheme.as_str(), "invalid"),
        ])
        .expect("retired variables are ignored");
    assert_eq!(
        loaded.shared.app.urls.api_base_url.as_deref(),
        Some("https://configured.test/path")
    );
    assert!(loaded.warnings().is_empty());
}

#[test]
fn environment_name_is_bridged_and_the_canonical_name_wins() {
    let stack = local("");
    let loaded = stack.load(&[("ENVIRONMENT_NAME", "test")]).expect("load");
    assert_eq!(loaded.env, Environment::Test);
    assert!(loaded.warnings()[0].contains("ENVIRONMENT_NAME"));

    let loaded = stack
        .load(&[("ENVIRONMENT", "effigy"), ("ENVIRONMENT_NAME", "test")])
        .expect("load");
    assert_eq!(loaded.env, Environment::Effigy);
    assert!(loaded.warnings().is_empty());
}

#[test]
fn precedence_runs_defaults_files_environment_profile() {
    let stack = Stack::new(&[
        (
            "default.toml",
            "[app.urls]\nfront_url = \"https://default.test\"\n[server]\nport = 1\nhost = \"default\"\n",
        ),
        (
            "effigy.toml",
            "[app.urls]\nfront_url = \"https://overlay.test\"\n[server]\nport = 2\n",
        ),
        ("local.toml", "[server]\nport = 3\n"),
    ]);
    let load = |extra: &[(&str, &str)]| {
        let mut env = vec![("ENVIRONMENT", "effigy")];
        env.extend_from_slice(extra);
        stack.load(&env).expect("load").shared
    };

    let files = load(&[]);
    assert_eq!(files.server.shutdown_timeout_secs, 15);
    assert_eq!(files.server.host, "default");
    assert_eq!(files.server.port, 3);
    assert_eq!(
        files.app.urls.front_url.as_deref(),
        Some("https://overlay.test")
    );

    assert_eq!(load(&[("PORT", "4")]).server.port, 4);
    assert_eq!(
        load(&[("EFFIGY_PROFILE_API_PUBLIC_URL", "https://profile-api.test"),])
            .app
            .urls
            .api_base_url
            .as_deref(),
        Some("https://profile-api.test")
    );
}

#[test]
fn an_empty_variable_is_unset() {
    let loaded = local("[server]\nport = 9\n")
        .load(&[
            ("ENVIRONMENT", "test"),
            ("PORT", "  "),
            ("DATABASE_URL", ""),
            ("DEMO_SEATS", ""),
        ])
        .expect("load");

    assert_eq!(loaded.shared.server.port, 9);
    assert!(loaded.shared.services.postgres.url.is_none());
    assert_eq!(loaded.env_var("DEMO_SEATS"), Ok(None));
}

#[test]
fn invalid_values_name_the_key_and_never_the_value() {
    for key in [
        "PORT",
        "SHUTDOWN_TIMEOUT_SECS",
        "TRUSTED_PROXY",
        "TRUSTED_PROXY_HOPS",
        "COOKIE_SECURE",
        "CSRF_PROTECTION",
        "SMTP_PORT",
        "BLOB_S3_PATH_STYLE",
        "BLOB_S3_PUBLIC_READ",
        "ALLOW_NOOP_BLOB",
        "EMAIL_ADAPTER",
        "SMTP_TLS",
        "DEMO_SEATS",
        "DEMO_ENABLED",
    ] {
        let report = load_test(&[(key, "s3cr3t-value")]).expect_err(key);
        assert_eq!(report.errors().len(), 1, "{key}: {report}");
        assert_eq!(report.errors()[0].subject(), key);
        assert!(!report.to_string().contains("s3cr3t-value"), "{report}");
    }

    // The right type, but out of range for the field.
    let report = load_test(&[("DEMO_SEATS", "-12345")]).expect_err("range");
    assert_eq!(report.errors()[0].subject(), "DEMO_SEATS");
    assert!(!report.to_string().contains("12345"), "{report}");
}

#[test]
fn app_keys_bind_into_the_namespace_and_env_var_refuses_undeclared() {
    let loaded = local("[demo]\nseats = 1\n")
        .load(&[
            ("ENVIRONMENT", "test"),
            ("DEMO_SEATS", "5"),
            ("DEMO_ENABLED", "true"),
            ("DEMO_TAGS", "a, b"),
            ("DEMO_API_KEY", "key-value"),
            ("DEMO_TOOL_DIR", "/srv/tool"),
            ("PATH", "/usr/bin"),
        ])
        .expect("load");

    assert_eq!(loaded.app.seats, 5);
    assert!(loaded.app.enabled);
    assert_eq!(loaded.app.tags, ["a", "b"]);
    assert_eq!(expose(&loaded.app.api_key), Some("key-value"));
    assert_eq!(loaded.env_var("DEMO_TOOL_DIR"), Ok(Some("/srv/tool")));
    assert!(loaded.env_var("PATH").is_err());
    assert!(loaded.env_var("DATABASE_URL").is_err());
    assert!(!format!("{loaded:?}").contains("key-value"));
}

#[test]
fn env_override_overlays_single_variables_without_replacing_the_source() {
    let stack = local("[server]\nport = 3000\nhost = \"127.0.0.1\"\n");
    let loaded = stack
        .loader(&[
            ("ENVIRONMENT", "test"),
            ("PORT", "4100"),
            ("HOST", "0.0.0.0"),
        ])
        .env_override("PORT", "4200")
        .load::<Demo>()
        .expect("load");
    assert_eq!(loaded.shared.server.port, 4200);
    assert_eq!(loaded.shared.server.host, "0.0.0.0");

    // Passing an empty string masks a set variable as unset.
    let masked = stack
        .loader(&[
            ("ENVIRONMENT", "test"),
            ("PORT", "4100"),
            ("HOST", "0.0.0.0"),
        ])
        .env_override("HOST", "")
        .load::<Demo>()
        .expect("load");
    assert_eq!(masked.shared.server.port, 4100);
    assert_eq!(masked.shared.server.host, "127.0.0.1");
}

#[test]
fn migration_url_binds_from_environment() {
    let loaded = load_test(&[("MIGRATION_DATABASE_URL", "postgres://direct/db")]).expect("load");
    assert_eq!(
        expose(&loaded.shared.services.postgres.migration_url),
        Some("postgres://direct/db")
    );
    assert!(
        local("[services.postgres]\nmigration_url = \"postgres://file/db\"\n")
            .load(&[("ENVIRONMENT", "test")])
            .is_err()
    );
}
