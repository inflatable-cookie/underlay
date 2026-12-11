# Contract: Config and Secrets

Status: active
Owner: repo maintainers
Depends on: `024-new-app-bootstrap-and-bring-up.md`, `025-rust-app-runtime-assembly-and-router-topology.md`, `028-runtime-surface-and-openapi-maturity-levels.md`, `030-auth-and-session-systems.md`

## Purpose

Underlay owns the config framework. An app loads its whole config with one
struct and `underlay_config::ConfigLoader`, and never calls `std::env::var`.

This contract is normative for the schema, selection, env overrides, validation
and secrets. [Guide 192](../../guides/192-config-model.md) shows how to use it.
Live consumers: `underlay-reference` (`apps/acme-api`) and `acowtancy`
(`apps/farmyard`). `compli-me` and `songsprout` are retired consumers.

`ConfigLoader` and the section types ship in 0.13.0 beside the older
`ConfigStack`, which stays as the low-level file merger. The TypeScript package
`@inflatable-cookie/underlay-config` uses the same stack rules in `loadConfig`.
The Rust service validators run at Rust startup.

## Config classes

Classify every setting before adding it.

| Class | Lives in |
| --- | --- |
| `secret` | environment or secret manager; a file only in local-dev, and only where listed below |
| `runtime-env` | environment, because it varies by deploy or host; Effigy injects it locally |
| `app-behavior` | typed config with committed defaults |

A value that is not secret and does not vary per environment does not belong in
the environment.

## Canonical schema

Underlay owns these tables. Everything else lives under a namespace the app
lists in `app.namespaces`.

```toml
[app]
name = "Acme"
namespaces = ["acme"]        # app-owned top-level tables
profile_roles = []           # api | front | admin: dev-profile URLs that arrive together

[app.urls]
api_base_url = ""            # absolute URL, or root-relative such as "/api"
front_url = ""
admin_url = ""
api_version = ""
supported_versions = []      # empty = [api_version]

[server]
host = "127.0.0.1"
port = 3000
shutdown_timeout_secs = 15
trusted_proxy = "none"       # none | cloudflare | real-ip | forwarded-for[:hops]

[logging]
level = "info"               # RUST_LOG wins

[web.cors]
allowed_origins = []

[web.cookies]
domain = ""
secure = true
same_site = "lax"            # lax | strict
prefix = ""
csrf_protection = true

[services.postgres]
url = ""                     # secret: files in local-dev only
test_url = ""                # secret: files in local-dev only
pooling = "session"          # session | transaction
# statement_cache_capacity = 100  # optional integer; omit to use SQLx default
max_connections = 10
min_connections = 1
acquire_timeout_secs = 30
idle_timeout_secs = 600

[services.email]
adapter = "noop"             # noop | smtp | ses
default_from = ""
support_email = ""
app_name = ""                # empty = app.name
app_url = ""                 # empty = app.urls.front_url
templates_dir = "templates/emails"
smtp_host = ""
smtp_port = 587
smtp_username = ""
smtp_tls = "required"        # required | opportunistic | none
ses_region = ""
ses_configuration_set = ""

[services.s3]
bucket = ""                  # default bucket; extra buckets are app-owned
region = "us-east-1"
endpoint_url = ""
public_base_url = ""         # object keys are appended: include the bucket for path style
presign_url_base = ""
path_style = false
public_read = false
allow_noop = false
access_key_id = ""           # secret: files in local-dev only
secret_access_key = ""       # secret: files in local-dev only

[auth]
webauthn_rp_id = ""
webauthn_rp_origins = []     # empty = front_url and admin_url origins
webauthn_rp_name = ""        # empty = app.name
google_client_id = ""
google_redirect_uri = ""
jwt_access_token_lifetime_minutes = 15
jwt_refresh_token_lifetime_days = 30
jwt_issuer = "underlay"
jwt_audience = ""
jwt_leeway_seconds = 30
totp_issuer = ""             # empty = app.name
password_min_length = 12
argon2_memory_kb = 65536
argon2_iterations = 3
argon2_parallelism = 4
login_rate_limit_per_hour = 10
register_rate_limit_per_hour = 5
password_change_rate_limit_per_hour = 5
passkey_register_rate_limit_per_hour = 5
passkey_login_rate_limit_per_hour = 10
refresh_rate_limit_per_hour = 60
refresh_fingerprint_strict = true
max_totp_attempts = 5
max_email_code_attempts = 5
max_backup_code_attempts = 5
max_email_codes_per_hour = 5
rate_limit_cleanup_interval_secs = 300
rate_limit_retry_after_short_secs = 60
rate_limit_retry_after_long_secs = 300
max_failed_logins = 5
lockout_duration_secs = 900
totp_state_timeout_secs = 300
email_state_timeout_secs = 600
verification_session_timeout_secs = 300
email_code_expiry_secs = 600
absolute_session_timeout_days = 30
security_alert_window_secs = 600
security_alert_cooldown_secs = 1800
security_alert_failed_attempts_threshold = 20
security_alert_distinct_users_threshold = 5
security_alert_lockouts_threshold = 3

[observability.error_tracking]
adapter = ""                 # the app validates adapter names
public_ingest = ""
connect_origin = ""
public_auth = ""             # browser-public by design
release = ""
```

