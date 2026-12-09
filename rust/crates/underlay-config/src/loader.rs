//! [`ConfigLoader`]: one call from files and environment to typed config.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use toml::{Table, Value};
use underlay_core::Environment;

use crate::app_table::{decode_app, read_app_keys};
use crate::bindings::{apply_shared, BRIDGED_ALIASES, BRIDGED_KEYS, SHARED_KEYS};
use crate::decode::{decode_shared, SHARED_TABLES};
use crate::env_reader::{EnvReader, EnvSource};
use crate::files::{check_secrets_in_files, check_top_level, read_files};
use crate::merge::merge_values;
use crate::profile::apply_profile;
use crate::report::{ConfigReport, Report};
use crate::sections::SharedConfig;
use crate::stack::validate_overlay_name;
use crate::url_shape::WebUrl;
use crate::validate::validate;
use crate::{discover_config_dir, EnvKey};

/// A shared service the process uses. Deployed checks run only for these, so
/// an API, its jobs and its tools can share config files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Service {
    Postgres,
    /// Browser-facing HTTP: CORS, cookies, CSRF and public URLs.
    Web,
    Auth,
    Email,
    S3,
}

/// An app's own config: the `[NAMESPACE]` table, its env keys and its checks.
///
/// Derive `Deserialize` with `#[serde(default, deny_unknown_fields)]`.
pub trait AppSection: DeserializeOwned {
    /// The top-level table, also listed in `app.namespaces` when present.
    const NAMESPACE: &'static str;

    /// Environment variables the app reads, including deprecated aliases.
    ///
    /// Wrap the array in `const { }`: the [`EnvKey`] constructors are `const`,
    /// but Rust does not extend their result to `'static` on its own.
    ///
    /// ```
    /// # use underlay_config::{AppSection, EnvKey};
    /// # #[derive(serde::Deserialize)]
    /// # struct Farmyard {}
    /// impl AppSection for Farmyard {
    ///     const NAMESPACE: &'static str = "farmyard";
    ///
    ///     fn env_keys() -> &'static [EnvKey] {
    ///         const { &[EnvKey::secret("AI_ROUTER_API_KEY").binds("farmyard.ai.api_key")] }
    ///     }
    /// }
    /// ```
    fn env_keys() -> &'static [EnvKey] {
        &[]
    }

    /// App checks, run after the shared ones. Add errors to `report`.
    fn validate(&self, _cx: &Context<'_>, _report: &mut Report) {}
}

/// What an app check can see.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    env: Environment,
    env_name: &'a str,
    shared: &'a SharedConfig,
    services: &'a [Service],
}

impl<'a> Context<'a> {
    pub fn env(&self) -> Environment {
        self.env
    }

    pub fn env_name(&self) -> &'a str {
        self.env_name
    }

    pub fn shared(&self) -> &'a SharedConfig {
        self.shared
    }

    pub fn requires(&self, service: Service) -> bool {
        self.services.contains(&service)
    }
}

/// `env_var` was asked for a key the app never declared.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("environment variable `{0}` is not declared in AppSection::env_keys")]
pub struct UndeclaredEnvKey(String);

/// A validated config.
#[derive(Clone)]
#[non_exhaustive]
pub struct Loaded<T> {
    /// Behaviour class.
    pub env: Environment,
    /// Raw `ENVIRONMENT`, which names the overlay (`uat`, `production`, …).
    pub env_name: String,
    pub shared: SharedConfig,
    pub app: T,
    declared: BTreeMap<&'static str, Option<String>>,
    warnings: Vec<String>,
}

impl<T> Loaded<T> {
    /// The value of a declared app key, `None` when unset.
    pub fn env_var(&self, name: &str) -> Result<Option<&str>, UndeclaredEnvKey> {
        self.declared
            .get(name)
            .map(Option::as_deref)
            .ok_or_else(|| UndeclaredEnvKey(name.to_owned()))
    }

