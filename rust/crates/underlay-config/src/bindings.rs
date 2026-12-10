//! The shared environment override table (Contract 031).

use underlay_core::Environment;

use crate::env_reader::{parse_bool, parse_list, EnvReader, Found};
use crate::report::Report;
use crate::sections::{EmailAdapterKind, SharedConfig, SmtpTlsMode, TrustedProxyMode};
use crate::url_shape::WebUrl;
use crate::Secret;

/// Built-in aliases bridged for one minor.
pub(crate) const BRIDGED_ALIASES: [(&str, &str); 2] = [
    ("ENVIRONMENT_NAME", "ENVIRONMENT"),
    ("TRUSTED_PROXY_MODE", "TRUSTED_PROXY"),
];

/// Names with a shared meaning. Apps cannot redeclare them.
pub(crate) const SHARED_KEYS: [&str; 47] = [
    "ENVIRONMENT",
    "CONFIG_DIR",
    "HOST",
    "PORT",
    "SHUTDOWN_TIMEOUT_SECS",
    "TRUSTED_PROXY",
    "TRUSTED_PROXY_HOPS",
    "MIGRATION_DATABASE_URL",
    "DATABASE_URL",
    "TEST_DATABASE_URL",
    "CORS_ORIGINS",
    "COOKIE_DOMAIN",
    "COOKIE_SECURE",
    "CSRF_PROTECTION",
    "SMTP_HOST",
    "SMTP_PORT",
    "SMTP_USERNAME",
    "SMTP_PASSWORD",
    "BLOB_S3_BUCKET",
    "BLOB_S3_REGION",
    "BLOB_S3_ENDPOINT_URL",
    "BLOB_S3_PUBLIC_URL_BASE",
    "BLOB_S3_PATH_STYLE",
    "BLOB_S3_PUBLIC_READ",
    "ALLOW_NOOP_BLOB",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AUTH_JWT_PRIVATE_KEY",
    "AUTH_JWT_PUBLIC_KEY",
    "ENCRYPTION_KEY",
    "AUTH_OAUTH_SECRET_KEY",
    "AUTH_GOOGLE_CLIENT_ID",
    "AUTH_GOOGLE_CLIENT_SECRET",
    "AUTH_GOOGLE_REDIRECT_URI",
    "ERROR_TRACKING_ADAPTER",
    "ERROR_TRACKING_DSN",
    "ERROR_TRACKING_AUTH",
    "EFFIGY_PROFILE_API_PUBLIC_URL",
    "EFFIGY_PROFILE_FRONT_PUBLIC_URL",
    "EFFIGY_PROFILE_ADMIN_PUBLIC_URL",
    "EFFIGY_PROFILE_BUCKET",
    "EFFIGY_PROFILE_S3_ENDPOINT",
    "EFFIGY_PROFILE_S3_PUBLIC_URL",
    "PUBLIC_HOST",
    "PUBLIC_PORT",
    "PUBLIC_SCHEME",
];

/// Shared keys whose canonical env-authority class is `secret`.
pub(crate) const SHARED_SECRET_KEYS: [&str; 14] = [
    "MIGRATION_DATABASE_URL",
    "DATABASE_URL",
    "TEST_DATABASE_URL",
    "SMTP_PASSWORD",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AUTH_JWT_PRIVATE_KEY",
    "AUTH_JWT_PUBLIC_KEY",
    "ENCRYPTION_KEY",
    "AUTH_OAUTH_SECRET_KEY",
    "AUTH_GOOGLE_CLIENT_SECRET",
    "ERROR_TRACKING_DSN",
    "ERROR_TRACKING_AUTH",
];

/// Canonical env-authority class (`"secret"` or `"runtime-env"`) for any
/// shared, bridged, or bridged-alias Underlay key.
pub(crate) fn shared_key_class(name: &str) -> Option<&'static str> {
    if SHARED_SECRET_KEYS.contains(&name) {
        Some("secret")
    } else if SHARED_KEYS.contains(&name)
        || BRIDGED_KEYS.iter().any(|(key, _)| *key == name)
        || BRIDGED_ALIASES.iter().any(|(alias, _)| *alias == name)
    {
        Some("runtime-env")
    } else {
        None
    }
}