Rules:

- Unknown keys in shared tables, and top-level tables not listed in
  `app.namespaces`, are errors. An app cannot add a field to a shared table.
- `app.environment` is rejected. `ENVIRONMENT` is the only source.
- An empty string is unset in shared tables and for bound app secrets. Other
  app values decode as written.
- Tables merge by key; arrays and scalars are replaced.
- Credentials use the redacting `Secret` type. These have no file field:
  SMTP password, JWT keys, `ENCRYPTION_KEY`, OAuth secrets, the AWS session
  token, and the error-tracking DSN and auth.
- App-domain settings (AI, video, commerce, publishing, extra buckets, Redis
  and the like) are app-owned.

## Composition

- Shared sections decode into `SharedConfig` (`ServerSection`,
  `PostgresSection`, `S3Section`, …).
- The app implements `AppSection` for one struct: `NAMESPACE`, `env_keys()`
  and `validate(cx, report)`. Derive `Deserialize` with
  `#[serde(default, deny_unknown_fields)]`.
- `Loaded<T>` holds `env`, `env_name`, `shared` and `app`.
  `Loaded::env_var(KEY)` returns a declared key and refuses any other.
- `ConfigLoader::require(&[Service::..])` picks which deployed checks run, so
  an API, a job runner and a tool can share files. TypeScript uses
  `loadConfig({ require: ["Postgres", "Web"] })` with the same service names;
  both loaders default to no required services.
- `ConfigLoader::env_source(..)` replaces the process environment in tests;
  `ConfigLoader::env_override(key, value)` overlays a single variable on top of
  the process environment or `env_source` (and an empty string masks it as
  unset). In TypeScript, `loadConfig({ envVarOverrides })` provides the same
  single-variable overlay.
- Load failures return one `ConfigReport` with every problem. Nothing panics,
  and no message contains a value.
- Warnings go to stderr, because config loads before tracing, and are also on
  `Loaded::warnings()` and `ConfigReport::warnings()`.

## Selection

- The default log format is JSON exactly when Environment::is_deployed() is
  true. Local, Effigy, and Test default to pretty output; Dev, Staging, and
  Prod default to JSON.
- `try_init_tracing` reports global subscriber initialization failures to the
  caller. It uses the same `RUST_LOG` filter and configured fallback level as
  `init_tracing`.
- `ENVIRONMENT` is required by both loaders. It picks the behaviour class
  and the `<name>.toml` overlay.
- `Environment::is_deployed()` is true for every tier outside Local, Effigy
  and Test, including Dev. Both loaders use this definition.
- `default.toml` is always required. `<name>.toml` is required when deployed.
- `local.toml` is a gitignored personal patch, read in `local` and `effigy`
  only. `ENVIRONMENT=test` ignores `local.toml` so tests stay hermetic. Deployed
  processes ignore it with a warning in 0.13 and will reject it in 0.14.
- `CONFIG_DIR` picks the directory; otherwise `config/` is discovered within the
  checkout.
- Operator ruling (Tom, 2026-12-08): Staging is the single pre-production
  tier; `uat` is an alias for Staging, while the raw name selects `uat.toml`.
  Unknown behavior environments resolve to Prod. Use `is_production()` for
  Prod only.
- `ENVIRONMENT_NAME` is a deprecated fallback when `ENVIRONMENT` is unset.
- Rust `ConfigStack` and the deprecated TypeScript `loadConfigStack` default
  to the `dev` overlay when unset. `Environment::default()` and
  `Environment::resolve` both default to Prod. `resolve` and `resolve_name`
  trim surrounding whitespace on both primary and legacy values.
  The root TypeScript config-stack export remains available during 0.13.

## Precedence

Lowest first:

1. struct defaults
2. `default.toml`
3. `<ENVIRONMENT>.toml`
4. `local.toml` (local-dev only)
5. env bindings, shared and app
6. dev-profile values (`ENVIRONMENT=effigy` only)

Transaction pooling requires PgBouncer 1.21 or newer with
`max_prepared_statements` greater than zero. The statement cache defaults to
SQLx's default; setting it to zero uses unnamed statements and is unsafe with
transaction pooling because prepare and bind can reach different backends, so
`statement_cache_capacity = 0` with `pooling = "transaction"` is a config error
and `underlay_db::create_pool` rejects the same effective value, including one
from the URL's `statement-cache-capacity` option. Session pooling accepts zero (see
[PgBouncer #1288](https://github.com/pgbouncer/pgbouncer/issues/1288) and
[SQLx #67](https://github.com/transact-rs/sqlx/issues/67)). A deployed load
requiring Postgres with transaction pooling requires `MIGRATION_DATABASE_URL` for session-bound
migrations.

## Env overrides

An empty variable is unset. An invalid value is an error naming the key, never
the value. Booleans are `true`, `false`, `1` or `0`; lists are comma-separated.

| Variables | Sets | Honoured |
| --- | --- | --- |
| `ENVIRONMENT`, `CONFIG_DIR` | selection | all |
| `HOST`, `PORT`, `SHUTDOWN_TIMEOUT_SECS`, `TRUSTED_PROXY`, `TRUSTED_PROXY_HOPS` | `server.*` | all |
| `DATABASE_URL` | `services.postgres.url` | all |
| `MIGRATION_DATABASE_URL` | `services.postgres.migration_url` (secret, env only) | all |
| `TEST_DATABASE_URL` | `services.postgres.test_url` | local-dev |
| `CORS_ORIGINS`, `COOKIE_DOMAIN`, `COOKIE_SECURE`, `CSRF_PROTECTION` | `web.*` | all, then validated |
| `SMTP_HOST`, `SMTP_PORT`, `SMTP_USERNAME`, `SMTP_PASSWORD` | `services.email.*` | all |
| `BLOB_S3_BUCKET`, `BLOB_S3_REGION`, `BLOB_S3_ENDPOINT_URL`, `BLOB_S3_PUBLIC_URL_BASE`, `BLOB_S3_PATH_STYLE`, `BLOB_S3_PUBLIC_READ`, `ALLOW_NOOP_BLOB` | `services.s3.*` | all |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` | static credentials | all |
| `AUTH_JWT_PRIVATE_KEY`, `AUTH_JWT_PUBLIC_KEY`, `ENCRYPTION_KEY`, `AUTH_OAUTH_SECRET_KEY`, `AUTH_GOOGLE_CLIENT_ID`, `AUTH_GOOGLE_CLIENT_SECRET`, `AUTH_GOOGLE_REDIRECT_URI` | `auth.*` | all |
| `ERROR_TRACKING_ADAPTER`, `ERROR_TRACKING_DSN`, `ERROR_TRACKING_AUTH` | `observability.error_tracking.*` | all |
| `EFFIGY_PROFILE_API_PUBLIC_URL`, `EFFIGY_PROFILE_FRONT_PUBLIC_URL`, `EFFIGY_PROFILE_ADMIN_PUBLIC_URL` | `app.urls.*` and the origin rewrite | `effigy` |
| `EFFIGY_PROFILE_S3_ENDPOINT`, `EFFIGY_PROFILE_S3_PUBLIC_URL` (together), `EFFIGY_PROFILE_BUCKET` | `services.s3.*` | `effigy` |

- Without `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, file credentials or
  the SDK chain apply. With either set, the pair and token from the environment
  replace the file pair as a whole.
- Secret values are kept as given, apart from surrounding newlines. Other
  values are trimmed.
- Shared names cannot be redeclared by an app.

### App keys

Declare each in `env_keys()` with `EnvKey::string`, `bool`, `integer`, `list` or
`secret`. `.binds("<namespace>.<path>")` writes it into the app struct,
`.sensitive()` marks a non-string key secret, and without a binding it is read
with `env_var`. `EnvKey::alias(old, canonical)` accepts a deprecated name.

The constructors are `const`; return them as `const { &[..] }`.

### Bridged for one minor

Each warns when used and is removed in 0.14.0.

| Deprecated | Replacement |
| --- | --- |
| `ENVIRONMENT_NAME`, and app names given to `legacy_environment_var` | `ENVIRONMENT` |
| `TRUSTED_PROXY_MODE` | `TRUSTED_PROXY` |
| `EMAIL_ADAPTER`, `SMTP_TLS`, `SES_REGION`, `SES_CONFIGURATION_SET` | `services.email.*` |
| `LOG_LEVEL` | `logging.level` |
| `PUBLIC_HOST`, `PUBLIC_PORT`, `PUBLIC_SCHEME` | `app.urls.api_base_url` (skipped when `ENVIRONMENT=effigy` and `EFFIGY_PROFILE_API_PUBLIC_URL` is set) |
| app aliases such as `ACME_DATABASE_URL` | the canonical key |

### Dev-profile values and the origin rewrite

- Profile URLs must be https origins. If any role in `app.profile_roles` is
  supplied, all of them must be.
- A profile URL replaces that role's `app.urls` value, keeping its path.
- Every other shared value on the declared origin moves with it, keeping its
  path: the other `app.urls`, CORS origins, passkey origins, email `app_url`,
  the Google redirect URI, error-tracking URLs and S3 URLs.
- A passkey RP ID equal to the declared host, and a cookie domain equal to the
  host or `.host`, are rewritten too.
- When roles share a declared origin, front wins over admin, then API.
- The S3 pair sets `endpoint_url`, `presign_url_base`, path style, and
  `public_base_url` (public URL plus bucket, without doubling a bucket the
  public URL already carries). `EFFIGY_PROFILE_BUCKET` sets `services.s3.bucket`;
  on its own it moves a bucket path already inside `public_base_url` with it.

Shared fixtures in `ts/config/fixtures/` define merge, precedence, selection and
rewrite behaviour for every loader.

## Validation

| When | Check |
| --- | --- |
| Always | parse and strict keys; URL shapes; `app.urls.api_version` ∈ `app.urls.supported_versions`; pool bounds; known adapter and enum values; passkey origins match the RP ID; non-zero Argon2 values and token lifetimes; S3 keys set as a pair |
| Deployed | overlay present; no secrets in any file |
| Deployed, `Postgres` | database URL set, so from the environment |
| Deployed, `Web` | CORS origins present, https, no wildcard, loopback or `.test`; secure cookies; CSRF on; public URLs not local |
| Deployed, `Auth` | JWT keys and `ENCRYPTION_KEY` present; `webauthn_rp_id` set and not local |
| Deployed, `Email` | `default_from` set and valid; no `noop`; SMTP host present and not loopback; SMTP username and password set together or neither |
| Deployed, `S3` | bucket set unless `allow_noop`; `public_read` false |
| Production | SMTP uses `smtp_tls = "required"`; a UAT capture server stays allowed |

- "No secrets in any file" covers the shared secret fields and app keys that are
  secret and bound.
- Passkey origins must be https, or http on loopback, on the RP ID or a
  subdomain. Passkeys rooted on an admin host set `webauthn_rp_origins`
  explicitly, because the front origin would not match.
- Apps add checks in `AppSection::validate`, with the whole loaded config
  visible. They cannot remove a shared check.

## Neutral `default.toml`

`default.toml` is read by every environment, so it names none.

- Not allowed: URLs, hostnames, cookie domain, passkey RP ID or origins,
  adapter choice, endpoints or credentials. Put them in `effigy.toml`,
  `uat.toml` or `production.toml`.
- Allowed: brand names, sender addresses, timeouts, limits and tuning.

The loader does not enforce this rule; `underlay-env-authority` enforces it
statically against `config/default.toml` and also forbids secret fields in
deployed overlays.

## Service configs

Enable the feature shown to build a service config from a section.

| Crate and feature | Conversions |
| --- | --- |
| `underlay-db` (`config`) | `DbConfig` |
| `underlay-email` (`config`) | `EmailManagerConfig`, plus `EmailManager::from_config` |
| `underlay-storage` (`config` enables `s3`) | `S3Config` |
| `underlay-core` (`aws`) | `AwsConfig`, including static credentials |
| `underlay-http` (`config`) | `HttpServerConfig`, `TrustedProxyConfig`, `CorsConfig` (`from_section` and `admin_from_section`), `AuthCookieConfig` (from `[web.cookies]` and `[auth]`) |
| `underlay_auth::webauthn` (`webauthn` and `config`) | `WebAuthnConfig` from `[auth]` and `[app.urls]` |

- `underlay-config` depends on `underlay-core`, serde and TOML (plus
  `thiserror` and `tracing`). Core is used with default features disabled.
  The [config weight budget](../../../rust/crates/underlay-config/weight.toml)
  excludes SQLx, Tokio and AWS from the normal dependency tree.
- To honour file or env S3 credentials, load `AwsConfig::from_section` and pass
  the SDK config to `S3Adapter::from_aws_config`. A complete credential pair
  and its optional session token replace the SDK's ambient provider chain.
  Without a pair, the SDK uses that chain. `AwsConfig` debug output includes
  only the endpoint origin.
- `server.host` defaults to loopback in every environment. A container sets
  `HOST` or `server.host`.

## Runtime and browser surface

- Local HTTP runtime and browser-auth settings live in typed config, not `.env`
  files, and the bootstrap reads them from the loaded config.
- Safe production CORS is an explicit origin list with credentials.
  `CorsConfig::default()` allows no cross-origin access; wildcard is an explicit
  opt-in for credential-free internal services.
- Mirror-origin with credentials is local-dev only; `cors_layer_for_env` refuses
  it elsewhere.
- Effigy bundles must not rely on generating repo `.env` files.

## Bootstrap boundary

- Environment is read at config bootstrap only. Services receive typed config.
- Generic infrastructure keys stay unprefixed (`DATABASE_URL`, `HOST`, `PORT`),
  auth keys use `AUTH_`, frontend public keys use `PUBLIC_`. App prefixes are
  for app-domain keys.
- Log effective config only through types that redact secrets.
- Renamed keys may be bridged temporarily: warn first, document the
  replacement, then remove.

## Local-dev secrets

- Real secrets stay out of committed files. Do not commit JWT keys, OAuth
  secrets, SMTP passwords or database credentials that open anything beyond a
  local dev stack.
- `config/effigy.toml` may hold the shared dev-stack credentials in the fields
  that allow a file value.
- Effigy-managed apps declare true local secrets under `[secrets.keys]`, stored
  in an ignored Effigy vault, with explicit targets such as `tasks`,
  `containers`, `state`, `artifacts` and `deploy`.
- Do not keep `.env`, `.env.local` or `.env.example` files.
- `config/env.toml` is the single declarative authority for allowed env keys,
  their classes (`secret`, `runtime-env`, `tooling`), requirement levels
  (`always`, `deployed`, `conditional`), consumers, vault targets, and aliases.
  `underlay-env-authority` cross-checks it against source reads, the Effigy
  secrets manifest, Render blueprints, and `config/*.toml` overlays, and
  supports `--live --consumer <name>` for process-env presence checks.
  The source scan resolves unambiguous Rust string constants used in env reads.
  For dynamic reads, including keys iterated from a `const` string slice, put
  `// env-authority: keys KEY_A, KEY_B` on the read or preceding line. This
  explicit list covers helper and loop data flow without guessing at it.
  `underlay_config::assert_env_keys_declared` checks Rust `AppSection::env_keys`
  parity in unit tests. Legacy `config/env-manifest.txt` and
  `config/required-secrets.txt` remain accepted with a deprecation warning
  during 0.13 (use `underlay-env-authority migrate` to draft `config/env.toml`);
  having both formats present is an error.

```toml
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"
identity = "passphrase"
unlock = "passphrase"

[secrets.keys.database_url]
required = true
targets = ["tasks", "containers"]
description = "Application database connection URL."
```

## Admin and front apps

- Browser-visible runtime values use `PUBLIC_*` or generated public config.
- Stable app behaviour is not hidden in frontend env keys.
- Required `PUBLIC_*` keys are declared in `config/env.toml` or setup
  docs.

### Generated public config

Run `generatePublicConfig` with Bun at build time for static and SSR apps.
It writes a TypeScript module exporting `publicApiConfig` only when the
contents change. The module carries the raw overlay name as `environment`
and the four public values from `app.urls`. An unset built-in value is `null`.

Only named fields are projected. Declare custom fields by dotted path in
`fields` and app-owned secret paths in `secretPaths`. Missing required
fields fail the build. Optional fields emit `null`. Values may be scalars
or lists of scalars. Shared and app-declared secret paths are refused,
including when the requested path contains a secret descendant.
`include: ["errorTracking"]` adds the adapter, browser ingest URL, connect
origin, public auth value and release.

For SSR, `resolveServerApiBaseUrl` takes the runtime environment and selects
the explicit API URL, then the Effigy API origin when `allowProfile` is set
in Effigy, then an HTTP URL built from the host and port, then a supplied
development fallback. The caller decides when to supply the fallback. The
resolver throws if the first available target is invalid or no target is set.
