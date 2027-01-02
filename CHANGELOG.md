# Underlay changelog

This log tracks shared contract changes and cross-cutting notes. See the
[Rust](rust/CHANGELOG.md) and [TypeScript](ts/CHANGELOG.md) changelogs for
release notes after 0.13.x.

## [Unreleased]

### Breaking

- Impact class: `breaking` until migrations are applied; affected consumers: apps using `underlay-auth` accounts, `underlay-delivery` or `underlay-payments`, and apps with their own SQL that ends sessions.
- Required actions: make every write to `auth.session` set `is_active` and `status` together, then apply the new auth, delivery and payments migrations before the new build. Follow the [upgrade guide](docs/guides/190-upgrade-compatibility.md#unreleased-last-use-session-states-message-sources-and-list-indexes).
- Validation: run the consumer's migrations and tests, and start the app on a migrated copy of its data.
- Deprecation/removal date: n/a.
- Reference docs: contracts [030](docs/knowledge/contracts/030-auth-and-session-systems.md), [061](docs/knowledge/contracts/061-message-delivery-and-consent.md) and [062](docs/knowledge/contracts/062-payment-event-intake.md), and the [Rust changelog](rust/CHANGELOG.md).

- Impact class: `breaking`; affected consumers: apps using `underlay_jobs::postgres` for jobs, scheduled tasks or the outbox.
- Train pins: next minor on both trains; no wire or config contract change.
- Required actions: apply the `underlay-jobs` migrations `0006` and, with `platform.domain_events`, `0007` before deploying, then show staff outbox events with `failed_at` set.
- Validation: run the consumer's migrations and tests.
- Deprecation/removal date: n/a.
- Reference docs: [upgrade steps](docs/guides/190-upgrade-compatibility.md#unreleased-schedule-state-and-outbox-retries), [contract 060](docs/knowledge/contracts/060-jobs-events-and-operator-systems.md) and the [Rust changelog](rust/CHANGELOG.md).

## [0.23.0] - 2026-12-29

### Breaking

- Impact class: `breaking`; affected consumers: apps that regenerate their API client and pass transport-managed headers through generated operation inputs. The transport additions (`onWriteSettled`, the `mapError` operation argument) are `additive`.
- Train pins: `rust-v0.23.0` and `ts-v0.23.0`; no wire or config contract change.
- Required actions: after regenerating, remove `X-Api-Version`, `X-Request-Id`, `If-Match`, `If-None-Match`, `Idempotency-Key`, `x-csrf-token` and `Authorization` from `input.headers` and pass conditionals once through `CallOptions`, or set `transportManagedHeaders: []` to keep the old inputs.
- Validation: regenerate the client, then run the consumer's type check and tests plus the installed contract compatibility checks in [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).
- Deprecation/removal date: n/a.
- Reference docs: [contract 095](docs/knowledge/contracts/095-generated-api-client-and-transport.md), the [TypeScript client guide](docs/guides/080-typescript-client.md) and the [TypeScript changelog](ts/CHANGELOG.md).

### Added

- Generated API clients leave transport-managed headers (`X-Api-Version`, `X-Request-Id`, `If-Match`, `If-None-Match`, `Idempotency-Key`, `x-csrf-token`, `Authorization`) out of operation inputs by default, configurable with `transportManagedHeaders`. `createApiTransport` gains `onWriteSettled` and passes the operation to `mapError` as a second argument. See [contract 095](docs/knowledge/contracts/095-generated-api-client-and-transport.md) and the [TypeScript changelog](ts/CHANGELOG.md).

## [0.22.0] - 2026-12-26

### Breaking

- Impact class: `breaking`; affected consumers: apps using sign-in, messaging and consent, payment events, privacy, save queues, generated clients or Nightfire integrations.
- Train pins: `rust-v0.22.0` and `ts-v0.22.0`; wire 1.1 provided by Rust, wire 1.0 required by TypeScript, and config 3.1.
- Required actions: follow the [upgrade guide](docs/guides/190-upgrade-compatibility.md) for sign-in flows, messaging and consent migrations, payment events, privacy retention and deletion, and the save queue. Adopt the generated API client and transport incrementally under [contract 095](docs/knowledge/contracts/095-generated-api-client-and-transport.md). Remove retired `argon2_*` configuration keys and replace Nightfire 0.7 wrappers with direct Nightfire 1.0 use.
- Validation: run consumer migrations, tests and installed contract compatibility checks described in [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).
- Deprecation/removal date: 2026-12-26.

- Remove superseded browser callback adapters and unused Argon2 configuration; expose the deletion warning request version and clarify sign-in and privacy contracts.
- Removed Nightfire 0.7 from Underlay across Rust and TypeScript (**breaking** for any caller still importing Underlay's Nightfire wrappers or features): dropped the `@inflatable-cookie/nightfire` dependency/peer dependency and the `./nightfire/editor`, `./nightfire/media`, and `./nightfire/content-card` exports (`ts/src/nightfire/` and `check:nightfire-boundary`), removed `underlay_storage::media::nightfire` and the `nightfire` feature (`full` now enables only `renditions`), removed `underlay_core::validation::nightfire_validation_to_app_error` and the `validation-nightfire` feature, and removed the `nightfire` dependency from `Cargo.toml`, `Cargo.lock`, and `deny.toml`. Consumer apps now use Nightfire 1.0 directly (e.g. `Opened::walk` / `Checked::walk` for media extraction) and own a `ContentCard`-style wrapper in app code. See the [upgrade guide](docs/guides/190-upgrade-compatibility.md#unreleased-nightfire-07-removed-from-underlay).

### Added

- Added an instance-scoped API transport with CSRF and rate-limit handling, and exposed Retry-After through default CORS.
- Added an opt-in session-scoped API response cache with single-flight GET deduplication, ETag 304 revalidation, TTL/stale-while-revalidate, and invalidation helpers.
- Added a framework-free OpenAPI-to-TypeScript command generator and the `underlay-generate-client` CLI with read-only drift checks, wire schema overrides, and transport metadata.
- Added Contract 095 for the generated API client and transport, with incremental domain-by-domain adoption and wire-parity verification guidance in the TypeScript client guide.
- Added an optional `timeoutForMethod` policy to `createHttpClient` and `createApiTransport`: a numeric result sets that method's per-attempt timeout, `null` disables the client deadline for that method while caller `AbortSignal` cancellation still applies, and `undefined` falls back to `timeoutMs`.

### Fixed

- Guarded API transport retries against session revocation and replacement, refreshed CSRF before 401 replays, and preserved the API mount path in both TypeScript HTTP clients. Requests to another origin or mount require a client configured for that destination.

### Changed

- Underlay Rust config loading now ignores and warns on the retired `[auth]` Argon2 tuning keys while continuing to reject other unknown keys.
- Decoupled `credentials: "omit"` from anonymous auth in `createApiTransport`, keeping bearer auth, session renewal, CSRF, and session-scoped caching for cookie-isolated authenticated calls.
- Generated API client domains now keep their operation descriptors domain-local and import shared helpers from `helpers.generated.ts`, while `operations.generated.ts` still composes the aggregate `operations` map, so importing one domain factory no longer retains unused domains' descriptors.

- Consumers may pin an Underlay commit instead of waiting for a release per
  piece while the app-plumbing work lands (lane `app-plumbing-before-launch`).
  The commit must be on `main` with its CI green, written as a full hash on
  both the Rust (`rev`) and TypeScript (`#<hash>`) surfaces; the exception ends
  with the closing release, after which consumers return to the tags. See the
  [temporary commit pin](docs/knowledge/contracts/023-release-and-compatibility-rollout.md#temporary-commit-pin)
  in contract 023, which also covers the `underlay-storage` redirect a consumer
  using both must apply.
- **Config contract 3.1 (additive).** The config contract revision moves from
  3.0 to 3.1 because only sample values in the `origin-rewrite` config fixture
  changed; no config keys, bindings, or loader behaviour changed. Consumers
  need do nothing and adopt 3.1 with their next train pins on both surfaces.
  Impact class: `additive`.

## [0.21.0] - 2026-12-20

### Breaking

- **Underlay colours come from Poodle (breaking).** Released in
  `rust-v0.21.0` and `ts-v0.21.0`. Underlay's TypeScript
  components read colours as
  `var(--underlay-color-NAME, <Poodle colour>)` and no longer define
  fixed light and dark `--underlay-color-*` values in `tokens.css`. Apps delete
  any `--underlay-color-*` mapping onto Poodle, replace their own reads of
  removed names with the Poodle colour, and keep an override only for a
  deliberate difference using the current names. Poodle themes and nested
  `[data-theme]` scopes now drive component colours, including script-set
  accents. `effigy health` checks the colour rule. See the
  [0.21.0 upgrade note](docs/guides/190-upgrade-compatibility.md#upgrading-to-0210),
  [TypeScript changelog](ts/CHANGELOG.md), and
  [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

## [0.20.3] - 2026-12-20

### Changed

- Released in `rust-v0.20.3` and `ts-v0.20.3`. Underlay develops against the
  Nightfire `0.7.3` npm package, and the peer range stays `>=0.7.1 <0.8`. The
  Rust `nightfire` tag stays at `v0.7.2`, whose code is identical; keep a
  direct Rust `nightfire` dependency on that same tag. Nightfire
  0.7.3 fixes dark text in dark themes and takes its editor colours from the
  surrounding Poodle theme, so apps need no `nightfire/styles.css` import and
  no dark-theme overrides. An app's own `--nightfire-*` overrides still win.
  Impact class: `additive`; consumers change nothing. See the
  [Nightfire guide](docs/guides/076-nightfire.md) and
  [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

## [0.19.0] - 2026-12-19

### Breaking

- **Breaking (0.19.0).** Released in `rust-v0.19.0` and `ts-v0.19.0`.
  Underlay requires Poodle `>=0.6.2 <0.7` and Nightfire
  `>=0.7.1 <0.8`. Update both peers together. Earlier Poodle versions can load
  an embed host outside its allow-list, and Nightfire 0.7.0 lacks the embed
  host fix and Poodle 0.6 support. Underlay also develops against Nightfire
  `0.7.2` and the Rust `nightfire` `v0.7.2` tag, which keeps start times and
  unlisted Vimeo hashes on page-link embeds; consumers with a direct Rust
  `nightfire` dependency move it to `v0.7.2` too. After upgrading, reparse
  stored Poodle embed results from their original input and apply your
  allow-list again before rendering; results parsed before 0.6.2 can carry an
  incorrect provider label. Shared action menus now use Poodle's interactive
  trigger mode; custom trigger snippets must render a focusable button and
  receive `{ expanded, hasPopup }`, and menu dialogs stay mounted through close
  so focus returns to the trigger after Escape, an action, or cancelling the
  dialog. See the [TypeScript upgrade note](ts/CHANGELOG.md#0190---2026-12-19),
  [Nightfire guide](docs/guides/076-nightfire.md), and
  [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

## [0.18.0] - 2026-12-13

### Changed

- Rust and TypeScript now release in lockstep as `rust-v0.18.0` and
  `ts-v0.18.0`. The single TypeScript package includes framework-free
  config and optional Svelte peers. See the
  [0.18.0 upgrade note](docs/guides/190-upgrade-compatibility.md#upgrading-to-0180)
  for dependency changes and rollback pins.

## [0.16.0] - 2026-12-13

### Breaking

- **Config contract 3.0 (breaking).** Released in `rust-v0.16.0`,
  `ts-v0.17.0` and `config-v0.16.0`. The deprecated public URL environment
  bridge is removed. Upgrade Rust, TypeScript and standalone config together;
  see the [Rust upgrade note](rust/CHANGELOG.md#0160---2026-12-13).

## [0.15.0] - 2026-12-11

### Breaking

- **Config contract 2.0 (breaking).** Released in `rust-v0.15.0`,
  `ts-v0.16.0` and `config-v0.15.0`. `statement_cache_capacity = 0` with
  `pooling = "transaction"` is now a config error in the Rust and TypeScript
  loaders. See the [Rust](rust/CHANGELOG.md#0150---2026-12-11) and
  [historical config notes](ts/CHANGELOG.md#0180---2026-12-13).
- **Consumer Upgrade Impact (breaking).** Released in `ts-v0.15.0`. SvelteKit
  owns CSP for its rendered pages under Contract 020. Apps using Underlay's
  nonce hooks must migrate. See the
  [TypeScript migration note](ts/CHANGELOG.md#0150---2026-12-11).

## [0.14.0] - 2026-12-11

### Added

- `effigy rust:test:db` runs the `#[ignore]`d Docker/Postgres tests across the
  DB crates, honouring `-p` and test filters the way `rust:test` does. It adds
  `--lib --tests -- --ignored --test-threads=1`, so libtest's `--ignored` no
  longer compiles the illustrative doctests. `underlay-db`'s non-compiling
  existence and pagination examples are now `text` blocks.

### Changed

- **Consumer Upgrade Impact (additive).** Wire and config contracts start at
  `1.0`. At the 0.14.0 cutover, pin Rust, TypeScript, and the standalone config
  package where used to their respective train tags. Run
  `underlay-workspace-shape --check-contracts` in mixed workspaces, then app
  validation. Keep the previous compatible pins for rollback. See
  [release and compatibility rollout](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

## [0.13.1] - 2026-12-09

### Added

- Additive Postgres transaction APIs let consumers compose job and dead-letter
  transitions, outbox appends, auth-state writes, security-alert inserts,
  reordering, and generated restore and purge operations with app-owned writes.
  Replace inline Underlay SQL with the matching `_in_tx` call on `&mut *tx`.
  For transactional enqueue, call `emit_enqueued` after commit to notify
  in-process sinks. Run your app's Postgres commit and rollback tests when
  adopting these APIs. See [Composing Underlay writes](docs/guides/055-background-jobs.md#composing-underlay-writes-in-your-transaction).

## [0.13.0] - 2026-12-09

### Added

- PostgreSQL transaction pooling configuration and a separate session URL for migrations.

- Config framework ([Contract 031](docs/knowledge/contracts/031-config-and-secrets.md)):
  `underlay-config` gains typed shared sections, `ConfigLoader`, `AppSection`,
  one env override table, fail-closed validators and a redacting `Secret`.
- `config` features on `underlay-db`, `-email`, `-blob`, `-aws`, `-http` and
  `-auth-webauthn` add `from_section` constructors, including
  `CorsConfig::admin_from_section`, `AuthCookieConfig::from_section` (deriving
  refresh-cookie max age from `auth.jwt_refresh_token_lifetime_days`), and
  `EmailManager::from_config`.
- `OAuthTokenCipher::from_key_string` is public so `AUTH_OAUTH_SECRET_KEY` from
  `Loaded` can be wired without env constructors.
- `ConfigLoader::env_override` (Rust) and `loadConfig({ envVarOverrides })`
  (TypeScript) overlay single environment variables on top of the process
  environment in tests.
- `Environment` and `LogFormat` are defined in `underlay-core`;
  `underlay-observability` re-exports them, so existing paths still compile.
- Shared loader fixtures in `ts/config/fixtures/`.
- `uat` is an alias for the Staging behavior tier. `Environment::is_deployed()`
  covers all tiers outside Local, Effigy and Test, including Dev.
  `is_production()` identifies Prod alone.
- The root `@inflatable-cookie/underlay` package exports `./config`
  (`ts/config/index.ts`) for UI apps, and the Bun-only
  `@inflatable-cookie/underlay-config` package shipped under separate tags for UI-free consumers before 0.18.0. Both provide `loadConfig`, `generatePublicConfig`, and
  `resolveServerApiBaseUrl`; the split package also ships the env-authority bin
  without UI dependencies.
- Declarative `config/env.toml` env authority (`underlay-env-authority`):
  cross-checks schema and standard Underlay key classes (shared via
  `ts/config/standard-env-keys.json`), Rust/TS/SvelteKit source reads,
  unused declared keys, Effigy secrets manifests (`infra/secrets.toml` /
  `effigy.toml`), Render blueprints, environment-neutral `config/default.toml`,
  and overlay secrets. Adds `--live --consumer <name>` for names-only process
  env checks, `migrate` to draft `config/env.toml` from legacy `.txt` files,
  `templates/config/env.example.toml`, and Rust parity helpers
  `underlay_config::check_env_keys_declared` / `assert_env_keys_declared`.

### Changed

- The `cors-canonical` consumer security check accepts
  `CorsConfig::admin_from_section` as well as `admin_cors_layer`.
- **Breaking:** `Environment` is non-exhaustive, `uat` now parses as Staging,
  and `ConfigStack` selects its default overlay from `ENVIRONMENT` instead of
  defaulting unconditionally to `dev`. `DEFAULT_ENV_VAR` now names `ENVIRONMENT`;
  the deprecated `with_environment_from_env` method is removed. Config stacks
  retain `ENVIRONMENT_NAME` as a warned fallback until the next minor.
- Upgrade: set `ENVIRONMENT` to the raw overlay name, remove calls to
  `with_environment_from_env`, and add wildcard arms to external `Environment`
  matches. Replace `== Environment::Prod` with `is_deployed()` for behavior
  required in deployed environments, such as HSTS; use `is_production()`
  for production-only behavior. Pin and test each consumer workspace with the
  new release, checking its selected overlay and deployed security settings.
  Roll back by restoring all Underlay pins and the previous environment settings.

- Upgrade notes, adopting `ConfigLoader`:
  - Impact class: `additive`, with `deprecation` of the bridged names below. No
    app changes behaviour until it calls `ConfigLoader`.
  - Affected consumers: `underlay-reference` and one other consumer app.
  - Required actions, when adopting:
    - Move TOML to the Contract 031 schema, make `default.toml` environment
      neutral, delete `app.environment`, and list app tables in `app.namespaces`.
    - Add an overlay for every deployed environment, including `dev`, and set
      `ENVIRONMENT` everywhere, including CI (`test`).
    - Set `HOST` or `server.host` to `0.0.0.0` in containers.
    - Replace `webauthn_rp_origin` and `webauthn_additional_rp_origins` with
      `webauthn_rp_origins`.
    - Declare app variables in `AppSection::env_keys` and remove
      `std::env::var` reads.
  - Validation:
    - Load each deployed overlay with placeholder secrets and read the report.
    - `effigy rust:test`
  - Deprecation/removal date: 0.14.0 removes `ENVIRONMENT_NAME` and
    `<APP>_ENV` fallbacks, `TRUSTED_PROXY_MODE`, `EMAIL_ADAPTER`, `SMTP_TLS`,
    `SES_*`, `PUBLIC_HOST`/`_PORT`/`_SCHEME`, `LOG_LEVEL` and app key aliases, and
    makes a deployed `local.toml` an error.
  - Reference docs:
    - `docs/knowledge/contracts/031-config-and-secrets.md`
    - `docs/guides/192-config-model.md`

### Deprecated

- `loadConfigStack` warns on first use and retains its legacy merging
  behavior during 0.13, with retirement in 0.14. To adopt the strict stack,
  pin the matching config tag and follow the [Bun build and runtime examples](docs/guides/120-configuration.md#recommended-project-layout).
  Validate each app build against its selected overlay and test the SSR API
  target. Roll back by restoring the previous Underlay pins and config.
- Legacy `config/env-manifest.txt` and `config/required-secrets.txt` env
  authority files remain accepted by `underlay-env-authority` with a
  `legacy-manifest-deprecated` warning during 0.13 and will be removed in 0.14.
  Keeping both `config/env.toml` and legacy `.txt` files is an error.

- Upgrade notes, adopting `config/env.toml` env authority:
  - Impact class: `deprecation` for legacy `.txt` manifests (`additive` for
    `config/env.toml`, `--live`, `migrate`, and `assert_env_keys_declared`);
    `scripts/check-env-manifest.sh` and the `.txt` example templates are removed.
  - Affected consumers: `underlay-reference` and one other consumer app.
  - Required actions, when adopting:
    - Run `underlay-env-authority migrate --write .` to draft `config/env.toml`,
      review `consumers`, `required`, `when`, and `[blueprint_services]`, and
      remove `config/env-manifest.txt` and `config/required-secrets.txt`.
    - Replace any `scripts/check-env-manifest.sh` calls with
      `underlay-env-authority --live --consumer <name> .`.
    - Add a one-line Rust unit test calling
      `underlay_config::assert_env_keys_declared("../../config/env.toml", App::env_keys())`.
  - Validation:
    - `underlay-env-authority .`
    - `effigy rust:test`
  - Deprecation/removal date: 0.14.0 removes legacy `.txt` manifest support.
  - Rollback: restore the `.txt` files and remove `config/env.toml`, or pin the
    previous Underlay release.
  - Reference docs:
    - `docs/knowledge/contracts/031-config-and-secrets.md`
    - `docs/knowledge/contracts/120-tooling-testing-and-contract-artifacts.md`
    - `docs/guides/121-consumer-config-rollout-kit.md`

### Removed

- Retired `scripts/check-env-manifest.sh` (replaced by
  `underlay-env-authority --live --consumer <name>`) and replaced
  `templates/config/env-manifest.example.txt` and
  `templates/config/required-secrets.example.txt` with
  `templates/config/env.example.toml`.

## [0.12.1] - 2026-12-08

### Security

- Update `serde_json` to 1.0.157, past RUSTSEC-2026-0649, RUSTSEC-2026-0650
  and RUSTSEC-2026-0659.

### Added

- `underlay-auth-webauthn` accepts an explicit list of additional RP origins.
  This additive API is optional; consumers can pass their other hosts with
  `WebAuthnConfig::with_additional_rp_origins`.

## [0.12.0] - 2026-11-29

### Changed

- **Breaking:** Upgrade consumers to SvelteKit 3, Vite 8, TypeScript 6,
  Svelte >=5.57.1 <6, Poodle >=0.5.0 <0.6 and Nightfire >=0.7.0 <0.8.
  Install Poodle and Nightfire as peers and use the Nightfire Rust v0.7.0 tag.
  Follow the SvelteKit 3 migration guide for app configuration and navigation;
  review the Poodle 0.5 default appearance in each consumer. Rust auth
  consumers must update WebAuthn and base64urlsafedata to 0.6; existing
  password hashes and passkey state remain readable.
- Pin the next Underlay release across each consumer workspace and refresh its
  lockfiles. Run the consumer's checks and visually review its UI. There is no
  deprecation window; roll back all pins to v0.11.3 if needed.

## [0.11.3] - 2026-11-26

### Added

- `underlay-http` exposes `admin_cors_layer_with_headers` for admin APIs that
  need additional allowed request headers. It appends typed headers and keeps
  the shared origin, method, and credential policy. `cors-canonical` accepts
  the helper.
- Impact class is additive. Adoption is optional and has no deprecation window.
- To adopt, pin all Underlay dependencies to this release, refresh the root
  locks, and call the helper with the additional headers your browser sends.
  Run `effigy qa:security` and verify a browser preflight from an allowed origin.
  Roll back by returning all Underlay pins to `v0.11.2`.
  [Admin CORS guide](docs/guides/192-config-model.md#cors-admin-apis)

## [0.11.2] - 2026-11-25

### Changed
- `underlay-consumer-security`: the `row-enrichment-loop` check now reports each
  sequential row loop that awaits inside its body at its own file and line,
  instead of once per file. The unannotated-Rust heuristic is unchanged. The
  `underlay/`, `tests/` and `_tests.rs` exclusions now apply to each file's path
  relative to the consumer root; `v0.11.1` matched them against the path printed
  from the root argument, which excluded every file when an absolute consumer
  root itself contained `/underlay/` or `/tests/`.
- A deliberate ordered loop, per-row external call or isolated per-row
  transaction can keep the check enabled with an exact, rule-scoped
  `// conformance: allow row-enrichment-loop: <reason>` line comment immediately
  above the loop. The marker text is matched case-insensitively on that exact
  rule name, requires a trimmed, non-empty same-line reason, and covers one loop
  only: a second loop header on the same line stays reported. The marker is
  itself a conformance failure when the reason is empty or missing or when it
  does not annotate the next line's detected loop. Accepted sites are reported
  with their path, loop line and reason even when the report also contains
  failures. The literal `conformance: allow` text keeps its existing meaning for
  the other checks (`per-row-reorder` per file, `build-env-read` per line); a
  marker scoped to this rule no longer acts as a generic waiver for either, even
  when its rule name is differently cased or its reason quotes the broad phrase.
  Only the `row-enrichment-loop` marker gets this scoped treatment.
- Impact class: additive checker surface and reporting precision; no public Rust
  or TypeScript API break. `v0.11.1` had no allowance path for this rule, so a
  loop that was reported before stays reported unless its site opts in.
- Affected consumers: `underlay-reference` and two other consumer apps. The
  per-loop marker is opt-in adoption; keeping the current rule disabled or
  skipped is not the intended resolution.
- Required actions:
  - Opt in where a loop is deliberately sequential by adding the reasoned marker
    above that loop. Do not delete broad `conformance: allow` waivers that
    `per-row-reorder` or `build-env-read` still rely on: `v0.11.1` read no
    allowance for this rule, so no existing file-level waiver was hiding a
    row-enrichment-loop finding.
  - On adoption, pin the release containing this change on every Underlay Rust
    and TypeScript declaration in the consumer root and child packages, then
    refresh the root `Cargo.lock` and `bun.lock` together.
- Validation: producer `effigy check:consumer-conformance-fixtures` for both
  entry points and the fixture cases, and `effigy qa:docs` for the guide;
  consumer `effigy qa:security` after the pin and lock refresh.
- Deprecation/removal date: n/a; the existing unannotated behavior is retained.
- Rollback: return all Underlay pins to `v0.11.1`.
- Reference docs:
  [security conformance](docs/guides/030-underlay-integration.md#security-conformance),
  [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

## [0.11.1] - 2026-11-23

### Fixed
- `tools/guardrails`: fixed a module-scope scanner regression introduced in `v0.11.0` where inline object type literals in function return annotations (such as `Promise<{ token: string; fetchFn: typeof fetch } | null>` or `{ credential: string; sessionId: string } | null`) prematurely closed `functionDepth`, causing function bodies to be scanned as module scope. Also treated direct `typeof <identifier>` operands and `typeof localStorage` / `typeof sessionStorage` checks as guarded SSR contexts.

### Changed
- Documentation: recorded the operator ruling retiring a consumer app from the active consumer-app sweep family.

## [0.11.0] - 2026-11-23

### Breaking
- **Breaking (`0.11.0` cuts).** Session lifecycle management moved out of
  `underlay-auth-jwt` into `underlay-auth-session`, retired compatibility
  facades and overdue `g09` aliases were removed across Rust and TypeScript,
  and the zero-consumer `underlay-media-postgres` crate was dropped:
- `underlay-auth-session` / `underlay-auth-jwt`: `SessionManager`,
  `SessionState`, `SessionStore`, and `SessionTokens` were removed from
  `underlay-auth-jwt` (`session.rs` deleted) and replaced by
  `underlay-auth-session` (`SessionService`, `SessionServiceConfig`,
  `SessionRepository`, `AccountProvider`, `AccountState`, `AccountStatus`,
  `SessionRecord`, `SessionFingerprint`, `Tokens`, `RefreshOutcome`).
- Removed Rust crates & features: `underlay-media-postgres` (apps own
  `MediaRepository` and `MediaUsageRepository` implementations directly),
  `underlay-nightfire` (import `nightfire` directly), and `underlay-http`
  feature `embed` / module `underlay_http::embed` (`lookup_audioboom`,
  `lookup_embed_metadata`, `lookup_metadata`, `EmbedMetaRequest`,
  `EmbedMetaResponse`).
- Removed `underlay-email` dev-capture backend (`DevCaptureAdapter`,
  `DevCaptureConfig`, `AdapterType::DevCapture`, `CapturedEmail`,
  `EmailStore`, `InMemoryEmailStore`).
- Removed overdue `g09` aliases: `AuthError::InvalidToken` (use
  `AuthError::TokenInvalid`), `underlay_db::pagination::PaginationParams`
  (use `CursorPaginationParams`), `underlay_http::pagination::PaginationParams`
  (use `PagePaginationParams`), and `SuggestionQuery::hint_order_sql` /
  `SuggestionQuery::hint_array_sql`.
- Removed 14 pass-through `@inflatable-cookie/underlay/nightfire/*` shims
  (`./nightfire`, `./nightfire/block-editor`, `./nightfire/block-ids`,
  `./nightfire/block-registration`, `./nightfire/block-versions`,
  `./nightfire/editor-registry`, `./nightfire/markdown`,
  `./nightfire/media-locator`, `./nightfire/render-registry`,
  `./nightfire/renderer`, `./nightfire/strategies`, `./nightfire/utils`,
  `./nightfire/validation`, `./nightfire/validator-registry`); only
  `./nightfire/editor` and `./nightfire/media` remain exported.
- Removed `./client/soft-delete` (`ts/src/client/soft-delete.ts`); import
  `isRestoreBlockedResult` and restore blocker types from
  `@inflatable-cookie/underlay/client/restore` (or
  `@inflatable-cookie/underlay/client`).
- Removed syllabus-specific formatters `formatRomanRange` and
  `formatOutcomeLabel` from `@inflatable-cookie/underlay/client/format`
  (`toRomanNumerals` remains).
- Bumped Rust MSRV from `1.95` to `1.97.1` across all 35 workspace crates
  (`rust-version.workspace = true`, `rust-toolchain.toml` pinned to `1.100.0`)
  and repinned Nightfire to `v0.6.0` (`nightfire` Rust tag `v0.6.0`,
  `@inflatable-cookie/nightfire` `>=0.6.0 <0.7`).
- Impact class: `breaking`.
- Affected consumers: all Rust and TypeScript consumers adopting `0.11.0`
  (`underlay-reference` and three other consumer apps).
- Required actions:
- Pin the `v0.11.0` tag on every Underlay Rust and TypeScript declaration,
  update Nightfire pins to `v0.6.0` / `>=0.6.0 <0.7`, ensure Rust toolchain
  is `>= 1.97.1`, and regenerate `Cargo.lock` and `bun.lock`.
- Migrate JWT session lifecycle callers from `underlay_auth_jwt::{SessionManager, SessionState, SessionStore, SessionTokens}`
  to `underlay_auth_session::{SessionService, SessionServiceConfig, SessionRepository, AccountProvider, ...}`.
- Replace `underlay-nightfire` with `nightfire` in `Cargo.toml` and replace
  the 14 retired `@inflatable-cookie/underlay/nightfire/*` imports with
  `@inflatable-cookie/nightfire/*`.
- Remove `underlay-media-postgres` and `underlay-http` `embed` feature
  declarations and any `underlay-email` `DevCapture` usage.
- Replace `AuthError::InvalidToken` with `AuthError::TokenInvalid`,
  `underlay_db::pagination::PaginationParams` with `CursorPaginationParams`,
  `underlay_http::pagination::PaginationParams` with `PagePaginationParams`,
  and remove `SuggestionQuery::hint_order_sql` / `hint_array_sql` callers.
- Replace `@inflatable-cookie/underlay/client/soft-delete` with
  `@inflatable-cookie/underlay/client/restore`, and move any
  `formatRomanRange` / `formatOutcomeLabel` callers into app-local helpers.
- Validation:
- Producer: `effigy qa`, `effigy rust:check`, `effigy rust:clippy`,
  `effigy rust:test`.
- Consumer: `effigy validate` (or `cargo check --workspace --all-targets` and
  `svelte-check` / unit tests) after repointing pins and imports.
- Deprecation/removal date: 2026-11-20 (removed in `0.11.0`; no overlapping
  deprecation window).
- Rollback: return all Underlay pins to `v0.10.5`.
- Reference docs:
- [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md)
- [contract 122](docs/knowledge/contracts/122-rust-public-api-inventory.md)
- [contract 030](docs/knowledge/contracts/030-auth-and-session-systems.md)

### Added
- Added `.github/workflows/ci.yml` running `effigy qa`,
  `effigy check:consumer-conformance-fixtures`, and `cargo-deny`, and added an
  MSRV (`1.97.1`) job plus `--all-features` Clippy and `underlay-db` Postgres
  integration coverage to `.github/workflows/rust.yml`.
- Added optional `resolveMedia(id)` hydration hook on `NightfireMediaContext`
  so `MediaEditor` renders titles and thumbnails for reopened saved media
  blocks.
- Added automated Rust ↔ OpenAPI ↔ TypeScript `AuthError::code()` drift tests
  and `effigy fmt:rust:check` release gate.

### Fixed
- Fixed Rust reliability & concurrency hazards across `underlay-ratelimit`
  (`max=0` and bounded eviction), `underlay-http` (`SingleFlight` panic/cancel
  safety and `CoalescedErrorResponse` `ErrorDetail` preservation),
  `underlay-jobs-postgres` (`mark_failure` attempt fencing), `underlay-media`
  (`square_crop_image` crop-before-resize OOM fix), `underlay-migration-core`
  (failed `Verify` stage no longer persists a completed resume checkpoint),
  `underlay-validation-derive` (`#[validate(required)]` on non-`String`
  `Option<T>`), and `underlay-testing` (non-blocking Tokio-tracked `TestDb`
  container teardown).
- Fixed TypeScript/Svelte runtime and UI defects across `useAuth` (logout
  epoch), `pagination-server` (filter-reset fencing), `reorder-session`
  (standalone `$effect.root` teardown), `batch-actions` (re-entrancy and
  mid-flight selection preservation), `validated-form` (`reset()` generation
  fencing), `blob-upload` (caller `allowedTypes` video support), `FormShell`
  (`useEnhanced` listener stability), `EntityList` / `EntityListCard` /
  `EntityRelationField`, `AdminUserMenu`, `AdminDashboardPage`, `AdminNavList`,
  `PasswordRequirements`, `UserForm`, and `MediaEditor`.

### Security
- Hardened `underlay-http-client` (`ExternalHttpClient`) against IP-literal
  and DNS-rebinding SSRF bypasses, disabled env proxies, capped/re-validated
  redirects, and redacted `Debug` output.
- Hardened `underlay-auth*`: fail-closed `RoleHierarchy::can_manage`, CAS
  session rotation & reuse detection in `underlay-auth-session`,
  `MAX_PASSWORD_BYTES` cap, OAuth empty-input/redirect checks, and pervasive
  `Debug` redaction across tokens, keys, and credentials.
- Hardened `underlay-blob` (`LocalAdapter` descriptor-pinned `openat`/`O_NOFOLLOW`
  containment and atomic publication; S3 `x-amz-meta-*` signing and SDK error
  redaction), `underlay-ai-runtime` (`Policy::none()` redirects and response
  caps), and `underlay-db` (`describe_db_error` client-safe sanitization and
  `underlay-query` SQL column identifier validation).
- Hardened TypeScript client & Svelte auth/template boundaries: cross-origin
  401 token-leak guard, `resolveRedirectTo` query/traversal sanitization,
  `ForgotPasswordFlow` transport-failure surfacing without account enumeration,
  and refreshed `Cargo.lock` transitive advisories (including `RUSTSEC-2026-0592`).

## [0.10.5] - 2026-10-15

### Security
- `underlay-auth-jwt` builds `jsonwebtoken` with the `aws_lc_rs` backend
  instead of `rust_crypto`. Underlay signs and verifies Ed25519 only, and the
  RustCrypto backend pulled in `rsa` (RUSTSEC-2023-0071, no fixed release)
  plus unused curve crates. `aws-lc-rs` was already in consumer graphs through
  rustls. Underlay's `deny.toml` drops its `RUSTSEC-2023-0071` ignore and
  allow-lists the `nightfire` git source, so `cargo deny check` passes.
- Impact class: dependency change only; no public Rust or TypeScript API
  change and no token-format change (Ed25519 signatures are deterministic, so
  existing tokens keep verifying).
- Affected consumers: all Rust consumers of `underlay-auth-jwt`.
- Required actions:
- Pin the new tag on every Underlay declaration and regenerate `Cargo.lock`
  and `bun.lock`; `rsa` leaves the lockfile.
- Remove any `RUSTSEC-2023-0071` ignore from the consumer's `deny.toml`.
- Validation: `cargo deny check advisories` in the consumer; its JWT login and
  refresh tests.
- Deprecation/removal date: n/a.
- Rollback: return all Underlay pins to the previous tag.
- Reference docs:
  [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

## [0.10.4] - 2026-10-15

### Changed
- `underlay_config::discover_config_dir` now also finds the nearest
  `config/default.toml` in an ancestor of the working directory, stopping at
  the checkout root (`.git`). Monorepo apps run from `apps/<api>` previously
  missed the repo-root `config/` and silently fell back to code defaults.
- Impact class: behavior fix; no public Rust or TypeScript API change. Apps
  that previously fell back to code defaults now load their repository config
  stack (`default.toml`, the environment overlay and `local.toml`).
- Affected consumers: monorepo consumers that call
  `discover_config_dir(None)` from a nested app directory, including Underlay
  Reference and one other consumer app. Apps with `./config` or `../config`, or a config
  directory environment variable, are unchanged.
- Required actions:
- Pin the new tag on every Underlay Rust and TypeScript declaration and
  regenerate `Cargo.lock` and `bun.lock`.
- Check that the repository config overlays now applied hold the intended
  development values; the startup warning about falling back to code defaults
  should disappear.
- Validation: `effigy rust:test underlay-config`; in a consumer, start the API
  from its app directory and confirm the effective configuration log reflects
  the repository config.
- Deprecation/removal date: n/a.
- Rollback: return all Underlay pins to `v0.10.3`.
- Reference docs:
  [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

## [0.10.3] - 2026-10-08

### Added
- Package the generic consumer security checker as the `underlay-consumer-security`
  Bun binary. The existing checkout script remains as a wrapper; released
  consumers can invoke the packaged checker without an Underlay sibling
  checkout. This is static conformance evidence, not proof of complete security.

### Changed
- Impact class: additive checker surface and accuracy fixes; no public Rust or
  TypeScript API break. Existing unsafe inputs may newly fail conformance.
- Affected consumers: Underlay Reference for packaged-checker adoption;
  consumers using the checkout script receive the more precise findings when
  they update that checkout.
- Required actions:
- When adopting `v0.10.3`, pin that same released tag on every Underlay Rust
  and TypeScript declaration in the consumer root and child packages, then
  regenerate the root `Cargo.lock` and `bun.lock`.
- After the tag exists, add the packaged invocation to Reference's
  `qa:security` task and deliberately include that task in `qa:conformance`.
  Do not mask missing coverage with broad skips or a sibling-checkout
  fallback. See the
  [security conformance invocation guide](docs/guides/030-underlay-integration.md#security-conformance).
- Validation:
- Producer: `effigy check:consumer-conformance-fixtures` for packaged and
  checkout entry-point behavior, query findings, and skip-only exit status.
- Consumer: `effigy qa:security` and `effigy qa:conformance` after Reference
  adopts the packaged task and pins the release.
- Deprecation/removal date: n/a; the checkout wrapper remains available for
  co-development.
- Rollback: retain or return all Underlay pins to `v0.10.2`.
- Reference docs:
  [Underlay integration guide](docs/guides/030-underlay-integration.md#security-conformance),
  [contract 023](docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

### Fixed
- Make consumer conformance findings more precise: bounded list/search reads,
  including generic SQLx calls, are assessed at their query call sites, and
  documented development-only OpenAPI mounts are recognized at their gates.
  Unsafe inputs missed by earlier checks may now be rejected. Skip-only runs
  exit 2 and report that coverage was not assessed.
- Document the standalone Nightfire TypeScript dependency as the released npm
  version in contract `023`, replacing the `git+ssh` annotated-tag form that
  Bun cannot resolve during lock regeneration. Consumer action: pin
  `@inflatable-cookie/nightfire` to the released npm version. Validation:
  `effigy qa:docs`; rollback: none, this is a documentation correction.

## [0.10.2] - 2026-09-27

### Changed
- Declare every runtime dependency as a semver range, with no exact pins:
  `@inflatable-cookie/poodle-svelte` `>=0.4.4 <0.5` and
  `@inflatable-cookie/nightfire` `>=0.4.1 <0.5`. Both stay regular
  `dependencies`, not peers, so consumers install nothing new. A consumer
  whose own Poodle pin is inside `>=0.4.4 <0.5`, or whose own Nightfire pin is
  inside `>=0.4.1 <0.5`, now resolves one copy of each instead of carrying a
  duplicate next to Underlay's; a consumer pinned below either floor (for
  example Nightfire `0.4.0`) still carries two. The Rust `nightfire` crate
  moves to git tag `v0.4.1`; the other runtime dependencies (`esm-env`,
  `isomorphic-dompurify`, `marked`, `smol-toml`) were already ranges. Nightfire
  `0.4.0` made Poodle an optional peer of its editor entry points and added
  Poodle-free renderers; `0.4.1` only widened that peer to a range. Underlay
  installs Poodle itself, so Nightfire's break does not reach Underlay
  consumers. Historical Underlay Nightfire facades stay in place. See
  `docs/knowledge/contracts/023-release-and-compatibility-rollout.md`.
- Impact class: additive. Consumer action: take the next Underlay tag and
  regenerate root locks. Validation: producer `effigy qa`; lock check that
  `bun.lock` resolves one `poodle-svelte` `0.4.4` and one Nightfire `0.4.1`,
  that `Cargo.lock` has `nightfire` at `v0.4.1` only, and a consumer-style
  check that a root pin of `poodle-svelte` `0.4.4` dedupes to one copy with
  Underlay installed. Rollback: retain `v0.10.1`.

## [0.10.1] - 2026-09-27

### Changed
- Consume Nightfire `0.3.1`: npm `@inflatable-cookie/nightfire` at exactly
  `0.3.1`, and the Rust `nightfire` crate from git tag `v0.3.1`. `0.3.1` is a
  non-breaking patch over `0.3.0`; its published `table` payload document no
  longer requires `section` on a row, so it accepts the payloads the editor
  produces. Dependencies and the Svelte peer are unchanged. The install still
  resolves one `@inflatable-cookie/poodle-svelte` `0.4.4` copy. Historical
  Underlay Nightfire facades stay in place.
- Impact class: additive. Consumer action: take the next Underlay tag and
  regenerate root locks. Validation: producer `effigy qa`; lock check that
  `bun.lock` has Nightfire `0.3.1` and one `poodle-svelte` `0.4.4`, and
  `Cargo.lock` has `nightfire` at `v0.3.1` only. Rollback: retain `v0.10.0`.

## [0.10.0] - 2026-09-27

### Changed
- Refreshed every dependency to its newest compatible release, including
  `@inflatable-cookie/poodle-svelte` `0.4.2` -> `0.4.4` (exact; `0.4.3` was
  never published) and `marked` `^17` -> `^18.0.9` to meet Poodle's peer.
  91 npm and 139 Rust packages moved within their ranges; majors held back
  (`vitest` 5, `typescript` 7, `isomorphic-dompurify` 4, `utoipa` 6,
  `tower-http` 0.7, `base64` 0.23). MSRV stays 1.95.
- Impact class: additive. Consumer action: take the next Underlay tag,
  regenerate root locks, and install `marked` `^18.0.9` if the consumer
  satisfies Poodle's peer itself. Validation: producer `effigy qa`,
  `cargo deny check advisories`. Rollback: retain `v0.9.12`.
- Raised the `svelte` peer from `^5.0.0` to `>=5.56.8 <6` so it matches
  Poodle 0.4.4. Consumers on Svelte below 5.56.8 get a peer conflict. This
  is breaking and ships in the next minor release.
- Impact class: breaking. Consumer action: install `svelte` `>=5.56.8 <6`
  before pinning the next Underlay minor tag, then regenerate the root lock.
  The `@sveltejs/kit` peer is unchanged. Validation: producer `effigy qa`;
  consumer Svelte check after the bump. Rollback: retain `v0.9.12` until
  ready to move. See
  `docs/knowledge/contracts/023-release-and-compatibility-rollout.md`.
- Consume Nightfire `0.3.0`: npm `@inflatable-cookie/nightfire` at exactly
  `0.3.0`, and the Rust `nightfire` crate from git tag `v0.3.0`. Nightfire's
  only consumer-visible break is the Svelte peer `>=5.56.8 <6`, which
  Underlay already declares. The install resolves one
  `@inflatable-cookie/poodle-svelte` `0.4.4` copy. Historical Underlay
  Nightfire facades stay in place.
- Impact class: additive. Consumer action: take the next Underlay tag and
  regenerate root locks. Validation: producer `effigy qa`; lock check that
  `bun.lock` has one `poodle-svelte` `0.4.4` and Nightfire `0.3.0`, and
  `Cargo.lock` has `nightfire` at `v0.3.0` only. Rollback: retain `v0.9.12`.

## [0.9.12] - 2026-09-19

### Fixed
- `Cargo.lock` for `v0.9.11` rewrote the third-party `rsa` crate from `0.9.10`
  to `0.9.11`, which does not exist on crates.io (`jsonwebtoken` needs
  `rsa ^0.9.6`). Clippy on GitHub Actions failed to select a version.
  `v0.9.12` restores `rsa = 0.9.10` and is the pin consumers should use.
  Do not pin `v0.9.11`.
- Impact class: additive patch (lockfile correction). Consumer action: pin
  `v0.9.12`, not `v0.9.11`. Rollback: `v0.9.10`.

## [0.9.11] - 2026-09-19

### Changed
- Consume standalone Nightfire `v0.2.0` for generic internals. Historical
  `@inflatable-cookie/underlay/nightfire/*` subpaths re-export the matching
  Nightfire package except `./nightfire/media`, which stays Underlay-owned
  (Nightfire removed `./media`). Rust `underlay-nightfire` is a name facade
  over crate `nightfire`. Existing consumer import paths do not change.
- Impact class: additive patch. Consumer action: move the Underlay git tag to
  `v0.9.11` and regenerate root locks. New code should import `nightfire` /
  `@inflatable-cookie/nightfire/*` directly. Validation: `effigy rust:check`,
  Nightfire-featured `underlay-media` / `underlay-validation` tests (g12.005).
  Rollback: retain `v0.9.10`.

## [0.9.10] - 2026-09-14

### Changed
- Updated the Underlay JavaScript integration to consume the published Poodle
  `0.4.2` patch, which repairs the published Svelte Tabs cross-window bridge
  regression without an API change. Existing Underlay Poodle callers remain
  source-compatible: the four `Tabs` callers (`LoginMethodTabs.svelte`,
  `TwoFactorStep.svelte`, `EntityDetailPage.svelte`, and
  `MediaPickerWorkflow.svelte`) pass the Svelte component suite unchanged, and
  no Underlay caller passes `crossWindowSourceBridge`.
- Impact class: additive patch correction. Consumer action: move the Underlay
  dependency tag to `v0.9.10` in the consumer root and regenerate the root
  locks; consumers do not change their own Poodle pins. Validation: full
  `effigy qa` at the producer root (see
  `docs/roadmaps/g13/002-poodle-0-4-2-producer-release.md`). Rollback: retain
  or return to the proven `v0.9.9` tag.

## [0.9.9] - 2026-09-14

### Changed
- Updated the Underlay JavaScript integration to consume the published Poodle
  `0.4.1` patch. Existing Underlay Poodle callers remain source-compatible;
  Markdown previews continue through Underlay's sanitizing helper.

## [0.9.8] - 2026-09-05

### Changed
- Updated the Underlay JavaScript integration to consume Poodle `0.3.0`,
  including the markdown-family imports moved to the Poodle `/markdown`
  subpath.

## [0.9.7] - 2026-09-02

### Added
- `underlay-blob`: additive owned verified promotion recovery.
  `OwnershipToken`, `OwnedDestinationAuthority`, and
  `OwnedPublicationFacts` plus fail-closed
  `BlobAdapter::put_bytes_create_only_owned`,
  `BlobAdapterPromotionExt::promote_verified_owned`, and
  `BlobAdapterPromotionExt::recover_owned_publication`. Exclusive create
  stores only a one-way token verifier plus server-derived SHA-256, size,
  and MIME as reserved metadata in the same backend commit as the bytes
  (S3: one conditional PutObject; local: xattrs on the unpublished temp
  inode before `linkat`). The v0.9.7 reserved-metadata verifier is SHA-256
  over a domain-separated, length-prefixed encoding of provider, bucket,
  key, and token, so copied metadata cannot recover under a new
  destination. Recovery uses durable token, destination authority, and
  `head` only — never staging — and every unproven incumbent stays
  `BlobError::DestinationExists`. Oversized local reserved xattrs are
  unproven facts, not `head`/`exists` I/O errors. Existing v0.9.6 methods
  and third-party adapters remain source-compatible. See
  `docs/knowledge/contracts/040-storage-blob-and-media-systems.md`.

## [0.9.6] - 2026-09-02

### Added
- `underlay-blob`: additive, fail-closed-by-default `BlobAdapter::get_bytes_bounded`
  and `BlobAdapter::put_bytes_create_only`, plus
  `BlobAdapterPromotionExt::promote_verified`, for immutable verified
  staging-to-published blob promotion. Captures a staging object once under a
  size bound, validates size/MIME/magic bytes, derives a server-side SHA-256,
  and publishes to a distinct destination key through exclusive create;
  staging is preserved and no client-supplied digest enters the path.
  Built-in S3 (one conditional `PutObject`) and local (descriptor-relative,
  no-follow bounded capture plus temp-file/`linkat` exclusive publication)
  adapters implement both new primitives;
  other `BlobAdapter` implementations keep compiling and refuse via
  `BlobError::Unsupported` until they do. Existing mutable upload/read/
  finalise APIs, including `finalise_upload_verified`, are unchanged and do
  not establish immutable publication. See
  `docs/knowledge/contracts/040-storage-blob-and-media-systems.md`.

## [0.9.5] - 2026-08-27

### Added
- Distributable `underlay-workspace-shape` and `underlay-env-authority`
  conformance tools now validate consumer workspace topology, package edges,
  environment reads, manifests, required-secret declarations, and deployed
  fail-closed policy.

### Changed
- Consumer guidance now treats one repository-root workspace with a private
  root `package.json`, `apps/*`, `packages/*`, one root lockfile, and released
  Underlay dependencies as the supported application shape.
- Bootstrap, runtime assembly, router topology, access policy, database
  migration, and testing contracts now carry explicit fleet-ready authority
  and review gates.

### Fixed
- Request-context rejections now use the canonical error envelope, page-list
  OpenAPI fields match their wire casing, and HTTP-client constructor fallback
  remains bounded to the supported compatibility path.
- Shared test-server and HTTP-client mock behavior now match the hosted Rust
  and component-test gates used by consumers.

## [0.9.4] - 2026-08-25

### Fixed
- Release gates now mirror hosted Clippy, including all targets, and the JWT
  test suite no longer carries imports rejected by that lane.

## [0.9.3] - 2026-08-25

### Fixed
- Release guidance now routes Underlay tags through a real consumer smoke and
  rejects Effigy's binary-only `release verify-install` closer.
- Release preparation now keeps Cargo and root package versions synchronized,
  and health plus release gates reject drift before another tag can be cut.

## [0.9.2] - 2026-08-25

### Fixed
- Registry-backed installs now resolve `@inflatable-cookie/poodle-svelte` at
  exact version `0.2.2`. The stale `^0.1.0` range and local sibling overrides
  are gone, so consumers can adopt Poodle `0.2.2` without a local Poodle
  checkout.

## [0.9.1] - 2026-08-21

### Changed
- Nightfire block/type adaptation moved into
  `ts/src/nightfire/editor/poodle-block-editor.ts` and typed against Poodle's
  exported `BlockTypeDefinition` and `BlockTypeGroup` rather than hand-copied
  structural mirrors. The unused type-picker mode calculation is dropped.
  The bridge package imported nothing - it was pure shape translation living in
  the wrong repository, and it was marked `publicIntent: false`, so depending on
  it made Underlay itself unpublishable and unusable as a Git dependency.

### Removed
- The `@inflatable-cookie/poodle-bridge-underlay` dependency. Nightfire's block
  editor now consumes Poodle's `BlockEditor` API directly.

## [0.9.0] - 2026-08-21

### Added
- Nightfire v2 envelope, with unversioned `snake_case` block type names.
- `entity-list-state` pattern and user tabs templates.
- `admin_cors_layer_from_env`, removing the last consumer-side CORS origin
  clones, plus a `cors-canonical` conformance check that keeps them out.
- `Environment::resolve_name` for raw overlay-name resolution.
- A build-env-read conformance guard.
- A production warning for empty CORS origins and a deprecation signal for
  legacy environment variables.

### Changed
- **Breaking.** JavaScript packages adopt the `@inflatable-cookie/underlay`
  scope; Poodle packages adopt `@inflatable-cookie/poodle-*`.
- Dependency majors across both stacks: Vite 8 with
  `@sveltejs/vite-plugin-svelte` 7, Zod 4, `lucide-svelte` 1.0, jsdom 30,
  SQLx 0.9, and the Rust auth-crypto wave alongside Tera, Toml and Validator.
- `ConfigStack::with_environment_from_env` is deprecated.

### Fixed
- `NightfireFieldBlockShell` no longer wipes edits made by the inner
  `NightfireBlockEditor`. Non-markdown blocks keep their payload in `data`,
  which the shell's normalised snapshot omits, so forwarding every snapshot
  discarded option and body edits as they were made.

## [0.8.0] - 2026-07-18

### Added
- First tagged release. Changelog tracking starts with this file; see the Git
  history for detail before this point.

[Unreleased]: https://github.com/inflatable-cookie/underlay/compare/v0.9.12...HEAD
[0.9.12]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.12
[0.9.11]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.11
[0.9.10]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.10
[0.9.9]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.9
[0.9.8]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.8
[0.9.7]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.7
[0.9.6]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.6
[0.9.5]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.5
[0.9.4]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.4
[0.9.3]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.3
[0.9.2]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.2
[0.9.1]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.1
[0.9.0]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.9.0
[0.8.0]: https://github.com/inflatable-cookie/underlay/releases/tag/v0.8.0
