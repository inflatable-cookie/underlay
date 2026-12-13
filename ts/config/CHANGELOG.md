# Config changelog

## [Unreleased]

## [0.16.0] - 2026-12-13

### Changed

- Impact class: `breaking`
- Affected consumers: underlay-reference and Acowtancy.
- Train pins and contract versions: `rust-v0.16.0`, `ts-v0.17.0` and `config-v0.16.0`, with wire 1.0 unchanged and
  config 3.0.
- Required actions:
  - Delete `PUBLIC_HOST`, `PUBLIC_PORT` and `PUBLIC_SCHEME` declarations from
    `config/env.toml` and any docs that list them.
  - Set `app.urls.api_base_url` in config. Effigy profiles already set
    `EFFIGY_PROFILE_API_PUBLIC_URL`.
  - Upgrade `rust-v0.16.0`, `ts-v0.17.0` and `config-v0.16.0` together.
- Validation:
  - The app's config checks (`qa:env-authority` or equivalent) and a normal
    API start with no `PUBLIC_*` variables set.
- Deprecation/removal date: deprecated in 0.13; removed 2026-12-13.
- Rollback: pin `rust-v0.15.2`, `ts-v0.16.1` and `config-v0.15.0` together.

### Breaking

- The deprecated `PUBLIC_HOST`, `PUBLIC_PORT` and `PUBLIC_SCHEME` URL bridge
  has been removed. Delete `PUBLIC_*` declarations from `config/env.toml` and
  set `app.urls.api_base_url`. Effigy profiles already provide
  `EFFIGY_PROFILE_API_PUBLIC_URL`. The config contract moves from 2.0 to 3.0;
  upgrade Rust, embedded TypeScript config and standalone config together.

## [0.15.0] - 2026-12-11

### Breaking

- Config contract 2.0 (was 1.2). `loadConfig` now fails with
  `services.postgres.statement_cache_capacity` when
  `services.postgres.pooling = "transaction"` and
  `statement_cache_capacity = 0`, matching the Rust loader. A zero cache uses
  unnamed statements, which are unsafe behind a transaction pooler. Unset the
  value (SQLx's default is 100) or set a positive one; session pooling still
  accepts zero. Rust, the root package and this package must be upgraded
  together, since a config epoch change needs all three on the same epoch.

### Changed

- Impact class: `breaking`
- Affected consumers: Acowtancy root and Cream, which pin the standalone
  package.
- Train pins and contract versions: `config-v0.15.0`, config contract 2.0.
  Pair with `rust-v0.15.0` and `ts-v0.16.0`.
- Required actions:
  - Remove `statement_cache_capacity = 0` under transaction pooling, if set.
- Validation:
  - `underlay-workspace-shape . --check-contracts`
- Deprecation/removal date: `n/a`
- Rollback: pin `config-v0.14.0` with `ts-v0.15.0` and `rust-v0.14.2`.

## [0.14.0] - 2026-12-11

### Fixed

- `loadConfig` accepts service requirements for deployed checks, and env-authority resolves Rust string constants used at read sites.

### Added

- The Effigy dev profile binds `EFFIGY_PROFILE_BUCKET` to `services.s3.bucket`
  (`ENVIRONMENT=effigy` only). With the S3 endpoint/public-URL pair it joins the
  bucket onto the public URL without doubling one already there; on its own it
  moves a bucket path already inside `services.s3.public_base_url` with it.
  Additive config contract revision 2.
- The standalone Bun package keeps its `config-v` tags and can release on its
  own schedule. The package declares the config contract its loader implements.
