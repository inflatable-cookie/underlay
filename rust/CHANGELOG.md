# Rust changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

### Fixed

- Deployed transaction pooling requires a migration URL only when Postgres is required.

### Added

- The Rust train gets its own `rust-v` tags. Consumers can check compatibility
  from `underlay_core::contracts` and can upgrade Rust independently when their
  TypeScript client still satisfies the wire contract.

### Changed

- **Breaking:** Query, suggestions, validation, AWS setup and the HTTP client
  move to `underlay-core`. Tracing initialization moves to
  `underlay_core::telemetry`. Enable the features and update imports using the
  [Rust migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-core).
- **Breaking:** Audit logging (`underlay-audit`), soft delete
  (`underlay-soft-delete`), and security alerts (`underlay-security-alerts`)
  move into `underlay-db` behind the `audit`, `soft-delete`, and
  `security-alerts` features, with soft-delete `#[macro_export]` macros at
  `underlay_db::`. Update imports and features using the
  [Rust migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-db).
- **Breaking:** JWT, sessions, password auth, TOTP, email verification, OAuth,
  WebAuthn, Postgres auth state and rate limiting move into feature-gated
  `underlay-auth` modules. Existing Axum extractor imports require the `axum`
  feature. Replace the old dependencies and imports using the
  [Rust migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-auth).