/// Deprecated names whose replacement is a TOML key, not another variable.
pub(crate) const BRIDGED_KEYS: [(&str, &str); 5] = [
    ("EMAIL_ADAPTER", "services.email.adapter"),
    ("SMTP_TLS", "services.email.smtp_tls"),
    ("SES_REGION", "services.email.ses_region"),
    (
        "SES_CONFIGURATION_SET",
        "services.email.ses_configuration_set",
    ),
    ("LOG_LEVEL", "logging.level"),
];

type Apply = fn(&mut SharedConfig, &Found) -> Result<(), &'static str>;

fn text(found: &Found) -> Option<String> {
    Some(found.text().to_owned())
}

fn secret(found: &Found) -> Option<Secret> {
    Some(Secret::new(found.secret()))
}

fn boolean(found: &Found) -> Result<bool, &'static str> {
    parse_bool(found.text()).ok_or("expected true, false, 1 or 0")
}

fn port(found: &Found) -> Result<u16, &'static str> {
    found
        .text()
        .parse()
        .map_err(|_| "expected a port number from 0 to 65535")
}

/// One variable, one field. Grouped keys are handled below.
const TABLE: [(&str, Apply); 35] = [
    ("HOST", |c, v| {
        c.server.host = v.text().to_owned();
        Ok(())
    }),
    ("PORT", |c, v| {
        c.server.port = port(v)?;
        Ok(())
    }),
    ("SHUTDOWN_TIMEOUT_SECS", |c, v| {
        c.server.shutdown_timeout_secs = v
            .text()
            .parse()
            .map_err(|_| "expected a whole number of seconds")?;
        Ok(())
    }),
    ("MIGRATION_DATABASE_URL", |c, v| {
        c.services.postgres.migration_url = secret(v);
        Ok(())
    }),
    ("DATABASE_URL", |c, v| {
        c.services.postgres.url = secret(v);
        Ok(())
    }),
    ("CORS_ORIGINS", |c, v| {
        let origins = parse_list(v.text());
        if !origins.is_empty() {
            c.web.cors.allowed_origins = origins;
        }
        Ok(())
    }),
    ("COOKIE_DOMAIN", |c, v| {
        c.web.cookies.domain = text(v);
        Ok(())
    }),
    ("COOKIE_SECURE", |c, v| {
        c.web.cookies.secure = boolean(v)?;
        Ok(())
    }),
    ("CSRF_PROTECTION", |c, v| {
        c.web.cookies.csrf_protection = boolean(v)?;
        Ok(())
    }),
    ("SMTP_HOST", |c, v| {
        c.services.email.smtp_host = text(v);
        Ok(())
    }),
    ("SMTP_PORT", |c, v| {
        c.services.email.smtp_port = port(v)?;
        Ok(())
    }),
    ("SMTP_USERNAME", |c, v| {
        c.services.email.smtp_username = text(v);
        Ok(())
    }),
    ("SMTP_PASSWORD", |c, v| {
        c.services.email.smtp_password = secret(v);
        Ok(())
    }),
    ("BLOB_S3_BUCKET", |c, v| {
        c.services.s3.bucket = text(v);
        Ok(())
    }),
    ("BLOB_S3_REGION", |c, v| {
        c.services.s3.region = v.text().to_owned();
        Ok(())
    }),
    ("BLOB_S3_ENDPOINT_URL", |c, v| {
        c.services.s3.endpoint_url = text(v);
        Ok(())
    }),
    ("BLOB_S3_PUBLIC_URL_BASE", |c, v| {
        c.services.s3.public_base_url = text(v);
        Ok(())
    }),
    ("BLOB_S3_PATH_STYLE", |c, v| {
        c.services.s3.path_style = boolean(v)?;
        Ok(())
    }),
    ("BLOB_S3_PUBLIC_READ", |c, v| {
        c.services.s3.public_read = boolean(v)?;
        Ok(())
    }),
    ("ALLOW_NOOP_BLOB", |c, v| {
        c.services.s3.allow_noop = boolean(v)?;
        Ok(())
    }),
    ("AUTH_JWT_PRIVATE_KEY", |c, v| {
        c.auth.jwt_private_key = secret(v);
        Ok(())
    }),
    ("AUTH_JWT_PUBLIC_KEY", |c, v| {
        c.auth.jwt_public_key = secret(v);
        Ok(())
    }),
    ("ENCRYPTION_KEY", |c, v| {
        c.auth.encryption_key = secret(v);
        Ok(())
    }),
    ("AUTH_OAUTH_SECRET_KEY", |c, v| {
        c.auth.oauth_secret_key = secret(v);
        Ok(())
    }),
    ("AUTH_GOOGLE_CLIENT_ID", |c, v| {
        c.auth.google_client_id = text(v);
        Ok(())
    }),
    ("AUTH_GOOGLE_CLIENT_SECRET", |c, v| {
        c.auth.google_client_secret = secret(v);
        Ok(())
    }),
    ("AUTH_GOOGLE_REDIRECT_URI", |c, v| {
        c.auth.google_redirect_uri = text(v);
        Ok(())
    }),
    ("ERROR_TRACKING_ADAPTER", |c, v| {
        c.observability.error_tracking.adapter = text(v);
        Ok(())
    }),
    ("ERROR_TRACKING_DSN", |c, v| {
        c.observability.error_tracking.dsn = secret(v);
        Ok(())
    }),
    ("ERROR_TRACKING_AUTH", |c, v| {
        c.observability.error_tracking.auth = secret(v);
        Ok(())
    }),
    ("EMAIL_ADAPTER", |c, v| {
        c.services.email.adapter = match v.text().to_ascii_lowercase().as_str() {
            "noop" => EmailAdapterKind::Noop,
            "smtp" => EmailAdapterKind::Smtp,
            "ses" => EmailAdapterKind::Ses,
            _ => return Err("expected noop, smtp or ses"),
        };
        Ok(())
    }),
    ("SMTP_TLS", |c, v| {
        c.services.email.smtp_tls = match v.text().to_ascii_lowercase().as_str() {
            "required" => SmtpTlsMode::Required,
            "opportunistic" => SmtpTlsMode::Opportunistic,
            "none" => SmtpTlsMode::None,
            _ => return Err("expected required, opportunistic or none"),
        };
        Ok(())
    }),
    ("SES_REGION", |c, v| {
        c.services.email.ses_region = text(v);
        Ok(())
    }),
    ("SES_CONFIGURATION_SET", |c, v| {
        c.services.email.ses_configuration_set = text(v);
        Ok(())
    }),
    ("LOG_LEVEL", |c, v| {
        c.logging.level = v.text().to_owned();
        Ok(())
    }),
];

