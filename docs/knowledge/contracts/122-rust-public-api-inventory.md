# 122 - Rust Public API Inventory

Status: active
Owner: repo maintainers
Depends on: `001`, `020`, `021`, `023`, `025`, `030`, `040`, `060`, `070`, `120`

## Purpose

This contract is the first Rust platform-contract inventory for `g06`.

It classifies the public Rust crate surface so future work can move Underlay
toward typed safe extension points without guessing which APIs are stable,
adapter-owned, internal, or migration targets.

## Classification

- `stable`: app-facing contract surface that should stay source-compatible
  unless a roadmap marks a breaking change.
- `adapter`: public because apps need a concrete backend or provider seam.
- `internal`: currently public or feature-public, but not intended as a broad
  app contract.
- `candidate-type`: safe to keep conceptually, but raw strings or loose values
  should move behind typed constructors.
- `candidate-remove`: public residue that needs caller proof before retention.

## Consumer Boundary

The proof family for this inventory is:

- `underlay-reference`
- `acowtancy`

Consumer-affecting changes must follow `023` and classify impact as
`additive`, `deprecation`, or `breaking`.

## Primary Crate Inventory

| Crate | Public surface | Classification | Migration note |
| --- | --- | --- | --- |
| `underlay-core` | `Uuid`, `RawUuid`, `IdGenerator`, `SystemIdGenerator`, `SingleResponse`, `ListResponse`, `ErrorEnvelope`, `ErrorBody`, `AppError`, `AppResult`, `Environment`, `LogFormat`, `contracts`, `AwsConfigSource`, and the modules below | stable | Foundation primitives and compatibility declarations. Do not widen with app-local domain behavior. `Environment` and `LogFormat` live here and are re-exported by `underlay-observability` and `underlay-config`; keep every path working. |
| `underlay-db` | pool config, migration helpers, schema helpers, SQL-dir runner, pagination, typed existence checks, identifier helpers, root `field_mapping!` re-export, and feature-gated `audit`, `soft_delete`, and `security_alerts` modules | stable + candidate-type | Identifier helpers are the first safety seam. `TypedExistsCheck` and typed value helpers are the retained existence-check surface; raw `ExistsCheck` and raw value helpers were removed in `g06.033`. Existence checks are neutral by default; callers use `TypedExistsCheck::active_only()` when a table follows Underlay's `deleted_at` soft-delete convention. `DbConfig` supports application pooling and a session migration URL; `create_migration_pool` supplies migration and listener pools. `DbConfig` fields are private and `Debug` redacts the database URL as of `g06.204`; consumers must use `new`, builders, and accessors. `SqlDirOptions` fields are private as of `g06.216`; callers must use defaults, builders, and accessors. Pagination is stable app-facing module surface and is split into private modules as of `g06.058`; consumers import `underlay_db::pagination::*` directly, so future changes must preserve the `pagination` front door, exported item names, cursor encoding, response shapes, and SQL helper behavior. Audit (`audit` feature), soft delete (`soft-delete` feature), and security alerts (`security-alerts` feature) live under `underlay_db::audit`, `underlay_db::soft_delete`, and `underlay_db::security_alerts`; typed table config is the only public dynamic table path and `SecurityAlertConfig` fields remain private (`g06.206`). |
| `underlay-http` | response helpers, `ApiError`, query parsing, pagination, CORS, context, caching, cookie helpers, feature-gated error logging / OpenAPI helpers | stable + candidate-type | Query parsing is stable app-facing surface used through both `underlay_http::query::*` and crate-root re-exports; it is split into private modules as of `g06.060`, and future changes must preserve sort/filter parsing semantics, `WhereBuilder`, `FieldMapping`, and the exported `field_mapping!` macro path. Cookie config and helpers are stable app-facing auth/CSRF surface used through both `underlay_http::*` and `underlay_http::cookies::*`; they are split into private modules as of `g06.062`, and future changes must preserve typed cookie values, header helper names, validation behavior, checked builders, typed setters, and read-only accessors. Raw string setters and public config fields were retired in `g06.172` and `g06.176`. CORS and HTTP server config expose checked transition paths as of `g06.194`: external CORS origins should use `try_with_origins`, parsed origins should use `with_origin_values`, and env-facing server config should use `try_from_env`. Known consumers moved their CORS layer conversion paths off direct `underlay_http::CorsConfig` field construction in `g06.195`; `CorsConfig` fields are private as of `g06.196`, so new apps must use builders and accessors. `HttpServerConfig` fields are private as of `g06.197`, so new apps must use constructors and accessors. Error logging is stable feature-gated operational surface used by consumers through crate-root exports and `error_logging_middleware`; it is split into private modules as of `g06.064`, and future changes must preserve the `error-logging` feature gate, row/filter shapes, middleware behavior, SQL helper names, and `ERROR_CONTEXT_HEADER`. `ErrorLoggingConfig` fields are private as of `g06.214`; consumers must use constructors, builders, and accessors. Feature-gated operational modules remain app-facing only when enabled. |
| `underlay-auth` | `AuthProvider`, principals, roles, repository traits, auth domain rows, optional extractors and hashing | stable | Shared auth boundaries. Consumers implement the user, credential, session and audit repositories for their own schemas. |
| `underlay_auth::state_postgres` | `AuthStateStore`, `AuthStateError` | adapter | Short-lived Postgres workflow state, with the table validated and quoted via `QualifiedTableName`. |
| `underlay_auth::session` | `SessionService`, `SessionServiceConfig`, `SessionRepository`, `SessionRecord`, `SessionFingerprint`, `Tokens`, `RefreshOutcome` | stable | Canonical session lifecycle and atomic refresh rotation with family reuse revocation. |
| `underlay_auth::jwt` | `JwtService`, claims, config, key pair, token fingerprint | stable | Token issuance and verification. `JwtConfig` uses constructors, builders and accessors. `JwtBehaviorDefaults` is the non-secret typed app config. |
| `underlay_storage::blob` | `BlobAdapter`, `BlobAdapterObjectKeyExt`, `BlobAdapterPromotionExt`, `VerifiedPromotionResult`, `OwnershipToken`, `OwnedDestinationAuthority`, `OwnedPublicationFacts`, `NoopAdapter`, upload/download/object types, `BlobObjectKey`, `BlobUploadConfig`, S3 adapter, local adapter | stable + adapter + retained-compatibility | Adapter trait and S3 adapter are stable. `LocalAdapter` is a narrow utility seam. `BlobUploadConfig` owns upload-size policy only; thumbnail/rendition policy belongs in `underlay_storage::media::renditions::RenditionConfig`. `UploadRequest` and `DownloadRequest` carry `BlobObjectKey` directly as of `g06.191`; callers parse external strings explicitly or use `from_object_key`. Typed adapter extension methods accept `BlobObjectKey`. Core adapter trait methods intentionally keep raw `&str` as the retained compatibility boundary for adapter internals, database-loaded object keys used in media display paths, metadata DTOs, tests, and migration/replay tooling; `g06.193` closes this item as retained rather than a remaining candidate-type gap. Storage config fields are private as of `g06.209`; consumers must use constructors, builders, and accessors. `g11.001` adds additive, fail-closed-by-default `BlobAdapter::get_bytes_bounded`/`put_bytes_create_only` (raw `&str`, matching the existing core-method boundary) plus `BlobAdapterPromotionExt::promote_verified` (typed `BlobObjectKey` staging/destination, matching the typed-extension convention) for immutable verified staging-to-published promotion; built-in S3 and local adapters implement both new primitives, other adapters refuse via `BlobError::Unsupported` until they do. Card 003 adds additive `OwnershipToken` (redacted Debug, never Displayed; minimum 32 bytes, fresh token per publication as operational hygiene), `OwnedDestinationAuthority`, `OwnedPublicationFacts`, fail-closed `BlobAdapter::put_bytes_create_only_owned`, `BlobAdapterPromotionExt::promote_verified_owned`, and `recover_owned_publication`. The v0.9.7 reserved-metadata verifier binds provider, bucket/namespace, and key with the token via length-prefixed SHA-256; existing v0.9.6 methods are unchanged, and oversized local reserved xattrs do not turn `head`/`exists` into I/O errors. |
| `underlay_storage::media` | module-root media domain IDs/entities/inputs, `MediaRepository`, `MediaRepositoryExt`, `MediaUsageRepository`, `MediaError`, `MediaResult`, re-exported `BlobObjectKey`; module-owned `storage`, `sync`, `nightfire`, and `renditions` helper surfaces | stable + candidate-type | Domain and repository traits are stable at the module root. `MediaRepository` owns lifecycle operations; `MediaUsageRepository` owns retained simple `MediaUsage` tracking; generalized usage-edge sync remains in `underlay_storage::media::sync::MediaUsageSyncRepository`. Stored object-key fields now use `BlobObjectKey`. Helper families are module-owned as of `g06.020`. Storage file-key helpers expose validated `BlobObjectKey` generation; public string-returning file-key helpers were retired in `g06.190`, while prefix helpers still return strings for list/delete prefix operations. `StorageKeyConfig` fields are private and fallible builders validate prefix/component values as of `g06.192`. Rendition generation returns typed result keys and validates raw-string wrapper inputs. `ThumbnailConfig` and `RenditionConfig` fields are private as of `g06.212`; consumers must use constructors, builders, and accessors. `domain.rs` is split into private internal modules as of `g06.053`; `renditions.rs` is split into private config/result/key/processing/service modules as of `g06.054`. Preserve module-root exports, `renditions::*` exports, and serialized type shapes for future changes. |
| `underlay-media-postgres` | *(retired in `0.11.0`)* | removed | Had zero consumers across the fleet; apps implement media persistence directly against `underlay_storage::media` traits. |
| `underlay-devtools` | migration/reset helpers, sync migrations, seed bundles, migration bundles, migration reports | adapter + candidate-type | Tooling only. Migration-bundle public exports are crate-root option/report types, `MigrationBundleRef`, `MigrationBundleError`, and build/publish/pull/run entry points. `MigrationBundleRef` requires digest-pinned SHA-256 refs for replay, and `BundleRunOptions` carries that typed ref directly as of `g06.189`. Local-store path handling is centralized behind an internal tooling boundary, local/remote publish and pull behavior is part of the tooling contract, and media-shard object keys are validated through the shared media/blob key rules. `migration_bundle.rs` is split into private model/package/build/output/run modules as of `g06.068`; future changes must preserve crate-root exports, package JSON shape, digest validation, local/remote publish and pull behavior, and seed-bundle private reuse. Devtools option fields are private as of `g07.025`; callers use constructors, builders, and accessors. Publish/pull option constructors still accept raw CLI/serialization values at the edge because tag refs remain valid there. No app runtime crate should depend on devtools behavior. |
| `underlay-jobs` | job types, handler/store traits, runner/registry, event hub, dead-letter store, scheduler config | stable | Core app-facing job contract. Concrete backend storage and notifications are opt-in through `postgres`. Consumer imports are crate-root oriented in the current proof family. `types.rs` is split into private internal modules as of `g06.056`; preserve `underlay_jobs::types::*`, crate-root exports, handler/store trait signatures, and serialized job/dead-letter/scheduled-task shapes for future changes. `JobConfig` fields are private as of `g06.217`; consumers must use presets, builders, and accessors. `JobRunnerConfig` fields are private as of `g06.207`; consumers must use builders and accessors. `SchedulerConfig` fields are private as of `g06.208`; consumers must use builders and accessors. |
| `underlay_jobs::postgres` | `JobRepository`, `RepoError`, `PgDeadLetterRepository`, `ScheduledTaskRepository`, `PgJobNotifier`, `Scheduler`, `PostgresJobRunnerExt`, `outbox`, `tasks`, job SQL constants | adapter | Concrete Postgres job adapter extracted in `g06.024`. Apps enable `postgres` for SQLx repositories, LISTEN/NOTIFY, outbox processing, scheduled task runtime, maintenance tasks, and migration SQL. Consumer imports are crate-root oriented in the current proof family. The repository is split into private operation modules as of `g06.072`; future changes must preserve `JobRepository`, `RepoError`, direct repository method names, `JobStore` behavior, dead-letter insertion behavior, SQL semantics, and module-root exports. `OutboxConfig` fields are private as of `g06.205`; consumers must use builders and accessors. |
| `underlay_jobs::events` | `DomainEvent`, `NewDomainEvent`, `DomainEventWriter`, `DOMAIN_EVENTS_SQL` | stable | Shared event types, schema and app-owned append seam. Enable `events` for this contract or `postgres` for the outbox runtime. |
| `underlay-migration-core` | migration pipeline model, plugin traits, run store, manifest, OCI layout, governance, audit, drift, integrity, recovery, verification rules | stable + adapter + candidate-type | Large public model is intentionally library-facing. Consumer imports should remain crate-root stable. `pipeline.rs` became a small module front door in `g06.051`; orchestration, resume, checkpoint, decision-support, and failure-classification helpers are now internal submodules while root exports stay stable. `MigrationOrchestrator` is the stable public orchestrator type; its stage helpers are split into private modules as of `g06.066`, and future changes must preserve `new`, `stage_order`, `run`, stage execution behavior, and persisted stage/report shapes. Verification rules are stable crate-root model surface and are split into private model/evaluator/benchmark/constructor modules as of `g06.070`; future changes must preserve rule/result type names, serialized rule shapes, standard-rule constructor names, evaluator behavior, benchmark behavior, and `PipelinePolicy` verification-rule accessors. `PipelinePolicy`, `AiThresholdPolicy`, and `IntegrityPolicy` fields are private as of `g07.024`; consumers must use defaults, builders, and accessors. `OciBundleConfig` fields are private as of `g07.026`; callers must use constructors and accessors. Governance and manifest policy structs remain public serialized document records validated by Underlay evaluators. OCI/bundle references now align with typed devtools bundle refs. |

