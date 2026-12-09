use crate::totp::TotpAlgorithm;

/// Maximum accepted TOTP clock-skew tolerance in steps (±10 steps = ±5 minutes at 30s period).
const MAX_SKEW_STEPS: i64 = 10;

/// Configuration for TOTP generation and verification.
///
/// # Example
///
/// ```
/// use underlay_auth::totp::{TotpConfig, TotpAlgorithm};
///
/// // Default config
/// let config = TotpConfig::default();
///
/// // Custom config with builder pattern
/// let config = TotpConfig::default()
///     .with_issuer("My App")
///     .with_digits(8)
///     .with_period_seconds(60)
///     .with_skew_steps(2);
/// ```
#[derive(Debug, Clone)]
pub struct TotpConfig {
    /// The issuer name displayed in authenticator apps.
    /// Default: "Underlay"
    issuer: String,
    /// The TOTP algorithm to use.
    /// Default: SHA1 (widely supported)
    algorithm: TotpAlgorithm,
    /// Number of digits in the TOTP code.
    /// Default: 6
    digits: u32,
    /// Time period for each code in seconds.
    /// Default: 30
    period_seconds: u64,
    /// How many time steps before/after current time are accepted.
    /// Default: 1 (accepts previous, current, and next code)
    skew_steps: i64,
}

impl Default for TotpConfig {
    fn default() -> Self {
        Self {
            issuer: "Underlay".to_string(),
            algorithm: TotpAlgorithm::Sha1,
            digits: 6,
            period_seconds: 30,
            skew_steps: 1,
        }
    }
}

impl TotpConfig {
    /// Create a new config with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the issuer name (shown in authenticator apps).
    pub fn with_issuer(mut self, issuer: impl Into<String>) -> Self {
        self.issuer = issuer.into();
        self
    }

    /// Set the TOTP algorithm.
    pub fn with_algorithm(mut self, algorithm: TotpAlgorithm) -> Self {
        self.algorithm = algorithm;
        self
    }

    /// Set the number of digits in TOTP codes.
    ///
    /// Common values: 6 (default, most compatible) or 8.
    /// Values are clamped to 6–9: fewer is insecure, and 10 or more would
    /// overflow the `10^digits` modulus.
    pub fn with_digits(mut self, digits: u32) -> Self {
        self.digits = digits.clamp(6, 9);
        self
    }

    /// Set the time period for each code in seconds.
    ///
    /// Default is 30 seconds. Some apps use 60 seconds.
    pub fn with_period_seconds(mut self, seconds: u64) -> Self {
        self.period_seconds = seconds.max(1);
        self
    }

    /// Set the time skew tolerance in steps (clamped to 0..=10).
    ///
    /// A value of 1 (default) accepts the previous, current, and next code.
    /// A value of 0 only accepts the current code (strict).
    /// A value of 2 provides more tolerance for clock drift.
    pub fn with_skew_steps(mut self, steps: i64) -> Self {
        self.skew_steps = steps.clamp(0, MAX_SKEW_STEPS);
        self
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    pub fn algorithm(&self) -> TotpAlgorithm {
        self.algorithm
    }

    pub fn digits(&self) -> u32 {
        self.digits
    }

    pub fn period_seconds(&self) -> u64 {
        self.period_seconds
    }

    pub fn skew_steps(&self) -> i64 {
        self.skew_steps
    }
}
