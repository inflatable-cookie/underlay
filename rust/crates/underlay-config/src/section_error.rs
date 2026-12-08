/// A section that cannot be turned into a service config.
///
/// Returned by the `from_section` conversions behind the service crates'
/// `config` features.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{key}: {reason}")]
pub struct SectionError {
    key: &'static str,
    reason: &'static str,
}

impl SectionError {
    pub const fn new(key: &'static str, reason: &'static str) -> Self {
        Self { key, reason }
    }

    /// The config path at fault.
    pub const fn key(&self) -> &'static str {
        self.key
    }
}
