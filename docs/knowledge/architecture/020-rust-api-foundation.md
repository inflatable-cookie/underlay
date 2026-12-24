# Rust API Foundation

Underlay’s Rust layer is intended to support a modular API codebase (multiple domain crates, one API surface).

## Core primitives (`underlay-core`)

- UUIDv7 IDs (`Uuid`) for predictable, time-sortable identifiers.
- A minimal `AppError` with a stable `code` and human-readable `message`.
- A stable error envelope (`ErrorEnvelope`) and response envelopes (`SingleResponse`, `ListResponse`).

## Error Codes

- Error codes are strings like `auth.forbidden`, `resource.not_found`, `content.invalid_payload`.
- Treat codes as part of the API contract; once shipped, keep them stable.

## Intended API conventions

- Versioning via a request header (e.g. `X-<Product>-Api-Version`) to support additive evolution.
- Error responses are always `ErrorEnvelope`.
- Success responses are `SingleResponse<T>` or `ListResponse<T>`.

## Integration crates

- `underlay_core::telemetry` initializes tracing subscribers.
- `underlay_http::observability` provides request tracing and request ID propagation.
- `underlay-http` provides Axum response helpers (envelopes, `error_response`, and CORS).
- `underlay-auth` provides an auth boundary and an Axum extractor that calls an app-supplied provider.
- `underlay-db` provides SQLx pool + migrator helpers and opt-in `audit`, `soft_delete`, and `security_alerts` modules.
- `underlay-delivery` provides service mail, campaigns, automations, in-app messages, stops, consent, provider events, erasure and export for messages, on the
  message delivery and consent tables.
- `underlay-payments` checks and stores payment provider events, keeps payments, refunds, disputes and optionally subscriptions as the provider reports them, and tells the product what changed.
- `underlay-privacy` lists which tables and columns hold personal data, checks the list against the database, exports one person's data, and deletes old records unless a legal hold keeps them.
- `underlay-jobs` provides job contracts with opt-in domain events and
  PostgreSQL runtime. `underlay_http::metrics` provides shared Prometheus helpers.