pub(crate) fn apply_shared(
    config: &mut SharedConfig,
    env: &EnvReader<'_>,
    environment: Environment,
    report: &mut Report,
) {
    for (name, apply) in &TABLE {
        let Some(found) = env.lookup(name, report) else {
            continue;
        };
        if let Some((_, replacement)) = BRIDGED_KEYS.iter().find(|(key, _)| key == name) {
            report.warn(format!(
                "{} is deprecated and will be removed in the next minor; set {replacement} in config",
                found.name
            ));
        }
        if let Err(expected) = apply(config, &found) {
            report.error(found.name.clone(), expected);
        }
    }

    if environment.is_local_dev() {
        if let Some(found) = env.lookup("TEST_DATABASE_URL", report) {
            config.services.postgres.test_url = secret(&found);
        }
    }

    apply_trusted_proxy(config, env, report);
    apply_aws_credentials(config, env, report);
    if !(environment == Environment::Effigy && env.is_set("EFFIGY_PROFILE_API_PUBLIC_URL")) {
        apply_public_url_parts(config, env, report);
    }
}

fn apply_trusted_proxy(config: &mut SharedConfig, env: &EnvReader<'_>, report: &mut Report) {
    if let Some(found) = env.lookup("TRUSTED_PROXY", report) {
        match TrustedProxyMode::parse(found.text()) {
            Some(mode) => config.server.trusted_proxy = mode,
            None => report.error(found.name.clone(), TrustedProxyMode::EXPECTED),
        }
    }
    let Some(found) = env.lookup("TRUSTED_PROXY_HOPS", report) else {
        return;
    };
    let Some(hops) = found.text().parse::<usize>().ok().filter(|hops| *hops > 0) else {
        report.error(found.name.clone(), "expected a whole number of at least 1");
        return;
    };
    match &mut config.server.trusted_proxy {
        TrustedProxyMode::ForwardedFor { hops: current } => *current = hops,
        _ => report.warn("TRUSTED_PROXY_HOPS is ignored unless the proxy mode is forwarded-for"),
    }
}

