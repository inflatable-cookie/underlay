//! One test per row of the validator table.

use super::support::*;
use std::fs;

/// The deployment passes, and each change fails on exactly its own subject.
fn assert_rejects(env_name: &str, changes: &[(&str, &str)], subject: &str) {
    assert_eq!(
        subjects(deployed(env_name, changes, &[])),
        [subject],
        "{changes:?}"
    );
}

#[test]
fn safe_deployments_pass_every_check() {
    for env_name in ["dev", "uat", "production"] {
        deployed(env_name, &[], &[]).unwrap_or_else(|report| panic!("{env_name}: {report}"));
    }
}

#[test]
fn unset_environment_fails() {
    let report = local("").load(&[]).expect_err("unset");
    assert_eq!(report.errors().len(), 1);
    assert_eq!(report.errors()[0].subject(), "ENVIRONMENT");

    assert_eq!(
        subjects(local("").load(&[("ENVIRONMENT", "  ")])),
        ["ENVIRONMENT"]
    );
    for name in ["default", "../production"] {
        assert_eq!(
            subjects(local("").load(&[("ENVIRONMENT", name)])),
            ["ENVIRONMENT"],
            "{name}"
        );
    }
}

#[test]
fn missing_deployed_overlay_fails() {
    // `production-typo` parses as Prod and has no overlay of its own.
    for name in ["uat", "dev", "production-typo"] {
        let result = local("").load(&[("ENVIRONMENT", name)]);
        assert_eq!(subjects(result), [format!("{name}.toml")], "{name}");
    }
    for name in ["test", "local", "effigy"] {
        local("")
            .load(&[("ENVIRONMENT", name)])
            .unwrap_or_else(|report| panic!("{name}: {report}"));
    }
}

#[test]
fn local_toml_is_ignored_with_a_warning_when_deployed() {
    let stack = Stack::new(&[
        ("default.toml", ""),
        ("uat.toml", "[server]\nport = 2\n"),
        ("local.toml", "[web.cookies]\nsecure = false\nport = ???\n"),
    ]);
    let loaded = stack.load(&[("ENVIRONMENT", "uat")]).expect("load");
    assert_eq!(loaded.shared.server.port, 2);
    assert!(loaded.shared.web.cookies.secure);
    assert!(loaded.warnings()[0].contains("local.toml"));
}

#[test]
fn missing_default_and_broken_toml_are_fatal_everywhere() {
    let empty = Stack::new(&[]);
    assert_eq!(
        subjects(empty.load(&[("ENVIRONMENT", "test")])),
        ["default.toml"]
    );

    let broken = Stack::new(&[(
        "default.toml",
        "[services.postgres]\nurl = \"postgres://s3cr3t",
    )]);
    let report = broken.load(&[("ENVIRONMENT", "test")]).expect_err("parse");
    assert_eq!(report.errors()[0].subject(), "default.toml");
    assert!(report.to_string().contains("line 2"), "{report}");
    assert!(!report.to_string().contains("s3cr3t"), "{report}");
}

#[test]
fn always_strict_keys() {
    for (files, subject) in [
        ("[server]\nprot = 1\n", "server.prot"),
        ("[server]\nprot = \"\"\n", "server.prot"),
        ("[web]\ncorz = {}\n", "web.corz"),
        (
            "[web.cors]\ncookie_secure = true\n",
            "web.cors.cookie_secure",
        ),
        ("[services.ai]\nenabled = true\n", "services.ai"),
        ("[integrations.vimeo]\n", "integrations"),
        ("[acme.front]\n", "acme"),
        ("[observability]\nx = 1\n", "observability.x"),
        (
            "[auth]\nargon2_memory_kb_extra = 1\n",
            "auth.argon2_memory_kb_extra",
        ),
        ("[auth]\nnew_key = 1\n", "auth.new_key"),
        ("[server]\nnew_key = 1\n", "server.new_key"),
    ] {
        let result = local(files).load(&[("ENVIRONMENT", "test")]);
        assert_eq!(subjects(result), [subject], "{files}");
    }

    let report = Stack::new(&[("default.toml", "[app]\nenvironment = \"production\"\n")])
        .load(&[("ENVIRONMENT", "test")])
        .expect_err("app.environment");
    assert_eq!(report.errors()[0].subject(), "app.environment");
    assert!(report.errors()[0].message().contains("ENVIRONMENT"));

    // A namespace table must be declared; a declared one need not be ours.
    let undeclared = Stack::new(&[("default.toml", "[demo]\nseats = 1\n")]);
    assert_eq!(
        subjects(undeclared.load(&[("ENVIRONMENT", "test")])),
        ["demo"]
    );
    Stack::new(&[(
        "default.toml",
        "[app]\nnamespaces = [\"demo\", \"acme\"]\n[acme.theme]\nname = \"x\"\n",
    )])
    .load(&[("ENVIRONMENT", "test")])
    .expect("other namespace");

    assert_eq!(
        subjects(local("[demo]\nseat = 1\n").load(&[("ENVIRONMENT", "test")])),
        ["demo"]
    );
}

