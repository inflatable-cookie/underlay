use toml::Value;

pub(crate) fn strip_retired_auth_argon2_keys(value: &mut Value) -> Vec<&'static str> {
    const KEYS: [&str; 3] = [
        "argon2_memory_kb",
        "argon2_iterations",
        "argon2_parallelism",
    ];

    let Some(Value::Table(auth)) = value.get_mut("auth") else {
        return Vec::new();
    };

    KEYS.into_iter()
        .filter(|key| auth.remove(*key).is_some())
        .collect()
}
