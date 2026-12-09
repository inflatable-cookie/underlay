# Config changelog

## [Unreleased]

### Fixed

- `loadConfig` accepts service requirements for deployed checks, and env-authority resolves Rust string constants used at read sites.

### Added

- The standalone Bun package keeps its `config-v` tags and can release on its
  own schedule. The package declares the config contract its loader implements.