#[test]
fn retired_argon2_file_keys_are_ignored_and_warned() {
    let stack = deployed_stack("uat", &[("auth.argon2_parallelism", "4")]);
    fs::write(
        stack.0.join("default.toml"),
        "[app]\nname = \"Acme\"\nnamespaces = [\"demo\"]\n\n[auth]\nargon2_memory_kb = 65536\nargon2_iterations = 3\n",
    )
    .expect("write retired keys to default config");

    let mut env = vec![("ENVIRONMENT", "uat")];
    env.extend(DEPLOYED_SECRETS);
    let loaded = stack
        .loader(&env)
        .require(&ALL_SERVICES)
        .load::<Demo>()
        .expect("retired keys are ignored");

    assert_eq!(loaded.warnings().len(), 3);
    for key in [
        "auth.argon2_memory_kb",
        "auth.argon2_iterations",
        "auth.argon2_parallelism",
    ] {
        assert!(
            loaded
                .warnings()
                .iter()
                .any(|warning| warning.contains(key)),
            "missing warning for {key}: {:?}",
            loaded.warnings()
        );
    }
}

#[test]
fn retired_argon2_keys_do_not_hide_overlay_read_or_parse_errors() {
    let unreadable = Stack::new(&[("default.toml", "")]);
    fs::create_dir(unreadable.0.join("uat.toml")).expect("create directory overlay");
    let read_report = unreadable
        .load(&[("ENVIRONMENT", "uat")])
        .expect_err("overlay read errors remain errors");
    assert_eq!(read_report.errors()[0].subject(), "uat.toml");

    let malformed = Stack::new(&[
        ("default.toml", ""),
        ("uat.toml", "[auth]\nargon2_memory_kb = 65536\nbroken = [\n"),
    ]);
    let parse_report = malformed
        .load(&[("ENVIRONMENT", "uat")])
        .expect_err("overlay parse errors remain errors");
    assert_eq!(parse_report.errors()[0].subject(), "uat.toml");
    assert!(parse_report.errors()[0].message().contains("invalid TOML"));
}

#[test]
fn always_url_shapes() {
    for (files, subject) in [
        (
            "[app.urls]\napi_base_url = \"api\"\n",
            "app.urls.api_base_url",
        ),
        (
            "[app.urls]\nfront_url = \"acme.test\"\n",
            "app.urls.front_url",
        ),
        (
            "[app.urls]\nadmin_url = \"ftp://acme.test\"\n",
            "app.urls.admin_url",
        ),
        (
            "[web.cors]\nallowed_origins = [\"https://acme.test/\"]\n",
            "web.cors.allowed_origins[0]",
        ),
        (
            "[services.email]\napp_url = \"/mail\"\n",
            "services.email.app_url",
        ),
        (
            "[services.s3]\nendpoint_url = \"silo:9000\"\n",
            "services.s3.endpoint_url",
        ),
        (
            "[services.s3]\npublic_base_url = \"https://u:p@acme.test\"\n",
            "services.s3.public_base_url",
        ),
        (
            "[services.s3]\npresign_url_base = \"https://\"\n",
            "services.s3.presign_url_base",
        ),
        (
            "[auth]\ngoogle_redirect_uri = \"callback\"\n",
            "auth.google_redirect_uri",
        ),
        (
            "[observability.error_tracking]\npublic_ingest = \"ingest\"\n",
            "observability.error_tracking.public_ingest",
        ),
        (
            "[observability.error_tracking]\nconnect_origin = \"https://a.test/x\"\n",
            "observability.error_tracking.connect_origin",
        ),
        (
            "[services.postgres]\nurl = \"mysql://db\"\n",
            "services.postgres.url",
        ),
    ] {
        let result = local(files).load(&[("ENVIRONMENT", "test")]);
        assert_eq!(subjects(result), [subject], "{files}");
    }

    local("[app.urls]\napi_base_url = \"/api\"\n[web.cors]\nallowed_origins = [\"*\"]\n")
        .load(&[("ENVIRONMENT", "test")])
        .expect("relative API URL and a local wildcard");
}

