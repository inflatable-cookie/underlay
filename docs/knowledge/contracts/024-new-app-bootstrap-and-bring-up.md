# Contract: New App Bootstrap and Bring-Up

Status: active
Owner: repo maintainers
Depends on: `020-http-transport-and-server-boundary.md`, `025-rust-app-runtime-assembly-and-router-topology.md`, `110-admin-template-system.md`, `120-tooling-testing-and-contract-artifacts.md`

## Purpose

Define the single supported workspace topology and bring-up posture for a normal
Underlay app.

This contract covers:

- the normative single-repository workspace shape
- the normative root JavaScript manifest
- package and crate families
- docs authority placement
- Effigy-first bootstrap and bring-up posture
- dependency and local-mount expectations
- minimum day-one config and env surfaces

It does not define detailed route grammar, template APIs, or migration policy.
Those build on top of this layer.

## Sources of Truth

Live workspace evidence:

- `acowtancy` — the proven implementation of this contract: one Git root,
  `apps/cream`, `apps/dairy`, `apps/farmyard`, `packages/cattle-grid`,
  `packages/froyo`, root `docs/`, one root Bun manifest and lockfile, internal
  `workspace:*` edges, and released Underlay/Poodle dependencies.
- `underlay-reference` — the conformant bootstrap fixture after `g09.025`.
- Historical workspace evidence includes `contact-patch`, `compli-me` and
  `songsprout`. [Contract 023](023-release-and-compatibility-rollout.md)
  owns the live rollout roster.

Supporting shared contracts:

- [`025-rust-app-runtime-assembly-and-router-topology.md`](025-rust-app-runtime-assembly-and-router-topology.md)
- [`110-admin-template-system.md`](110-admin-template-system.md)
- [`120-tooling-testing-and-contract-artifacts.md`](120-tooling-testing-and-contract-artifacts.md)

If a consumer workspace diverges from this contract, this contract wins. The
completed rollout spec is retained as historical evidence in Git history.

## Contract Goal

Underlay should make a new app workspace boring to start, with exactly one shape
to copy.

A normal team should not have to rediscover:

- how many repositories a product needs
- which packages belong in the workspace and where they sit
- where docs authority lives
- how Underlay and Poodle enter the dependency graph
- which env and config files must exist on day one

## Scope Boundary

In scope:

- workspace root topology and root manifest shape
- default package families
- root and package README/Effigy posture
- local bootstrap and bring-up flow
- app-local env-manifest and secret-bootstrap expectations
- root-level dev orchestration

Out of scope:

- app domain modeling
- detailed API route shape
- release policy
- migration policy beyond bring-up hooks

## Shared Boundary

### Workspace topology rule

A normal Underlay product is **one Git repository**. Polyrepo layouts are
unsupported.

```text
.
├── apps/
│   ├── api/
│   ├── admin/
│   └── front/
├── packages/
│   ├── client/
│   └── ui/
├── docs/
├── package.json
├── bun.lock
└── effigy.toml
```

Rules:

- one Git root owns the whole product workspace;
- runtime applications live under `apps/*`;
- reusable internal libraries live under `packages/*`;
- docs authority is the root `docs/` directory;
- the root owns one `README.md`, one `effigy.toml`, one `package.json`, and one
  `bun.lock`;
- no nested Git repositories, Git submodules, or child bootstraps inside the
  workspace;
- no symlinked or vendored source copies of Underlay or Poodle inside the
  workspace;
- names may be product-specific, but roles must not become implicit.

Normal package family:

- `apps/<api>` — Rust backend
- `apps/<admin>` — admin SvelteKit app
- `apps/<front>` — optional product-facing SvelteKit app
- `packages/<client>` — shared TypeScript API client
- `packages/<ui>` — optional shared UI package
- `docs/` — docs authority

Allowed naming variation: `apps/farmyard`, `apps/dairy`, `apps/cream`,
`packages/cattle-grid`, `packages/froyo`. The ownership split must still map
back to the family above, and the root README must state which directory plays
which role.

