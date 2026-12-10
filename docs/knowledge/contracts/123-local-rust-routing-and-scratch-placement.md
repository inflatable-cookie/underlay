# Contract: Local Rust Routing and Scratch Placement

Status: active
Owner: repo maintainers
Depends on: `022-testing-posture-and-shared-harnesses.md`, `120-tooling-testing-and-contract-artifacts.md`

## Purpose

Durable rules for local-host facts about this checkout:

- which command runs Rust for ordinary local work
- how to compare clean-build times on the shared Oxide pool
- where agent and proof scratch lives

Operator ruling: Tom, 2026-10-25, relayed by Oxide Supervisor. It supersedes the
earlier postponed exceptions and the pre-formal-v0.15 retention of `:cargo`
escape tasks. It does not retroactively qualify earlier recorded results and it
does not authorise replays of them.

This contract covers this repository. Consumer apps keep their own manifests and
their own commands; nothing here asks a consumer to install, adopt or rewrite
anything.

## Sources of Truth

- [`effigy.toml`](../../../effigy.toml) — the effective local route catalogue
- [`rust/scripts/check-coverage.sh`](../../../rust/scripts/check-coverage.sh) —
  external tool routed through `oxide exec`
- [`rust/scripts/test-check-coverage.sh`](../../../rust/scripts/test-check-coverage.sh)
  — fake-tool proof of that route
- [`scripts/test-consumer-conformance-fixtures.sh`](../../../scripts/test-consumer-conformance-fixtures.sh)
  — proof scratch placement
- [`AGENTS.md`](../../../AGENTS.md), [`rust/AGENTS.md`](../../../rust/AGENTS.md)

## Rust routing

Ordinary Rust work runs through Oxide.

The workspace check, Clippy and ordinary test selectors allow Oxide to choose a
local or remote runner. When changing the Darwin extended-attribute code in
the `underlay_storage::blob` local adapter, run the relevant checks on macOS with
`effigy --platform local <selector>`. Run the ignored Docker/Postgres tests on
the host with a local container runtime; `rust:test:db` pins the host runner
for that reason.

- Modeled commands: `oxide check|test|clippy|build|run|fmt`. Effigy selectors
  `rust:build`, `rust:check`, `rust:clippy`, `rust:test`, `rust:test:db`,
  `fmt:rust` and `fmt:rust:check` spell Oxide directly. `rust:test:db` adds
  `--lib --tests -- --ignored --test-threads=1`, so the ignored Docker/Postgres
  tests run without libtest compiling doctests; it selects every DB-test crate
  unless `-p` narrows the set, and pins the host runner because the Docker CLI
  lives there.
- A tool that runs Cargo itself, or needs its own target directory or
  `CARGO_TARGET_DIR`, runs `oxide exec -- <tool> …`. The inner `cargo` word
  belongs to that tool, including Tarpaulin and the feature matrix checker.
- `oxide exec` replaces a `CARGO_TARGET_DIR` inherited by its own invocation
  with `<workspace>/target`. A tool-specific target directory survives only
  when the tool sets it for its Cargo child, through that child's environment
  or an inner Cargo `--target-dir` argument. This also applies to Tarpaulin;
  setting the variable before `oxide exec` does not preserve it (Oxide
  contract correction at `5222f9e`, 2026-10-25).
- Oxide owns build storage, so it refuses `--target-dir` and the build-dir
  config keys.
- The `oxide init` block in `AGENTS.md` is managed; do not restate it.

### Feature and dependency gates

`effigy rust:each-feature` checks each workspace library with defaults
disabled, then enables each Cargo feature individually. It uses
`oxide exec` and library builds so peer package features and dev targets
cannot mask an incomplete feature declaration.

`effigy rust:weight` reads each crate's `weight.toml`. Under `[features]`,
`no-default-features` covers the base build and each Cargo feature has its
own list of allowed direct third-party normal dependencies. The gate uses
`oxide tree` across all targets. An optional `forbidden_prefixes` list
excludes matching packages anywhere in the normal dependency tree.

Both gates run in `validate` and the release gates. Pass crate names after
`--` to run a focused check. On GitHub-hosted runners the gates use the
runner's Cargo toolchain, as the Rust workflow does.

No selector keeps a plain-Cargo `:cargo` sibling. Their removal is the point:
they read as supported local routes and quietly wrote build output into the
checkout's `target/`.

Escape posture:

- The only escapes are operator decisions, recorded on the task that uses them.
- `EFFIGY_OXIDE_ESCAPE=cargo` applies to a routed surface that honours it, such
  as Effigy's own oxide-selector routes. Underlay's catalog routes spell `oxide`
  directly, so they do not read that variable.
- Running Cargo by hand outside Effigy is the manual escape.
- No custom escape wrapper, no silent fallback, no automatic retry on Cargo. A
  missing or refusing Oxide fails the run loudly.

## Comparing clean-build times

