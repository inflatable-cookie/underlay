//! Dev-profile values (`ENVIRONMENT=effigy` only) and the origin rewrite.

use crate::env_reader::EnvReader;
use crate::report::Report;
use crate::sections::SharedConfig;
use crate::url_shape::WebUrl;

/// Rewrite priority: when two roles declare the same origin, the earlier wins.
const ROLES: [(&str, &str); 3] = [
    ("front", "EFFIGY_PROFILE_FRONT_PUBLIC_URL"),
    ("admin", "EFFIGY_PROFILE_ADMIN_PUBLIC_URL"),
    ("api", "EFFIGY_PROFILE_API_PUBLIC_URL"),
];

pub(crate) const ROLE_NAMES: [&str; 3] = ["api", "front", "admin"];

/// A declared origin and the profile origin that replaces it.
struct Swap {
    declared_origin: String,
    declared_host: String,
    origin: String,
    host: String,
}

pub(crate) fn apply_profile(config: &mut SharedConfig, env: &EnvReader<'_>, report: &mut Report) {
    apply_url_profile(config, env, report);
    apply_s3_profile(config, env, report);
}

fn apply_url_profile(config: &mut SharedConfig, env: &EnvReader<'_>, report: &mut Report) {
    let mut present = Vec::new();
    let mut profile = Vec::new();
    for (role, key) in ROLES {
        let Some(found) = env.lookup(key, report) else {
            continue;
        };
        present.push(role);
        match WebUrl::parse_origin(found.text()).filter(|url| url.scheme == "https") {
            Some(url) => profile.push((role, url)),
            None => report.error(found.name.clone(), "expected an https origin with no path"),
        }
    }
    check_roles_arrive_together(&config.app.profile_roles, &present, report);

    let mut swaps = Vec::new();
    for (role, url) in &profile {
        let slot = role_slot(config, role);
        let declared = slot.as_deref().and_then(WebUrl::parse);
        let rest = declared.as_ref().map_or("", |url| trim_root(&url.rest));
        *slot = Some(format!("{}{rest}", url.origin()));
        if let Some(declared) = declared {
            swaps.push(Swap {
                declared_origin: declared.origin(),
                declared_host: declared.host,
                origin: url.origin(),
                host: url.host.clone(),
            });
        }
    }
    if swaps.is_empty() {
        return;
    }

    let replaced: Vec<&str> = profile.iter().map(|(role, _)| *role).collect();
    for role in ROLE_NAMES {
        if !replaced.contains(&role) {
            rewrite_optional_url(role_slot(config, role), &swaps);
        }
    }

    config
        .web
        .cors
        .allowed_origins
        .iter_mut()
        .chain(config.auth.webauthn_rp_origins.iter_mut())
        .for_each(|value| rewrite_url(value, &swaps));

    let s3 = &mut config.services.s3;
    let tracking = &mut config.observability.error_tracking;
    for slot in [
        &mut config.services.email.app_url,
        &mut config.auth.google_redirect_uri,
        &mut tracking.public_ingest,
        &mut tracking.connect_origin,
        &mut s3.endpoint_url,
        &mut s3.public_base_url,
        &mut s3.presign_url_base,
    ] {
        rewrite_optional_url(slot, &swaps);
    }

    if let Some(rp_id) = &mut config.auth.webauthn_rp_id {
        if let Some(swap) = swaps
            .iter()
            .find(|swap| rp_id.eq_ignore_ascii_case(&swap.declared_host))
        {
            rp_id.clone_from(&swap.host);
        }
    }

    if let Some(domain) = &mut config.web.cookies.domain {
        let (dot, bare) = match domain.strip_prefix('.') {
            Some(bare) => (".", bare),
            None => ("", domain.as_str()),
        };
        if let Some(swap) = swaps
            .iter()
            .find(|swap| bare.eq_ignore_ascii_case(&swap.declared_host))
        {
            *domain = format!("{dot}{}", swap.host);
        }
    }
}