#[test]
fn always_pool_bounds() {
    for (files, subject) in [
        (
            "max_connections = 0\nmin_connections = 0",
            "services.postgres.max_connections",
        ),
        (
            "max_connections = 2\nmin_connections = 3",
            "services.postgres.min_connections",
        ),
        (
            "acquire_timeout_secs = 0",
            "services.postgres.acquire_timeout_secs",
        ),
        (
            "idle_timeout_secs = 0",
            "services.postgres.idle_timeout_secs",
        ),
    ] {
        let result =
            local(&format!("[services.postgres]\n{files}\n")).load(&[("ENVIRONMENT", "test")]);
        assert_eq!(subjects(result), [subject], "{files}");
    }
}

#[test]
fn always_known_adapter_and_enum_values() {
    for (files, subject) in [
        (
            "[services.email]\nadapter = \"sendgrid\"\n",
            "services.email.adapter",
        ),
        (
            "[services.email]\nsmtp_tls = \"maybe\"\n",
            "services.email.smtp_tls",
        ),
        (
            "[web.cookies]\nsame_site = \"none\"\n",
            "web.cookies.same_site",
        ),
        (
            "[server]\ntrusted_proxy = \"nginx\"\n",
            "server.trusted_proxy",
        ),
        ("[app]\nprofile_roles = [\"web\"]\n", "app.profile_roles"),
    ] {
        let result = Stack::new(&[("default.toml", files)]).load(&[("ENVIRONMENT", "test")]);
        assert_eq!(subjects(result), [subject], "{files}");
    }
}

#[test]
fn always_passkey_origins_match_the_rp_id() {
    for (auth, subject) in [
        (
            "webauthn_rp_id = \"acme.test\"\nwebauthn_rp_origins = [\"https://other.test\"]",
            "auth.webauthn_rp_origins[0]",
        ),
        (
            "webauthn_rp_id = \"acme.test\"\nwebauthn_rp_origins = [\"https://evilacme.test\"]",
            "auth.webauthn_rp_origins[0]",
        ),
        (
            "webauthn_rp_id = \"acme.test\"\nwebauthn_rp_origins = [\"http://acme.test\"]",
            "auth.webauthn_rp_origins[0]",
        ),
        (
            "webauthn_rp_id = \"https://acme.test\"",
            "auth.webauthn_rp_id",
        ),
        ("webauthn_rp_id = \"acme.test\"", "auth.webauthn_rp_origins"),
        (
            "webauthn_rp_origins = [\"https://acme.test\"]",
            "auth.webauthn_rp_id",
        ),
    ] {
        let result = local(&format!("[auth]\n{auth}\n")).load(&[("ENVIRONMENT", "test")]);
        assert_eq!(subjects(result), [subject], "{auth}");
    }

    local("[auth]\nwebauthn_rp_id = \"localhost\"\nwebauthn_rp_origins = [\"http://localhost:4174\"]\n")
        .load(&[("ENVIRONMENT", "test")])
        .expect("http loopback");
}

#[test]
fn token_lifetimes_are_non_zero() {
    for field in [
        "jwt_access_token_lifetime_minutes",
        "jwt_refresh_token_lifetime_days",
    ] {
        let result = local(&format!("[auth]\n{field} = 0\n")).load(&[("ENVIRONMENT", "test")]);
        assert_eq!(subjects(result), [format!("auth.{field}")]);
    }
}

#[test]
fn deployed_secret_in_a_file_fails() {
    for (path, literal) in [
        ("services.postgres.url", "\"postgres://file/db\""),
        ("services.postgres.test_url", "\"postgres://file/test\""),
    ] {
        assert_rejects("uat", &[(path, literal)], path);
    }
    let report = deployed(
        "production",
        &[
            ("services.s3.access_key_id", "\"s3cr3t-id\""),
            ("services.s3.secret_access_key", "\"s3cr3t-key\""),
            ("demo.api_key", "\"s3cr3t-app\""),
        ],
        &[],
    )
    .expect_err("file secrets");
    let subjects: Vec<_> = report
        .errors()
        .iter()
        .map(|issue| issue.subject())
        .collect();
    assert_eq!(
        subjects,
        [
            "services.s3.access_key_id",
            "services.s3.secret_access_key",
            "demo.api_key"
        ]
    );
    assert!(!report.to_string().contains("s3cr3t"), "{report}");

    // An empty string is unset, and local-dev may keep dev credentials.
    deployed("uat", &[("services.postgres.url", "\"\"")], &[]).expect("empty");
    local("[services.postgres]\nurl = \"postgres://file/db\"\n")
        .load(&[("ENVIRONMENT", "test")])
        .expect("local-dev file secret");
}

