//! Runs the JSON fixtures shared with the TypeScript loader. Their format is
//! documented in `ts/config/fixtures/README.md`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::support::Stack;
use crate::{AppSection, Loaded, Service};

#[derive(Debug, Default, Deserialize, Serialize)]
struct Open(BTreeMap<String, toml::Value>);

impl AppSection for Open {
    const NAMESPACE: &'static str = "demo";
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureFile {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    files: BTreeMap<String, Vec<String>>,
    env: BTreeMap<String, String>,
    #[serde(default)]
    require: Vec<String>,
    expect: Expect,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Expect {
    env: Option<String>,
    env_name: Option<String>,
    values: BTreeMap<String, serde_json::Value>,
    unset: Vec<String>,
    errors: Vec<String>,
    warnings: Vec<String>,
}

fn run(file: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ts/config/fixtures")
        .join(file);
    let raw = std::fs::read_to_string(&path).expect("read fixture");
    let fixture: FixtureFile = serde_json::from_str(&raw).expect("parse fixture");
    assert!(!fixture.cases.is_empty(), "{file} has no cases");

    for case in fixture.cases {
        let contents: Vec<(String, String)> = case
            .files
            .iter()
            .map(|(name, lines)| (name.clone(), lines.join("\n")))
            .collect();
        let borrowed: Vec<(&str, &str)> = contents
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let stack = Stack::new(&borrowed);
        let services: Vec<Service> = case
            .require
            .iter()
            .map(|name| match name.as_str() {
                "Postgres" => Service::Postgres,
                "Web" => Service::Web,
                "Auth" => Service::Auth,
                "Email" => Service::Email,
                "S3" => Service::S3,
                _ => panic!("unknown service {name}"),
            })
            .collect();
        let result = crate::ConfigLoader::new()
            .config_dir(&stack.0)
            .env_source(case.env.clone())
            .require(&services)
            .load::<Open>();
        check(&format!("{file}: {}", case.name), &case.expect, result);
    }
}

fn check(name: &str, expect: &Expect, result: Result<Loaded<Open>, crate::ConfigReport>) {
    let (loaded, warnings) = match result {
        Ok(loaded) => {
            assert!(expect.errors.is_empty(), "{name}: expected errors");
            let warnings = loaded.warnings().to_vec();
            (Some(loaded), warnings)
        }
        Err(report) => {
            let subjects: Vec<_> = report
                .errors()
                .iter()
                .map(|issue| issue.subject())
                .collect();
            assert_eq!(subjects, expect.errors, "{name}: {report}");
            (None, report.warnings().to_vec())
        }
    };

    assert_eq!(
        warnings.len(),
        expect.warnings.len(),
        "{name}: {warnings:?}"
    );
    for wanted in &expect.warnings {
        assert!(
            warnings.iter().any(|warning| warning.contains(wanted)),
            "{name}: no warning mentions {wanted}: {warnings:?}"
        );
    }
    let Some(loaded) = loaded else {
        return;
    };

    if let Some(env) = &expect.env {
        assert_eq!(&loaded.env.to_string(), env, "{name}");
    }
    if let Some(env_name) = &expect.env_name {
        assert_eq!(&loaded.env_name, env_name, "{name}");
    }
    let mut config = serde_json::to_value(&loaded.shared).expect("serialise");
    config["demo"] = serde_json::to_value(&loaded.app).expect("serialise app");
    let lookup = |path: &str| {
        path.split('.')
            .try_fold(&config, |value, part| value.get(part))
    };
    for (path, wanted) in &expect.values {
        assert_eq!(lookup(path), Some(wanted), "{name}: {path}");
    }
    for path in &expect.unset {
        assert!(
            lookup(path).is_none_or(serde_json::Value::is_null),
            "{name}: {path} is set"
        );
    }
}

#[test]
fn merge_fixtures() {
    run("merge.json");
}

#[test]
fn precedence_fixtures() {
    run("precedence.json");
}

#[test]
fn selection_fixtures() {
    run("selection.json");
}

#[test]
fn origin_rewrite_fixtures() {
    run("origin-rewrite.json");
}
