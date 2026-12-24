# AGENTS (Underlay)

## Scope

`underlay` is the shared foundation other Inflatable Cookie apps build on:
reusable Rust crates, a typed TypeScript client, retained Svelte workflow and
template shells, and the cross-project guidance that keeps them coherent.

Nothing here is a private implementation detail. Every Rust crate and every
`@inflatable-cookie/underlay/*` subpath export is a published contract that
named consumer apps already import. Assume a change you make here reaches those
apps, and design for the general case rather than the caller in front of you.

## Hard Rules

- Keep shared code generic and project-agnostic.
- Do not move app-specific behavior from consumer repos into Underlay without a
  clear reusable boundary.
- Preserve the separation between `rust/`, `ts/`, `contracts/`, and `docs/`.
- Prefer extracting stable patterns over adding one-off compatibility shims.
- Treat the public Rust crate surface and the explicit TypeScript subpath
  exports as consumer contracts. `docs/knowledge/contracts/122-rust-public-api-inventory.md`
  classifies which Rust APIs are stable, adapter-owned, or internal; check it
  before changing a signature, and follow
  `docs/knowledge/contracts/023-release-and-compatibility-rollout.md` when a change is
  consumer-visible.
- The Rust workspace and TypeScript package share one release version. See
  [release](docs/knowledge/contracts/release.md) for train tags and contract
  versions. Breaking train changes take the minor version. Rust MSRV is
  1.97.1. Do not raise MSRV, change edition, or drop a supported toolchain
  without an explicit decision.
- Treat each live consumer root as the rollout boundary. When config, secrets,
  shared admin surfaces, or retained template behavior change, inspect the root
  and all affected child packages inside that consumer workspace. `underlay-reference`
  is the reference consumer.
- Name no consumer in files, commits or pull requests. Underlay is a public
  repository: use invented examples (Acme, `underlay-reference`) and say
  "consumer apps" when you mean them. Consumer-specific detail belongs in that
  consumer's private repository, not here.

## Knowledge and Planning

Underlay uses the Northstar docs structure (`northstar-docs` skill) for repository knowledge.
The repository holds knowledge and code; Nucleus holds tasks, briefs, status and
outcomes (see the Nucleus skill). Never write task status, handoffs or delivery
logs into the repository.

- `docs/README.md` — docs entry point.
- `docs/knowledge/` — current truth, one owner per fact. Contracts are
  normative; guides only explain them.
- `docs/knowledge/questions.md` — open questions; check here before asking.
- `docs/knowledge/contracts/release.md` — how a release is cut.

When a change alters what is true, update the owning knowledge file in the same
PR. An operator ruling given in conversation goes into its owning file before
the thread ends.

## Papercuts

File small, recurring friction in Nucleus with `papercut.add` (see the
Nucleus skill). The repository holds no papercut file or triage folder.

## Effigy-First Execution

Effigy is the command surface; the contract block at the end of this file
covers how to route by job. What is specific to Underlay:

- Prefer `effigy health` as the day-to-day baseline. `effigy doctor` is useful
  for broader repo scans, but Underlay carries known structural scan findings
  there, so its warnings are not a fresh regression signal.
- Northstar AGENTS reviews use `effigy qa:docs:agent-defaults` here. This repo
  does not ship `check:agent-instructions`.
- Fall back to raw `oxide`, `bun`, or `vitest` only when the needed operation is
  not represented in `effigy.toml`. Rust goes through `oxide` (Cargo with
  managed build storage), never plain `cargo`; a tool that runs Cargo itself or
  needs its own target directory runs `oxide exec -- <tool>`. No selector keeps
  a plain-Cargo `:cargo` sibling. The only escape is an operator decision —
  `EFFIGY_OXIDE_ESCAPE=cargo` on a routed surface that honours it, or Cargo by
  hand outside Effigy — never a silent fallback.
- First-time local bring-up from outside this repo:
  `effigy bootstrap git@github.com:inflatable-cookie/underlay.git`

## Validation

Run what your change touches, then stop. Choose the narrowest Effigy selector
for the change and run each required check once; do not repeat a passing run.

```bash
effigy health            # cheap baseline
effigy rust:check        # oxide check --workspace --all-features
effigy rust:clippy       # denies warnings
effigy rust:test         # full Rust workspace
effigy rust:test -- -p underlay-a -p underlay-b
effigy rust:test -- -p underlay-config -- some_test
effigy rust:test:db      # ignored Docker/Postgres tests across the DB crates
effigy rust:test:db -- -p underlay-db -- some_test
effigy fmt:rust:check    # oxide fmt --all --check; read-only
effigy fmt:rust          # oxide fmt --all; mutates the workspace
effigy fmt:ts -- ts/src/client/format.ts        # format the named TypeScript files
effigy fmt:ts:check -- ts/src/client/format.ts  # read-only formatting check
effigy check:coverage-route  # fake-tool proof of the coverage wrapper's Oxide route
effigy test:unit         # vitest, filter {args} to the touched code
effigy test:components   # vitest component config
effigy test:browser      # account flows in Chromium against the real handlers; needs Docker
effigy test --plan       # when the test shape is what you need to know
effigy qa:docs           # docs checks when docs changed
# Use targeted raw tool commands only when Effigy does not cover the path
```