## Secondary Crates

These crates remain part of the Rust surface, but they are not the first
`g06` migration gate:

| Crate family | Classification | Note |
| --- | --- | --- |
| `underlay_auth::{password, email_totp, oauth, totp, webauthn}` | stable + adapter | Provider-specific credential flows. Keep app-facing shared traits in `underlay-auth`. `underlay_auth::password::PasswordConfig` fields are private as of `g06.200`; consumers must use defaults, builders, and accessors. `underlay_auth::email_totp::EmailTotpConfig` fields are private as of `g06.201`; consumers must use builders and accessors. `underlay_auth::oauth::GoogleOAuthConfig` fields are private as of `g06.202`; consumers must use constructors, builders, and accessors, and app-service verified-email policy changes use `with_require_verified_email`. `underlay_auth::oauth::OAuthTokenCipher::from_key_string` builds the cipher from a loaded key string without reading process env. `underlay_auth::totp::TotpConfig` and `underlay_auth::webauthn::WebAuthnConfig` fields are private as of `g06.210`; consumers must use constructors, builders, and accessors. WebAuthn additional origins use `with_additional_rp_origins` and `additional_rp_origins`. |
| `underlay_auth::ratelimit` | `RateLimitBackend`, configuration and concrete backends | stable + adapter | Construct `RateLimitConfig` with its constructors and accessors. Enable the Postgres adapter separately. |
| `underlay-email`, `underlay-observability`, `underlay-metrics` | stable + adapter | Covered by `060`, `020`, and operational contracts. Review only when affected by a gate. Email manager, SMTP, and SES config fields are private as of `g06.213`; consumers must use constructors, builders, and accessors, and `EmailManager::from_config` builds a manager from `EmailManagerConfig`. Observability retains request IDs, request tracing and trace context. `Environment` is non-exhaustive; Staging is the pre-production tier (`uat` is an alias), with `is_deployed` and `is_production` predicates. |
| `underlay-validation-derive`, `underlay-testing` | stable | Support-layer contracts. Core re-exports `Validate` with `derive`. |
| `underlay-config` | stable | Canonical config framework ([Contract 031](031-config-and-secrets.md)): `ConfigLoader` (including `env_source` and `env_override`), `Loaded`, `AppSection`, `Context`, `Service`, `EnvKey`, `EnvKeyKind`, `Report`, `ConfigReport`, `ConfigIssue`, `Secret`, `SharedConfig` and its `*Section` types and enums, `SectionError`, `UndeclaredEnvKey`, plus `check_env_keys_declared`, `assert_env_keys_declared`, and `EnvAuthorityParityError` for `config/env.toml` parity tests. `ConfigStack`, discovery and merge helpers remain the low-level merger; it selects overlays from `ENVIRONMENT`, with `ENVIRONMENT_NAME` a deprecated fallback until the next minor. Section types are decoded data: public fields, `#[non_exhaustive]`, built from `Default`. Secrets never implement `Display` or `Serialize`. The crate must not depend on SQLx, Tokio or AWS. The schema, override names, validator outcomes and `ts/config/fixtures/` are contract behavior. The `config` features of `underlay-db`, `-email`, `-storage`, `-http` (`CorsConfig::from_section`, `CorsConfig::admin_from_section`, `AuthCookieConfig::from_section`) and `-auth-webauthn` add `from_section` constructors. |
| `underlay-ai-runtime` | stable | Covered by `080`. `RetryConfig`, `CircuitBreakerConfig`, and `RouteChainConfig` fields are private as of `g06.211`; consumers must use defaults, builders, and accessors. |
| `underlay-nightfire` | *(retired in `0.11.0`)* | removed | Thin re-export facade retired; consumers import `nightfire` directly. |

