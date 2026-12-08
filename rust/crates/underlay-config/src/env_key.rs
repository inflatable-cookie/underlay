/// Value type of an app-registered environment variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EnvKeyKind {
    String,
    /// `true`, `false`, `1` or `0`.
    Bool,
    Integer,
    /// Comma separated.
    List,
}

/// One environment variable an app declares in
/// [`AppSection::env_keys`](crate::AppSection::env_keys).
///
/// ```
/// use underlay_config::EnvKey;
///
/// const KEYS: &[EnvKey] = &[
///     EnvKey::secret("AI_ROUTER_API_KEY").binds("farmyard.ai.api_key"),
///     EnvKey::bool("AI_RUNTIME_ENABLED").binds("farmyard.ai.enabled"),
///     // Read through `Loaded::env_var`, bound to nothing.
///     EnvKey::string("FARMYARD_OCI_DIR"),
///     // A deprecated name for a shared key, honoured with a warning.
///     EnvKey::alias("ACME_DATABASE_URL", "DATABASE_URL"),
/// ];
/// ```
#[derive(Debug, Clone, Copy)]
pub struct EnvKey {
    name: &'static str,
    kind: EnvKeyKind,
    secret: bool,
    target: Option<&'static str>,
    alias_for: Option<&'static str>,
}

impl EnvKey {
    const fn new(name: &'static str, kind: EnvKeyKind) -> Self {
        Self {
            name,
            kind,
            secret: false,
            target: None,
            alias_for: None,
        }
    }

    pub const fn string(name: &'static str) -> Self {
        Self::new(name, EnvKeyKind::String)
    }

    pub const fn bool(name: &'static str) -> Self {
        Self::new(name, EnvKeyKind::Bool)
    }

    pub const fn integer(name: &'static str) -> Self {
        Self::new(name, EnvKeyKind::Integer)
    }

    pub const fn list(name: &'static str) -> Self {
        Self::new(name, EnvKeyKind::List)
    }

    /// A secret string. Its target may be set in a file only in local-dev.
    pub const fn secret(name: &'static str) -> Self {
        Self::string(name).sensitive()
    }

    /// A deprecated name for `canonical`, a shared or app-declared key.
    pub const fn alias(name: &'static str, canonical: &'static str) -> Self {
        let mut key = Self::string(name);
        key.alias_for = Some(canonical);
        key
    }

    /// Mark the value as secret.
    pub const fn sensitive(mut self) -> Self {
        self.secret = true;
        self
    }

    /// Set the dotted config path this variable overrides. The path must sit
    /// under the app's namespace.
    pub const fn binds(mut self, target: &'static str) -> Self {
        self.target = Some(target);
        self
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub const fn kind(&self) -> EnvKeyKind {
        self.kind
    }

    pub const fn is_secret(&self) -> bool {
        self.secret
    }

    pub const fn target(&self) -> Option<&'static str> {
        self.target
    }

    pub const fn alias_for(&self) -> Option<&'static str> {
        self.alias_for
    }
}
