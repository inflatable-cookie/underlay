# Config changelog

## [Unreleased]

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