## Consolidation into Underlay Core

This is a breaking Rust train change. Replace the old Cargo dependencies with
`underlay-core` and enable the features for the imported paths. The
[machine-readable map](../../../rust/consolidation-map.toml) supplies the
crate, module, macro and feature rewrites. A module row covers every public
item and submodule of the old crate unless it names specific exports.

| Previous path | New path | Core features |
| --- | --- | --- |
| `underlay_query::*` and public query submodules | `underlay_core::query::*` | Always available |
| `underlay_query::field_mapping!` | `underlay_core::field_mapping!` (also re-exported at `underlay_db::field_mapping!` and `underlay_http::field_mapping!`) | Always available |
| `underlay_suggestions::*` | `underlay_core::query::suggestions::*` | `suggestions` |
| `underlay_validation::*`, including `validators` and `slugify` | `underlay_core::validation::*` | `validation` |
| `underlay_validation::Validate` derive | `underlay_core::validation::Validate` derive | `derive` |
| `underlay_validation::field_validation::*` and root UUID helpers | `underlay_core::validation::field_validation::*` and validation-root UUID helpers | `validation-uuid` |
| `underlay_validation::slugify::slugify` and root `slugify` function | `underlay_core::validation::slugify::slugify` and validation-root `slugify` function | `validation-slug` |
| `underlay_validation::validation_to_app_error` | `underlay_core::validation::validation_to_app_error` | `validation-validator` |
| `underlay_validation::nightfire_validation_to_app_error` | `underlay_core::validation::nightfire_validation_to_app_error` | `validation-nightfire` |
| `underlay_validation::ValidatedJson` | `underlay_core::validation::ValidatedJson` | `validation-axum` until the extractor moves to `underlay-http` |
| `underlay_aws::*` | `underlay_core::aws::*` | `aws` |
| `underlay_http_client::*` | `underlay_core::client::*` | `client` |
| `underlay_observability::{init_tracing, init_tracing_for_env, ObservabilityConfig}` | `underlay_core::telemetry::{init_tracing, init_tracing_for_env, ObservabilityConfig}` | `telemetry` |

