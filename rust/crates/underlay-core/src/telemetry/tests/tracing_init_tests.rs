use super::*;

#[test]
fn environment_paths_re_export_the_core_types() {
    let env: crate::Environment = Environment::parse("uat");
    let format: crate::LogFormat = env.default_log_format();
    assert_eq!(env, Environment::Staging);
    assert_eq!(format, LogFormat::Json);
}

#[test]
fn observability_config_builders_apply_overrides() {
    let cfg = ObservabilityConfig::new()
        .with_level("debug")
        .with_json()
        .with_pretty()
        .with_format(LogFormat::Json)
        .with_environment(Environment::Prod);

    assert_eq!(cfg.level(), Some("debug"));
    assert_eq!(cfg.format(), LogFormat::Json);
    assert_eq!(cfg.environment(), Some(Environment::Prod));
}

#[test]
fn for_environment_uses_env_default_format() {
    let prod = ObservabilityConfig::for_environment(Environment::Prod);
    assert_eq!(prod.format(), LogFormat::Json);
    assert_eq!(prod.environment(), Some(Environment::Prod));
    assert_eq!(prod.level(), None);

    let local = ObservabilityConfig::for_environment(Environment::Local);
    assert_eq!(local.format(), LogFormat::Pretty);
    assert_eq!(local.environment(), Some(Environment::Local));
}

#[test]
fn fallible_init_uses_environment_format_and_filter() {
    // Each invocation gets its own global subscriber and RUST_LOG setting.
    const TEST: &str = "telemetry::tests::fallible_init_uses_environment_format_and_filter";
    const CHILD_ENV: &str = "UNDERLAY_TEST_TELEMETRY_ENV";

    if let Ok(env) = std::env::var(CHILD_ENV) {
        let config =
            ObservabilityConfig::for_environment(Environment::parse(&env)).with_level("warn");
        try_init_tracing(config).unwrap();
        tracing::info!("underlay-test-info-event");
        tracing::warn!("underlay-test-warn-event");
        for format in [LogFormat::Json, LogFormat::Pretty] {
            assert!(try_init_tracing(ObservabilityConfig::new().with_format(format)).is_err());
        }
        return;
    }

    for (env, rust_log, expect_info) in [
        ("dev", Some("info"), true),
        ("test", None, false),
        ("test", Some("["), false),
    ] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", TEST, "--nocapture"]);
        command.env(CHILD_ENV, env).env_remove("RUST_LOG");
        if let Some(rust_log) = rust_log {
            command.env("RUST_LOG", rust_log);
        }
        let result = command.output().unwrap();
        let stdout = String::from_utf8(result.stdout).unwrap();
        assert!(result.status.success(), "{stdout}\n{:?}", result.stderr);
        assert_eq!(stdout.contains("underlay-test-info-event"), expect_info);
        let line = stdout
            .lines()
            .find(|line| line.contains("underlay-test-warn-event"))
            .unwrap();
        let event = serde_json::from_str::<serde_json::Value>(line);
        if env == "dev" {
            assert_eq!(event.unwrap()["message"], "underlay-test-warn-event");
        } else {
            assert!(event.is_err());
        }
    }
}
