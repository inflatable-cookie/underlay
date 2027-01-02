# 030 - Underlay Integration

This document explains how to integrate the Underlay foundation library into your new project. Underlay provides cross-cutting primitives that your app composes rather than reimplementing.

## What is Underlay?

Underlay is a reusable foundation that provides:

| Crate | Purpose |
|-------|---------|
| `underlay-core` | IDs, error types, response envelopes, shared query types and opt-in tracing setup |
| `underlay-http` | Axum helpers, CORS, errors, request IDs, and opt-in tracing and metrics |
| `underlay-auth` | Auth boundary and opt-in modules, including Axum extractors and Ed25519 JWT issuance and verification |
| `underlay-db` | SQLx helpers (optional) |
| `underlay-jobs` | Background jobs with opt-in domain events and PostgreSQL outbox processing |
| `underlay-email` | Email with SMTP, SES and Postmark adapters, delivery outcomes and the mail account guard |
| `underlay-delivery` | Service mail, campaigns, automations, in-app messages, stops, consent, unsubscribe and click links, provider events, erasure and export for messages, with their tables |
| `underlay-payments` | Checks and stores payment provider events, keeps payments, refunds, disputes and, if you turn them on, subscriptions right, and tells your app what changed |
| `underlay-privacy` | Lists which tables and columns hold personal data, checks the list against the database, exports one person's data, and deletes old records unless a legal hold keeps them |
| `underlay-storage` | Opt-in blob adapters, media types and media processing |

## How Underlay Enters the Workspace

