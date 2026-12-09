# Rust changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

### Added

- The Rust train gets its own `rust-v` tags. Consumers can check compatibility
  from `underlay_core::contracts` and can upgrade Rust independently when their
  TypeScript client still satisfies the wire contract.
