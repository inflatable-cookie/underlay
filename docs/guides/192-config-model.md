# 192 - Config Model (effigy dev environment, overlays, env/CORS)

The canonical config model for Underlay and its consumers, as converged in
the 2026-08 config convergence (the 2026-08-03 config convergence log in Git history).
If a consumer deviates from this page, fix the consumer.

Related: `docs/knowledge/architecture/070-consumer-drift-prevention.md`,
`docs/sweeps/021-consumer-security-convergence.md` §1,
`docs/guides/191-admin-resource-checklist.md`.

## The dev environment is called `effigy`

One identifier fleet-wide: running inside the effigy container dev stack.
Not `local` (ambiguous — host vs container), not per-app names.

- The underlay-effigy-bundle injects `ENVIRONMENT=effigy` into every
  task-rendered process via its env schema (`env/dev.env.schema`), including
  managed dev-session apps and (since effigy `6d958589`) the shell tab.
- `local` stays a legacy alias; app-specific vars (`ACME_ENV`, `CP_ENV`,
  `COMPLI_ENV`, `COMPOSER_ENV`) are deprecated fallbacks. Config stacks also
  accept `ENVIRONMENT_NAME` as a deprecated fallback, for removal in the next
  minor; they warn once when it is used.
- `Environment` (`underlay_core::Environment`) has
  the `Effigy` variant; gates use
  `is_local_dev()` (`Local | Effigy | Test`) for dev-only behavior (seeds,
  CORS mirror, loopback defaults).

## Loading config (apps never read env vars themselves)

Declare one struct for the app's own table and load everything with
`ConfigLoader`. The rules are in
[Contract 031](../knowledge/contracts/031-config-and-secrets.md).

```rust
use serde::Deserialize;
use underlay_config::{AppSection, ConfigLoader, Context, EnvKey, Report, Secret, Service};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Acme {
    ai_enabled: bool,
    ai_api_key: Option<Secret>,
}

impl AppSection for Acme {
    const NAMESPACE: &'static str = "acme";

    fn env_keys() -> &'static [EnvKey] {
        const { &[EnvKey::secret("AI_ROUTER_API_KEY").binds("acme.ai_api_key")] }
    }

    fn validate(&self, _cx: &Context<'_>, report: &mut Report) {
        if self.ai_enabled && self.ai_api_key.is_none() {
            report.error("AI_ROUTER_API_KEY", "required when AI is enabled");
        }
    }
}

let config = ConfigLoader::new()
    .legacy_environment_var("ACME_ENV")
    .require(&[Service::Postgres, Service::Web, Service::Auth])
    .load::<Acme>()?;
```

Then build service configs from the sections, with each crate's `config`
feature:

```rust
let db = DbConfig::from_section(&config.shared.services.postgres)?;
let server = HttpServerConfig::from_section(&config.shared.server, &config.shared.app.urls)?;
let cors = underlay_http::try_cors_layer_for_env(
    CorsConfig::admin_from_section(config.env, &config.shared.web.cors)?,
    config.env,
)?;
let cookies = AuthCookieConfig::from_section(&config.shared.web.cookies, &config.shared.auth)?;
let passkeys = WebAuthnConfig::from_section(&config.shared.auth, &config.shared.app.urls)?;
let email = EmailManager::from_config(
    &EmailManagerConfig::from_section(&config.shared.services.email)?,
).await?;
```

In tests, pass variables with `env_source` (to replace the process environment)
or `env_override(key, value)` (to override individual variables on top of it)
instead of mutating process env.

`ENVIRONMENT` is required. Staging is the single pre-production tier: `uat`
resolves to Staging but still selects `uat.toml`. Use `is_deployed()` for
all tiers outside Local, Effigy and Test, and `is_production()` for Prod only.
Unknown behavior names resolve to Prod.

## Config file layering

```
config/default.toml        committed, names no environment
config/<env>.toml          committed, named overlay (effigy.toml, uat.toml, …)
config/local.toml          gitignored, personal overrides, local-dev only
env bindings               secrets and runtime wiring (env, vault)
dev-profile values         EFFIGY_PROFILE_*, ENVIRONMENT=effigy only
```

