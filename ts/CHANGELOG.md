# TypeScript changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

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

  The `underlay-consumer-security` `csp-served` check can report missing CSP
  when SvelteKit configuration is the only source. Verify the served policy
  directly if the check flags a migrated app.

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