#[test]
fn secrets_without_a_file_field_fail_in_every_environment() {
    for (files, env_key) in [
        ("[services.email]\nsmtp_password = \"x\"\n", "SMTP_PASSWORD"),
        (
            "[services.s3]\nsession_token = \"x\"\n",
            "AWS_SESSION_TOKEN",
        ),
        ("[auth]\njwt_private_key = \"x\"\n", "AUTH_JWT_PRIVATE_KEY"),
        ("[auth]\njwt_public_key = \"x\"\n", "AUTH_JWT_PUBLIC_KEY"),
        ("[auth]\nencryption_key = \"x\"\n", "ENCRYPTION_KEY"),
        (
            "[auth]\noauth_secret_key = \"x\"\n",
            "AUTH_OAUTH_SECRET_KEY",
        ),
        (
            "[auth]\ngoogle_client_secret = \"x\"\n",
            "AUTH_GOOGLE_CLIENT_SECRET",
        ),
        (
            "[observability.error_tracking]\ndsn = \"x\"\n",
            "ERROR_TRACKING_DSN",
        ),
        (
            "[observability.error_tracking]\nauth = \"x\"\n",
            "ERROR_TRACKING_AUTH",
        ),
    ] {
        let report = local(files)
            .load(&[("ENVIRONMENT", "test")])
            .expect_err(env_key);
        assert!(report.errors()[0].message().contains(env_key), "{report}");
    }
}

#[test]
fn deployed_database_url_comes_from_the_environment() {
    assert_eq!(
        subjects(deployed("uat", &[], &[("DATABASE_URL", "")])),
        ["DATABASE_URL"]
    );
    // Only for a process that uses Postgres.
    deployed_stack("uat", &[])
        .load(&[("ENVIRONMENT", "uat")])
        .expect("no services required");
}

#[test]
fn deployed_web() {
    for (path, literal, subject) in [
        ("web.cors.allowed_origins", "[]", "web.cors.allowed_origins"),
        (
            "web.cors.allowed_origins",
            "[\"http://acme.example\"]",
            "web.cors.allowed_origins[0]",
        ),
        (
            "web.cors.allowed_origins",
            "[\"*\"]",
            "web.cors.allowed_origins[0]",
        ),
        (
            "web.cors.allowed_origins",
            "[\"https://*.acme.example\"]",
            "web.cors.allowed_origins[0]",
        ),
        (
            "web.cors.allowed_origins",
            "[\"https://localhost\"]",
            "web.cors.allowed_origins[0]",
        ),
        (
            "web.cors.allowed_origins",
            "[\"https://127.0.0.1\"]",
            "web.cors.allowed_origins[0]",
        ),
        (
            "web.cors.allowed_origins",
            "[\"https://[::1]\"]",
            "web.cors.allowed_origins[0]",
        ),
        (
            "web.cors.allowed_origins",
            "[\"https://acme.test\"]",
            "web.cors.allowed_origins[0]",
        ),
        ("web.cookies.secure", "false", "web.cookies.secure"),
        (
            "web.cookies.csrf_protection",
            "false",
            "web.cookies.csrf_protection",
        ),
        (
            "app.urls.api_base_url",
            "\"https://localhost:3000\"",
            "app.urls.api_base_url",
        ),
    ] {
        for env_name in ["dev", "uat"] {
            assert_rejects(env_name, &[(path, literal)], subject);
        }
    }

    // These two also leave the derived passkey origins off the RP ID.
    for path in ["app.urls.front_url", "app.urls.admin_url"] {
        let found = subjects(deployed("uat", &[(path, "\"https://acme.test\"")], &[]));
        assert!(found.contains(&path.to_owned()), "{path}: {found:?}");
    }
}

#[test]
fn deployed_auth() {
    for key in [
        "AUTH_JWT_PRIVATE_KEY",
        "AUTH_JWT_PUBLIC_KEY",
        "ENCRYPTION_KEY",
    ] {
        assert_eq!(subjects(deployed("uat", &[], &[(key, "")])), [key]);
    }
    assert_rejects(
        "uat",
        &[("auth.webauthn_rp_id", "\"\"")],
        "auth.webauthn_rp_id",
    );
    assert_rejects(
        "uat",
        &[
            ("auth.webauthn_rp_id", "\"localhost\""),
            ("auth.webauthn_rp_origins", "[\"http://localhost\"]"),
        ],
        "auth.webauthn_rp_id",
    );
}