### Root JavaScript manifest rule

The root manifest is the only JavaScript workspace declaration:

```json
{
  "name": "@org/project",
  "private": true,
  "packageManager": "bun@1.3.14",
  "workspaces": [
    "apps/admin",
    "apps/front",
    "packages/client",
    "packages/ui"
  ]
}
```

Rules:

- list only JavaScript packages that own a manifest — a Rust-only app directory
  is not a workspace member;
- use explicit workspace paths, not glob patterns;
- keep `packageManager` and `workspaces` at the root;
- keep exactly one `bun.lock` at the root and no child lockfiles;
- run one frozen root install through Effigy, not per-package installs.

### Rust ownership rule

Rust workspaces stay application-local.

Rules:

- the Rust `Cargo.toml` workspace lives inside the owning `apps/<api>` directory
  when that is its natural boundary;
- do not hoist a Cargo workspace to the repository root to mirror the JavaScript
  workspace;
- Rust crates inside an app use normal in-app path members.

### Dependency rule

Underlay and Poodle are consumed as released dependencies.

Rules:

- pin Underlay per surface using the [released install forms](023-release-and-compatibility-rollout.md#release-posture-and-consumer-pin);
- use `@inflatable-cookie/underlay/config` for Bun workspaces that need
  `loadConfig` or build-time public config. The same package ships the
  `underlay-env-authority` bin;
- depend on Poodle through released package versions;
- use `workspace:*` for internal JavaScript dependencies between `apps/*` and
  `packages/*`;
- do not use `file:` dependencies for Underlay, Poodle, or internal packages;
- sibling Underlay/Poodle checkouts are a QA and tooling convenience only —
  they may back conformance scripts, dev mounts, and machine-local Cargo
  `[patch]` links written by `effigy deps link`, but they must never be the
  committed application dependency shape, and the generated `.cargo/config.toml`
  must stay untracked;
- pin Underlay everywhere it is declared — the release tag, or a temporary
  commit pin under [contract 023](023-release-and-compatibility-rollout.md#temporary-commit-pin) —
  so `bun.lock` and `Cargo.lock` stay reproducible.

### Docs authority rule

Docs authority is the root `docs/` directory.

Rules:

- do not leave docs authority implicit;
- do not split planning authority across a sibling docs repository;
- package READMEs may point at root `docs/` instead of duplicating it.

### Effigy-first root posture

The root workspace uses Effigy as the default command surface.

Expected root loop:

- `effigy tasks`
- `effigy health`
- `effigy test --plan`

Expected common root commands:

- `effigy dev`
- `effigy validate`
- `effigy qa`
- the workspace-owned local state task, such as `effigy state:local`

Rules:

- root tasks own cross-package orchestration;
- keep orchestration in Effigy rather than mirroring it into root package
  scripts;
- the frozen root install is an Effigy task, for example a
  `workspace:js:prepare` task running `bun install --frozen-lockfile`;
- local database and seed state is applied through a workspace-owned Effigy
  state task, not through root-owned DB aliases;
- the API package owns the migration runner and exposes a `migration:*` front
  door; call it from the workspace root through child-catalog routing;
- do not reintroduce root `db:migrate` / `db:reset` aliases. They were retired
  from the live proof's task surface, and a root alias that shadows
  package-owned `migration:*` routing is drift.

### Package-scoped Effigy posture

Package-scoped work runs through the root catalog, not through child repo
selectors.

Rules:

- address a package's tasks by their catalog-qualified selector, for example
  `effigy <package>/dev` or `effigy <package>/check`;
- when running from inside a package directory, run `effigy <task>` plainly;
- never add `--repo .` while already inside the target tree;
- package scripts may remain convenience wrappers, but are not the shared
  posture.

### Bundle and workspace-config rule

When a workspace uses the shared Effigy bundle model, the root `effigy.toml`
declares:

- `bundle.base`
- host/project metadata
- `bundle.dirs`
- local system mounts

Rules:

- `bundle.dirs` maps the real docs/api/client/ui/front/admin ownership split onto
  `apps/*`, `packages/*`, and `docs/` paths;
- there are no child product repositories to declare — a workspace that needs a
  child bootstrap entry for an application or library has not converged on this
  contract;
- declared dev mounts for Underlay/Poodle are tooling mounts and do not change
  the committed dependency shape.

### External inputs and tooling mounts

Sibling checkouts and explicit read-only content inputs are not workspace
children.

Allowed non-workspace inputs:

- a sibling Underlay or Poodle checkout used for QA, conformance scripts, dev
  mounts, or untracked Cargo `[patch]` links written by `effigy deps link`
- an explicit read-only content or data input, such as a sibling corpus mounted
  for import, generation, or review

Rules:

- these inputs must not become JavaScript workspace members;
- they must not introduce nested Git metadata inside the product workspace;
- they must not be committed `file:` dependencies on Underlay or Poodle;
- they must not replace the released Underlay/Poodle dependency shape;
- they are not polyrepo support, nested product repos, or a second docs
  authority;
- name them in bootstrap docs or Effigy mounts when operators need them;
- do not list them in root `workspaces`.

### Bootstrap rule

A new consumer starts from the complete `underlay-reference` workspace,
including its root Effigy config, API, web apps, packages and lockfiles. Copy
it into a new repository without its Git history, rename the app identities,
and select paired released Rust and TypeScript train pins. Refresh and review
the locks after changes, then restore with frozen locks. The
[template quick start](../../../templates/README.md) explains the steps;
[contract 023](023-release-and-compatibility-rollout.md#release-posture-and-consumer-pin)
owns pin compatibility.

Once the consumer repository exists, it supports first-time setup through:

- `effigy bootstrap <repo-url>`
- optional `--start`

Rules:

- bootstrap clones one repository and prepares the whole workspace;
- bootstrap runs the frozen root dependency install;
- after renaming, format the Rust workspace in write mode
  (`oxide fmt --all --manifest-path apps/<api>/Cargo.toml`): renaming changes
  identifier lengths and import order, and the API format check fails
  otherwise;
- bootstrap leaves the workspace ready for immediate health or dev commands;
- `--start` is the explicit opt-in for launching the live dev stack.

### Environment and config rule

A normal workspace exposes at least:

- `config/env.toml` declaring runtime env keys, startup-critical secrets,
  consumers, and vault targets (legacy `config/env-manifest.txt` and
  `config/required-secrets.txt` remain accepted with a deprecation warning
  during migration)
- API config layering notes where the API supports typed config files

Use the [canonical loader order](031-config-and-secrets.md#precedence) for
layered configuration. Static and SSR apps can generate a browser config
module from the same stack during the build.

Rules:

- runtime packages must not rely on undocumented env keys;
- runtime packages must not depend on committed `.env` files;
- admin/front packages document the minimum public env surface;
- API packages document config precedence when they support layered config;
- the static env-authority checker validates `config/env.toml` against source
  reads, secrets manifests, Render blueprints, and `config/*.toml` overlays; it
  never reads `.env` files or secret values;
- live value presence uses `underlay-env-authority --live --consumer <name>`
  (names only) and must not become a CI requirement for material secrets.

### Bring-up rule

A new workspace has one boring bring-up path:

1. bootstrap the workspace, or prepare the already cloned root with its frozen
   install task
2. on first bring-up, create the local secrets vault (`effigy secrets init`;
   re-running it on an existing checkout stops at
   `[error] secrets vault already exists at ...`), then unlock it
   (`effigy secrets unlock`) before starting anything secret-backed
3. start the local services needed by the workspace, then apply local state
   through its Effigy task (the reference uses `effigy state:local`)
4. run `effigy health`
5. run `effigy test --plan`
6. use `effigy dev` or `effigy dev <surface>` for the desired dev stack
7. use the API package's `migration:*` front door through catalog routing when
   schema work is needed

Secrets unlock is once per vault on each machine, not once per session:
`effigy secrets unlock` authorizes secret-backed commands and tasks until
`effigy secrets lock` revokes it. A locked vault refuses secret-backed
startup, e.g. `<vault> is locked: secret input requires an interactive TTY.
Unlock it once with 'effigy secrets unlock', or set
'EFFIGY_SECRET_PASSPHRASE' for this invocation`, so unlock before step 3.
With no TTY for the passphrase prompt, export `EFFIGY_SECRET_PASSPHRASE`
for each prompting command (`init` and `unlock` each prompt headlessly).
The variable is a per-invocation passphrase source and is never stored;
`unlock` run with it still seals the machine-local credential, so later
commands and tasks need no passphrase until `secrets lock`.

Headless services: without a terminal, plain `effigy dev` refuses with a
non-zero exit and a `--headless`/`--detach` hint before it starts or tears
down anything (Effigy `main` at or after `312c75d`; `--plan` still exits 0). Bring the stack up
headlessly with `effigy dev --headless` (follows the run as text in the
foreground; also `EFFIGY_MANAGED_HEADLESS=1`) or `effigy dev --detach`
(starts it in the background), then inspect it with the task-local
`effigy dev status`, `effigy dev logs`, and `effigy dev stop` companions
from another shell.

Rules:

- the root README makes this path obvious;
- package READMEs refine local loops without fighting the root story;
- local URLs, gateway hosts, and container/dev notes belong in the root
  workspace docs when they matter.

## What Good Looks Like

Good outcomes:

- one repository, one root manifest, one lockfile, one docs authority;
- `apps/*` and `packages/*` make every package role obvious;
- Underlay and Poodle arrive as released dependencies with a reproducible lock;
- Effigy is the obvious root and package-scoped loop;
- bootstrap and bring-up do not depend on tribal memory.

Bad outcomes:

- nested Git repositories, submodules, or symlinked source dependencies;
- child `bun.lock` files or per-package installs;
- internal packages or Underlay/Poodle wired with committed `file:` paths;
- a declared JavaScript workspace outside `apps/*` or `packages/*`;
- a `libs/*` directory standing in for `packages/*`;
- treating a tooling mount or read-only content input as a workspace child;
- docs authority spread across repositories or left implied;
- `config/env.toml` missing for runtime apps that read env.

## Questions This Contract Should Settle

- How many repositories does a normal Underlay product use? One.
- Where do applications and reusable packages live? `apps/*` and `packages/*`.
- What is the exact root JavaScript manifest shape?
- How do Underlay and Poodle enter the dependency graph?
- What is the canonical first-run bring-up flow?

## Assessment State

Assessed across Underlay and all six consumer roots by `g09.045` on 2026-08-26.

Verdict: `conforming` after the `g09.046`–`g09.056` repair wave and exact fleet
closeout `g09.054`.

Current closeout state:

- all six roots conform to one Git root, `apps/*` / `packages/*`, explicit root
  workspaces, one root lock, released dependencies, root docs authority, and
  Effigy-first state/migration ownership
- every root carries complete `config/env.toml` authority (or legacy
  `config/env-manifest.txt` + `config/required-secrets.txt` during migration)
- workspace-shape now rejects unsupported workspace prefixes and committed
  `file:` Underlay/Poodle edges; env/secret authority is a separate static
  check
- external read-only inputs and sibling tooling mounts are classified as
  non-workspace inputs

Shared wording and checker coverage were repaired in `g09.046`. Fleet adoption
and proof completed through `g09.054`; all six exact roots pass workspace and
env authority. See the
`g09.045` assessment.
The final exact-head matrix is in the
`g09.054` closeout.

## Next Task

The downstream `g09.058` and `g09.059` route-retirement lanes are complete. No
current repair remains for this contract; re-enter planning before widening it.
