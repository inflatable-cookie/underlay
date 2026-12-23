use std::sync::Arc;
use std::time::Duration;

use crate::adapter::EmailAdapter;
use crate::error::EmailResult;
use crate::types::{Email, EmailAddress, EmailBuilder, SendResult};

/// Manager for sending emails through a configured adapter.
///
/// The `EmailManager` provides a high-level interface for sending emails,
/// handling common tasks like setting default from addresses and logging.
pub struct EmailManager {
    adapter: Arc<dyn EmailAdapter>,
    default_from: EmailAddress,
}

impl EmailManager {
    /// Create a new email manager with the given adapter and default from address.
    pub fn new(adapter: Arc<dyn EmailAdapter>, default_from: EmailAddress) -> Self {
        Self {
            adapter,
            default_from,
        }
    }

    /// Build an `EmailManager` from an [`EmailManagerConfig`].
    ///
    /// Returns [`crate::EmailError::AdapterUnavailable`] if the selected
    /// adapter's crate feature (`smtp` or `ses`) is not enabled.
    pub async fn from_config(config: &EmailManagerConfig) -> EmailResult<Self> {
        let adapter: Arc<dyn EmailAdapter> = match config.adapter_type() {
            AdapterType::Noop => Arc::new(crate::NoopAdapter::new()),
            #[cfg(feature = "smtp")]
            AdapterType::Smtp(smtp) => Arc::new(crate::SmtpAdapter::new(smtp)?),
            #[cfg(not(feature = "smtp"))]
            AdapterType::Smtp(_) => {
                return Err(crate::EmailError::AdapterUnavailable(
                    "smtp feature is not enabled".to_string(),
                ));
            }
            #[cfg(feature = "ses")]
            AdapterType::Ses(ses) => Arc::new(crate::SesAdapter::new(ses).await?),
            #[cfg(not(feature = "ses"))]
            AdapterType::Ses(_) => {
                return Err(crate::EmailError::AdapterUnavailable(
                    "ses feature is not enabled".to_string(),
                ));
            }
        };
        Ok(Self::new(adapter, config.default_from().clone()))
    }

    /// Get the name of the underlying adapter.
    pub fn adapter_name(&self) -> &'static str {
        self.adapter.name()
    }

    /// Get the default from address.
    pub fn default_from(&self) -> &EmailAddress {
        &self.default_from
    }

    /// Send an email.
    pub async fn send(&self, email: &Email) -> EmailResult<SendResult> {
        self.adapter.send(email).await
    }

    /// Send an email using the builder pattern with the default from address.
    pub async fn send_email(
        &self,
        to: EmailAddress,
        subject: impl Into<String>,
        text_body: impl Into<String>,
        html_body: Option<String>,
    ) -> EmailResult<SendResult> {
        let mut builder = Email::builder()
            .from(self.default_from.clone())
            .to(to)
            .subject(subject)
            .text_body(text_body);

        if let Some(html) = html_body {
            builder = builder.html_body(html);
        }

        let email = builder.build()?;
        self.send(&email).await
    }

    /// Create an email builder pre-configured with the default from address.
    pub fn email_builder(&self) -> EmailBuilder {
        Email::builder().from(self.default_from.clone())
    }

    /// Check the health of the email adapter.
    pub async fn health_check(&self) -> EmailResult<()> {
        self.adapter.health_check().await
    }
}

/// Configuration for the email manager.
#[derive(Debug, Clone)]
pub struct EmailManagerConfig {
    /// Default from address for emails.
    default_from: EmailAddress,
    /// Adapter type to use.
    adapter_type: AdapterType,
}

/// Available email adapter types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterType {
    /// No-op adapter (does nothing, for testing).
    Noop,
    /// SMTP adapter using lettre.
    Smtp(SmtpConfig),
    /// AWS SES adapter.
    Ses(SesConfig),
}

/// Default SMTP connection/request timeout.
pub const DEFAULT_SMTP_TIMEOUT: Duration = Duration::from_secs(30);

/// SMTP adapter configuration.
#[derive(Clone, PartialEq, Eq)]
pub struct SmtpConfig {
    /// SMTP server hostname.
    host: String,
    /// SMTP server port.
    port: u16,
    /// Username for authentication (optional).
    username: Option<String>,
    /// Password for authentication (optional).
    password: Option<String>,
    /// TLS mode.
    tls_mode: TlsMode,
    /// Socket/operation timeout for SMTP connections.
    timeout: Duration,
    /// Whether the server is trusted to refuse duplicates.
    resend_refuses_duplicates: bool,
}

/// TLS mode for SMTP connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TlsMode {
    /// Require implicit TLS on port 465 and STARTTLS on other ports.
    #[default]
    Required,
    /// Use TLS if available, but allow unencrypted.
    Opportunistic,
    /// Never use TLS (not recommended for production).
    None,
}