Core defaults enable no optional modules. Each validation subfeature enables
`validation`. Enable `derive` explicitly for code that previously relied on
the validation crate's default. Existing HTTP query imports and macro
re-exports keep working. Query parsing, SQL builder semantics and validation
payloads are preserved. `AwsConfig::from_section(&s3)` takes an
`AwsConfigSource` implemented by `underlay_config::S3Section`, so the config
crate can decode those settings with a feature-free dependency on core.

## Consolidation into Underlay DB

This is a breaking Rust train change. Replace the old Cargo dependencies with
`underlay-db` and enable the features for the imported paths. The
[machine-readable map](../../../rust/consolidation-map.toml) supplies the
crate, module, macro and feature rewrites.

| Previous path | New path | DB features |
| --- | --- | --- |
| `underlay_audit::*` | `underlay_db::audit::*` | `audit` |
| `underlay_soft_delete::*` | `underlay_db::soft_delete::*` | `soft-delete` |
| `underlay_soft_delete::{impl_soft_deletable!, impl_restore_single!, impl_purge_single!}` | `underlay_db::{impl_soft_deletable!, impl_restore_single!, impl_purge_single!}` (also re-exported from `underlay_db::soft_delete`) | `soft-delete` |
| `underlay_security_alerts::*` | `underlay_db::security_alerts::*` | `security-alerts` |
| `underlay_query::field_mapping!` | `underlay_db::field_mapping!` (re-exported from `underlay_core::field_mapping!`) | Always available |

