//! Tracing subscriber setup for Underlay applications.

pub use crate::{Environment, LogFormat};
use tracing_subscriber::util::SubscriberInitExt;
pub use tracing_subscriber::util::TryInitError;
use tracing_subscriber::{fmt, EnvFilter};

/// Configuration for observability (logging, tracing).
///
/// # Example
///
/// ```
/// use underlay_core::telemetry::{ObservabilityConfig, LogFormat, Environment};
///
/// // Default config (pretty format, info level fallback)
/// let config = ObservabilityConfig::default();
///
/// // Custom config
/// let config = ObservabilityConfig::default()
///     .with_level("debug")
///     .with_format(LogFormat::Json);
///
/// // Environment-based config (recommended)
/// let config = ObservabilityConfig::for_environment(Environment::Prod)
///     .with_level("info");
///
/// // Production config (explicit)
/// let config = ObservabilityConfig::new()
///     .with_level("warn")
///     .with_json();
/// ```
#[derive(Debug, Clone, Default)]
pub struct ObservabilityConfig {
    /// Fallback log level when `RUST_LOG` is not present.
    /// Default: "info"
    level: Option<String>,
    /// Log output format.
    /// Default: Pretty
    format: LogFormat,
    /// Runtime environment (optional, for context in logs).
    environment: Option<Environment>,
}

impl ObservabilityConfig {
    /// Create a new config with default values.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn level(&self) -> Option<&str> {
        self.level.as_deref()
    }

    pub fn format(&self) -> LogFormat {
        self.format
    }

    pub fn environment(&self) -> Option<Environment> {
        self.environment
    }

    /// Create a config with environment-appropriate defaults.
    ///
    /// - Local/Effigy/Test: Pretty format
    /// - Dev/Staging/Prod: JSON format
    pub fn for_environment(env: Environment) -> Self {
        Self {
            level: None,
            format: env.default_log_format(),
            environment: Some(env),
        }
    }

    /// Set the fallback log level (used when `RUST_LOG` is not set).
    ///
    /// Valid values: "trace", "debug", "info", "warn", "error"
    pub fn with_level(mut self, level: impl Into<String>) -> Self {
        self.level = Some(level.into());
        self
    }

    /// Set the log output format.
    pub fn with_format(mut self, format: LogFormat) -> Self {
        self.format = format;
        self
    }

    /// Use pretty (human-readable) log format.
    pub fn with_pretty(mut self) -> Self {
        self.format = LogFormat::Pretty;
        self
    }

    /// Use JSON log format (for log aggregation).
    pub fn with_json(mut self) -> Self {
        self.format = LogFormat::Json;
        self
    }

    /// Set the environment (for context in logs).
    pub fn with_environment(mut self, env: Environment) -> Self {
        self.environment = Some(env);
        self
    }
}

/// Initialise `tracing` for an application.
///
/// Conventions:
/// - Prefer `RUST_LOG` for runtime filtering.
/// - Fall back to `config.level` if `RUST_LOG` is absent.
/// - Use the configured format. Environment-based defaults are Pretty for
///   Local/Effigy/Test and JSON for Dev/Staging/Prod.
///
/// # Pretty Format
///
/// Human-readable output with colors, suitable for terminal viewing.
///
/// # JSON Format
///
/// Structured JSON output optimized for log aggregation systems:
/// - Includes current span context
/// - Emits span close events for timing
/// - Flattens event fields for easier querying
///
/// # Panics
///
/// Panics if global initialization fails. Use [`try_init_tracing`] to handle
/// this error, for example when another subscriber is already installed.
pub fn init_tracing(config: ObservabilityConfig) {
    try_init_tracing(config).expect("failed to initialize global tracing");
}

/// Try to initialize global `tracing` using the configured format and filter.
///
/// Returns an error if a global subscriber is already installed or if the
/// global log bridge cannot be installed.
pub fn try_init_tracing(config: ObservabilityConfig) -> Result<(), TryInitError> {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        let level = config.level().unwrap_or("info");
        EnvFilter::new(level)
    });

    match config.format() {
        LogFormat::Pretty => fmt()
            .pretty()
            .with_env_filter(env_filter)
            .with_target(true)
            .finish()
            .try_init(),
        LogFormat::Json => fmt()
            .json()
            .with_env_filter(env_filter)
            .with_target(true)
            .with_current_span(true)
            .with_span_events(fmt::format::FmtSpan::CLOSE)
            .flatten_event(true)
            .finish()
            .try_init(),
    }
}

/// Initialise `tracing` with environment-based defaults.
///
/// This is a convenience function that selects the appropriate log format
/// based on the runtime environment:
/// - Local/Effigy/Test: Pretty text format for readability
/// - Dev/Staging/Prod: JSON format for log aggregation
///
/// Panics if global initialization fails, like [`init_tracing`].
///
/// # Example
///
/// ```ignore
/// use underlay_core::telemetry::{init_tracing_for_env, Environment};
///
/// let env = Environment::parse(&std::env::var("APP_ENV").unwrap_or_default());
/// init_tracing_for_env(env, "info");
/// ```
pub fn init_tracing_for_env(env: Environment, default_level: &str) {
    init_tracing(ObservabilityConfig::for_environment(env).with_level(default_level));
}

#[cfg(test)]
#[path = "tests/tracing_init_tests.rs"]
mod tests;
