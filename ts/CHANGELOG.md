# TypeScript changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

### Breaking

- In `ts-v0.15.0`, `createCspResolveOptions` stops stamping nonces into rendered
  HTML and forwards the supplied options unchanged. `generateNonce` and
  `applyCspHeaders` are also deprecated. `applyCspHeaders` preserves existing
  enforcing and report-only CSP headers.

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
