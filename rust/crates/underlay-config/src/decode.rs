//! Strict, collect-everything decoding of the merged tree into shared sections.

use serde::de::DeserializeOwned;
use toml::{Table, Value};

use crate::report::Report;
use crate::sections::SharedConfig;

pub(crate) const SHARED_TABLES: [&str; 7] = [
    "app",
    "server",
    "logging",
    "web",
    "services",
    "auth",
    "observability",
];

pub(crate) fn decode_shared(root: &Table, report: &mut Report) -> SharedConfig {
    let mut shared = SharedConfig {
        app: section(root, "app", &["urls"], report),
        server: section(root, "server", &[], report),
        logging: section(root, "logging", &[], report),
        auth: section(root, "auth", &[], report),
        ..SharedConfig::default()
    };

    let app = child_table(root, "app", report);
    shared.app.urls = section(&app, "app.urls", &[], report);

    let web = parent_table(root, "web", &["cors", "cookies"], report);
    shared.web.cors = section(&web, "web.cors", &[], report);
    shared.web.cookies = section(&web, "web.cookies", &[], report);

    let services = parent_table(root, "services", &["postgres", "email", "s3"], report);
    shared.services.postgres = section(&services, "services.postgres", &[], report);
    shared.services.email = section(&services, "services.email", &[], report);
    shared.services.s3 = section(&services, "services.s3", &[], report);

    let observability = parent_table(root, "observability", &["error_tracking"], report);
    shared.observability.error_tracking =
        section(&observability, "observability.error_tracking", &[], report);

    shared
}

/// The table `name` of `parent`, or empty. Reports a non-table once.
fn child_table(parent: &Table, name: &str, report: &mut Report) -> Table {
    match parent.get(name) {
        Some(Value::Table(table)) => table.clone(),
        Some(_) => {
            report.error(name, "expected a table");
            Table::new()
        }
        None => Table::new(),
    }
}

/// A table that only holds other tables.
fn parent_table(root: &Table, name: &str, children: &[&str], report: &mut Report) -> Table {
    let table = child_table(root, name, report);
    for key in table.keys() {
        if !children.contains(&key.as_str()) {
            let path = format!("{name}.{key}");
            report.error(path, "unknown key");
        }
    }
    table
}

/// Decode the table at `path` (its last segment looked up in `parent`).
///
/// Every field has a default, so each key can be tried on its own; that finds
/// all the bad keys instead of the first.
fn section<S>(parent: &Table, path: &str, children: &[&str], report: &mut Report) -> S
where
    S: DeserializeOwned + Default,
{
    let name = path.rsplit('.').next().unwrap_or(path);
    let table = match parent.get(name) {
        Some(Value::Table(table)) => table,
        Some(_) => {
            report.error(path, "expected a table");
            return S::default();
        }
        None => return S::default(),
    };

    let mut accepted = Table::new();
    for (key, value) in table {
        if children.contains(&key.as_str()) {
            continue;
        }
        let value = normalize(value.clone());
        let unset = matches!(&value, Value::String(text) if text.is_empty());
        let probe = Value::Table(Table::from_iter([(key.clone(), value.clone())]));
        match probe.try_into::<S>() {
            Err(err) if err.message().starts_with("unknown field") => {
                report.error(format!("{path}.{key}"), unknown_key_message(path, key));
            }
            _ if unset => {}
            Err(err) => report.error(format!("{path}.{key}"), redact_message(err.message())),
            Ok(_) => {
                accepted.insert(key.clone(), value);
            }
        }
    }

    Value::Table(accepted).try_into().unwrap_or_else(|err| {
        report.error(path, redact_message(err.message()));
        S::default()
    })
}

/// Trim strings and drop empty list entries: an empty string means unset.
fn normalize(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(text.trim().to_owned()),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(normalize)
                .filter(|item| !matches!(item, Value::String(text) if text.is_empty()))
                .collect(),
        ),
        other => other,
    }
}

fn unknown_key_message(path: &str, key: &str) -> String {
    let hint = match (path, key) {
        ("app", "environment") => "remove it; ENVIRONMENT selects the environment",
        ("services.email", "smtp_password") => "a secret with no file field; set SMTP_PASSWORD",
        ("services.s3", "session_token") => "a secret with no file field; set AWS_SESSION_TOKEN",
        ("auth", "jwt_private_key") => "a secret with no file field; set AUTH_JWT_PRIVATE_KEY",
        ("auth", "jwt_public_key") => "a secret with no file field; set AUTH_JWT_PUBLIC_KEY",
        ("auth", "encryption_key") => "a secret with no file field; set ENCRYPTION_KEY",
        ("auth", "oauth_secret_key") => "a secret with no file field; set AUTH_OAUTH_SECRET_KEY",
        ("auth", "google_client_secret") => {
            "a secret with no file field; set AUTH_GOOGLE_CLIENT_SECRET"
        }
        ("observability.error_tracking", "dsn") => {
            "a secret with no file field; set ERROR_TRACKING_DSN"
        }
        ("observability.error_tracking", "auth") => {
            "a secret with no file field; set ERROR_TRACKING_AUTH"
        }
        ("auth", "webauthn_rp_origin" | "webauthn_additional_rp_origins") => {
            "use the webauthn_rp_origins list"
        }
        ("web.cors", "cookie_domain" | "cookie_secure") => "cookie settings live in [web.cookies]",
        _ => return "unknown key".to_owned(),
    };
    format!("unknown key: {hint}")
}

/// serde quotes the offending value in type errors. Keep only the expectation.
pub(crate) fn redact_message(message: &str) -> String {
    if message.starts_with("invalid type") || message.starts_with("invalid value") {
        if let Some((_, expected)) = message.rsplit_once(", expected ") {
            return format!("invalid value, expected {expected}");
        }
        return "invalid value".to_owned();
    }
    if message.starts_with("unknown variant") {
        if let Some((_, expected)) = message.split_once("`, expected ") {
            return format!("unknown value, expected {expected}");
        }
        return "unknown value".to_owned();
    }
    message.to_owned()
}
