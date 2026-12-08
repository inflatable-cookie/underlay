use super::*;

#[test]
fn environment_paths_re_export_the_core_types() {
    let env: underlay_core::Environment = Environment::parse("uat");
    let format: underlay_core::LogFormat = env.default_log_format();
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
