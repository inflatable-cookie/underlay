# TypeScript changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

## [0.14.0] - 2026-12-11

### Security

- HTTP client debug logs now include the method and request pathname only, so
  query strings and their values are not printed.

### Added

- `underlay-migrate-0.14` rewrites Rust imports, Cargo dependencies and
  features, and all three Underlay train pins. Use `--dry-run` to preview the
  diff or `--check` to detect pending edits.

- The root package gets its own `ts-v` tags and declares the minimum wire
  revision it needs. Run `underlay-workspace-shape --check-contracts` against
  the installed dependencies when changing pins.
