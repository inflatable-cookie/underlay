use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::bindings::{
    shared_key_class, BRIDGED_ALIASES, BRIDGED_KEYS, SHARED_KEYS, SHARED_SECRET_KEYS,
};
use crate::{assert_env_keys_declared, check_env_keys_declared, EnvKey};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StandardEnvKeysFixture {
    keys: BTreeMap<String, String>,
    bridged_aliases: BTreeMap<String, String>,
}

#[test]
fn standard_env_keys_fixture_matches_rust_bindings() {
    let fixture_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ts/config/standard-env-keys.json");
    let raw = fs::read_to_string(&fixture_path).expect("read standard-env-keys.json");
    let fixture: StandardEnvKeysFixture =
        serde_json::from_str(&raw).expect("parse standard-env-keys.json");

    let mut expected_keys = BTreeMap::new();
    for key in SHARED_KEYS {
        let class = shared_key_class(key).expect("shared key has class");
        expected_keys.insert(key.to_owned(), class.to_owned());
    }
    for (key, _) in BRIDGED_KEYS {
        let class = shared_key_class(key).expect("bridged key has class");
        expected_keys.insert(key.to_owned(), class.to_owned());
    }
    for (alias, _) in BRIDGED_ALIASES {
        let class = shared_key_class(alias).expect("bridged alias has class");
        expected_keys.insert(alias.to_owned(), class.to_owned());
    }

    assert_eq!(
        fixture.keys, expected_keys,
        "ts/config/standard-env-keys.json diverged from bindings.rs"
    );

    let expected_aliases: BTreeMap<String, String> = BRIDGED_ALIASES
        .iter()
        .map(|(alias, canonical)| ((*alias).to_owned(), (*canonical).to_owned()))
        .collect();
    assert_eq!(fixture.bridged_aliases, expected_aliases);

    for secret_key in SHARED_SECRET_KEYS {
        assert_eq!(
            fixture.keys.get(secret_key).map(String::as_str),
            Some("secret"),
            "secret key {secret_key} must have class secret"
        );
    }
}

fn write_temp_env_toml(name: &str, contents: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "underlay-config-env-authority-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("env.toml");
    fs::write(&path, contents).expect("write env.toml");
    path
}

#[test]
fn assert_env_keys_declared_passes_when_all_keys_and_classes_match() {
    const APP_KEYS: &[EnvKey] = &[
        EnvKey::secret("ACME_API_TOKEN").binds("acme.api_token"),
        EnvKey::string("ACME_REGION").binds("acme.region"),
        EnvKey::alias("ACME_LEGACY_DB_URL", "DATABASE_URL"),
    ];

    let path = write_temp_env_toml(
        "ok",
        r#"
version = 1

[keys.ENVIRONMENT]
class = "runtime-env"
required = "always"

[keys.DATABASE_URL]
class = "secret"
required = "deployed"
aliases = ["ACME_LEGACY_DB_URL"]

[keys.ACME_API_TOKEN]
class = "secret"
required = "always"

[keys.ACME_REGION]
class = "runtime-env"
"#,
    );

    assert_env_keys_declared(&path, APP_KEYS);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn check_env_keys_declared_reports_missing_and_mismatched_keys() {
    const APP_KEYS: &[EnvKey] = &[
        EnvKey::secret("ACME_API_TOKEN"),
        EnvKey::string("ACME_MISSING"),
        EnvKey::alias("ACME_OLD_TOKEN", "ACME_API_TOKEN"),
    ];

    let path = write_temp_env_toml(
        "errors",
        r#"
version = 1

[keys.DATABASE_URL]
class = "runtime-env"

[keys.ACME_API_TOKEN]
class = "runtime-env"
"#,
    );

    let err = check_env_keys_declared(&path, APP_KEYS).expect_err("should fail parity");
    let problems = err.problems();
    assert!(
        problems
            .iter()
            .any(|p| p.contains("standard key DATABASE_URL must have class \"secret\"")),
        "expected DATABASE_URL class error, got: {problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.contains("shared key ENVIRONMENT is not declared")),
        "expected ENVIRONMENT missing error, got: {problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.contains("secret app key ACME_API_TOKEN must have class \"secret\"")),
        "expected ACME_API_TOKEN class error, got: {problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.contains("app key ACME_MISSING is not declared")),
        "expected ACME_MISSING error, got: {problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.contains("app alias ACME_OLD_TOKEN (for ACME_API_TOKEN) is not declared")),
        "expected ACME_OLD_TOKEN alias error, got: {problems:?}"
    );

    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}
