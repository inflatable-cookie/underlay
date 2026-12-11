# TypeScript changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

### Changed

- **Behaviour change:** `underlay-consumer-security` checks CSP per web app;
  workspaces that relied on another app’s CSP configuration can now fail.

## [0.15.0] - 2026-12-11

### Breaking

- In `ts-v0.15.0`, `createCspResolveOptions` stops stamping nonces into rendered
  HTML and forwards the supplied options unchanged. Its return type now makes
  `transformPageChunk` optional. `generateNonce` and `applyCspHeaders` are
  also deprecated. `applyCspHeaders` preserves existing enforcing and
  report-only CSP headers. On a response without either header, its nonce
  argument still adds a CSP source, so standalone callers must supply a
  matching nonce through their own renderer.

  **Migration for underlay-reference (`acme-front`, `acme-admin`) and Acowtancy
  Dairy.** Remove the manual nonce and CSP calls from `src/hooks.server.ts`.
  Pass existing options to `resolve` directly and use `applySecurityHeaders`
  for non-CSP headers. Move the policy to `kit.csp` in Kit 2 or to the
  `sveltekit({ csp })` plugin options in Kit 3. Keep Dairy's existing hash
  mode for its static build. For static output, verify the built hashes and
  the host's CSP together.

  On a dynamically served page, verify that the enforcing CSP header nonce
  matches the script nonces in the HTML and that an injected body script with
  `nonce="%sveltekit.nonce%"` keeps the literal value and stays inert. See the
  [security guide](../docs/guides/068-security.md#content-security-policy-csp).

  The `underlay-consumer-security` `csp-served` check now accepts a `csp`
  option in `svelte.config.*` or `vite.config.*` as a serving-layer source.

### Changed

- Impact class: `breaking`
- Affected consumers: underlay-reference (`acme-front`, `acme-admin`) and
  Acowtancy Dairy, wherever `src/hooks.server.ts` calls `generateNonce`,
  `createCspResolveOptions` or `applyCspHeaders`.
- Train pins and contract versions: `ts-v0.15.0`; wire and config contracts
  unchanged. Pair with `rust-v0.14.2` for the auth security fixes.
- Required actions:
  - Move CSP to `kit.csp` (Kit 2) or `sveltekit({ csp })` (Kit 3) and drop the
    manual nonce calls, per the migration note above.
- Validation:
  - A served page's CSP header nonce matches its script nonces, and an
    injected `nonce="%sveltekit.nonce%"` stays literal.
  - `bunx underlay-consumer-security .` reports `PASS csp-served`.
- Deprecation/removal date: `n/a` (the deprecated helpers remain until a
  later minor).
- Rollback: pin `ts-v0.14.0`. That restores nonce stamping and drops the
  route-protection fix.
- Reference docs:
  - [Security guide](../docs/guides/068-security.md#content-security-policy-csp)

### Security

- Route protection now fails closed on encoded separators and dot segments:
  `isPublicPath` never treats a path containing `%2F`, `%5C` or `%2E` (any
  case, including double-encoded forms) as public, and `normalizePath`
  returns `""` for encoded separators and nested percent escapes. This
  closes bypasses where `/admin/users/..%2F..%2Flogin` or `/%256cogin`
  matched the public `/login` path while SvelteKit routing served a
  protected dynamic route. Matching otherwise mirrors the router's single
  `decode_pathname` pass (`%25` preserved, `decodeURI` per piece).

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