`underlay-db` defaults enable no optional modules (`default = []`). All
`0.13.1` `_in_tx` helpers and their Postgres integration tests remain intact
under the new module paths.

## Consolidation into Underlay Auth

Replace the old Cargo dependencies with `underlay-auth` and enable the features
for the imported paths. Each row covers the old crate's public items and
submodules. The [machine-readable map](../../../rust/consolidation-map.toml)
records the crate, module and feature rewrites.

| Previous path | New path | Auth features |
| --- | --- | --- |
| `underlay_auth_jwt::*` | `underlay_auth::jwt::*` | `jwt` |
| `underlay_auth_session::*` | `underlay_auth::session::*` | `session` |
| `underlay_auth_password::*` | `underlay_auth::password::*` | `password`; use `password-hibp` for the old `hibp` feature |
| `underlay_auth_totp::*` | `underlay_auth::totp::*` | `totp` |
| `underlay_auth_email_totp::*`, including `purposes` | `underlay_auth::email_totp::*` | `email-totp` |
| `underlay_auth_oauth::*` | `underlay_auth::oauth::*` | `oauth` |
| `underlay_auth_webauthn::*` | `underlay_auth::webauthn::*` | `webauthn`; use `webauthn-attestation` for `attestation` and `webauthn-danger-state` for `danger-allow-state-serialisation` |
| `underlay_auth_webauthn::WebAuthnConfig::from_section` | `underlay_auth::webauthn::WebAuthnConfig::from_section` | `webauthn` and `config` |
| `underlay_auth_state_postgres::*` | `underlay_auth::state_postgres::*` | `state-postgres` |
| `underlay_ratelimit::*` | `underlay_auth::ratelimit::*` | `ratelimit`; use `ratelimit-postgres` for the old `postgres` feature |

