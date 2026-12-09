//! The shared validator table (Contract 031). Every failure is collected.

use underlay_core::Environment;

use crate::loader::Service;
use crate::profile::ROLE_NAMES;
use crate::report::Report;
use crate::sections::{EmailAdapterKind, PostgresPooling, SharedConfig, SmtpTlsMode};
use crate::url_shape::{is_local_host, is_loopback_host, WebUrl};

pub(crate) fn validate(
    config: &SharedConfig,
    env: Environment,
    services: &[Service],
    report: &mut Report,
) {
    always(config, report);
    if env.is_deployed() {
        if config.services.postgres.pooling == PostgresPooling::Transaction
            && config.services.postgres.migration_url.is_none()
        {
            report.error(
                "MIGRATION_DATABASE_URL",
                "required for transaction pooling when deployed",
            );
        }
        for service in services {
            match service {
                Service::Postgres => deployed_postgres(config, report),
                Service::Web => deployed_web(config, report),
                Service::Auth => deployed_auth(config, report),
                Service::Email => deployed_email(config, report),
                Service::S3 => deployed_s3(config, report),
            }
        }
    }
    if env.is_production() {
        production(config, report);
    }
}

fn always(config: &SharedConfig, report: &mut Report) {
    url_shapes(config, report);

    for role in &config.app.profile_roles {
        if !ROLE_NAMES.contains(&role.as_str()) {
            report.error("app.profile_roles", "expected api, front or admin");
        }
    }

    if let Some(version) = &config.app.urls.api_version {
        if !config.app.urls.supported_versions.contains(version) {
            report.error(
                "app.urls.api_version",
                "must be listed in app.urls.supported_versions",
            );
        }
    }

    let db = &config.services.postgres;
    if db.pooling == PostgresPooling::Transaction
        && db.statement_cache_capacity.is_some_and(|n| n != 0)
    {
        report.error(
            "services.postgres.statement_cache_capacity",
            "must be 0 with transaction pooling",
        );
    }
    if db.max_connections == 0 {
        report.error("services.postgres.max_connections", "must be at least 1");
    }
    if db.min_connections > db.max_connections {
        report.error(
            "services.postgres.min_connections",
            "must not exceed max_connections",
        );
    }
    for (path, value) in [
        (
            "services.postgres.acquire_timeout_secs",
            db.acquire_timeout_secs,
        ),
        ("services.postgres.idle_timeout_secs", db.idle_timeout_secs),
    ] {
        if value == 0 {
            report.error(path, "must be greater than 0");
        }
    }

    let auth = &config.auth;
    for (path, positive) in [
        (
            "auth.jwt_access_token_lifetime_minutes",
            auth.jwt_access_token_lifetime_minutes > 0,
        ),
        (
            "auth.jwt_refresh_token_lifetime_days",
            auth.jwt_refresh_token_lifetime_days > 0,
        ),
        ("auth.argon2_memory_kb", auth.argon2_memory_kb > 0),
        ("auth.argon2_iterations", auth.argon2_iterations > 0),
        ("auth.argon2_parallelism", auth.argon2_parallelism > 0),
    ] {
        if !positive {
            report.error(path, "must be greater than 0");
        }
    }

    let s3 = &config.services.s3;
    if s3.access_key_id.is_some() != s3.secret_access_key.is_some() {
        report.error(
            "services.s3.access_key_id",
            "access_key_id and secret_access_key must be set together",
        );
    }

    passkeys(config, report);
}

fn url_shapes(config: &SharedConfig, report: &mut Report) {
    let urls = &config.app.urls;
    if let Some(value) = &urls.api_base_url {
        let relative = value.starts_with('/') && !value.starts_with("//");
        if !relative && WebUrl::parse(value).is_none() {
            report.error(
                "app.urls.api_base_url",
                "expected an absolute http(s) URL or a root-relative path",
            );
        }
    }

    let s3 = &config.services.s3;
    let tracking = &config.observability.error_tracking;
    for (path, value) in [
        ("app.urls.front_url", &urls.front_url),
        ("app.urls.admin_url", &urls.admin_url),
        ("services.email.app_url", &config.services.email.app_url),
        ("services.s3.endpoint_url", &s3.endpoint_url),
        ("services.s3.public_base_url", &s3.public_base_url),
        ("services.s3.presign_url_base", &s3.presign_url_base),
        ("auth.google_redirect_uri", &config.auth.google_redirect_uri),
        (
            "observability.error_tracking.public_ingest",
            &tracking.public_ingest,
        ),
    ] {
        if value
            .as_deref()
            .is_some_and(|value| WebUrl::parse(value).is_none())
        {
            report.error(path, "expected an absolute http(s) URL");
        }
    }

    if tracking
        .connect_origin
        .as_deref()
        .is_some_and(|value| WebUrl::parse_origin(value).is_none())
    {
        report.error(
            "observability.error_tracking.connect_origin",
            "expected an http(s) origin with no path",
        );
    }

    for (index, origin) in config.web.cors.allowed_origins.iter().enumerate() {
        // A browser's Origin header never ends in a slash.
        let exact = WebUrl::parse(origin).is_some_and(|url| url.rest.is_empty());
        if origin != "*" && !exact {
            report.error(
                format!("web.cors.allowed_origins[{index}]"),
                "expected an http(s) origin with no path or trailing slash",
            );
        }
    }

    let db = &config.services.postgres;
    for (path, value) in [
        ("services.postgres.url", &db.url),
        ("services.postgres.test_url", &db.test_url),
        ("services.postgres.migration_url", &db.migration_url),
    ] {
        if value.as_ref().is_some_and(|url| {
            !(url.expose().starts_with("postgres://") || url.expose().starts_with("postgresql://"))
        }) {
            report.error(path, "expected a postgres:// or postgresql:// URL");
        }
    }
}

