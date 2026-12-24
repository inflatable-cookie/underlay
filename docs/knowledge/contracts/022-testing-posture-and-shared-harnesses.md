# Contract: Testing Posture and Shared Harnesses

Status: active
Owner: repo maintainers
Depends on: `021-database-migration-and-schema-workflow.md`, `024-new-app-bootstrap-and-bring-up.md`, `120-tooling-testing-and-contract-artifacts.md`

## Purpose

Define the normal testing posture for Underlay app workspaces and how shared
harnesses should be used.

This contract covers:

- the minimum test posture for normal API and admin packages
- stronger target posture for mature apps
- when to use shared Rust and TS harnesses
- expected task surfaces for health, validate, and QA flows

It does not redefine the lower shared testing tools themselves. Those stay with
`120`.

## Sources of Truth

Shared testing support:

- [`120-tooling-testing-and-contract-artifacts.md`](120-tooling-testing-and-contract-artifacts.md)
- [`underlay-testing`](../../../rust/crates/underlay-testing/src/lib.rs)
- [TypeScript testing exports](../../../ts/src/testing/index.ts)

Reference evidence:

- `underlay-reference` — root tasks plus `apps/acme-api`, `apps/acme-admin`,
  and `apps/acme-front`

Observed test roots:

- Rust:
  - `crates/*/tests`
  - `src/tests/*`
- TS/Svelte:
  - `tests/`
  - `vitest.config.ts`

If these diverge, the contract plus the clearest modern proof posture
(`underlay-reference`) win.

## Contract Goal

Underlay should make app-level proof expectations predictable.

A normal app team should not have to rediscover:

- what `health` versus `validate` should cover
- which packages need only build/type baselines versus deeper tests
- when to use shared HTTP, DB, and client mocks
- what minimum proof is expected before merging normal admin or API work

The goal is one declared baseline with a stronger target posture where the app
surface justifies it.

## Scope Boundary

In scope:

- API package proof posture
- admin/front package proof posture
- shared harness usage
- Effigy task semantics for test-related loops

Out of scope:

- CI implementation details
- one-off app-specific test environments
- performance/load/security special test lanes

## Shared Boundary

### Root task semantics

Normal meaning:

- `health`
  - fast local baseline
- `validate`
  - stronger merge-ready baseline
- `qa`
  - validate plus extra quality surfaces when the repo owns them

Rules:

- `health` should stay cheap and trustworthy
- `validate` should represent the normal local merge gate
- `qa` may layer docs, lint, audits, or other broader checks

### Coverage tooling

Install Tarpaulin with `oxide install cargo-tarpaulin`. The coverage script
still requires `cargo-tarpaulin` and runs the tool as
`oxide exec -- cargo tarpaulin --workspace --all-features --out Xml`: Tarpaulin invokes Cargo
itself, so its inner `cargo` word belongs to the tool, and the `oxide exec`
lease is routing only. Arguments, thresholds and exit behaviour stay in
`rust/scripts/check-coverage.sh`. Routing does not qualify Tarpaulin's
instrumentation, profile or platform behaviour. See
[`123-local-rust-routing-and-scratch-placement.md`](123-local-rust-routing-and-scratch-placement.md).

### Underlay repository test routes

The hosted Rust job runs the ignored Postgres suites in `underlay-auth`,
`underlay-db`, `underlay-http`, `underlay-jobs`, and `underlay-testing`
against its Postgres service. `effigy rust:test:db` also runs those in
`underlay-delivery`, `underlay-payments` and `underlay-privacy`, which the hosted job does not
yet name. Both use all features, library and integration-test targets, and serial execution. Locally,
that selector uses `UNDERLAY_TEST_DATABASE_URL` when supplied and otherwise
falls back to Docker-backed test databases.

