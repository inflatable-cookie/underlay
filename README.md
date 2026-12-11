# Underlay

![Rust CI](https://github.com/inflatable-cookie/underlay/actions/workflows/rust.yml/badge.svg) ![CI](https://github.com/inflatable-cookie/underlay/actions/workflows/ci.yml/badge.svg)

Underlay is a reusable foundation for building full-stack apps with stable cross-project patterns.

It provides:

- Rust backend primitives and crates
- typed TypeScript client contracts
- retained Svelte workflow/page shells and Nightfire editor/runtime surfaces
- shared runtime and utility helpers
- auth, observability, storage, and migration foundations
- docs and guidance for integrating the library into real projects

## Repo Layout

- `rust/` - Rust crates
- `ts/` - TypeScript and Svelte exports
- `contracts/` - shared contract artifacts
- `docs/` - documentation authority

## TS Package Surface

Underlay’s current TypeScript/Svelte package boundary is explicit:

- `@inflatable-cookie/underlay/patterns`
  - retained workflow/page-shell UI
- `@inflatable-cookie/underlay/templates`
  - higher-order admin page templates, sections, and cards
- `@inflatable-cookie/underlay/styles`
  - shared CSS tokens and stylesheets (`./styles`, `./styles/*.css`)
- `@inflatable-cookie/underlay/runtime/*`
  - shared app/runtime helpers and controllers via explicit feature subpaths (plus `./runtime`)
- `@inflatable-cookie/underlay/utils/*`
  - small standalone helpers via focused subpaths
- `@inflatable-cookie/underlay/client/*`
  - transport and SvelteKit-facing client helpers via explicit feature subpaths (plus `./client`)
- `@inflatable-cookie/underlay/nightfire/*`
  - Underlay-retained Nightfire editor and media subpaths (`./nightfire/editor`, `./nightfire/media`)
- `@inflatable-cookie/underlay/testing`
  - TypeScript/Svelte test helpers and mock HTTP client
- `@inflatable-cookie/underlay/tools/*`
  - consumer guardrails, workspace-shape, env-authority, and template checks
- `@inflatable-cookie/underlay/server/*`
  - server-side CSP, security headers, and layered config helpers (`./server`, `./server/config-stack`)

The flat root import surface `@inflatable-cookie/underlay` is retired. Import from
the explicit package subpaths above instead.

Use Poodle directly for foundational primitives and generic composites.

## Docs Start Here

- `docs/knowledge/vision.md`
- `docs/knowledge/architecture/000-overview.md`
- `docs/guides/000-overview.md`

## Development

Use Effigy as the default command surface from the Underlay repo root:

```bash
effigy tasks
effigy health
effigy test --plan
```

First-time bring-up from another directory:

```bash
effigy bootstrap git@github.com:inflatable-cookie/underlay.git
```

Common local commands:

```bash
effigy qa:docs
effigy validate
effigy qa
effigy rust:build
effigy rust:check
effigy rust:test
effigy test:components
effigy fmt:ts -- ts/src/client/format.ts
effigy fmt:ts:check -- ts/src/client/format.ts
```

TypeScript formatting uses the local pinned Prettier with `.prettierrc.json`.
Pass explicit changed-file paths; formatting is separate from health, validate
and QA. Svelte formatting is outside these selectors' documented scope.

For shared UI discovery, use the ACME reference apps in `underlay-reference`
for retained Underlay workflow shells and helpers. Use Poodle's own
preview/docs for primitives and generic composites that no longer belong to
Underlay.

Use `effigy doctor` when you want broader repo scans. Underlay currently carries structural scan findings in that surface, so `health` is the better day-to-day baseline.

### Postgres Integration Tests

Rust tests that need Postgres are `#[ignore]`d by default. The shared `TestDb`
harness uses `UNDERLAY_TEST_DATABASE_URL` when it is set and otherwise starts a
`testcontainers` container. `underlay-db`'s `postgres_integration` tests need
Docker, including the PgBouncer test. When an external URL is set and Docker is
unavailable, those tests skip with a visible `::warning` line (shown with
`--show-output`); set `UNDERLAY_REQUIRE_CONTAINER_TESTS=1` to fail instead, as a
hosted job that must run the PgBouncer proof should. The other crates' `TestDb`
tests use the external URL.

- Install runtime and CLI:
  - `brew install colima docker`
  - `colima start`
  - verify with `docker ps`
- Run every ignored Docker/Postgres test across the DB crates:
  - `effigy rust:test:db`
- Narrow to packages, or filter test names, the way `rust:test` does:
  - `effigy rust:test:db -- -p underlay-db -p underlay-jobs`
  - `effigy rust:test:db -- -p underlay-db -- some_test`
- Point the shared `TestDb` harness at a disposable database:
  - `UNDERLAY_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres effigy rust:test:db`

The selector runs `--lib --tests -- --ignored --test-threads=1 --show-output`, so `--ignored`
reaches the ignored unit and integration tests but not doctests. Do not add
`--ignored` to `rust:test` or `oxide test` for this: ignored doctests are still
compiled, and the illustrative ones are prose rather than runnable proof.

### Coverage

- Install tarpaulin: `oxide install cargo-tarpaulin`
- Run coverage check: `rust/scripts/check-coverage.sh`, which launches the tool
  through `oxide exec -- cargo tarpaulin --workspace --all-features --out Xml`
- Prove the wrapper's dispatch, output and exit behaviour without running
  Tarpaulin: `effigy check:coverage-route`
