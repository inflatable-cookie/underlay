//! Defaults, derived values, redaction and `env_keys` registration.

use serde::Deserialize;

use super::support::*;
use crate::{AppSection, EnvKey, SameSitePolicy, SmtpTlsMode, TrustedProxyMode};

#[test]
fn an_empty_stack_decodes_to_the_documented_defaults() {
    let loaded = Stack::new(&[("default.toml", "")])
        .load(&[("ENVIRONMENT", "test")])
        .expect("load");
    let shared = loaded.shared;

    assert_eq!(shared.server.host, "127.0.0.1");
    assert_eq!(shared.server.port, 3000);
    assert_eq!(shared.server.trusted_proxy, TrustedProxyMode::None);
    assert_eq!(shared.logging.level, "info");
    assert!(shared.web.cookies.secure && shared.web.cookies.csrf_protection);
    assert_eq!(shared.web.cookies.same_site, SameSitePolicy::Lax);
    assert_eq!(shared.services.postgres.max_connections, 10);
    assert_eq!(shared.services.email.smtp_tls, SmtpTlsMode::Required);
    assert_eq!(shared.services.email.templates_dir, "templates/emails");
    assert_eq!(shared.services.s3.region, "us-east-1");
    assert_eq!(shared.auth.password_min_length, 12);
    assert_eq!(shared.auth.argon2_memory_kb, 65536);
    assert_eq!(shared.auth.argon2_iterations, 3);
    assert_eq!(shared.auth.argon2_parallelism, 4);
    assert_eq!(shared.auth.refresh_rate_limit_per_hour, 60);
    assert_eq!(shared.auth.absolute_session_timeout_days, 30);
    assert!(shared.auth.webauthn_rp_origins.is_empty());
    assert_eq!(loaded.app.seats, 0);
}

#[test]
fn empty_strings_are_unset_and_derived_values_are_filled() {
    let loaded = local(
        r#"
[app.urls]
front_url = "https://acme.test"
admin_url = "https://admin.acme.test/console"
api_version = "2025-01-01"

[server]
host = ""

[services.email]
app_name = ""
smtp_tls = ""

[auth]
webauthn_rp_id = "acme.test"
webauthn_rp_origins = [""]
"#,
    )
    .load(&[("ENVIRONMENT", "test")])
    .expect("load");
    let shared = loaded.shared;

    assert_eq!(shared.server.host, "127.0.0.1");
    assert_eq!(shared.services.email.app_name.as_deref(), Some("Acme"));
    assert_eq!(
        shared.services.email.app_url.as_deref(),
        Some("https://acme.test")
    );
    assert_eq!(shared.auth.totp_issuer.as_deref(), Some("Acme"));
    assert_eq!(shared.auth.webauthn_rp_name.as_deref(), Some("Acme"));
    assert_eq!(
        shared.auth.webauthn_rp_origins,
        ["https://acme.test", "https://admin.acme.test"]
    );
    assert_eq!(shared.app.urls.supported_versions, ["2025-01-01"]);
}

#[test]
fn type_errors_and_debug_output_never_show_a_value() {
    let report = local("[services.postgres]\nurl = 987654\nmax_connections = \"s3cr3t\"\n")
        .load(&[("ENVIRONMENT", "test")])
        .expect_err("types");
    assert_eq!(report.errors().len(), 2, "{report}");
    let rendered = report.to_string();
    assert!(!rendered.contains("987654"), "{rendered}");
    assert!(!rendered.contains("s3cr3t"), "{rendered}");

    let loaded = load_test(&[
        ("DATABASE_URL", "postgres://u:s3cr3t@db/acme"),
        ("SMTP_PASSWORD", "s3cr3t"),
        ("AUTH_JWT_PRIVATE_KEY", "s3cr3t"),
    ])
    .expect("load");
    assert!(!format!("{loaded:?}").contains("s3cr3t"));
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct BadKeys {}

impl AppSection for BadKeys {
    const NAMESPACE: &'static str = "bad";

    fn env_keys() -> &'static [EnvKey] {
        const {
            &[
                EnvKey::string("DATABASE_URL"),
                EnvKey::string("TWICE"),
                EnvKey::string("TWICE"),
                EnvKey::string("OUTSIDE").binds("web.cookies.secure"),
                EnvKey::alias("OLD", "NOWHERE"),
            ]
        }
    }
}

