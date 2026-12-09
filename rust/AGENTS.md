# AGENTS (Underlay Rust)

Refines the root `AGENTS.md`; it still applies. This file covers what is
specific to `rust/`.

## Scope

One Cargo workspace, with `underlay-*` crates under `rust/crates/`, all published
together on the `rust-v` train at a single `[workspace.package]` version. Crates are layered: a small
foundation (`underlay-core`, `underlay-config`), then
capability crates (`underlay-http`, `underlay-auth*`, `underlay-media`,
`underlay-jobs`, `underlay-blob`), then Postgres adapters (`*-postgres`) and
tooling (`underlay-devtools`, `underlay-testing`).

## Hard Rules

- A crate names its layer. Adapters depend on their capability crate, never the
  reverse, and no runtime crate depends on `underlay-devtools`.
- Shared dependency versions live in `[workspace.dependencies]` in the root
  `Cargo.toml`. Add a version there, not in a member manifest.
- MSRV is 1.97.1, declared once at `[workspace.package]`. Do not use a newer
  language or `std` API without an explicit version-policy decision.
- The lint baseline is `[workspace.lints.clippy]`; crates opt in with
  `[lints] workspace = true`. `effigy rust:clippy` denies warnings.
- `Debug` must not render credentials, bearer tokens, or other protected data.
  Write a manual `Debug` that redacts the secret field, as `DbConfig`,
  `JwtConfig`, and `GoogleOAuthConfig` already do.
- Public API changes are consumer changes. Check
  `docs/knowledge/contracts/122-rust-public-api-inventory.md` for the crate's
  classification before altering a signature, trait, or visibility.

## Validation

```bash
effigy rust:check    # oxide check --workspace --all-features
effigy rust:clippy   # oxide clippy --workspace --all-targets --all-features -- -D warnings
effigy rust:each-feature  # isolate each library feature and the no-default build
effigy rust:weight        # check each feature against its weight.toml
effigy rust:test     # full Rust workspace
effigy rust:test -- -p underlay-a -p underlay-b
effigy rust:test -- -p underlay-config -- some_test
effigy rust:test:db  # ignored Docker/Postgres tests across the DB crates
effigy rust:test:db -- -p underlay-db -- some_test
```

Ordinary local Rust routes go through Oxide; there is no plain-Cargo `:cargo`
sibling. A tool that runs Cargo itself (Tarpaulin) runs
`oxide exec -- <tool> …`. See
`../docs/knowledge/contracts/123-local-rust-routing-and-scratch-placement.md`.

`underlay-db`'s Postgres integration target is `#[ignore]`d and needs a Docker
runtime. Pass `UNDERLAY_TEST_DATABASE_URL` to point the shared `TestDb` harness
at a disposable database instead of a `testcontainers` container:

```bash
effigy rust:test:db -- -p underlay-db
UNDERLAY_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres \
  effigy rust:test:db
```

The selector passes `--lib --tests`, so libtest's `--ignored` reaches ignored
unit and integration tests and skips doctests, whose ignored examples are prose
rather than runnable proof.

## Source of Truth

- [`../AGENTS.md`](../AGENTS.md)
- [`../docs/knowledge/contracts/122-rust-public-api-inventory.md`](../docs/knowledge/contracts/122-rust-public-api-inventory.md)
- [`../docs/knowledge/contracts/023-release-and-compatibility-rollout.md`](../docs/knowledge/contracts/023-release-and-compatibility-rollout.md)
- [`../docs/knowledge/architecture/020-reference-grade-underlay-architecture.md`](../docs/knowledge/architecture/020-reference-grade-underlay-architecture.md)
