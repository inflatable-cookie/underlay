# 122 - Rust Public API Inventory

Status: active
Owner: repo maintainers
Depends on: `001`, `020`, `021`, `023`, `025`, `030`, `031`, `040`, `060`, `061`, `070`, `120`

## Contract boundary

This inventory classifies app-facing Rust APIs by their published crate and
feature. Stable surfaces preserve public signatures, behavior, and serialized
shapes across compatible releases. Adapter surfaces expose concrete backends
and provider seams. Tooling surfaces serve development, tests, and migrations.
Implementation submodules behind these exports are internal.

Consumer-visible changes follow [Contract 023](023-release-and-compatibility-rollout.md).
The live proof app is `underlay-reference`. For the
consolidation, use the [machine-readable map](../../../rust/consolidation-map.toml)
and the tables below to update dependencies, imports, macro paths, and features.
The tables identify previous crates by their Cargo package names.

## Published crates

| Crate | Stable surface and adapter boundaries |
| --- | --- |
| `underlay-core` | IDs and generators, errors and envelopes, `Environment`, `LogFormat`, compatibility declarations, and shared query types. Feature-gated capabilities provide validation, suggestions, AWS config, a shared HTTP client, keyed hashes (`secret`), and tracing initialization. |
| `underlay-config` | `ConfigLoader`, typed sections, env authority, diagnostics, and redacted secrets. The config crate decodes settings without SQLx, Tokio, or an AWS SDK. Capability crates own `from_section` conversions. See [Contract 031](031-config-and-secrets.md). |
| `underlay-http` | Axum response, error, query, pagination, context, CORS, cookie, caching, and request ID APIs. Optional features expose tracing, W3C trace context, Prometheus metrics, request validation, OpenAPI types, and database-backed error logging. |
| `underlay-db` | Pools, migration runners, schema helpers, typed identifiers and existence checks, pagination, `RestoreNumber`, `DeleteGuard` with `ask_before_delete`, `lock_named`, and feature-gated audit, soft-delete, and security-alert APIs. |
| `underlay-auth` | Auth provider, principals, roles, repositories, and domain rows. Feature-gated modules expose JWT, session rotation, credentials, auth state, and rate-limit adapters. `accounts` exposes the flow types, `check_schema`, `security_changed`, `move_to_removed`, `close_account`, `forget_account`, `remove_shell`, `AccountProduct`, `check_policies`, `AccountMailer`, the address helpers, and the session, emailed-code, action-proof, email-entry, address, password sign-in, set-up window, authenticator, passkey, Google, password, address-change, methods-list, last-used and support methods on `Accounts` from [Contract 030](030-auth-and-session-systems.md#account-flows), and grows with each build step. `accounts-http` adds `accounts::http`: Axum handlers with fixed request and reply types, `AccountsHttp`, `SignedInFields`, `Renames`, and `Call` and `InSession` for an app's own handlers. `openapi` gives those types schemas. `testing` adds `testing::ScriptedGoogle` for tests only. App schemas implement the repository traits. |
| `underlay-jobs` | Job types, handler/store traits, registry, runner, event hooks, dead letters, scheduler config, and timed graceful shutdown (`ShutdownController`, `ShutdownReceiver`, `ShutdownTiming`, interruption disposition, outcome resolution, and claim reconciliation). `events` provides event shapes and the writer seam. `postgres` provides concrete repositories, notifications, scheduling, outbox, and SQL. `postgres::tasks::accounts` has the clean-up jobs for the singular auth tables, and the `accounts` feature adds the inactive-account and session-settling ones. |
| `underlay-storage` | Blob adapter contract and object keys, optional S3 and local adapters, and opt-in media traits and types, storage keys, and renditions. Media persistence is app-owned. |
| `underlay-email` | Email manager, configuration and sending contracts, with SMTP, SES and Postmark adapters and optional templates. `EmailAdapter::deliver`, `OutgoingEmail`, `DeliveryOutcome`, `MailStreams` and `AccountCheck` make up the checked path, and `PostmarkEvents`, `ResendEvents` and `SesEvents` check and translate webhooks, in [Contract 061](061-message-delivery-and-consent.md). |
| `underlay-delivery` | `Delivery` and `DeliveryProduct`: stops, provider events, hash keys, the purpose list, consent, `Delivery::optional_mail` for signed-in preference pages, lifting one's own stop, unsubscribe links, erasure (with `mark_late` for rows that come after its start) and export, queuing and sending service mail, codes, campaigns and their counts (`group_counts`, `group_counts_for`), automations and in-app messages, `from_source` on each message type, quiet hours and throttles, click links, the restore hold, and recording historical stops and consent. Its `accounts` feature adds `CodeMailer` for `underlay_auth::accounts`, and `axum` adds `one_click` and `follow_click`. Also the `delivery` tables (`DELIVERY_TABLES_SQL`, `DELIVERY_LIST_SQL`, `DELIVERY_LIFT_SQL`, `DELIVERY_RETENTION_SQL`, `DELIVERY_TOTALS_SQL`, `DELIVERY_SOURCE_SQL`), `check_schema`, `HashKeys`, `CanonicalAddress` and the stored words. For retention, `SendSettings::history_days`, `Delivery::rehash_addresses`, and for code that deletes its rows `lock_keys_shared`, the first lock, and `keep_totals` with `GoneMessage`, follow [Contract 061](061-message-delivery-and-consent.md). |
| `underlay-payments` | The `payment` tables (`PAYMENT_TABLES_SQL`, `PAYMENT_UNCOLLECTIBLE_SQL`, `PAYMENT_LIST_INDEXES_SQL`), `check_schema`, `Payments` with its start-up checks, `receive` and the event store, `PaymentProduct` with `PaymentChange` and `PaymentView`, the calls that ask for money (`expect`, `may_ask`, `find_asked`, `attach`, `cancel_expected`), the Stripe ID lookup, support, erasure, export and hold calls, `left_over` for what catch-up found, `register_jobs` and `sweep_task`, `AlertSink`, the staff lists, `retire_account`, `retire_closed_account` and the stored words. With `subscriptions`: `SUBSCRIPTION_TABLES_SQL`, `SUBSCRIPTION_PAYMENT_INDEX_SQL`, `subscription_changed` with `SubscriptionChange` and `SubscriptionView`, and the subscription form of the asking, support and list calls. Features: `axum` for the route handler, `openapi` for the staff list's types, `subscriptions`, `testing` for a scripted Stripe and a signer. Being built in steps under [Contract 062](062-payment-event-intake.md). |
| `underlay-privacy` | The `privacy` tables (`PRIVACY_TABLES_SQL`, `PRIVACY_DOOR_SQL`), `check_schema`, the words of a register (`Tables`, `Class`, `Table` with `export_note`, `Column`, `Kind` including `OwnDocument`), `Register` with its `check`, `parts` for what Underlay registers, `draft`, `PrivacySettings`, `OutsideLog`, `AlertSink`, `RemoveOld`, `name_file`, `drop_file`, `ExportSettings` with `TellReady`, and `Privacy`: its start-up check, holds (`place_hold`, `end_hold`, `live_holds`, `ended_holds`, `hold`, `Hold`, `HoldPage`), timed deletion (including old proof), requests (`list_requests`, `person_requests`, `export_access`, `RequestFilter`, `RequestGroup`, `StaffRequest`, `RequestPage`, `ExportAccess`), exports, deletions, the jobs, and repeating holds and deletions after a restore. It is the app's `DeleteGuard`. Deletions add `DeletionSettings`, `DeletionProduct`, `Part`, `PeopleRule`, `Leaving`, `DeletionPlan` and `still_here`. Features: `messages` and `payments` for the parts `Messages` and `PaymentLinks`, and `messages_by_time` with the first, `axum` for the `door` in front of a router, `cli` for the `underlay-privacy-draft` command. Implements [Contract 063](063-privacy-requests-retention-and-audit.md). |
| `underlay-ai-runtime` | Provider-agnostic AI contracts, OpenAI-compatible adapter, routing, retry, and circuit breaker configuration. See [Contract 080](080-ai-runtime-and-suggestions.md). |
| `underlay-devtools` | Tooling for database reset and migration sync. The `migration` feature includes pipeline/plugin/run-store contracts, bundle and seed workflows, verification, and governance reporting. |
| `underlay-testing` | Test support. `db` provides stable Postgres fixtures `TestDb` (per-test schemas), `TestDbServer` and `TestDatabase` (per-test database clones), all using the same pool type as `underlay-db`. `server` provides Axum test helpers. |
| `underlay-validation-derive` | Validation derive macro, re-exported by core's `derive` feature. |

## Stable entry points

- Core owns the shared envelope and query contracts. HTTP retains both its
  query module and crate-root re-exports. Preserve SQL builder semantics,
  field mapping and macro exports. `FieldMapping` validates plain columns with
  `is_safe_column_identifier` and accepts compile-time static SQL expressions
  via `map_expr`, `filter_expr`, and `sort_expr` (parenthesised when rendered,
  with filter values kept as bound parameters). `WhereBuilder::add_mapped_filter`
  and `WhereBuilder::add_filter` fail closed with `FALSE` and record a
  `FilterDiagnostic` when a declared field target is unusable, while undeclared
  client fields remain ignored. `QueryParams` and `ListQueryParams` expose
  `sql_order_by_mapped`, `sql_order_by_mapped_or`, and `sql_order_by_checked_or`,
  skipping invalid declared sort columns with a diagnostic and falling back to
  a safe default order. `Environment` is non-exhaustive. Staging accepts the
  `uat` alias and shares the deployed predicates with production.
- `underlay_http::caching` (and the HTTP crate root) exposes
  `weak_etag_for_bytes` for cached read revalidation (`If-None-Match`) and
  `strong_etag_for_version` for length-prefixed strong version tags used in
  `If-Match` write preconditions. `if_match_matches` keeps RFC 9110 strong
  comparison strict and emits a warning diagnostic (via `tracing::warn!` when
  tracing is enabled, or `stderr` in default builds) when `current_etag` is weak.
- Use checked constructors, typed values, builders, and accessors for HTTP
  cookie and CORS configuration, DB config and identifiers, and provider
  configuration. Request contexts, the error logging middleware and error
  log filters, cookie helpers, and error envelopes retain their public shapes.
- Use `TypedExistsCheck::active_only()` for tables that follow Underlay's
  soft-delete convention. Pagination stays available through
  `underlay_db::pagination` and preserves cursor encoding, response shapes,
  and SQL helper behavior. DB migration pools support a separate session URL.
- The storage modules retain their domain exports and serialized shapes.
  Prefer typed `BlobObjectKey` extension methods at application boundaries.
  Raw string methods remain part of the adapter contract. Verified create-only
  promotion and token-based recovery fail closed unless the adapter implements
  the required primitives. Media lifecycle, simple usage, and usage-edge sync
  keep separate repository seams.
- Session rotation retains atomic reuse detection with a bounded replay
  window (`SessionServiceConfig::refresh_replay_window`, default 10s, zero
  disables) that returns the current refresh token for the immediately
  previous version; older or out-of-window replays still revoke the family.
  Access verification is session-scoped and returns roles from the session
  record while still writing access-token fingerprints for rollback safety.
  The auth crate's root `SessionRepository` is the shared app repository trait,
  while `underlay_auth::session::SessionRepository` serves the rotation
  service.
- Job repository methods preserve the job-store contract, dead-letter
  insertion, and SQL semantics. `JobStore`, `DeadLetterStore`, and
  `DomainEventWriter` are app-facing contracts. `JobStore` includes additive
  defaulted `interrupt_claimed`, `heartbeat_claimed`, `begin_shutdown_drain`,
  `supports_shutdown_pre_release`, `fetch_next_with_claim_id`,
  `supports_claim_reconciliation`, `record_outcome_resolution`, and
  `reconcile_claim` methods used by timed graceful shutdown; Postgres
  implements them with `JobRepository::interrupt_claimed`,
  `interrupt_claimed_in_tx`, `heartbeat_claimed`, `begin_shutdown_drain`,
  `record_outcome_resolution`, and `reconcile_claim`. `SHUTDOWN_RESOLUTION_SQL` adds the resolution tables used
  by bounded settlement and stalled recovery. Timed shutdown entry points are additive:
  `JobRunner::run_until_shutdown_with_timeout` / `_with_timing`,
  `PostgresJobRunnerShutdownExt::run_with_notifier_until_shutdown_with_timeout` /
  `_with_timing`, and the matching outbox `*_until_shutdown_with_timeout` /
  `*_with_timing` methods. Outbox timed shutdown reports unresolved stages or
  a failed completion-resolution fallback through `OutboxShutdownError`;
  completed success updates/commits use a bounded primary attempt plus durable
  completion resolution when the primary stalls or errors. Existing untimed
  shutdown signatures and table name `platform.domain_events` stay unchanged.
  `JOB_SCHEDULED_TASK_SQL` and `DOMAIN_EVENT_RETRIES_SQL` add columns the job
  repository, scheduler and outbox processor require.
- Devtools retains bundle refs, build/publish/pull/run options and reports, and
  serialized package shapes. Replay refs require a pinned SHA-256 digest.
  `MigrationOrchestrator`, plugin traits, verification rules, and persisted
  stage reports remain stable under `underlay_devtools::migration`.
  Runtime crates stay independent of devtools.

## Consolidation into Underlay Core

This is a breaking Rust train change. Replace the old Cargo dependencies with
`underlay-core` and enable the features for the imported paths. The
[machine-readable map](../../../rust/consolidation-map.toml) supplies the
crate, module, macro and feature rewrites. A module row covers every public
item and submodule of the old crate unless it names specific exports.

| Former Cargo crate and export | New path | Core features |
| --- | --- | --- |
| `underlay-query` / `*` and public query submodules | `underlay_core::query::*` | Always available |
| `underlay-query` / `field_mapping!` | `underlay_core::field_mapping!` (also re-exported at `underlay_db::field_mapping!` and `underlay_http::field_mapping!`) | Always available |
| `underlay-suggestions` / `*` | `underlay_core::query::suggestions::*` | `suggestions` |
| `underlay-validation` / `*`, including `validators`, except `ValidatedJson` | `underlay_core::validation::*` | `validation` |
| `underlay-validation` / `Validate` derive | `underlay_core::validation::Validate` derive | `derive` |
| `underlay-validation` / `field_validation::*` and root UUID helpers | `underlay_core::validation::field_validation::*` and validation-root UUID helpers | `validation-uuid` |
| `underlay-validation` / `slugify::slugify` and root `slugify` function | `underlay_core::validation::slugify::slugify` and validation-root `slugify` function | `validation-slug` |
| `underlay-validation` / `validation_to_app_error` | `underlay_core::validation::validation_to_app_error` | `validation-validator` |
| `underlay-validation` / `nightfire_validation_to_app_error` | Retired (apps map Nightfire 1.0 errors directly) | Removed |
| `underlay-aws` / `*` | `underlay_core::aws::*` | `aws` |
| `underlay-http-client` / `*` | `underlay_core::client::*` | `client` |
| `underlay-observability` / `{init_tracing, init_tracing_for_env, ObservabilityConfig}` | `underlay_core::telemetry::{init_tracing, init_tracing_for_env, ObservabilityConfig}` | `telemetry` |

Core defaults enable no optional modules. Each validation subfeature enables
`validation`. Enable `derive` explicitly for code that previously relied on
the validation crate's default. The Axum extractor has its own
[HTTP migration](#consolidation-into-underlay-http). Existing HTTP query imports and macro
re-exports keep working. Query parsing, SQL builder semantics and validation
payloads are preserved. `AwsConfig::from_section(&s3)` takes an
`AwsConfigSource` implemented by `underlay_config::S3Section`, so the config
crate can decode those settings with a feature-free dependency on core.

## Consolidation into Underlay DB

This is a breaking Rust train change. Replace the old Cargo dependencies with
`underlay-db` and enable the features for the imported paths. The
[machine-readable map](../../../rust/consolidation-map.toml) supplies the
crate, module, macro and feature rewrites.

| Former Cargo crate and export | New path | DB features |
| --- | --- | --- |
| `underlay-audit` / `*` | `underlay_db::audit::*` | `audit` |
| `underlay-soft-delete` / `*` | `underlay_db::soft_delete::*` | `soft-delete` |
| `underlay-soft-delete` / `{impl_soft_deletable!, impl_restore_single!, impl_purge_single!}` | `underlay_db::{impl_soft_deletable!, impl_restore_single!, impl_purge_single!}` (also re-exported from `underlay_db::soft_delete`) | `soft-delete` |
| `underlay-security-alerts` / `*` | `underlay_db::security_alerts::*` | `security-alerts` |
| `underlay-query` / `field_mapping!` | `underlay_db::field_mapping!` (re-exported from `underlay_core::field_mapping!`) | Always available |

`underlay-db` defaults enable no optional modules (`default = []`). All
`0.13.1` `_in_tx` helpers and their Postgres integration tests remain intact
under the new module paths.

## Consolidation into Underlay Auth

Replace the old Cargo dependencies with `underlay-auth` and enable the features
for the imported paths. Each row covers the old crate's public items and
submodules. The [machine-readable map](../../../rust/consolidation-map.toml)
records the crate, module and feature rewrites.

| Former Cargo crate and export | New path | Auth features |
| --- | --- | --- |
| `underlay-auth-jwt` / `*` | `underlay_auth::jwt::*` | `jwt` |
| `underlay-auth-session` / `*` | `underlay_auth::session::*` | `session` |
| `underlay-auth-password` / `*` | `underlay_auth::password::*` | `password`; use `password-hibp` for the old `hibp` feature |
| `underlay-auth-totp` / `*` | `underlay_auth::totp::*` | `totp` |
| `underlay-auth-email-totp` / `*`, including `purposes` | `underlay_auth::email_totp::*` | `email-totp` |
| `underlay-auth-oauth` / `*` | `underlay_auth::oauth::*` | `oauth` |
| `underlay-auth-webauthn` / `*` | `underlay_auth::webauthn::*` | `webauthn`; use `webauthn-attestation` for `attestation` and `webauthn-danger-state` for `danger-allow-state-serialisation` |
| `underlay-auth-webauthn` / `WebAuthnConfig::from_section` | `underlay_auth::webauthn::WebAuthnConfig::from_section` | `webauthn` and `config` |
| `underlay-auth-state-postgres` / `*` | `underlay_auth::state_postgres::*` | `state-postgres` |
| `underlay-ratelimit` / `*` | `underlay_auth::ratelimit::*` | `ratelimit`; use `ratelimit-postgres` for the old `postgres` feature |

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

| Former Cargo crate and export | New path | Jobs features |
| --- | --- | --- |
| `underlay-jobs-postgres` / `*`, including `outbox` and `tasks` | `underlay_jobs::postgres::*` | `postgres` |
| `underlay-events` / `*` | `underlay_jobs::events::*` | `events` |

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

| Former Cargo crate and export | New path | Storage features |
| --- | --- | --- |
| `underlay-blob` / `*`, including `adapters` | `underlay_storage::blob::*` | `blob` |
| `underlay-blob` / `{LocalAdapter, LocalConfig}` and their `adapters` re-exports | `underlay_storage::blob::{LocalAdapter, LocalConfig}` and their `adapters` re-exports | `local` |
| `underlay-blob` / `{S3Adapter, S3Config}` and their `adapters` re-exports | `underlay_storage::blob::{S3Adapter, S3Config}` and their `adapters` re-exports | `s3` |
| `underlay-blob` / `S3Config::from_section` | `underlay_storage::blob::S3Config::from_section` | `config` |
| `underlay-media` / `*`, including `domain`, `repository`, `storage` and `sync` | `underlay_storage::media::*` | `media` |
| `underlay-media` / `{image, renditions}::*` | `underlay_storage::media::{image, renditions}::*` | `renditions` |
| `underlay-media` / `nightfire::*` | Retired (apps use Nightfire 1.0 `Opened::walk` / `Checked::walk` directly) | Removed |

Storage defaults enable no modules. `media`, `local` and `s3` enable `blob`.
Object-key helpers are part of `media`. The `object-keys` feature enables
`media` on its own. `full` enables `renditions`. `config` enables `s3`, which
uses `underlay_core::aws`.

## Consolidation into Underlay HTTP

Replace the HTTP integrations with the following imports and features. Core's
`telemetry` feature owns subscriber initialization.

| Former Cargo crate and export | New path | HTTP features |
| --- | --- | --- |
| `underlay-observability` / `RequestId`, `RequestIdLayer`, `REQUEST_ID_HEADER`, `request_id_layer`, `Environment`, `LogFormat` | Same names under `underlay_http::observability` | Always available |
| `underlay-observability` / `trace_layer` | `underlay_http::observability::trace_layer` | `tracing` |
| `underlay-observability` / `TraceContext`, `TRACEPARENT_HEADER`, `TRACESTATE_HEADER` | Same names under `underlay_http::observability` and the existing HTTP root re-exports | `opentelemetry` |
| `underlay-metrics` / all exports | `underlay_http::metrics::*` | `metrics`, or `metrics-process` to retain the old default Linux process collector |
| `underlay-validation` / `ValidatedJson` (old `axum` feature) | `underlay_http::validation::ValidatedJson` | `validation` |

HTTP defaults enable no optional modules. `opentelemetry` enables `tracing`
and adds W3C header parsing and span fields. Use `metrics` alone for a
Prometheus registry and handler without process collection. `validation`
enables core validation and preserves the extractor's status codes and
response bodies. Import the validation trait and derive from
`underlay_core::validation`.

## Consolidation into Underlay Devtools

| Former Cargo crate and export | New path | Devtools features |
| --- | --- | --- |
| `underlay-migration-core` / all exports | `underlay_devtools::migration::*` | `migration` |

Enable `migration` for migration and seed bundles, pipeline reports, and the
CLI's `migration` and `seed` commands. The existing bundle and report exports
keep their devtools crate-root paths. Database setup, reset, and migration
sync are available with empty defaults.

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
