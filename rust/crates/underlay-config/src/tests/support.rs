use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::merge::set_dotted_value;
use crate::{AppSection, ConfigLoader, ConfigReport, Context, EnvKey, Loaded, Report, Service};

pub(super) const ALL_SERVICES: [Service; 5] = [
    Service::Postgres,
    Service::Web,
    Service::Auth,
    Service::Email,
    Service::S3,
];

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Demo {
    pub(super) seats: u32,
    pub(super) enabled: bool,
    pub(super) tags: Vec<String>,
    pub(super) api_key: Option<crate::Secret>,
    pub(super) forbidden: bool,
}

impl AppSection for Demo {
    const NAMESPACE: &'static str = "demo";

    fn env_keys() -> &'static [EnvKey] {
        const {
            &[
                EnvKey::integer("DEMO_SEATS").binds("demo.seats"),
                EnvKey::bool("DEMO_ENABLED").binds("demo.enabled"),
                EnvKey::list("DEMO_TAGS").binds("demo.tags"),
                EnvKey::secret("DEMO_API_KEY").binds("demo.api_key"),
                EnvKey::string("DEMO_TOOL_DIR"),
                EnvKey::alias("ACME_DATABASE_URL", "DATABASE_URL"),
                EnvKey::alias("ACME_ALLOW_NOOP_BLOB", "ALLOW_NOOP_BLOB"),
                EnvKey::alias("ACME_SEATS", "DEMO_SEATS"),
            ]
        }
    }

    fn validate(&self, cx: &Context<'_>, report: &mut Report) {
        if self.forbidden && cx.requires(Service::Web) && !cx.env().is_local_dev() {
            report.error("demo.forbidden", "not allowed when deployed");
        }
    }
}

/// A throwaway config directory.
pub(super) struct Stack(pub(super) PathBuf);

impl Stack {
    pub(super) fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "underlay-config-loader-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create config dir");
        for (name, contents) in files {
            fs::write(dir.join(name), contents).expect("write config file");
        }
        Self(dir)
    }

    pub(super) fn loader(&self, env: &[(&str, &str)]) -> ConfigLoader {
        ConfigLoader::new()
            .config_dir(&self.0)
            .env_source(env.iter().copied())
    }

    pub(super) fn load(&self, env: &[(&str, &str)]) -> Result<Loaded<Demo>, ConfigReport> {
        self.loader(env).load()
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const BASE: &str = "[app]\nname = \"Acme\"\nnamespaces = [\"demo\"]\n";

/// A local-dev stack: `default.toml` plus the given files.
pub(super) fn local(default_extra: &str) -> Stack {
    Stack::new(&[("default.toml", &format!("{BASE}{default_extra}"))])
}

/// Load a local-dev (`test`) stack with extra variables.
pub(super) fn load_test(env: &[(&str, &str)]) -> Result<Loaded<Demo>, ConfigReport> {
    let mut vars = vec![("ENVIRONMENT", "test")];
    vars.extend_from_slice(env);
    local("").load(&vars)
}

const DEPLOYED_OVERLAY: &str = r#"
[app.urls]
api_base_url = "https://api.acme.example"
front_url = "https://acme.example"
admin_url = "https://admin.acme.example"

[web.cors]
allowed_origins = ["https://acme.example", "https://admin.acme.example"]

[services.email]
adapter = "smtp"
default_from = "noreply@acme.example"
smtp_host = "mail.acme.example"

[services.s3]
bucket = "acme-media"

[auth]
webauthn_rp_id = "acme.example"
"#;

pub(super) const DEPLOYED_SECRETS: [(&str, &str); 4] = [
    ("DATABASE_URL", "postgres://u:p@db.internal/acme"),
    ("AUTH_JWT_PRIVATE_KEY", "private"),
    ("AUTH_JWT_PUBLIC_KEY", "public"),
    ("ENCRYPTION_KEY", "encryption"),
];

/// A deployment that passes every check, with `changes` (dotted path, TOML
/// literal) applied to its overlay.
pub(super) fn deployed_stack(env_name: &str, changes: &[(&str, &str)]) -> Stack {
    let mut overlay: Value = toml::from_str(DEPLOYED_OVERLAY).expect("overlay parses");
    for (path, literal) in changes {
        let table: Table = toml::from_str(&format!("v = {literal}")).expect("literal parses");
        set_dotted_value(&mut overlay, path, table["v"].clone()).expect("set value");
    }
    let overlay = toml::to_string(&overlay).expect("serialise overlay");
    Stack::new(&[
        ("default.toml", BASE),
        (&format!("{env_name}.toml"), &overlay),
    ])
}

/// Load that deployment with every service required. `env` entries override the
/// default secrets; an empty value unsets one.
pub(super) fn deployed(
    env_name: &str,
    changes: &[(&str, &str)],
    env: &[(&str, &str)],
) -> Result<Loaded<Demo>, ConfigReport> {
    let mut vars = vec![("ENVIRONMENT", env_name)];
    vars.extend(DEPLOYED_SECRETS);
    vars.retain(|(name, _)| !env.iter().any(|(other, _)| other == name));
    vars.extend_from_slice(env);
    deployed_stack(env_name, changes)
        .loader(&vars)
        .require(&ALL_SERVICES)
        .load()
}

pub(super) fn subjects(result: Result<Loaded<Demo>, ConfigReport>) -> Vec<String> {
    match result {
        Ok(_) => Vec::new(),
        Err(report) => report
            .errors()
            .iter()
            .map(|issue| issue.subject().to_owned())
            .collect(),
    }
}
