//! Parity helper for checking Rust `EnvKey` declarations against `config/env.toml`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use toml::Value;

use crate::bindings::shared_key_class;
use crate::EnvKey;

/// Error returned when `config/env.toml` cannot be read, is invalid, or is
/// missing declarations for Rust environment keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvAuthorityParityError {
    path: PathBuf,
    problems: Vec<String>,
}

impl EnvAuthorityParityError {
    /// The `config/env.toml` path that was checked.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Individual parity problems found, in deterministic order.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }
}

impl fmt::Display for EnvAuthorityParityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "env authority parity failed for {}:",
            self.path.display()
        )?;
        for problem in &self.problems {
            writeln!(f, "  - {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for EnvAuthorityParityError {}

/// Check that `env_toml_path` declares `ENVIRONMENT`, every key in `app_keys`
/// (with `class = "secret"` when `EnvKey::is_secret()` is true), and gives any
/// declared Underlay standard key its canonical class.
pub fn check_env_keys_declared(
    env_toml_path: impl AsRef<Path>,
    app_keys: &[EnvKey],
) -> Result<(), EnvAuthorityParityError> {
    let path = env_toml_path.as_ref().to_path_buf();
    let content = fs::read_to_string(&path).map_err(|err| EnvAuthorityParityError {
        path: path.clone(),
        problems: vec![format!("failed to read env authority file: {err}")],
    })?;

    let root: toml::Table = content.parse().map_err(|err| EnvAuthorityParityError {
        path: path.clone(),
        problems: vec![format!("failed to parse TOML: {err}")],
    })?;

    let mut problems = Vec::new();

    match root.get("version").and_then(Value::as_integer) {
        Some(1) => {}
        _ => problems.push("version must be 1".to_owned()),
    }

    let Some(keys_table) = root.get("keys").and_then(Value::as_table) else {
        problems.push("missing [keys] table".to_owned());
        return Err(EnvAuthorityParityError { path, problems });
    };

    let mut declared_classes: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut declared_aliases: BTreeMap<String, String> = BTreeMap::new();

    for (key_name, entry) in keys_table {
        let Some(table) = entry.as_table() else {
            problems.push(format!("[keys.{key_name}] must be a table"));
            continue;
        };

        let class = table
            .get("class")
            .and_then(Value::as_str)
            .map(str::to_owned);
        declared_classes.insert(key_name.clone(), class.clone());

        if let Some(expected_class) = shared_key_class(key_name) {
            if class.as_deref() != Some(expected_class) {
                problems.push(format!(
                    "standard key {key_name} must have class \"{expected_class}\""
                ));
            }
        }

        if let Some(aliases) = table.get("aliases").and_then(Value::as_array) {
            for alias_val in aliases {
                if let Some(alias) = alias_val.as_str() {
                    declared_aliases.insert(alias.to_owned(), key_name.clone());
                }
            }
        }
    }

    if !declared_classes.contains_key("ENVIRONMENT") {
        problems.push("shared key ENVIRONMENT is not declared in [keys]".to_owned());
    }

    let mut checked_app_keys = BTreeSet::new();
    for key in app_keys {
        let name = key.name();
        if !checked_app_keys.insert(name) {
            continue;
        }

        if let Some(canonical) = key.alias_for() {
            let declared_directly = declared_classes.contains_key(name);
            let declared_as_alias = declared_aliases
                .get(name)
                .is_some_and(|target| target == canonical);
            if !declared_directly && !declared_as_alias {
                problems.push(format!(
                    "app alias {name} (for {canonical}) is not declared in [keys] or aliases"
                ));
            }
            continue;
        }

        match declared_classes.get(name) {
            None => {
                problems.push(format!("app key {name} is not declared in [keys]"));
            }
            Some(class) => {
                if key.is_secret() && class.as_deref() != Some("secret") {
                    problems.push(format!(
                        "secret app key {name} must have class \"secret\" in [keys.{name}]"
                    ));
                }
            }
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        problems.sort();
        Err(EnvAuthorityParityError { path, problems })
    }
}

/// Panic if [`check_env_keys_declared`] reports any missing or mismatched keys.
///
/// Intended as a one-line unit test in consumer apps:
///
/// ```no_run
/// use underlay_config::{assert_env_keys_declared, AppSection};
///
/// // assert_env_keys_declared("../../config/env.toml", MyAppSection::env_keys());
/// ```
#[track_caller]
pub fn assert_env_keys_declared(env_toml_path: impl AsRef<Path>, app_keys: &[EnvKey]) {
    if let Err(err) = check_env_keys_declared(env_toml_path, app_keys) {
        panic!("{err}");
    }
}