    /// Deprecations and ignored inputs, already printed to stderr.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

impl<T: fmt::Debug> fmt::Debug for Loaded<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loaded")
            .field("env", &self.env)
            .field("env_name", &self.env_name)
            .field("shared", &self.shared)
            .field("app", &self.app)
            .field("env_keys", &self.declared.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// The strict loader for the canonical schema.
///
/// Precedence, lowest first: struct defaults, `default.toml`,
/// `<ENVIRONMENT>.toml`, `local.toml` (local-dev only), environment bindings,
/// then dev-profile values (`ENVIRONMENT=effigy` only).
///
/// ```no_run
/// use serde::Deserialize;
/// use underlay_config::{AppSection, ConfigLoader, Loaded, Service};
///
/// #[derive(Debug, Default, Deserialize)]
/// #[serde(default, deny_unknown_fields)]
/// struct Acme {
///     seats: u32,
/// }
///
/// impl AppSection for Acme {
///     const NAMESPACE: &'static str = "acme";
/// }
///
/// let config: Loaded<Acme> = ConfigLoader::new()
///     .require(&[Service::Postgres, Service::Web])
///     .load()?;
/// println!("listening on port {}", config.shared.server.port);
/// # Ok::<(), underlay_config::ConfigReport>(())
/// ```
#[derive(Clone, Default)]
pub struct ConfigLoader {
    config_dir: Option<PathBuf>,
    legacy_environment_vars: Vec<String>,
    services: Vec<Service>,
    env: EnvSource,
    env_overrides: BTreeMap<String, String>,
}

impl ConfigLoader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Use this directory instead of `CONFIG_DIR` or discovery.
    pub fn config_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config_dir = Some(dir.into());
        self
    }

    /// Accept a deprecated name for `ENVIRONMENT`, with a warning.
    /// `ENVIRONMENT_NAME` is always accepted.
    pub fn legacy_environment_var(mut self, name: impl Into<String>) -> Self {
        self.legacy_environment_vars.push(name.into());
        self
    }

    pub fn require(mut self, services: &[Service]) -> Self {
        for service in services {
            if !self.services.contains(service) {
                self.services.push(*service);
            }
        }
        self
    }

    /// Read variables from `vars` instead of the process environment.
    pub fn env_source<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env = EnvSource::Map(
            vars.into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        );
        self
    }

    /// Override a single environment variable on top of the process environment
    /// (or [`Self::env_source`]). Pass an empty string to mask a set variable as
    /// unset.
    pub fn env_override(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_overrides.insert(key.into(), value.into());
        self
    }

    /// Load, override and validate. Returns every failure at once.
    pub fn load<T: AppSection>(&self) -> Result<Loaded<T>, ConfigReport> {
        let mut report = Report::default();
        let keys = T::env_keys();
        check_registrations(T::NAMESPACE, keys, &mut report);
        let reader = EnvReader::new(&self.env, &self.env_overrides, self.aliases(keys));

        let Some(env_name) = select_environment(&reader, &mut report) else {
            return Err(report.into_failure());
        };
        let env = Environment::parse(&env_name);

        let dir = self.config_dir.clone().unwrap_or_else(|| {
            reader
                .lookup("CONFIG_DIR", &mut report)
                .map(|found| PathBuf::from(found.text()))
                .unwrap_or_else(|| discover_config_dir(None))
        });
        let Some(files) = read_files(&dir, &env_name, env, &mut report) else {
            return Err(report.into_failure());
        };

        let mut merged = Value::Table(Table::new());
        for (_, file) in &files {
            merge_values(&mut merged, file.clone());
        }
        let Value::Table(root) = merged else {
            report.error("config", "expected TOML tables");
            return Err(report.into_failure());
        };

        let mut shared = decode_shared(&root, &mut report);
        check_top_level(&root, T::NAMESPACE, &shared.app.namespaces, &mut report);
        if env.is_deployed() {
            check_secrets_in_files(&files, keys, &mut report);
        }

        apply_shared(&mut shared, &reader, env, &mut report);
        let app_env = read_app_keys(keys, &reader, &mut report);
        if env == Environment::Effigy {
            apply_profile(&mut shared, &reader, &mut report);
        }
        derive_defaults(&mut shared);
        validate(&shared, env, &self.services, &mut report);

        let app = decode_app::<T>(&root, keys, &app_env, &mut report);
        if let Some(app) = &app {
            let cx = Context {
                env,
                env_name: &env_name,
                shared: &shared,
                services: &self.services,
            };
            app.validate(&cx, &mut report);
        }

        match app {
            Some(app) if !report.has_errors() => {
                let warnings = report.finish()?;
                Ok(Loaded {
                    env,
                    env_name,
                    shared,
                    app,
                    declared: app_env.declared,
                    warnings,
                })
            }
            _ => Err(report.into_failure()),
        }
    }

    fn aliases(&self, keys: &'static [EnvKey]) -> Vec<(String, &'static str)> {
        let built_in = BRIDGED_ALIASES
            .iter()
            .map(|(alias, target)| ((*alias).to_owned(), *target));
        let legacy = self
            .legacy_environment_vars
            .iter()
            .map(|alias| (alias.clone(), "ENVIRONMENT"));
        let app = keys
            .iter()
            .filter_map(|key| Some((key.name().to_owned(), key.alias_for()?)));
        built_in.chain(legacy).chain(app).collect()
    }
}