`underlay-auth` defaults enable no optional modules. Enable `axum` for the
existing `underlay_auth::{Authenticated, HasAuthProvider, OptionalAuthenticated}`
imports. The `hashing` feature still enables the root Argon2 re-exports and
`underlay_auth::hashing`. `underlay_auth::impl_auth_error_from!` remains a root
macro. The root `SessionRepository` is the shared auth repository trait, and
`underlay_auth::session::SessionRepository` is the rotation service trait.

The rate-limit Postgres migration is now in
[`rust/crates/underlay-auth/migrations/ratelimit/0001__rate_limit_counters.sql`](../../../rust/crates/underlay-auth/migrations/ratelimit/0001__rate_limit_counters.sql).
Keep the migration's existing version and checksum in app migration histories.

## Consolidation into Underlay Jobs

Replace the absorbed dependencies with `underlay-jobs` and enable the listed
features. Each row covers every public item and submodule of the old crate.
The [machine-readable map](../../../rust/consolidation-map.toml) records
the crate, module and feature rewrites.

| Previous path | New path | Jobs features |
| --- | --- | --- |
| `underlay_jobs_postgres::*`, including `outbox` and `tasks` | `underlay_jobs::postgres::*` | `postgres` |
| `underlay_events::*` | `underlay_jobs::events::*` | `events` |