- `default.toml` holds brand names, limits and tuning. URLs, hostnames,
  adapters and endpoints go in the named overlays.
- `config/effigy.toml` owns the shared dev-stack constants (dev DB URL,
  object-store dev settings, `.test` hostnames, passkey dev origins). Real
  secrets stay in the effigy vault.
- `<env>.toml` is required outside `local`, `effigy` and `test`.
- `config/local.toml` layers over both files in `local` and `effigy` (so stale
  copies silently override `effigy.toml`). `ENVIRONMENT=test` ignores
  `local.toml` so tests stay hermetic.

### Apps not yet on `ConfigLoader`

`ConfigStack` still merges `default` → `<env>` → `local`, with every overlay
optional and `dev` when `ENVIRONMENT` is unset. Such apps resolve behaviour with
`Environment::resolve("ENVIRONMENT", None)`, which fails closed to Prod.

## CORS (admin APIs)

One construction point in `underlay-http`:

```rust
// Origins from the CORS_ORIGINS env var (comma list), mirror-origin in
// local dev when empty:
let cors = underlay_http::admin_cors_layer_from_env(env);

// Origins from app config instead:
let cors = underlay_http::admin_cors_layer(env, origins_from_config);
```

Use the opt-in constructor to add request headers to the canonical policy.

```rust
let cors = underlay_http::admin_cors_layer_with_headers(
    env,
    origins_from_config,
    [axum::http::HeaderName::from_static("idempotency-key")],
);
```

The extra header applies to this layer. The helper satisfies `cors-canonical`.

- Canonical headers: `x-api-version`, `x-csrf-token`, `x-auth-token-mode`,
  `if-match`, `if-none-match` + defaults; credentials on.
- Mirror-origin only in `is_local_dev()`; explicit origins otherwise;
  invalid origins are a boot-time panic.
- Prod/Staging with empty origins logs a boot warning (deny-all is
  fail-closed but usually a misconfiguration).
- App-local `build_cors_layer` / `underlay_env` clones are conformance
  violations (`cors-canonical` check).

## Dev seeds and credentials

- Seeds run only when `env.is_local_dev()` **and** the DB URL is local
  (`underlay_db::is_local_database_url`).
- Shared dev credentials in all `migrations_dev` seeds:
  `admin@example.com` / `UnderlayDev2026!` / TOTP secret
  `UNDERLAYDEVTOTPSECRET234567ABCDE` — one authenticator entry for the
  whole fleet. (farmyard's legacy-dump seed harness is the tracked
  exception — `g09.010`.)
- Seeds upsert by `id` so existing dev DBs migrate the old admin row.

## Bootstrapping a new consumer onto the model

1. Base it on the underlay-effigy-bundle (env schema injects
   `ENVIRONMENT=effigy`; catalog discovery already ignores `config/`).
2. Load config with `ConfigLoader` and one `AppSection` struct; delete local
   env parsing and `std::env::var` reads.
3. Use a shared admin CORS layer constructor in place of any local builder.
4. Commit a neutral `config/default.toml`, `config/effigy.toml` with the
   dev-stack constants, and an overlay for every deployed environment; keep
   `local.toml` personal-only.
5. Seed the shared dev credentials from `migrations_dev/`.
6. Add `qa:security` using `bunx underlay-consumer-security .` when the
   pinned Underlay release exposes that bin; workspace-shape and env-authority
   checks do not provide security coverage.

For transaction pooling, set `services.postgres.pooling = "transaction"` and
provide the direct session connection as `MIGRATION_DATABASE_URL` when deployed.
Use PgBouncer 1.21 or newer with `max_prepared_statements` greater than zero,
and leave `statement_cache_capacity` unset or above zero: zero fails config load.
`DbConfig::from_section` carries both connection settings; use
`underlay_db::create_migration_pool` for migrations.