Container-only tests (including the PgBouncer and database clone proofs) skip when
an external Postgres URL is set and Docker is unavailable, and print a
`::warning` annotation naming each skipped test. Setting
`UNDERLAY_REQUIRE_CONTAINER_TESTS=1` turns that skip into a failure. The hosted
ignored-suite step sets it, so a missing container runtime fails the job
rather than passing silently.

Run `effigy test:browser` when the account handlers, `client/accounts` or
`runtime/accounts` change. It serves the real handlers on a throwaway Postgres and drives
them with a headless Chromium, in about 15 seconds. It needs Docker, and
`bun x playwright-core install chromium-headless-shell` once. It is not in `validate`, QA or
the hosted jobs.

Run `effigy rust:test:registry` locally with Docker to exercise the ignored
migration bundle OCI registry round trip. The fixture starts and removes its
own registry container; it is separate from the hosted Postgres job.

Coverage is separately invoked, not part of `validate` or per-PR CI. Rust
coverage includes all features to measure feature-gated consumer code.
Run `effigy test:coverage` for the TypeScript coverage gate. It includes
`ts/src`, `ts/config`, and TypeScript CLI sources in `ts/bin`. Thresholds
are enforced separately for runtime, `ts/src/tools`, and config plus CLI code;
the runtime bar is unchanged. The CLI figures include entry points exercised
in subprocesses, which V8 does not credit to the parent test process.

### Underlay repository TypeScript formatting

Underlay's `fmt:ts` and `fmt:ts:check` selectors invoke the root development
dependency's pinned Prettier with the committed `.prettierrc.json` options.
The first writes formatting; the second checks without writing and returns
nonzero for formatting differences or formatter errors.

Pass explicit changed TypeScript file paths after `--`. These selectors are
separate from `health`, `validate` and `qa`; adding them does not require a
repository-wide formatting migration. They do not establish Svelte formatting
support or prescribe a consumer application's formatter configuration.

### API minimum posture

Every normal API package should prove at least:

- build or check baseline
- schema migration/reset posture through the owned DB tasks

Allowed minimal examples today:

- `cargo build`
- `cargo check --workspace --all-features`

Rules:

- every API package must have a cheap baseline in `health`
- `validate` must be stronger than or equal to `health`
- DB task ownership belongs in the API package even if tests are still light

### API strong target posture

The stronger target for mature APIs is:

- build/check baseline
- DB-backed integration coverage for shared persistence seams
- route-level HTTP coverage where the API surface is central to product risk

Shared harness rule:

- use `underlay-testing::TestDb` for single-schema DB-backed integration tests
  where the shared harness owns the schema lifecycle
- use `underlay-testing::TestDbServer` for suites that migrate fixed schemas
  and need a separate database for each test
- use `underlay-testing::TestServer` for in-memory HTTP/router tests where the
  route surface is being exercised

Rules:

- do not re-invent one-off DB container and router harnesses when the shared
  harness fits
- app-local fixtures are allowed, but the base DB and server mechanics should
  prefer the shared seam

### Per-test databases for fixed schemas

Share one `TestDbServer` in the suite and call
`create_database(&MIGRATOR)` for each test. The server applies the SQLx
migrations once per fingerprint and role, then clones the migrated database
with its schemas, seed data and migration history. PostgreSQL locks coordinate
template creation across test binaries. Changed migrations build a new
template.

With Docker, retain the server for the suite so all tests on it reuse the
container. When the last server or database handle drops, the container and
its databases are removed. With `UNDERLAY_TEST_DATABASE_URL`, use a disposable
Postgres server, a direct connection to the `postgres` maintenance database
and a role with `CREATEDB` and the privileges needed for the migrations.
Call `TestDatabase::cleanup` to close the pool and drop each test database.
Call `TestDbServer::clear_templates` after suites finish to remove cached
templates owned by that role, including those from old migration sets.

See the [crate docs](../../../rust/crates/underlay-testing/src/lib.rs) for
an example.

### Rich-state API rule