/// Env credentials replace file credentials as a set, so a key from one source
/// is never paired with a secret from another.
fn apply_aws_credentials(config: &mut SharedConfig, env: &EnvReader<'_>, report: &mut Report) {
    let id = env.lookup("AWS_ACCESS_KEY_ID", report);
    let key = env.lookup("AWS_SECRET_ACCESS_KEY", report);
    let token = env.lookup("AWS_SESSION_TOKEN", report);
    if id.is_none() && key.is_none() {
        return;
    }
    let s3 = &mut config.services.s3;
    s3.access_key_id = id.as_ref().and_then(secret);
    s3.secret_access_key = key.as_ref().and_then(secret);
    s3.session_token = token.as_ref().and_then(secret);
}

/// Bridge `PUBLIC_HOST`, `PUBLIC_PORT` and `PUBLIC_SCHEME` into
/// `app.urls.api_base_url`.
fn apply_public_url_parts(config: &mut SharedConfig, env: &EnvReader<'_>, report: &mut Report) {
    let host = env.lookup("PUBLIC_HOST", report);
    let port = env.lookup("PUBLIC_PORT", report);
    let scheme = env.lookup("PUBLIC_SCHEME", report);
    if host.is_none() && port.is_none() && scheme.is_none() {
        return;
    }
    report.warn(
        "PUBLIC_HOST, PUBLIC_PORT and PUBLIC_SCHEME are deprecated and will be removed in the next minor; set app.urls.api_base_url",
    );

    let current = config
        .app
        .urls
        .api_base_url
        .as_deref()
        .and_then(WebUrl::parse);
    let new_host = host.as_ref().map(|found| found.text().to_owned());
    let Some(host_name) = new_host
        .clone()
        .or_else(|| current.as_ref().map(|url| url.host.clone()))
    else {
        report.warn("PUBLIC_PORT and PUBLIC_SCHEME are ignored without PUBLIC_HOST");
        return;
    };

    let scheme = match &scheme {
        Some(found) => match found.text() {
            "http" => "http",
            "https" => "https",
            _ => {
                report.error(found.name.clone(), "expected http or https");
                return;
            }
        },
        None => match (&new_host, &current) {
            (None, Some(url)) => url.scheme,
            _ if matches!(host_name.as_str(), "localhost" | "127.0.0.1" | "0.0.0.0") => "http",
            _ => "https",
        },
    };
    let port = match &port {
        Some(found) => match found.text().parse::<u16>() {
            Ok(port) => Some(port),
            Err(_) => {
                report.error(found.name.clone(), "expected a port number from 0 to 65535");
                return;
            }
        },
        None if new_host.is_none() => current.as_ref().and_then(|url| url.port),
        None => None,
    };

    let path = current.map(|url| url.rest).unwrap_or_default();
    let built = match port {
        Some(port) => format!("{scheme}://{host_name}:{port}{path}"),
        None => format!("{scheme}://{host_name}{path}"),
    };
    match WebUrl::parse(&built) {
        Some(url) => config.app.urls.api_base_url = Some(format!("{}{}", url.origin(), url.rest)),
        None => report.error("PUBLIC_HOST", "expected a host name"),
    }
}