#[test]
fn bad_env_key_registrations_are_reported_not_panicked() {
    let report = local("")
        .loader(&[("ENVIRONMENT", "test")])
        .load::<BadKeys>()
        .expect_err("registrations");
    let mut found: Vec<_> = report
        .errors()
        .iter()
        .map(|issue| issue.subject())
        .collect();
    found.sort_unstable();
    assert_eq!(found, ["DATABASE_URL", "OLD", "OUTSIDE", "TWICE"]);
}

#[test]
fn app_table_type_errors_name_the_path_and_never_the_value() {
    for (files, subject) in [
        ("[demo]\nseats = \"s3cr3t\"\n", "demo.seats"),
        ("[demo]\nenabled = 987654\n", "demo.enabled"),
        ("[demo]\napi_key = 987654\n", "demo.api_key"),
    ] {
        let report = local(files)
            .load(&[("ENVIRONMENT", "test")])
            .expect_err(subject);
        assert_eq!(report.errors()[0].subject(), subject, "{report}");
        let rendered = report.to_string();
        assert!(!rendered.contains("987654"), "{rendered}");
        assert!(!rendered.contains("s3cr3t"), "{rendered}");
    }
}

#[test]
fn the_contract_schema_lists_the_defaults() {
    let contract = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/knowledge/contracts/031-config-and-secrets.md"),
    )
    .expect("read Contract 031");
    let documented = contract
        .split_once("## Canonical schema")
        .and_then(|(_, rest)| rest.split_once("```toml\n"))
        .and_then(|(_, rest)| rest.split_once("\n```"))
        .map(|(block, _)| block)
        .expect("schema block");
    let shared = |toml: &str| {
        let loaded = Stack::new(&[("default.toml", toml)])
            .load(&[("ENVIRONMENT", "test")])
            .unwrap_or_else(|report| panic!("{report}"));
        serde_json::to_value(loaded.shared).expect("serialise")
    };
    let minimal = "[app]\nname = \"Acme\"\nnamespaces = [\"acme\"]\n";

    assert_eq!(shared(documented), shared(minimal));

    // Every field of every shared table is in the block.
    let listed: toml::Table = toml::from_str(documented).expect("schema parses");
    let listed = serde_json::to_value(listed).expect("serialise");
    let env_only = [
        "smtp_password",
        "session_token",
        "dsn",
        "auth.auth",
        "error_tracking.auth",
        "jwt_private_key",
        "jwt_public_key",
        "encryption_key",
        "oauth_secret_key",
        "google_client_secret",
    ];
    let mut pending = vec![(String::new(), shared(minimal))];
    while let Some((path, value)) = pending.pop() {
        let Some(table) = value.as_object() else {
            continue;
        };
        for (key, child) in table {
            let child_path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            let skipped = env_only
                .iter()
                .any(|name| child_path.ends_with(&format!(".{name}")));
            if skipped {
                continue;
            }
            if child_path == "services.postgres.statement_cache_capacity" {
                assert!(documented.contains("# statement_cache_capacity = 100"));
                continue;
            }
            let found = child_path
                .split('.')
                .try_fold(&listed, |value, part| value.get(part));
            assert!(found.is_some(), "Contract 031 omits {child_path}");
            pending.push((child_path, child.clone()));
        }
    }
}

#[test]
fn an_empty_app_secret_placeholder_is_unset() {
    let loaded = local("[demo]\napi_key = \"\"\n")
        .load(&[("ENVIRONMENT", "test")])
        .expect("load");
    assert!(loaded.app.api_key.is_none());
}