Apps with heavier migration/state posture may expose additional test DB or
managed-suite flows.

Example:

- an app-owned managed DB suite with setup and teardown

Rules:

- richer suites are allowed and often necessary
- they extend the baseline; they do not replace the boring `health` and
  `validate` story

### Admin and front minimum posture

Every normal SvelteKit admin or front package should prove at least:

- sync step
- `svelte-check`
- build in `validate`

Observed shared posture:

- `health` -> `check`
- `validate` -> `check` + `build`

Rules:

- this is the minimum merge-ready baseline for normal app shells
- package-local `dev`, `check`, `build`, and `validate` should remain obvious

### Admin and front strong target posture

The stronger target for mature app shells is:

- sync + typecheck + build
- lint when the app already owns a stable lint posture
- component or workflow-shell tests where shared UI/runtime behavior is the
  point of risk

Rules:

- do not require every app shell to have large test suites before the baseline
  is healthy
- do require component/workflow tests when shared Underlay behavior is being
  extended or normalized

### TS mock rule

Use the shared HTTP client mock when testing shared runtime, command, pattern,
or template behavior that depends on the `HttpClient` seam.

Rules:

- prefer `createMockHttpClient()` over ad hoc command mocks when the shared
  client contract is what matters
- app-local mocks are still allowed when the shared mock does not fit the test
  shape, but they should not replace it by default

### Minimum versus strong posture rule

Minimum posture means the app is on-contract for ordinary development.

Strong posture means the app proves more:

- DB-backed test suites
- HTTP route tests
- lint and guardrails
- component/workflow-shell tests
- managed test DB orchestration

Rules:

- audits should classify an app as minimum versus strong, not just “tested” or
  “untested”
- minimum is acceptable for smaller or earlier app surfaces
- strong is expected where the app owns more critical shared behavior

## What Good Looks Like

Good outcomes:

- `health`, `validate`, and `qa` mean roughly the same thing across repos
- API packages own DB and route proof posture
- admin/front packages own sync, typecheck, and build posture
- shared harnesses are used when they fit
- stronger apps extend the baseline without redefining it

Bad outcomes:

- `health` is expensive and mistrusted
- packages duplicate custom DB/server harnesses unnecessarily
- some apps rely only on build while others silently assume route or component
  proof with no contract saying so
- app-local mocks drift from the shared client seam

## Questions This Contract Should Settle

- What is the minimum proof expected for a normal Underlay API package?
- What is the minimum proof expected for a normal admin or front package?
- When should shared DB, HTTP, and client harnesses be used?
- How should audits describe minimum versus strong test posture?

## Assessment State

Assessed 2026-08-26 by `g09.036`; initial verdict: `drifting`.

The minimum-versus-strong distinction holds. Fourteen runtime packages meet the
minimum, some API and front packages are strong, and some APIs drift because
their health routes omit an API build/check baseline. One managed suite was
sound at package QA but root QA did not reach it.

Shared harness findings:

- `TestDb` remains sound for single-schema shared-crate tests, but its generated
  schema cannot isolate the fixed named schema sets used by all five apps
- the operator selected app-owned whole-app fixed-schema suites at `g09.044`;
  no generic multi-schema or database-per-test design is implied
- `TestServer` now has one bounded Underlay Reference health-route proof; no
  fleet-wide rewrite is implied
- `createMockHttpClient()` now proves structural compatibility by extending the
  exported `HttpClient`; the app-local compatibility cast is removed

See
`g09.036 - Testing Posture Contract Assessment`.

Repair state: `conforming` after `g09.037`–`g09.044`. The six-root proof,
minimum-versus-strong classifications, and operator-owned DB boundary are in
`g09.044 - Migration And Testing Fleet Closeout`.

## Next Task

Assess bootstrap, runtime assembly, and access-model contracts through
`g09.045`. Keep fixed-schema whole-app suites app-owned unless later evidence
justifies a separate shared-lifecycle design.