Underlay is a **released dependency**, not a directory inside your repository.
Both language surfaces resolve the same way: a **pinned release tag** on the
Underlay Git repository. [Contract 023](../knowledge/contracts/023-release-and-compatibility-rollout.md#temporary-commit-pin)
owns the narrow temporary commit-pin exception that applies while the
app-plumbing work lands.

Do not symlink Underlay into the workspace, add it as a Git submodule, vendor
its source, or point a `file:` dependency at a sibling checkout.
[Contract 024](../knowledge/contracts/024-new-app-bootstrap-and-bring-up.md) owns this
rule.

A sibling `../underlay` checkout is still useful for QA scripts and dev mounts,
for example to run conformance checks. That is a tooling convenience
and must never become the committed dependency shape.

## Rust Integration

Declare the crates once in the app-local Cargo workspace at
`apps/api/Cargo.toml`, pinned to a release tag:

```toml
# apps/api/Cargo.toml

[workspace]
members = [
  "crates/core",
  "crates/api",
  "crates/auth",
  "crates/db",
  "crates/infra",
]

[workspace.dependencies]
underlay-core = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", tag = "rust-vX.Y.Z", features = ["telemetry"] }
underlay-http = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", tag = "rust-vX.Y.Z", features = ["openapi", "tracing", "metrics-process"] }
underlay-auth = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", tag = "rust-vX.Y.Z", features = ["axum", "jwt"] }
```

The tag makes the workspace build without a sibling checkout. Keep the Cargo
workspace inside `apps/api`; do not hoist it to the repository root and do not
add `path` dependencies that reach outside the repository.

Develop Underlay in its own checkout with its own independent harness — its
own `effigy.toml`, lockfiles, and checks. Consumer projects do not link to
that checkout: they reference a released git tag, or, while the temporary
commit-pin exception in
[contract 023](../knowledge/contracts/023-release-and-compatibility-rollout.md#temporary-commit-pin)
applies, a commit on `main`. Pick up co-development changes by moving that
pin and refreshing the lockfile, never by committing a `path` dependency or
a machine-local patch.

## TypeScript Integration

Underlay's TS package name is `@inflatable-cookie/underlay`, but source imports
should target explicit subpaths such as:

- `@inflatable-cookie/underlay/client/*`
- `@inflatable-cookie/underlay/runtime/*`
- `@inflatable-cookie/underlay/patterns`
- `@inflatable-cookie/underlay/utils/*`

Depend on a released tag from each consuming package's manifest:

```json
{
  "dependencies": {
    "@inflatable-cookie/underlay": "git+ssh://git@github.com/inflatable-cookie/underlay.git#v0.10.5"
  }
}
```

Pin the tag so the root `bun.lock` stays reproducible. Resolve the dependency
with one frozen install from the repository root:

```bash
bun install --frozen-lockfile
```

Internal packages in the same workspace use `workspace:*` instead:

```json
{
  "dependencies": {
    "@myorg/client": "workspace:*",
    "@myorg/ui": "workspace:*"
  }
}
```

### Workspace-shape conformance

Keep workspace topology drift separate from security conformance. Add a
consumer-owned Effigy task that invokes the published bin entry for both the
topology check and the installed-contract check, then compose it into `health`
or `validate`. This one spelling is the workspace-shape gate
(`qa:workspace-shape`):

```toml
[tasks."qa:workspace-shape"]
run = [
  { run = "underlay-workspace-shape ." },
  { run = "underlay-workspace-shape . --check-contracts" },
]
```

The first step checks the workspace topology; the second checks the installed
Rust and TypeScript contract epochs. Use `--manifest-path apps/api/Cargo.toml`
on the second step to select the Rust workspace when the consumer root holds
more than one Cargo manifest. During co-development against a sibling
`../underlay` checkout, invoke the same entry point with the same arguments
via `bun ../underlay/ts/bin/underlay-workspace-shape.ts`; keep the
`qa:workspace-shape` selector name either way.

The checker enforces one Git root, root `private: true`, a pinned
`packageManager`, explicit workspace paths contained by the Git root, complete
`apps/*` / `packages/*` workspace membership, no declared workspaces outside
those prefixes, one root `bun.lock`, no child lockfiles, no internal `file:`
edges, no committed `file:` Underlay/Poodle dependencies, and `workspace:*` for
internal JavaScript dependencies. Keep security checks in a separate
`qa:security` task; workspace-shape and env-authority checks do not cover
consumer security.

### Security conformance

Underlay provides one generic security checker through both its published
package and the existing checkout script. The package command is additive
under contract 023: consumers can adopt it when they pin a release that
contains the `underlay-consumer-security` bin.

For a released package, invoke the binary through Bun:

```toml
[tasks."qa:security"]
run = "bunx underlay-consumer-security ."
```

The command needs Bun, Bash, ripgrep (`rg`), and Git for the tracked-secret
check, matching the existing consumer tooling used by the checker. It
inspects the current consumer root and does not need an Underlay checkout.
For co-development, the legacy direct shell path remains available:

```toml
[tasks."qa:security"]
run = "bash ../underlay/scripts/check-consumer-conformance.sh ."
```

The packaged and checkout entry points call the same checker. No consumer
change is required to keep using the legacy path; switching to the released
bin is an optional additive adoption. The checker reports bounded list reads,
scoped migration allowances, development-only OpenAPI mounts, and sequential
row-enrichment loops at the specific query, mount or loop. A list/search query
must use its own SQL `LIMIT` or `FETCH` clause, query-builder
`.limit()`/`.take()`, or an explicit ID-set predicate such as `id = ANY($1)`.
A whole-set migration read can use a reasoned
`// conformance: allow bounded-queries: <reason>` comment immediately above
that query statement. OpenAPI mounts must be inside a development environment
branch, or inside an `include_docs` option whose in-repo call sites derive the
option from the development environment or are themselves behind a development
environment guard.

An unannotated Rust loop of the form `for row in rows { ... .await }` is
reported at its own file and line as a possible N+1. Batch the work with
`ANY($1)` or `?include=` where the reads can be combined. An ordered write
sequence, a per-row external call, or an isolated per-row transaction that has
to stay sequential can keep the check enabled with a rule-scoped, reasoned
comment on the line immediately above the loop:

```rust
// conformance: allow row-enrichment-loop: ledger appends must stay in arrival order.
for row in rows {
    append_ledger_entry(pool, row).await?;
}
```

One marker covers exactly one loop, matched case-insensitively on that exact
rule name. Two loop headers that start on the same line are two sites: the
marker covers the first and the second stays reported. A marker with an empty
or missing same-line reason, or a marker that is not immediately above a
detected row loop (for example a stale marker above an unrelated statement or
an in-memory loop), is itself a conformance failure. Accepted sites are
reported with their path, loop line and reason, alongside any remaining
failures. The check skips `target`, and matches the `underlay/`, `tests/` and
`_tests.rs` exclusions against each file's path relative to the consumer root.

Only the `row-enrichment-loop` marker gets this scoped treatment. Every other
check keeps its existing allowance shape and its exact broad text: the literal
`// conformance: allow` waives `per-row-reorder` for a whole file and
`build-env-read` on the line that carries it. A `row-enrichment-loop` marker
never waives another check, even when the marker is differently cased or its
reason quotes `conformance: allow`.

### Env-authority conformance

Keep env/secret inventory separate from workspace topology. Add a consumer-owned
Effigy task that invokes the published bin entry, then compose it into `health`
or `validate`:

```toml
[tasks."qa:env-authority"]
run = "underlay-env-authority ."
```

When Underlay is installed as a released dependency:

```toml
[tasks."qa:env-authority"]
run = "bunx underlay-env-authority ."
```

A sibling `../underlay` checkout can use:

```toml
[tasks."qa:env-authority"]
run = "bun ../underlay/ts/config/bin/underlay-env-authority.ts ."
```

The checker validates `config/env.toml` against source reads, the Effigy
secrets manifest (`infra/secrets.toml` or `effigy.toml`), Render blueprints,
and `config/*.toml` overlays (including environment-neutral `default.toml`).
It never reads `.env` files or secret values. For live process-environment
presence checks, run `underlay-env-authority --live --consumer <name> .` (names
only, never a CI secret requirement). Workspaces still on legacy `.txt` files
can run `underlay-env-authority migrate .` to draft `config/env.toml`.

### Upgrading Underlay

1. bump the pinned tag in every manifest that declares it;
2. run `bun install` from the repository root;
3. bump the Cargo `tag` values in `apps/api/Cargo.toml`;
4. commit the single updated `bun.lock` and `Cargo.lock`;
5. check [190-upgrade-compatibility](./190-upgrade-compatibility.md) for
   breakage expectations.

## Verifying Integration

### 1) Verify Rust Integration

```rust
use underlay_core::Uuid;

#[derive(Debug)]
pub struct MyId(pub Uuid);

impl MyId {
    pub fn new() -> Self {
        Self(Uuid::new_v7())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_generation_works() {
        let id = MyId::new();
        // Underlay Uuid is a UUIDv7 wrapper.
        assert_ne!(id.0.to_string(), "");
    }
}
```

### 2) Verify TypeScript Integration

Underlay’s error envelope shape is:

```ts
import type { ErrorEnvelope } from "@inflatable-cookie/underlay/client/types";

const example: ErrorEnvelope = {
  error: {
    code: "test.ok",
    message: "Test successful",
  },
};
```

## Common Integration Issues

### Issue: "cannot find underlay-core"

Cause: the crate is missing from `[workspace.dependencies]` in
`apps/api/Cargo.toml`, or the member crate did not opt in with
`underlay-core.workspace = true`.

### Issue: a package resolves a different Underlay version than its siblings

Cause: manifests pin different Underlay tags, or a stale child lockfile is
shadowing the root `bun.lock`. Align the tags, delete any child lockfile, and
reinstall from the repository root.

### Issue: "Package path . is not exported from @inflatable-cookie/underlay"

Cause: source code is importing the retired root barrel `@inflatable-cookie/underlay`
instead of an explicit package subpath.

Fix: move the import onto the real package surface:

- `@inflatable-cookie/underlay/client/*`
- `@inflatable-cookie/underlay/runtime/*`
- `@inflatable-cookie/underlay/patterns`
- `@inflatable-cookie/underlay/utils/*`

## Next Steps

Proceed to [040-rust-backend](./040-rust-backend.md).