Run full `effigy qa` (`validate` + `qa:docs`) on `main` at Nucleus milestones,
not as a per-task default. Format selectors stay out of health, validate, and
qa; run `fmt:rust:check` when formatted Rust source changed.

TypeScript formatting uses the pinned local Prettier and `.prettierrc.json`.
Pass the changed TypeScript paths explicitly to `fmt:ts` and `fmt:ts:check`.
These selectors do not include Svelte formatting or run automatically in QA.

`underlay-db` Postgres integration tests need a running Docker runtime and are
`#[ignore]`d by default; see `README.md` for the bring-up. Run them with
`effigy rust:test:db` rather than adding `--ignored` to `rust:test`: the
selector adds `--lib --tests`, so libtest's `--ignored` never compiles the
illustrative doctests that are not runnable database proof.

## Scratch Placement

- Use a unique scratch directory under `AGENTS_SCRATCH_DIR` from
  `.agents.local.env` when set; otherwise use system temp via `mktemp -d`.
- Delete only scratch your own run created; leave unknown state where it is.
- Proof output records key presence, never secret values, and no generic `HOME`
  override substitutes for the scratch rule.
- Product-managed temp files are not agent scratch; leave runtime behaviour and
  guest `/tmp` files alone.
- Owner: `docs/knowledge/contracts/123-local-rust-routing-and-scratch-placement.md`.

## Documentation Rules

- Consumer-facing product docs live in `docs/guides/`, `docs/usage/`,
  `docs/patterns/` and `docs/sweeps/`; internal truth lives in
  `docs/knowledge/`.
- Do not leave compatibility shim docs behind when paths or sections change.
- Writing style: `docs/knowledge/contracts/writing-style.md`.

<!-- BEGIN EFFIGY AGENT CONTRACT -->
## Effigy Agent Contract

Use Effigy as the default command surface for supported project work.

Route by job, not by startup ritual:
- use `rg` and the documentation index (`docs/README.md`) for code and docs understanding
- use `effigy tasks` for selector inventory
- use `effigy doctor` for routing ambiguity or repo health
- use `effigy test --plan` when test execution shape matters

Prefer `effigy <task>`, `effigy test`, and the matching built-in surface over
raw package-manager or shell commands when Effigy covers the path. Use
`effigy --json <command>` whenever another agent or tool will consume output.

Effigy guidance is maintained in the installed shared Agent Skill. Read the
installed `effigy/SKILL.md` from one of these user skill roots when using
Effigy-specific agent guidance: `~/.agents/skills`, `~/.codex/skills`,
`~/.claude/skills`, or `~/.cursor/skills`. Resolve symlinks first; aliases to
the same canonical skill directory are one installation. If distinct roots
contain the skill, report the ambiguity and choose one source explicitly.

This repo's `.agents/skills/effigy` copy is optional project-local content,
not the maintained guidance source. Preserve it if it exists; plain init does
not create or refresh it. The named `skill.codex_project` init action is an
explicit snapshot opt-in and may replace files at maintained paths. Named-skill lookup (`effigy skill run <SKILL>/<task>`) still gives an
invocation project's local skill source precedence, as defined by contract 042.

If no installed Effigy Agent Skill is present, say so and suggest
`npx skills add inflatable-cookie/effigy -g`; init does not download or install
skills. A filesystem check cannot prove what an already-running agent loaded;
use a fresh agent context to verify discovery.

Agent Skill guidance and the `effigy` executable are separate channels. A
current skill does not prove the binary on `PATH` is current; check the
resolved executable independently with `command -v effigy` and
`effigy --version`. Heavy selectors route through the Queue/Nucleus scheduler;
Effigy has no local admission capability query.

Do not add a current-directory repo override while already inside the target
repo. Do not edit
`.github/workflows/` or run release mutations unless the user explicitly asks.

Upstream Effigy reference docs (in the Effigy repository, not paths in this
repo):
- [Effigy agent adoption](https://github.com/inflatable-cookie/effigy/blob/main/docs/guides/047-agent-and-cross-repo-adoption.md)
- [Installed skill task sources](https://github.com/inflatable-cookie/effigy/blob/main/docs/knowledge/contracts/042-external-skill-task-runner-contract.md)
- [Heavy validation admission](https://github.com/inflatable-cookie/effigy/blob/main/docs/guides/080-host-wide-validation-admission.md)
- [JSON contracts](https://github.com/inflatable-cookie/effigy/blob/main/docs/guides/017-json-output-contracts.md)
<!-- END EFFIGY AGENT CONTRACT -->

<!-- oxide:begin -->
## Rust commands: use `oxide`

- Write `oxide` wherever you would write `cargo`: `oxide check`, `oxide test`, `oxide run -- <args>`, `oxide add <crate>`.
- Profiles: `quick` (default), `--profile debug` for a debugger, `--release`. Oxide places build output, so it refuses `--target-dir`.
- A `waiting for …` line means another build holds a slot; let it wait. `oxide status` shows the pool, slots and waits.
- Use `oxide clean`, not `cargo clean`.

Managed by `oxide init`; edits between these markers are replaced.
<!-- oxide:end -->
