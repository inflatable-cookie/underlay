use serde::Deserialize;

use crate::Secret;

/// `[auth]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct AuthSection {
    pub webauthn_rp_id: Option<String>,
    /// Unset means the `front_url` and `admin_url` origins.
    pub webauthn_rp_origins: Vec<String>,
    /// Unset means `app.name`.
    pub webauthn_rp_name: Option<String>,
    pub google_client_id: Option<String>,
    pub google_redirect_uri: Option<String>,

    pub jwt_access_token_lifetime_minutes: i64,
    pub jwt_refresh_token_lifetime_days: i64,
    pub jwt_issuer: String,
    pub jwt_audience: Option<String>,
    pub jwt_leeway_seconds: u64,
    /// Unset means `app.name`.
    pub totp_issuer: Option<String>,
    pub password_min_length: usize,
    pub argon2_memory_kb: u32,
    pub argon2_iterations: u32,
    pub argon2_parallelism: u32,

    pub login_rate_limit_per_hour: u32,
    pub register_rate_limit_per_hour: u32,
    pub password_change_rate_limit_per_hour: u32,
    pub passkey_register_rate_limit_per_hour: u32,
    pub passkey_login_rate_limit_per_hour: u32,
    pub refresh_rate_limit_per_hour: u32,
    /// Reject a token refresh whose client fingerprint conflicts.
    pub refresh_fingerprint_strict: bool,
    pub max_totp_attempts: u32,
    pub max_email_code_attempts: u32,
    pub max_backup_code_attempts: u32,
    pub max_email_codes_per_hour: u32,
    pub rate_limit_cleanup_interval_secs: u64,
    pub rate_limit_retry_after_short_secs: u64,
    pub rate_limit_retry_after_long_secs: u64,

    pub max_failed_logins: u32,
    pub lockout_duration_secs: u64,

    pub totp_state_timeout_secs: u64,
    pub email_state_timeout_secs: u64,
    pub verification_session_timeout_secs: u64,
    pub email_code_expiry_secs: u64,
    pub absolute_session_timeout_days: u64,

    pub security_alert_window_secs: u64,
    pub security_alert_cooldown_secs: u64,
    pub security_alert_failed_attempts_threshold: u32,
    pub security_alert_distinct_users_threshold: u32,
    pub security_alert_lockouts_threshold: u32,

    /// Environment only: `AUTH_JWT_PRIVATE_KEY`.
    #[serde(skip)]
    pub jwt_private_key: Option<Secret>,
    /// Environment only: `AUTH_JWT_PUBLIC_KEY`.
    #[serde(skip)]
    pub jwt_public_key: Option<Secret>,
    /// Environment only: `ENCRYPTION_KEY`.
    #[serde(skip)]
    pub encryption_key: Option<Secret>,
    /// Environment only: `AUTH_OAUTH_SECRET_KEY`.
    #[serde(skip)]
    pub oauth_secret_key: Option<Secret>,
    /// Environment only: `AUTH_GOOGLE_CLIENT_SECRET`.
    #[serde(skip)]
    pub google_client_secret: Option<Secret>,
}

impl Default for AuthSection {
    fn default() -> Self {
        Self {
            webauthn_rp_id: None,
            webauthn_rp_origins: Vec::new(),
            webauthn_rp_name: None,
            google_client_id: None,
            google_redirect_uri: None,
            jwt_access_token_lifetime_minutes: 15,
            jwt_refresh_token_lifetime_days: 30,
            jwt_issuer: "underlay".to_owned(),
            jwt_audience: None,
            jwt_leeway_seconds: 30,
            totp_issuer: None,
            password_min_length: 12,
            argon2_memory_kb: 65536,
            argon2_iterations: 3,
            argon2_parallelism: 4,
            login_rate_limit_per_hour: 10,
            register_rate_limit_per_hour: 5,
            password_change_rate_limit_per_hour: 5,
            passkey_register_rate_limit_per_hour: 5,
            passkey_login_rate_limit_per_hour: 10,
            refresh_rate_limit_per_hour: 60,
            refresh_fingerprint_strict: true,
            max_totp_attempts: 5,
            max_email_code_attempts: 5,
            max_backup_code_attempts: 5,
            max_email_codes_per_hour: 5,
            rate_limit_cleanup_interval_secs: 300,
            rate_limit_retry_after_short_secs: 60,
            rate_limit_retry_after_long_secs: 300,
            max_failed_logins: 5,
            lockout_duration_secs: 900,
            totp_state_timeout_secs: 300,
            email_state_timeout_secs: 600,
            verification_session_timeout_secs: 300,
            email_code_expiry_secs: 600,
            absolute_session_timeout_days: 30,
            security_alert_window_secs: 600,
            security_alert_cooldown_secs: 1800,
            security_alert_failed_attempts_threshold: 20,
            security_alert_distinct_users_threshold: 5,
            security_alert_lockouts_threshold: 3,
            jwt_private_key: None,
            jwt_public_key: None,
            encryption_key: None,
            oauth_secret_key: None,
            google_client_secret: None,
        }
    }
}
