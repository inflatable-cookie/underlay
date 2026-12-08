//! The app's own table and its declared environment keys.

use std::collections::BTreeMap;

use toml::{Table, Value};

use crate::decode::redact_message;
use crate::env_reader::{parse_bool, parse_list, EnvReader};
use crate::merge::set_dotted_value;
use crate::report::Report;
use crate::{AppSection, EnvKey, EnvKeyKind};

pub(crate) struct AppEnv {
    /// Every declared key, for [`Loaded::env_var`].
    pub(crate) declared: BTreeMap<&'static str, Option<String>>,
    /// `(env name, target path, value)` for the bound keys that are set.
    bound: Vec<(String, &'static str, Value)>,
}

pub(crate) fn read_app_keys(
    keys: &[EnvKey],
    reader: &EnvReader<'_>,
    report: &mut Report,
) -> AppEnv {
    let mut app = AppEnv {
        declared: BTreeMap::new(),
        bound: Vec::new(),
    };
    for key in keys.iter().filter(|key| key.alias_for().is_none()) {
        let Some(found) = reader.lookup(key.name(), report) else {
            app.declared.insert(key.name(), None);
            continue;
        };
        let raw = if key.is_secret() {
            found.secret()
        } else {
            found.text()
        };
        let value = match key.kind() {
            EnvKeyKind::String => Ok(Value::String(raw.to_owned())),
            EnvKeyKind::Bool => parse_bool(found.text())
                .map(Value::Boolean)
                .ok_or("expected true, false, 1 or 0"),
            EnvKeyKind::Integer => found
                .text()
                .parse()
                .map(Value::Integer)
                .map_err(|_| "expected an integer"),
            EnvKeyKind::List => Ok(Value::Array(
                parse_list(raw).into_iter().map(Value::String).collect(),
            )),
        };
        match value {
            Ok(value) => {
                app.declared.insert(key.name(), Some(raw.to_owned()));
                if let Some(target) = key.target() {
                    app.bound.push((found.name.clone(), target, value));
                }
            }
            Err(expected) => report.error(found.name.clone(), expected),
        }
    }
    app
}

/// An empty placeholder for a bound secret is unset, as the deployed secrets
/// check reads it, so it never decodes to an empty credential.
fn drop_empty_secrets(table: &mut Table, namespace: &str, keys: &[EnvKey]) {
    for key in keys.iter().filter(|key| key.is_secret()) {
        let Some(path) = key
            .target()
            .and_then(|target| target.strip_prefix(namespace)?.strip_prefix('.'))
        else {
            continue;
        };
        remove_empty(table, path);
    }
}

fn remove_empty(table: &mut Table, path: &str) {
    match path.split_once('.') {
        Some((head, rest)) => {
            if let Some(Value::Table(child)) = table.get_mut(head) {
                remove_empty(child, rest);
            }
        }
        None => {
            if matches!(table.get(path), Some(Value::String(text)) if text.trim().is_empty()) {
                table.remove(path);
            }
        }
    }
}

pub(crate) fn decode_app<T: AppSection>(
    root: &Table,
    keys: &[EnvKey],
    env: &AppEnv,
    report: &mut Report,
) -> Option<T> {
    let mut own = match root.get(T::NAMESPACE) {
        Some(Value::Table(table)) => table.clone(),
        _ => Table::new(),
    };
    drop_empty_secrets(&mut own, T::NAMESPACE, keys);
    let files = Value::Table(own);
    let prefix = format!("{}.", T::NAMESPACE);
    let bind = |table: &mut Value, target: &str, value: &Value| {
        let path = target.strip_prefix(&prefix).unwrap_or(target);
        set_dotted_value(table, path, value.clone())
    };

    let mut table = files.clone();
    for (name, target, value) in &env.bound {
        if bind(&mut table, target, value).is_err() {
            report.error(name.as_str(), format!("cannot be written to `{target}`"));
        }
    }

    let error = match table.try_into::<T>() {
        Ok(app) => return Some(app),
        Err(error) => error,
    };

    // Name the variable when the files alone are fine.
    let mut blamed = false;
    if files.clone().try_into::<T>().is_ok() {
        for (name, target, value) in &env.bound {
            let mut probe = files.clone();
            if bind(&mut probe, target, value).is_ok() && probe.try_into::<T>().is_err() {
                report.error(name.as_str(), format!("invalid value for `{target}`"));
                blamed = true;
            }
        }
    }
    if !blamed {
        let (subject, message) = app_error(T::NAMESPACE, &error);
        report.error(subject, message);
    }
    None
}

/// The full key path when serde knows it, and its message without any value.
fn app_error(namespace: &str, error: &toml::de::Error) -> (String, String) {
    let rendered = error.to_string();
    let path = rendered
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("in `")?.strip_suffix('`'));
    let subject = match path {
        Some(path) => format!("{namespace}.{path}"),
        None => namespace.to_owned(),
    };
    (subject, redact_message(error.message()))
}
