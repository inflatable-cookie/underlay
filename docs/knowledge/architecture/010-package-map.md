# Package Map

Underlay is split by layer, mirroring how consuming apps are structured.

## Rust Crates

The current crate map is the live implementation shape. The target
reference-grade reset is documented in
[020-reference-grade-underlay-architecture.md](020-reference-grade-underlay-architecture.md).
Crate roots and adapter/tooling boundaries change only in controlled breaking
batches, proven against the live consumer fleet.

### Core

| Crate | Purpose |
|-------|---------|
| `underlay-core` | Cross-cutting primitives: `Uuid` (v7), `AppError`, DTO envelopes (`ListResponse`, `SingleResponse`, `ErrorEnvelope`), query types and builders. Opt-in validation, suggestions, AWS config, HTTP client and tracing setup. |
| `underlay-config` | Layered TOML configuration helpers (file stacking; apps own typed config) |
| `underlay-http` | Axum response helpers, CORS, cookies, pagination, request IDs, and opt-in tracing, metrics, validation and error logging |
| `underlay-validation-derive` | `#[derive(Validate)]` proc macro for automatic validation codegen |

### Authentication

| Crate | Purpose |
|-------|---------|
| `underlay-auth` | Auth contracts, opt-in Axum extractors, credential workflows, sessions, Postgres auth state and rate limiting |

### Data & Storage

| Crate | Purpose |
|-------|---------|
| `underlay-db` | SQLx pool setup, migration runner, dev reset helpers, pagination, and opt-in `audit`, `soft_delete`, and `security_alerts` modules |
| `underlay-storage` | Blob storage with pluggable backends and media library contracts, object keys, renditions and usage tracking |

### Infrastructure

| Crate | Purpose |
|-------|---------|
| `underlay-jobs` | Job contracts, runner, registry, dead letters, and opt-in domain events and PostgreSQL persistence, scheduling and outbox |
| `underlay-email` | Email infrastructure with pluggable backends (SMTP, SES, Postmark), delivery outcomes, webhook checks, the mail account guard and templates |
| `underlay-delivery` | Service mail, campaigns, automations, in-app messages, stops, consent, unsubscribe and click links, provider events, erasure and export for messages, with their tables and hash keys, built in steps under [contract 061](../contracts/061-message-delivery-and-consent.md) |
| `underlay-payments` | Payment tables, start-up account checks, the event store, payments with their refunds and disputes, optional subscriptions, asking for money once, and the staff lists, built in steps under [contract 062](../contracts/062-payment-event-intake.md) |
| `underlay-privacy` | The `privacy` tables, the register of personal data with its check, legal holds, timed deletion, file removal, requests and exports, built in steps under [contract 063](../contracts/063-privacy-requests-retention-and-audit.md) |
| `underlay-ai-runtime` | Provider-agnostic AI runtime contracts, OpenAI-compatible client, routing candidate selection |

### Developer Tools

| Crate | Purpose |
|-------|---------|
| `underlay-testing` | `TestDb`, `TestServer`, common fixtures for integration testing |
| `underlay-devtools` | Database migration sync and reset, with an opt-in deterministic migration pipeline and bundle tooling |

### Feature Flags

Several crates use feature flags to keep optional dependencies out of the default build:

| Crate | Flags | Notes |
|-------|-------|-------|
| `underlay-core` | See the [Rust API inventory](../contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-core) | Empty defaults. Enable features for the capabilities the app imports. |
| `underlay-db` | `config`, `audit`, `soft-delete`, `security-alerts` | Empty defaults. Enable features for config section decoding, audit logging, soft delete, or security alerts. |
| `underlay-storage` | See the [Rust API inventory](../contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-storage) | Empty defaults. Enable blob, media, or the capabilities the app uses. |
| `underlay-payments` | `axum`, `openapi`, `subscriptions`, `testing` | Empty defaults. `subscriptions` needs its own migration. `testing` is for dev-dependencies only. |
| `underlay-privacy` | `axum`, `cli` | Empty defaults. `axum` adds the door for a restored database. `cli` builds the `underlay-privacy-draft` command. |
| `underlay-email` | `smtp`, `ses`, `postmark`, `templates` | Backend + template engine |
| `underlay-http` | See the [Rust API inventory](../contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-http) | Empty defaults. Enable features for the HTTP integrations the app uses. |
| `underlay-jobs` | `events`, `postgres` | Job contracts are always available. `postgres` adds SQLx and cron and enables `events`. |
| `underlay-devtools` | `migration` | Deterministic pipeline, reports and bundle tooling |
| `underlay-testing` | `db`, `server`, `full` | Test infrastructure scope |
| `underlay-auth` | See the [Rust API inventory](../contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-auth) | Empty defaults. Enable features for the auth and rate-limit paths the app imports. |

## TypeScript + Svelte

`ts/src/` is currently organized into these domains:

- `client/`: HTTP, query, pagination, auth, navigation, media, and transport helpers
- `nightfire/`: the two retained Underlay entry points, `editor` and `media`; the generic structured-content system lives in the standalone `nightfire` package (see below)
- `patterns/`: retained workflow shells, auth flows, relation selector, optimistic/list/reorder/navigation helpers
- `runtime/`: browser/runtime orchestration helpers and app-facing controllers
- `server/`: CSP and security-header server helpers
- `styles/`: shared CSS tokens, base, forms, and optimistic-state styles
- `templates/`: higher-order admin template system (`EntityListPage`, `EntityDetailPage`, `EntityFormPage`, related modules/cards)
- `testing/`: TS test helpers
- `tools/`: repo guardrails and template-surface tooling
- `utils/`: focused standalone helpers

### Nightfire extraction boundary

The generic structured-content system lives in Rust crate `nightfire` and
TypeScript/Svelte package `@inflatable-cookie/nightfire` in
`github.com/inflatable-cookie/nightfire`.

The standalone package owns its own focused subpaths for protocol types,
registries, validation, rendering, editing, markdown, strategies, and media
helpers. It must not depend on Underlay, SvelteKit, Vite, Underlay templates,
or Underlay client/runtime surfaces. Underlay's Rust workspace depends on a released `nightfire` Git tag in
`Cargo.toml`, while its TypeScript package consumes
`@inflatable-cookie/nightfire` from npm in `package.json` (see
[076-nightfire.md](../../guides/076-nightfire.md) for the current pinned
release). Only `@inflatable-cookie/underlay/nightfire/editor` and
`@inflatable-cookie/underlay/nightfire/media` remain exported by Underlay; the
14 pass-through `./nightfire/*` shims are retired.

The standalone Nightfire repository owns both Rust crate `nightfire` and the
TypeScript/Svelte package. The `underlay-nightfire` Rust facade is retired.
Shared fixtures in the standalone repository keep both implementations aligned.

Public package guidance is documented in the repo root [README.md](../../../README.md)
and the architecture overview rather than repeated here as an old namespace map.

## Contracts

- `contracts/openapi/underlay.openapi.yaml` contains the shared envelope schemas.

Apps can embed their own OpenAPI docs and import/inline these shapes as needed.