/// AWS SES adapter configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SesConfig {
    /// AWS region for SES.
    region: String,
    /// Optional configuration set name.
    configuration_set: Option<String>,
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            host: "localhost".to_string(),
            port: 587,
            username: None,
            password: None,
            tls_mode: TlsMode::Required,
            timeout: DEFAULT_SMTP_TIMEOUT,
            resend_refuses_duplicates: false,
        }
    }
}

impl Default for SesConfig {
    fn default() -> Self {
        Self {
            region: "us-east-1".to_string(),
            configuration_set: None,
        }
    }
}

impl EmailManagerConfig {
    /// Create email manager configuration with an explicit adapter type.
    pub fn new(default_from: EmailAddress, adapter_type: AdapterType) -> Self {
        Self {
            default_from,
            adapter_type,
        }
    }

    /// Create email manager configuration using the no-op adapter.
    pub fn noop(default_from: EmailAddress) -> Self {
        Self::new(default_from, AdapterType::Noop)
    }

    /// Return the default from address.
    pub fn default_from(&self) -> &EmailAddress {
        &self.default_from
    }

    /// Return the configured adapter type.
    pub fn adapter_type(&self) -> &AdapterType {
        &self.adapter_type
    }
}

impl std::fmt::Debug for SmtpConfig {
    /// Redacts the SMTP password. Host, port, username, and TLS mode stay
    /// visible so a misconfigured relay is still diagnosable.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("tls_mode", &self.tls_mode)
            .field("timeout", &self.timeout)
            .field("resend_refuses_duplicates", &self.resend_refuses_duplicates)
            .finish()
    }
}

impl SmtpConfig {
    /// Create SMTP configuration for a host with default port and TLS settings.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            ..Default::default()
        }
    }

    /// Set the SMTP server port.
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Set SMTP credentials.
    pub fn with_credentials(
        mut self,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        self.username = Some(username.into());
        self.password = Some(password.into());
        self
    }

    /// Set the SMTP TLS mode.
    pub fn with_tls_mode(mut self, tls_mode: TlsMode) -> Self {
        self.tls_mode = tls_mode;
        self
    }

    /// Set the SMTP operation timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The server is Resend's, which refuses a second copy of a message for 24 hours.
    /// An attempt nobody heard the end of may then be repeated.
    ///
    /// Off by default. Turn it on only once your own test account has been seen
    /// refusing a duplicate: with any other server it sends the message twice.
    pub fn with_resend_refusing_duplicates(mut self) -> Self {
        self.resend_refuses_duplicates = true;
        self
    }

    /// Whether the server is trusted to refuse duplicates.
    pub fn resend_refuses_duplicates(&self) -> bool {
        self.resend_refuses_duplicates
    }

    /// Return the SMTP host.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Return the SMTP port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Return the configured SMTP username.
    pub fn username(&self) -> Option<&str> {
        self.username.as_deref()
    }

    /// Return the configured SMTP password.
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// Return the SMTP TLS mode.
    pub fn tls_mode(&self) -> TlsMode {
        self.tls_mode
    }

    /// Return the configured SMTP timeout.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

impl SesConfig {
    /// Create SES configuration for an AWS region.
    pub fn new(region: impl Into<String>) -> Self {
        Self {
            region: region.into(),
            configuration_set: None,
        }
    }

    /// Set the optional SES configuration set name.
    pub fn with_configuration_set(mut self, configuration_set: impl Into<String>) -> Self {
        self.configuration_set = Some(configuration_set.into());
        self
    }

    /// Return the AWS region.
    pub fn region(&self) -> &str {
        &self.region
    }

    /// Return the optional SES configuration set name.
    pub fn configuration_set(&self) -> Option<&str> {
        self.configuration_set.as_deref()
    }
}

#[cfg(test)]
#[path = "tests/manager_tests.rs"]
mod tests;

#[cfg(test)]
mod debug_redaction_tests {
    use super::{AdapterType, SmtpConfig, TlsMode};

    fn config() -> SmtpConfig {
        SmtpConfig::new("smtp.example.com")
            .with_port(587)
            .with_credentials("mailer@example.com", "super-secret-smtp-password")
            .with_tls_mode(TlsMode::Required)
    }

    #[test]
    fn debug_redacts_the_smtp_password() {
        let rendered = format!("{:?}", config());

        assert!(!rendered.contains("super-secret-smtp-password"));
        assert!(rendered.contains("[REDACTED]"));
        assert!(rendered.contains("smtp.example.com"));
        assert!(rendered.contains("mailer@example.com"));
        assert!(rendered.contains("587"));
    }

    #[test]
    fn debug_omits_a_password_that_is_not_set() {
        let rendered = format!("{:?}", SmtpConfig::new("smtp.example.com"));

        assert!(rendered.contains("password: None"));
        assert!(!rendered.contains("[REDACTED]"));
    }

    #[test]
    fn adapter_type_debug_does_not_leak_the_password() {
        let rendered = format!("{:?}", AdapterType::Smtp(config()));

        assert!(!rendered.contains("super-secret-smtp-password"));
        assert!(rendered.contains("[REDACTED]"));
    }
}
