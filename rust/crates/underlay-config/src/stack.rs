use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;

use serde::de::DeserializeOwned;
use toml::Value;

use crate::merge::{merge_values, select_namespaced_or_legacy, set_dotted_value};
use crate::retired::strip_retired_auth_argon2_keys;
use crate::{ConfigError, DEFAULT_CONFIG_DIR, DEFAULT_ENVIRONMENT, DEFAULT_ENV_VAR};

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigStack {
    config_dir: PathBuf,
    environment: Option<String>,
    local_overlay: Option<String>,
    env_overrides: Vec<(String, Value)>,
}

impl ConfigStack {
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
            environment: Some(environment_from_vars(
                env::var(DEFAULT_ENV_VAR).ok(),
                || env::var("ENVIRONMENT_NAME").ok(),
            )),
            local_overlay: None,
            env_overrides: Vec::new(),
        }
    }

    pub fn from_project_root(root: impl AsRef<Path>) -> Self {
        Self::new(root.as_ref().join(DEFAULT_CONFIG_DIR))
    }

    pub fn with_environment(mut self, environment: impl Into<String>) -> Self {
        let environment = environment.into();
        self.environment = if environment.trim().is_empty() {
            None
        } else {
            Some(environment)
        };
        self
    }

    pub fn with_optional_local_overlay(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.local_overlay = if name.trim().is_empty() {
            None
        } else {
            Some(name)
        };
        self
    }

    pub fn with_env_override(mut self, dotted_key: impl Into<String>, value: Value) -> Self {
        self.env_overrides.push((dotted_key.into(), value));
        self
    }

    pub fn load<T>(&self) -> Result<T, ConfigError>
    where
        T: DeserializeOwned,
    {
        let value = self.load_value()?;
        value.try_into().map_err(ConfigError::Decode)
    }

    pub fn load_namespaced_or_legacy<T>(&self, namespace: &str) -> Result<T, ConfigError>
    where
        T: DeserializeOwned,
    {
        let mut value = select_namespaced_or_legacy(self.load_raw_value()?, namespace);
        warn_retired_auth_argon2_keys(&mut value);
        value.try_into().map_err(ConfigError::Decode)
    }

    pub fn load_value(&self) -> Result<Value, ConfigError> {
        let mut value = self.load_raw_value()?;
        warn_retired_auth_argon2_keys(&mut value);
        Ok(value)
    }

    fn load_raw_value(&self) -> Result<Value, ConfigError> {
        let mut merged = Value::Table(Default::default());

        self.merge_required_file(&mut merged, "default")?;

        if let Some(environment) = &self.environment {
            self.merge_optional_file(&mut merged, environment)?;
        }

        if let Some(local_overlay) = &self.local_overlay {
            self.merge_optional_file(&mut merged, local_overlay)?;
        }

        for (key, value) in &self.env_overrides {
            set_dotted_value(&mut merged, key, value.clone())?;
        }

        Ok(merged)
    }

    fn merge_required_file(&self, merged: &mut Value, name: &str) -> Result<(), ConfigError> {
        let path = self.config_dir.join(format!("{name}.toml"));
        let next = read_toml_file(&path)?;
        merge_values(merged, next);
        Ok(())
    }

    fn merge_optional_file(&self, merged: &mut Value, name: &str) -> Result<(), ConfigError> {
        validate_overlay_name(name)?;
        let path = self.config_dir.join(format!("{name}.toml"));
        let next = match read_toml_file(&path) {
            Ok(value) => value,
            Err(ConfigError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        merge_values(merged, next);
        Ok(())
    }
}

fn warn_retired_auth_argon2_keys(value: &mut Value) {
    for key in strip_retired_auth_argon2_keys(value) {
        eprintln!("warning: config: auth.{key} is retired and ignored");
    }
}

pub(crate) fn read_toml_file(path: &Path) -> Result<Value, ConfigError> {
    let raw = fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })?;

    toml::from_str::<Value>(&raw).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })
}

pub(crate) fn validate_overlay_name(name: &str) -> Result<(), ConfigError> {
    let reason = if name.is_empty() {
        Some("name cannot be empty")
    } else if name.trim() != name {
        Some("name cannot contain leading or trailing whitespace")
    } else if name == "." || name == ".." {
        Some("name cannot be a dot path component")
    } else if name.contains('/') || name.contains('\\') {
        Some("name cannot contain path separators")
    } else if name.chars().any(char::is_control) {
        Some("name cannot contain control characters")
    } else {
        None
    };

    if let Some(reason) = reason {
        return Err(ConfigError::InvalidOverlayName {
            name: name.to_owned(),
            reason,
        });
    }

    Ok(())
}

fn environment_from_vars(
    primary: Option<String>,
    legacy: impl FnOnce() -> Option<String>,
) -> String {
    let value = primary.or_else(|| {
        let value = legacy();
        if value.is_some() {
            static WARN: Once = Once::new();
            WARN.call_once(|| {
                tracing::warn!("ENVIRONMENT_NAME is deprecated; set ENVIRONMENT instead")
            });
        }
        value
    });
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_ENVIRONMENT.to_owned())
}

#[cfg(test)]
mod environment_tests {
    use super::environment_from_vars;

    #[test]
    fn environment_precedence_and_defaults() {
        assert_eq!(
            environment_from_vars(Some(" uat ".into()), || Some("prod".into())),
            "uat"
        );
        assert_eq!(
            environment_from_vars(None, || Some("staging".into())),
            "staging"
        );
        assert_eq!(environment_from_vars(None, || None), "dev");
        assert_eq!(
            environment_from_vars(Some(String::new()), || Some("prod".into())),
            "dev"
        );
    }
}
