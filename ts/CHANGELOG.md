# TypeScript changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

### Added

- The root package gets its own `ts-v` tags and declares the minimum wire
  revision it needs. Run `underlay-workspace-shape --check-contracts` against
  the installed dependencies when changing pins.
