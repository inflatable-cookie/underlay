//! The file stack: which files are read, and what they may contain.

use std::path::Path;

use toml::{Table, Value};
use underlay_core::Environment;

use crate::decode::SHARED_TABLES;
use crate::report::Report;
use crate::retired::strip_retired_auth_argon2_keys;
use crate::stack::read_toml_file;
use crate::{ConfigError, EnvKey};

/// The files of the stack, in merge order. `None` when the stack is broken.
pub(crate) fn read_files(
    dir: &Path,
    env_name: &str,
    env: Environment,
    report: &mut Report,
) -> Option<Vec<(String, Value)>> {
    let mut wanted = vec![("default.toml".to_owned(), true)];
    wanted.push((format!("{env_name}.toml"), env.is_deployed()));
    if env_name != "local" && env != Environment::Test {
        if env.is_deployed() {
            if dir.join("local.toml").exists() {
                report.warn("local.toml is ignored when deployed");
            }
        } else {
            wanted.push(("local.toml".to_owned(), false));
        }
    }

    let mut files = Vec::new();
    let mut broken = false;
    for (name, required) in wanted {
        match read_toml_file(&dir.join(&name)) {
            Ok(mut value) => {
                for key in strip_retired_auth_argon2_keys(&mut value) {
                    report.warn(format!("auth.{key} is retired and ignored"));
                }
                files.push((name, value));
            }
            Err(ConfigError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                if required {
                    report.error(name.as_str(), "required config file is missing");
                    // A missing overlay still leaves a stack worth checking.
                    broken |= name == "default.toml";
                }
            }
            Err(ConfigError::Parse { path, source }) => {
                report.error(name, parse_error_message(&path, &source));
                broken = true;
            }
            Err(_) => {
                report.error(name, "could not be read");
                broken = true;
            }
        }
    }
    (!broken).then_some(files)
}

/// The parser's own `Display` quotes the offending line, which may hold a
/// credential. Report the line number instead.
fn parse_error_message(path: &Path, error: &toml::de::Error) -> String {
    let line = error.span().and_then(|span| {
        let raw = std::fs::read(path).ok()?;
        let before = raw.get(..span.start)?;
        Some(before.iter().filter(|byte| **byte == b'\n').count() + 1)
    });
    match line {
        Some(line) => format!("invalid TOML at line {line}: {}", error.message()),
        None => format!("invalid TOML: {}", error.message()),
    }
}

pub(crate) fn check_top_level(
    root: &Table,
    namespace: &str,
    namespaces: &[String],
    report: &mut Report,
) {
    for declared in namespaces {
        if SHARED_TABLES.contains(&declared.as_str()) {
            report.error("app.namespaces", "cannot list a table Underlay owns");
        }
    }
    for (key, value) in root {
        if SHARED_TABLES.contains(&key.as_str()) {
            continue;
        }
        if !namespaces.contains(key) {
            let message = if key == namespace {
                "list this table in app.namespaces"
            } else {
                "unknown top-level table; app tables are listed in app.namespaces"
            };
            report.error(key.as_str(), message);
        } else if !value.is_table() {
            report.error(key.as_str(), "expected a table");
        }
    }
}

const SHARED_FILE_SECRETS: [(&str, &str); 4] = [
    ("services.postgres.url", "DATABASE_URL"),
    ("services.postgres.test_url", "TEST_DATABASE_URL"),
    ("services.s3.access_key_id", "AWS_ACCESS_KEY_ID"),
    ("services.s3.secret_access_key", "AWS_SECRET_ACCESS_KEY"),
];

pub(crate) fn check_secrets_in_files(
    files: &[(String, Value)],
    keys: &[EnvKey],
    report: &mut Report,
) {
    let app = keys
        .iter()
        .filter(|key| key.is_secret())
        .filter_map(|key| Some((key.target()?, key.name())));
    for (path, env_key) in SHARED_FILE_SECRETS.into_iter().chain(app) {
        for (file, value) in files {
            let set = path
                .split('.')
                .try_fold(value, |value, part| value.get(part))
                .is_some_and(
                    |value| !matches!(value, Value::String(text) if text.trim().is_empty()),
                );
            if set {
                report.error(
                    path,
                    format!("secret set in {file}; deployed environments take it from {env_key}"),
                );
            }
        }
    }
}
