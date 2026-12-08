use underlay_config::EnvKey;

pub const KEYS: &[EnvKey] = &[
    EnvKey::secret("ACME_API_SECRET"),
];

pub fn read_dynamic(name: &str) -> Option<String> {
    let _ = std::env::var("PATH");
    let _ = std::env::var("CARGO_PKG_NAME");
    // env-authority: keys ACME_DYNAMIC_A
    std::env::var(name).ok()
}