#[test]
fn deployed_email() {
    for env_name in ["dev", "uat", "production"] {
        assert_rejects(
            env_name,
            &[("services.email.default_from", "\"\"")],
            "services.email.default_from",
        );
        assert_rejects(
            env_name,
            &[("services.email.default_from", "\"not-an-email\"")],
            "services.email.default_from",
        );
        assert_rejects(
            env_name,
            &[("services.email.adapter", "\"noop\"")],
            "services.email.adapter",
        );
        for host in ["\"\"", "\"localhost\"", "\"127.0.0.1\"", "\"::1\""] {
            assert_rejects(
                env_name,
                &[("services.email.smtp_host", host)],
                "services.email.smtp_host",
            );
        }
        assert_eq!(
            subjects(deployed(env_name, &[], &[("SMTP_USERNAME", "mailer")])),
            ["services.email.smtp_username"]
        );
    }
}

#[test]
fn deployed_s3() {
    assert_rejects(
        "uat",
        &[("services.s3.bucket", "\"\"")],
        "services.s3.bucket",
    );
    assert_rejects(
        "uat",
        &[("services.s3.public_read", "true")],
        "services.s3.public_read",
    );
    deployed(
        "uat",
        &[
            ("services.s3.bucket", "\"\""),
            ("services.s3.allow_noop", "true"),
        ],
        &[],
    )
    .expect("storage-less on purpose");
}

#[test]
fn production_requires_smtp_tls_while_uat_does_not() {
    for tls in ["\"none\"", "\"opportunistic\""] {
        let change = [("services.email.smtp_tls", tls)];
        deployed("uat", &change, &[]).expect("UAT capture server");
        assert_rejects("production", &change, "services.email.smtp_tls");
    }
}

#[test]
fn deployed_service_checks_run_only_for_required_services() {
    let stack = Stack::new(&[("default.toml", ""), ("production.toml", "")]);
    stack
        .load(&[("ENVIRONMENT", "production")])
        .expect("nothing required");
}

#[test]
fn every_failure_is_collected_and_apps_can_only_add() {
    let report = deployed(
        "production",
        &[
            ("server.port", "\"abc\""),
            ("server.prot", "1"),
            ("web.cookies.secure", "false"),
            ("services.email.smtp_tls", "\"none\""),
            ("demo.forbidden", "true"),
        ],
        &[("ENCRYPTION_KEY", ""), ("SMTP_PORT", "x")],
    )
    .expect_err("many");
    let mut found: Vec<_> = report
        .errors()
        .iter()
        .map(|issue| issue.subject())
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "ENCRYPTION_KEY",
            "SMTP_PORT",
            "demo.forbidden",
            "server.port",
            "server.prot",
            "services.email.smtp_tls",
            "web.cookies.secure",
        ]
    );
}

#[test]
fn transaction_pooling_preserves_cache_and_requires_deployed_migration_url() {
    let config = local("[services.postgres]\npooling = \"transaction\"\n")
        .load(&[("ENVIRONMENT", "test")])
        .expect("local config");
    assert_eq!(
        config.shared.services.postgres.statement_cache_capacity,
        None
    );
    let config =
        local("[services.postgres]\npooling = \"transaction\"\nstatement_cache_capacity = 2\n")
            .load(&[("ENVIRONMENT", "test")])
            .expect("configured cache");
    assert_eq!(
        config.shared.services.postgres.statement_cache_capacity,
        Some(2)
    );
    let zero =
        local("[services.postgres]\npooling = \"transaction\"\nstatement_cache_capacity = 0\n")
            .load(&[("ENVIRONMENT", "test")]);
    assert_eq!(
        subjects(zero),
        ["services.postgres.statement_cache_capacity"]
    );
    local("[services.postgres]\nstatement_cache_capacity = 0\n")
        .load(&[("ENVIRONMENT", "test")])
        .expect("session pooling allows a zero cache");
    let changes = [("services.postgres.pooling", "\"transaction\"")];
    assert_eq!(
        subjects(deployed("uat", &changes, &[])),
        ["MIGRATION_DATABASE_URL"]
    );
    deployed(
        "uat",
        &changes,
        &[("MIGRATION_DATABASE_URL", "postgres://direct/db")],
    )
    .expect("direct migration URL");
}