fn check_roles_arrive_together(required: &[String], present: &[&str], report: &mut Report) {
    if !required.iter().any(|role| present.contains(&role.as_str())) {
        return;
    }
    for (role, key) in ROLES {
        if required.iter().any(|name| name == role) && !present.contains(&role) {
            report.error(
                key,
                "missing; the app.profile_roles URLs must arrive together",
            );
        }
    }
}

fn role_slot<'a>(config: &'a mut SharedConfig, role: &str) -> &'a mut Option<String> {
    let urls = &mut config.app.urls;
    match role {
        "api" => &mut urls.api_base_url,
        "front" => &mut urls.front_url,
        _ => &mut urls.admin_url,
    }
}

fn trim_root(rest: &str) -> &str {
    if rest == "/" {
        ""
    } else {
        rest
    }
}

fn rewrite_optional_url(slot: &mut Option<String>, swaps: &[Swap]) {
    if let Some(value) = slot {
        rewrite_url(value, swaps);
    }
}

/// Replace the origin of `value` when it is a declared origin; keep the path.
fn rewrite_url(value: &mut String, swaps: &[Swap]) {
    let Some(url) = WebUrl::parse(value) else {
        return;
    };
    let origin = url.origin();
    if let Some(swap) = swaps.iter().find(|swap| swap.declared_origin == origin) {
        *value = format!("{}{}", swap.origin, trim_root(&url.rest));
    }
}

/// The S3 profile values: a server-side endpoint, the browser-facing URL of
/// the same path-style store, and the Effigy-provisioned bucket name.
fn apply_s3_profile(config: &mut SharedConfig, env: &EnvReader<'_>, report: &mut Report) {
    let bucket = env
        .lookup("EFFIGY_PROFILE_BUCKET", report)
        .map(|found| found.text().to_owned());
    let previous = match &bucket {
        Some(name) => config.services.s3.bucket.replace(name.clone()),
        None => None,
    };
    let endpoint = env.lookup("EFFIGY_PROFILE_S3_ENDPOINT", report);
    let public = env.lookup("EFFIGY_PROFILE_S3_PUBLIC_URL", report);
    match (endpoint, public) {
        (None, None) => {
            // Without the URL pair only the bucket changes. When the bucket
            // is also part of the public URL, move that path with it so the
            // two stay consistent; otherwise leave the URL alone.
            if let (Some(name), Some(old)) = (bucket.as_ref(), previous.as_ref()) {
                if let Some(url) = config.services.s3.public_base_url.as_mut() {
                    let trimmed = url.trim_end_matches('/').to_owned();
                    if let Some(base) = trimmed.strip_suffix(&format!("/{old}")) {
                        *url = join_bucket(base, name);
                    }
                }
            }
        }
        (Some(endpoint), Some(public)) => {
            let endpoint = endpoint.text().trim_end_matches('/').to_owned();
            let public = public.text().trim_end_matches('/').to_owned();
            let s3 = &mut config.services.s3;
            s3.endpoint_url = Some(endpoint);
            s3.public_base_url = Some(match &s3.bucket {
                Some(bucket) => join_bucket(&public, bucket),
                None => public.clone(),
            });
            s3.presign_url_base = Some(public);
            s3.path_style = true;
        }
        _ => report.error(
            "EFFIGY_PROFILE_S3_ENDPOINT",
            "EFFIGY_PROFILE_S3_ENDPOINT and EFFIGY_PROFILE_S3_PUBLIC_URL must be set together",
        ),
    }
}

/// `public_base_url` carries the bucket as its last path segment. A profile
/// public URL that already ends in the bucket stays as it is.
fn join_bucket(public: &str, bucket: &str) -> String {
    let base = public.trim_end_matches('/');
    if base.strip_suffix(&format!("/{bucket}")).is_some() {
        base.to_owned()
    } else {
        format!("{base}/{bucket}")
    }
}
