# Rust changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

### Added

- The Rust train gets its own `rust-v` tags. Consumers can check compatibility
  from `underlay_core::contracts` and can upgrade Rust independently when their
  TypeScript client still satisfies the wire contract.

### Changed

- **Breaking:** Query, suggestions, validation, AWS setup and the HTTP client
  move to `underlay-core`. Tracing initialization moves to
  `underlay_core::telemetry`. Enable the features and update imports using the
  [Rust migration table](../docs/knowledge/contracts/122-rust-public-api-inventory.md#consolidation-into-underlay-core).