The job contract, runner, registry and job event hooks remain available at
the same paths. The `events` feature uses the existing job dependencies.
`postgres` enables `events` and adds SQLx and cron. Both features are opt-in.

The SQL files now live under
[`underlay-jobs/migrations`](../../../rust/crates/underlay-jobs/migrations) and
[`underlay-jobs/sql`](../../../rust/crates/underlay-jobs/sql). Keep the existing
migration versions and checksums in app histories.

## Consolidation into Underlay Storage

Replace the absorbed dependencies with `underlay-storage` and enable the
features for the imported paths. The
[machine-readable map](../../../rust/consolidation-map.toml) records the
crate, module and feature rewrites.

| Previous path | New path | Storage features |
| --- | --- | --- |
| `underlay_blob::*`, including `adapters` | `underlay_storage::blob::*` | `blob` |
| `underlay_blob::{LocalAdapter, LocalConfig}` and their `adapters` re-exports | `underlay_storage::blob::{LocalAdapter, LocalConfig}` and their `adapters` re-exports | `local` |
| `underlay_blob::{S3Adapter, S3Config}` and their `adapters` re-exports | `underlay_storage::blob::{S3Adapter, S3Config}` and their `adapters` re-exports | `s3` |
| `underlay_blob::S3Config::from_section` | `underlay_storage::blob::S3Config::from_section` | `config` |
| `underlay_media::*`, including `domain`, `repository`, `storage` and `sync` | `underlay_storage::media::*` | `media` |
| `underlay_media::{image, renditions}::*` | `underlay_storage::media::{image, renditions}::*` | `renditions` |
| `underlay_media::nightfire::*` | `underlay_storage::media::nightfire::*` | `nightfire` |

Storage defaults enable no modules. `media`, `local` and `s3` enable `blob`.
Object-key helpers are part of `media`. The `object-keys` feature enables
`media` on its own. `full` enables `renditions` and `nightfire`, as it did on
the media crate. `config` enables `s3`, which uses `underlay_core::aws`.

## Transaction-scoped Postgres APIs

The `_in_tx` entry points on `JobRepository`, `PgDeadLetterRepository` and
`AuthStateStore`, plus outbox append, security alert inserts, scoped reordering,
and the restore/purge macro siblings follow
[Contract 021](021-database-migration-and-schema-workflow.md). These APIs live
on concrete adapters or as functions. `JobStore`, `DeadLetterStore`,
`DomainEventWriter` and the auth repository traits retain their existing shapes.

`SoftDeletable::soft_delete_in_tx` retains `&mut Transaction<'_, Postgres>`
because consumers implement that trait. `impl_restore_single!` and
`impl_purge_single!` generate `<name>_in_tx` siblings accepting
`&mut PgConnection` alongside their pool functions.

## First Migration Gates

### Gate 1: Typed Safety Primitives

Introduce or promote typed constructors for:

- `SqlIdentifier`
- `QualifiedTableName`
- `BlobObjectKey`
- `CookieName`
- `CookiePath`
- `CookieDomain`
- `MigrationBundleRef`

Acceptance:

- invalid values fail before SQL, filesystem, HTTP header, or registry IO
- raw-string APIs are classified as compatibility, migration target, or
  internal-only
- new public APIs prefer typed values

Impact: additive first, deprecation later.

### Gate 2: Auth And Session

Freeze session-store expectations around atomic refresh rotation.

Acceptance:

- `SessionStore` compare-and-swap semantics are documented
- consumer-owned `SessionStore` implementations are scanned before any further
  trait movement
- refresh replay tests live in `underlay_auth::session`

Status: complete in `g06.003`.

Impact: no direct code change for current named consumers; breaking if the trait
changes again or if an unknown consumer owns a direct implementation.

### Gate 3: HTTP Safe Builders

Keep auth and CSRF cookie construction centralized.

Acceptance:

- consumers do not hand-build auth or CSRF cookie strings
- invalid SameSite/Secure/domain/path/token combos fail centrally
- typed cookie fields are additive before any raw-field deprecation

Status: complete in `g06.004`.

Impact: additive now; deprecation only for later raw-field retirement.

### Gate 4: DB Identifier Boundary

Move dynamic schema/table/column use to typed identifiers.

Acceptance:

- dynamic identifiers are quoted through `underlay-db`
- values remain bound parameters
- audit, security-alert, existence, media, and test schema helpers are covered

Status: complete through `g06.037`.

Impact: additive first; deprecation for raw table-name helpers after consumer
proof.

### Gate 5: Media And Devtools Modularity

Keep public contracts separate from adapter/tooling internals.

Acceptance:

- media repository traits remain app-facing; Postgres operation modules remain
  internal
- migration bundle refs cannot escape expected local/remote stores
- devtools stays tooling-only

Status: complete in `g06.006`, `g06.007`, and `g06.049`.

Impact: additive/deprecation.

### Gate 6: Consumer Compatibility Closeout

Record current four-consumer proof for the `g06` public Rust surface changes.

Acceptance:

- targeted consumer API checks pass or failures are classified
- additive, internal, breaking, compatibility-fix, and deprecation impact is
  explicit
- remaining structural validation findings are visible

Status: complete in `g06.008`.

Impact: no new code impact; release-note and compatibility proof only.

### Gate 7: Jobs Postgres Adapter Extraction (historical)

Separate the job contract crate from concrete Postgres storage and notification
runtime.

Acceptance:

- `underlay-jobs` remains the app-facing job contract crate
- `underlay-jobs-postgres` owns SQLx repositories, LISTEN/NOTIFY support,
  outbox processing, scheduled task runtime, operational task helpers, and SQL
  migration constants
- consumers depend on `underlay-jobs-postgres` for concrete Postgres usage

Status: complete in `g06.024`. See [Consolidation into Underlay Jobs](#consolidation-into-underlay-jobs) for current imports.

Impact: breaking for consumers currently importing concrete Postgres job
exports from `underlay-jobs`.

## Consumer Dependency Readout

Current consumer crates depend heavily on:

- `underlay-core`
- `underlay-http`
- `underlay-auth`
- `underlay-db`
- `underlay-storage`
- `underlay-devtools`
- `underlay-jobs`

Observed proof points:

- canonical session rotation lives in `underlay_auth::session` (`SessionRepository` and `SessionService`); the legacy `underlay-auth-jwt` `SessionStore`/`SessionManager` surface was retired in `0.11.0`
- two named consumers, including `underlay-reference`, now use Underlay CSRF helpers
- `AuthCookieConfig` is present across the current API family
- `acowtancy/apps/farmyard` owns additional migration-bundle reference parsing that
  should be considered during `MigrationBundleRef` work

## Stop Conditions

Stop and re-enter planning if:

- a public trait change affects a consumer-owned implementation not already in
  the migration plan
- a typed safety wrapper would force broad churn without an additive bridge
- a module split exposes new public APIs just to satisfy internal organization
- devtools behavior starts leaking into runtime app contracts
