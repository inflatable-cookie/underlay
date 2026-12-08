//! A whole app config from one struct: no `std::env::var` anywhere.

use std::fs;

use serde::Deserialize;
use underlay_config::{
    AppSection, ConfigLoader, Context, EnvKey, Environment, Loaded, Report, Secret, Service,
};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Farmyard {
    commerce: Commerce,
    ai: Ai,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Commerce {
    payment_provider: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Ai {
    enabled: bool,
    api_key: Option<Secret>,
}

impl AppSection for Farmyard {
    const NAMESPACE: &'static str = "farmyard";

    fn env_keys() -> &'static [EnvKey] {
        const {
            &[
                EnvKey::secret("AI_ROUTER_API_KEY").binds("farmyard.ai.api_key"),
                EnvKey::bool("AI_RUNTIME_ENABLED").binds("farmyard.ai.enabled"),
                EnvKey::string("FARMYARD_OCI_DIR"),
            ]
        }
    }

    fn validate(&self, cx: &Context<'_>, report: &mut Report) {
        if !cx.env().is_local_dev() && self.commerce.payment_provider == "fake" {
            report.error(
                "farmyard.commerce.payment_provider",
                "fake payments are local only",
            );
        }
        if self.ai.enabled && self.ai.api_key.is_none() {
            report.error("AI_ROUTER_API_KEY", "required when AI is enabled");
        }
    }
}

const DEFAULT_TOML: &str = r#"
[app]
name = "Acowtancy"
namespaces = ["farmyard"]

[farmyard.commerce]
payment_provider = "stripe"
"#;

const EFFIGY_TOML: &str = r#"
[app.urls]
front_url = "https://acowtancy.test"
admin_url = "https://dairy.acowtancy.test"

[services.postgres]
url = "postgres://postgres:secret@postgres:5432/acowtancy"

[farmyard.commerce]
payment_provider = "fake"

[auth]
webauthn_rp_id = "acowtancy.test"
"#;

fn load(env: &[(&str, &str)]) -> Result<Loaded<Farmyard>, underlay_config::ConfigReport> {
    let dir = std::env::temp_dir().join(format!(
        "underlay-config-example-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir_all(&dir).expect("create config dir");
    fs::write(dir.join("default.toml"), DEFAULT_TOML).expect("default.toml");
    fs::write(dir.join("effigy.toml"), EFFIGY_TOML).expect("effigy.toml");

    let result = ConfigLoader::new()
        .config_dir(&dir)
        .require(&[Service::Postgres, Service::Web, Service::Auth])
        .env_source(env.iter().copied())
        .load();
    fs::remove_dir_all(&dir).expect("remove config dir");
    result
}

#[test]
fn one_struct_loads_the_whole_config() {
    let config = load(&[
        ("ENVIRONMENT", "effigy"),
        ("AI_RUNTIME_ENABLED", "true"),
        ("AI_ROUTER_API_KEY", "router-key"),
        ("FARMYARD_OCI_DIR", "/srv/oci"),
    ])
    .expect("load");

    assert_eq!(config.env, Environment::Effigy);
    assert_eq!(config.shared.server.port, 3000);
    assert_eq!(config.app.commerce.payment_provider, "fake");
    assert!(config.app.ai.enabled);
    assert_eq!(
        config.app.ai.api_key.as_ref().map(Secret::expose),
        Some("router-key")
    );
    assert_eq!(config.env_var("FARMYARD_OCI_DIR"), Ok(Some("/srv/oci")));
    assert!(!format!("{config:?}").contains("router-key"));
}

#[test]
fn app_checks_join_the_report() {
    let report =
        load(&[("ENVIRONMENT", "effigy"), ("AI_RUNTIME_ENABLED", "1")]).expect_err("missing key");
    assert_eq!(report.errors()[0].subject(), "AI_ROUTER_API_KEY");
}