/// Mirrors what `underlay-auth-webauthn` will accept.
fn passkeys(config: &SharedConfig, report: &mut Report) {
    let auth = &config.auth;
    let Some(rp_id) = &auth.webauthn_rp_id else {
        if !auth.webauthn_rp_origins.is_empty() {
            report.error("auth.webauthn_rp_id", "required when origins are set");
        }
        return;
    };
    let rp_id = rp_id.to_ascii_lowercase();
    if !crate::url_shape::is_host_name(&rp_id) {
        report.error(
            "auth.webauthn_rp_id",
            "expected a host name, without scheme or port",
        );
        return;
    }
    if auth.webauthn_rp_origins.is_empty() {
        report.error(
            "auth.webauthn_rp_origins",
            "set it, or app.urls.front_url or admin_url",
        );
    }
    for (index, origin) in auth.webauthn_rp_origins.iter().enumerate() {
        let on_rp = WebUrl::parse_origin(origin).is_some_and(|url| {
            let on_host = url.host == rp_id
                || url
                    .host
                    .strip_suffix(&rp_id)
                    .is_some_and(|prefix| prefix.ends_with('.'));
            on_host && (url.scheme == "https" || is_loopback_host(&url.host))
        });
        if !on_rp {
            report.error(
                format!("auth.webauthn_rp_origins[{index}]"),
                "must be an https origin (or http loopback) on the RP ID or a subdomain of it",
            );
        }
    }
}

fn deployed_postgres(config: &SharedConfig, report: &mut Report) {
    if config.services.postgres.url.is_none() {
        report.error("DATABASE_URL", "required when deployed");
    }
}

fn deployed_web(config: &SharedConfig, report: &mut Report) {
    let origins = &config.web.cors.allowed_origins;
    if origins.is_empty() {
        report.error("web.cors.allowed_origins", "required when deployed");
    }
    for (index, origin) in origins.iter().enumerate() {
        let url = WebUrl::parse(origin);
        // A malformed origin is already reported by `url_shapes`.
        if url.is_none() && origin != "*" {
            continue;
        }
        if !url.is_some_and(|url| url.scheme == "https" && !is_local_host(&url.host)) {
            report.error(
                format!("web.cors.allowed_origins[{index}]"),
                "deployed origins must be https, with no wildcard, loopback or .test host",
            );
        }
    }

    let cookies = &config.web.cookies;
    if !cookies.secure {
        report.error("web.cookies.secure", "must be true when deployed");
    }
    if !cookies.csrf_protection {
        report.error("web.cookies.csrf_protection", "must be true when deployed");
    }

    let urls = &config.app.urls;
    for (path, value) in [
        ("app.urls.api_base_url", &urls.api_base_url),
        ("app.urls.front_url", &urls.front_url),
        ("app.urls.admin_url", &urls.admin_url),
    ] {
        if value
            .as_deref()
            .and_then(WebUrl::parse)
            .is_some_and(|url| is_local_host(&url.host))
        {
            report.error(path, "must not be a local host when deployed");
        }
    }
}

fn deployed_auth(config: &SharedConfig, report: &mut Report) {
    let auth = &config.auth;
    for (key, value) in [
        ("AUTH_JWT_PRIVATE_KEY", &auth.jwt_private_key),
        ("AUTH_JWT_PUBLIC_KEY", &auth.jwt_public_key),
        ("ENCRYPTION_KEY", &auth.encryption_key),
    ] {
        if value.is_none() {
            report.error(key, "required when deployed");
        }
    }
    match auth.webauthn_rp_id.as_deref() {
        None => report.error("auth.webauthn_rp_id", "required when deployed"),
        Some(rp_id) if is_local_host(rp_id) => {
            report.error("auth.webauthn_rp_id", "must not be localhost when deployed");
        }
        Some(_) => {}
    }
}

fn deployed_email(config: &SharedConfig, report: &mut Report) {
    let email = &config.services.email;
    match email.default_from.as_deref() {
        None => report.error("services.email.default_from", "required when deployed"),
        Some(addr) if !is_basic_email_address(addr) => {
            report.error("services.email.default_from", "not a valid email address");
        }
        Some(_) => {}
    }
    match email.adapter {
        EmailAdapterKind::Noop => {
            report.error("services.email.adapter", "noop is refused when deployed");
        }
        EmailAdapterKind::Smtp => {
            match &email.smtp_host {
                None => report.error("services.email.smtp_host", "required when deployed"),
                Some(host) if is_loopback_host(host) => report.error(
                    "services.email.smtp_host",
                    "must not be loopback when deployed",
                ),
                Some(_) => {}
            }
            if email.smtp_username.is_some() != email.smtp_password.is_some() {
                report.error(
                    "services.email.smtp_username",
                    "set both SMTP_USERNAME and SMTP_PASSWORD, or neither",
                );
            }
        }
        EmailAdapterKind::Ses => {}
    }
}

fn is_basic_email_address(email: &str) -> bool {
    if email
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty() && !domain.is_empty() && !domain.contains('@') && domain.contains('.')
}

fn deployed_s3(config: &SharedConfig, report: &mut Report) {
    let s3 = &config.services.s3;
    if s3.bucket.is_none() && !s3.allow_noop {
        report.error("services.s3.bucket", "required unless allow_noop is set");
    }
    if s3.public_read {
        report.error("services.s3.public_read", "must be false when deployed");
    }
}

fn production(config: &SharedConfig, report: &mut Report) {
    let email = &config.services.email;
    if email.adapter == EmailAdapterKind::Smtp && email.smtp_tls != SmtpTlsMode::Required {
        report.error("services.email.smtp_tls", "must be required in production");
    }
}