fn is_shared_key(name: &str) -> bool {
    SHARED_KEYS.contains(&name) || BRIDGED_KEYS.iter().any(|(key, _)| *key == name)
}

fn check_registrations(namespace: &str, keys: &[EnvKey], report: &mut Report) {
    if namespace.is_empty() || namespace.contains('.') || SHARED_TABLES.contains(&namespace) {
        report.error(
            "AppSection::NAMESPACE",
            "must be one table name that Underlay does not own",
        );
    }
    let prefix = format!("{namespace}.");
    for (index, key) in keys.iter().enumerate() {
        let name = key.name();
        if keys[..index].iter().any(|other| other.name() == name) {
            report.error(name, "declared twice in env_keys");
        }
        if is_shared_key(name) {
            report.error(name, "is a shared key and cannot be redeclared");
        }
        if let Some(canonical) = key.alias_for() {
            let declared = keys
                .iter()
                .any(|other| other.alias_for().is_none() && other.name() == canonical);
            if !declared && !is_shared_key(canonical) {
                report.error(name, "is an alias of an unknown key");
            }
            if key.target().is_some() {
                report.error(name, "is an alias and cannot bind a path of its own");
            }
        } else if key
            .target()
            .is_some_and(|target| !target.starts_with(&prefix))
        {
            report.error(name, "must bind a path under the app namespace");
        }
    }
}

/// `ENVIRONMENT` picks both the behaviour class and the overlay. It is never
/// guessed.
fn select_environment(reader: &EnvReader<'_>, report: &mut Report) -> Option<String> {
    let Some(found) = reader.lookup("ENVIRONMENT", report) else {
        report.error(
            "ENVIRONMENT",
            "not set; name the environment, for example effigy, test, uat or production",
        );
        return None;
    };
    let name = found.text().to_owned();
    if validate_overlay_name(&name).is_err() || name.eq_ignore_ascii_case("default") {
        report.error("ENVIRONMENT", "is not a usable overlay file name");
        return None;
    }
    Some(name)
}

/// Fill the values the schema derives from others.
fn derive_defaults(config: &mut SharedConfig) {
    let urls = &mut config.app.urls;
    if urls.supported_versions.is_empty() {
        urls.supported_versions.extend(urls.api_version.clone());
    }

    let name = config.app.name.clone();
    let email = &mut config.services.email;
    email.app_name = email.app_name.take().or_else(|| name.clone());
    // A malformed front URL is reported once, not again as `app_url`.
    email.app_url = email.app_url.take().or_else(|| {
        let front = config.app.urls.front_url.as_ref();
        front.filter(|url| WebUrl::parse(url).is_some()).cloned()
    });

    let auth = &mut config.auth;
    auth.webauthn_rp_name = auth.webauthn_rp_name.take().or_else(|| name.clone());
    auth.totp_issuer = auth.totp_issuer.take().or(name);
    if auth.webauthn_rp_id.is_some() && auth.webauthn_rp_origins.is_empty() {
        for url in [&config.app.urls.front_url, &config.app.urls.admin_url] {
            let Some(origin) = url
                .as_deref()
                .and_then(WebUrl::parse)
                .map(|url| url.origin())
            else {
                continue;
            };
            if !auth.webauthn_rp_origins.contains(&origin) {
                auth.webauthn_rp_origins.push(origin);
            }
        }
    }
}