A wall-clock clean build is only a number when both sides see the same host
load. Sequential cache-disabled pairs of the same change swung from +75.1 s to
−67.1 s while compiling identical third-party units; one unchanged
`aws-lc-sys` build script alone went 47.8 s → 106.3 s. Starting both fresh
builds together at four Cargo jobs each moved the same comparison to +5.9 s
(170.9 s before, 176.8 s after).

Run the pair as one matched event, one fresh checkout per side:

```bash
export OXIDE_COMPILER_CACHE=off
export CARGO_INCREMENTAL=0

oxide clean                      # each side: private target and slot affinity

( cd "$before" && oxide build -j 4 --locked --all-features --timings ) &
( cd "$after"  && oxide build -j 4 --locked --all-features --timings ) &
wait
```

- `oxide clean`, not `cargo clean`, and the same `-j` on both sides. An
  unmatched job count is a load difference, not a code difference. Four jobs
  each is the recorded figure on this host; keep whatever you pick identical.
- Start both before either finishes. Concurrency is what matches load; it also
  keeps each side from picking up the other's warm slot.
- `oxide clean` does not delete shared slots, so a run can still land warm.
  Read the summary line: `oxide: quick · slot N cold · …`. A `warm` slot reused
  another checkout's artifacts and the pair is not a clean-build comparison.
  Re-run it.

Record per build:

- wall clock, from Cargo's `Finished … in N s` line, plus the Oxide summary
  elapsed time (it includes admission and slot wait, so it is not the compile)
- the `target/cargo-timings/cargo-timing-<stamp>-<hash>.html` path Cargo prints
  for each side, kept as evidence with the result
- unit count and enabled features; run the same `--all-features` and the same
  `rustc` on both sides and state the toolchain
- host load at start from `oxide status`: slots, waiting commands and the
  active-build limit

Read it as a comparison, not a before/after:

- Compare first-party unit times from the two `--timings` reports. Both reports
  list every unit, so compare the units the change touches and the first-party
  total, and leave per-unit noise elsewhere out of the result.
- A swing in an unchanged third-party build script, or in an unchanged
  dependency's own compile, is host noise. Re-run the concurrent pair instead
  of reporting it as a regression.
- A sequential pair is evidence of load sensitivity, not a result. Do not quote
  one alongside a matched-load number.

Briefs that set a wall-clock threshold set it against the matched-load result
for that pair, not against a single sequential run from another host state.

## Remaining Cargo words by class

The current ordinary local Rust route inventory contains no unexplained Cargo
invocation. Cargo still appears where it is the subject or the host:

- hosted CI: `.github/workflows/` and CI examples in guides run Cargo, because
  hosted runners have no Oxide.
- generic consumer recipes: guide snippets that `cd apps/api` and run a consumer
  app's own workspace. These are consumer examples, not this checkout's routes.
- Cargo as subject or metadata: `cargo-tarpaulin` and other `cargo-*` binary
  names, dependency and crate names, `[package]`/`[workspace]` manifest schema,
  `cargo:` build-script directives, release notes and changelog entries about
  Cargo, and workspace-shape checks that read `Cargo.toml`.
- product and fixture behavior: scripts, samples and fixtures whose behavior is
  the thing being proved, plus container/VM guests that build inside their own
  target directory.
- historical records: release, upgrade and sweep records that quote what a past
  run executed, and guides that declare themselves a historical reference for
  retired posture (for example `205-legacy-migration-framework.md`). They are
  evidence, not live instructions. Recheck trigger: reviving such a guide as a
  current route means re-routing its commands through Oxide before it can be
  followed again.

These are classified, not pending migrations. Do not mechanically rewrite them.

## Scratch placement

Use a unique directory under `AGENTS_SCRATCH_DIR` from the ignored
`.agents.local.env` when set; otherwise use system temp via `mktemp -d`.
`.agents.local.env.example` lists the admitted machine-local variables, including
`AGENTS_WORKTREE_CONTAINER_DIR` for worktree placement. Environment values take
precedence over the local file. If the configured scratch directory is missing,
fixture scripts report the path and fall back to `TMPDIR` or system temp.

- Delete only scratch your own run created. Preserve unknown state.
- Evidence records key presence and outcomes, never raw secret values.
- Product-managed temp files are not agent scratch; runtime behavior is separate.

## Proof

- `effigy check:coverage-route` proves the coverage wrapper's Oxide dispatch,
  argument pass-through, stdout/stderr and exit preservation, threshold
  handling, and the missing-`cargo-tarpaulin` refusal, with fake executables and
  no real coverage run.
- `effigy check:consumer-conformance-fixtures` exercises scratch placement end to end locally and in hosted CI.

## Related

- [`022-testing-posture-and-shared-harnesses.md`](022-testing-posture-and-shared-harnesses.md)
  owns testing posture and the coverage threshold.
- [`120-tooling-testing-and-contract-artifacts.md`](120-tooling-testing-and-contract-artifacts.md)
  owns shared tooling boundaries.
- [`023-release-and-compatibility-rollout.md`](023-release-and-compatibility-rollout.md)
  owns consumer-visible rollout.
