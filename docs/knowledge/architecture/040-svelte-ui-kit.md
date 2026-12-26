# Svelte UI Kit

Underlay’s UI kit is intentionally minimal and app-agnostic.

Poodle is the canonical home for shared Svelte primitives and generic
composites. Underlay now keeps only the package surfaces that still express
workflow shells, app/runtime orchestration, or retained specialized systems.

## Goals

- Keep foundational UI in Poodle rather than maintaining parallel Underlay
  implementations.
- Keep only the retained Underlay package surfaces that still express real
  workflow, runtime, or specialized-editor value.
- Keep styling token-based so each app can own branding.

## Exports

- `@inflatable-cookie/poodle-svelte` / `@inflatable-cookie/poodle-svelte`
  - canonical design-system primitives and generic composites
- `@inflatable-cookie/underlay/patterns`
  - retained workflow and page-shell surface
  - auth workflows and `SpaFormShell`
- `@inflatable-cookie/underlay/runtime/*`
  - retained app/runtime helpers, controllers, and framework-agnostic
    browser/state orchestration via explicit feature subpaths
- `@inflatable-cookie/underlay/utils/*`
  - small standalone helper surface via focused subpaths
  - use `utils/webauthn`, `utils/html`, `utils/sequence`, and `utils/slug`
  - keep broader app-formatting helpers on `utils/i18n` for now; presentational
    display-format helpers that earn shared UI ownership should move to Poodle
- `@inflatable-cookie/underlay/client/*`
  - transport, SvelteKit integration, query parsing, and client-only
    navigation helpers via explicit feature subpaths
- `@inflatable-cookie/nightfire/*`
  - standalone structured-content protocol/editor/runtime package; consumer apps depend on Nightfire 1.0 directly, with no Underlay wrapper or peer dependency
- `@inflatable-cookie/underlay/styles/base.css`
  - minimal CSS variables

## Nightfire namespace

- `@inflatable-cookie/nightfire` is the sole TypeScript/Svelte structured
  content package.
- Underlay carries no Nightfire dependency, peer dependency, or
  `@inflatable-cookie/underlay/nightfire/*` subpath export. Consumer apps use
  Nightfire 1.0 directly.
- The standalone package may peer on Svelte and consume the lowest required
  Poodle surface. It must not acquire SvelteKit, Vite, template, auth, client,
  or application-runtime dependencies merely because those exist in Underlay.
