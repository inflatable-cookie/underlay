# Contract: Release and Compatibility Rollout

Status: active
Owner: repo maintainers
Depends on: `001-working-rules.md`, `022-testing-posture-and-shared-harnesses.md`, `024-new-app-bootstrap-and-bring-up.md`, `027-api-canonical-path-cutovers-and-compatibility-retirement.md`, `111-consumer-template-adoption-and-exception-policy.md`

## Purpose

Define how shared Underlay changes should roll through the consumer fleet.

This contract covers:

- when a shared change needs an explicit rollout plan
- compatibility alias and deprecation-window posture at the fleet level
- cross-repo rollout order
- released Git-tag consumer pins, hold-back, upgrade, and rollback, plus the
  temporary commit-pin exception below
- the Svelte peer range consumers must satisfy
- release-note and upgrade-note expectations
- proof required before a compatibility surface can be retired

It does not redefine API path cutover mechanics. That stays in `027`.
It does not redefine workspace topology or bootstrap. That stays in `024`.

## Sources of Truth

Shared release and upgrade guidance:

- [`024-new-app-bootstrap-and-bring-up.md`](024-new-app-bootstrap-and-bring-up.md)
- [`docs/guides/030-underlay-integration.md`](../../guides/030-underlay-integration.md)
- [`docs/guides/040-rust-backend.md`](../../guides/040-rust-backend.md)
- [`docs/guides/190-upgrade-compatibility.md`](../../guides/190-upgrade-compatibility.md)
- [`docs/guides/200-project-sync.md`](../../guides/200-project-sync.md)
- [`docs/guides/code/190-upgrade-compatibility/feature-upgrade-note-template.md`](../../guides/code/190-upgrade-compatibility/feature-upgrade-note-template.md)
- [`docs/guides/code/190-upgrade-compatibility/release-log-upgrade-block-template.md`](../../guides/code/190-upgrade-compatibility/release-log-upgrade-block-template.md)
- [`package.json`](../../../package.json) `peerDependencies.svelte` — declared Svelte peer range

Prior rollout and retirement evidence:

- the `g01` roll-up in Git history (consumer-upgrade communication evidence)
- the `g05` roll-up in Git history (Rust runtime contract audit evidence)
- [`027-api-canonical-path-cutovers-and-compatibility-retirement.md`](027-api-canonical-path-cutovers-and-compatibility-retirement.md)
- [`111-consumer-template-adoption-and-exception-policy.md`](111-consumer-template-adoption-and-exception-policy.md)

Consumer fleet:

- `underlay-reference` is the in-repo proof app. Every other live consumer
  records its own pin and rollout state in its own repository; this repository
  keeps no consumer list.
- A retired consumer receives no rollouts. Mentions of one in historical
  records are evidence, not current fleet membership.
- The rollout boundary for a live consumer is its repository root and its
  affected child packages.

## Contract Goal

Underlay should make cross-repo rollout boring.

A normal shared change should not leave teams guessing:

- whether a compatibility alias is needed
- whether the change is additive, deprecating, or breaking
- which repo should move first
- how long an old surface may stay live
- what proof is required before retirement

The goal is one declared fleet-rollout posture instead of case-by-case
judgment.

## Scope Boundary

In scope:

- shared TS, Svelte, Rust, config, migration, and docs changes that affect
  consumer apps
- the declared Svelte peer range
- compatibility windows
- released Git-tag consumer pins, hold-back, upgrade, and rollback, plus the
  temporary commit-pin exception below
- release and upgrade-note expectations
- rollout order across Underlay and its live consumer repos
- retirement proof for deprecated shared surfaces

Out of scope:

- app-internal release process
- registry-publishing mechanics
- CI implementation details
- one-off emergency fixes that do not change consumer obligations
- workspace topology and bootstrap; those stay in `024`

## Shared Boundary

### Rollout-plan trigger rule

A change needs an explicit rollout plan when it alters:

- public APIs
- public exports or import paths
- configuration keys or required env/config structure
- migrations or database bring-up posture
- recommended integration patterns
- shared page, workflow, or runtime ownership rules

Rules:

- do not treat consumer rollout planning as optional follow-up work
- add `Consumer Upgrade Impact` in the active roadmap batch
- ship the upgrade note or compatibility note in the same batch

### Impact classification rule

Every consumer-affecting shared change must be classified as one of:

- `additive`
- `deprecation`
- `breaking`

Rules:

- use `additive` when adoption is optional and no existing caller breaks
- use `deprecation` when the old surface still works temporarily but has a
  declared replacement and sunset plan
- use `breaking` when consumers must change code or config to stay working

### Compatibility window rule

Compatibility windows are allowed only when they buy real fleet safety.

Allowed reasons:

- server and client cannot cut over atomically
- multiple consumer repos need staged adoption
- config or migration transitions need dual-read, dual-route, or warning-first
  posture

Rules:

- compatibility windows must be explicit, not implied
- write concrete dates when a deprecation window or sunset exists
- do not keep aliases or compatibility exports indefinitely because they are
  convenient
- do not stack multiple overlapping generations of fallback surface

### Cross-repo rollout order rule

Default rollout order:

1. land the shared Underlay change
2. add compatibility posture if needed
3. cut and validate the affected Underlay release tags
4. repoint the clearest reference consumer to the new tags
5. repoint the remaining affected consumers
6. update docs and inventories to treat the new surface as primary
7. retire the old surface once consumer proof exists

Rules:

- prefer `underlay-reference` as the first consumer proof when the change fits
  the reference app
- use the most directly affected live app first when the proof is not a good
  fit for `underlay-reference`
- do not retire a surface before the live callers have already moved
- do not bump a consumer pin until the Underlay release tag exists and has
  been validated, except under the temporary commit-pin exception below
- a consumer cannot pin an unreleased shared commit, branch, or local checkout,
  except under the temporary commit-pin exception in
  [Release Posture And Consumer Pin](#release-posture-and-consumer-pin)

### Svelte peer range rule

Underlay's `svelte` peer is `>=5.57.1 <6`, meeting the SvelteKit 3 minimum and
Poodle peer range.

Operator ruling 2026-09-27: Underlay moves its Svelte peer to meet Poodle.
Poodle does not lower its floor to meet Underlay.

Rules:

- `package.json` `peerDependencies.svelte` is the declared range
- raising the Svelte floor is `breaking` for consumers below the new floor
- a Svelte-floor move ships in the next minor release
- do not change the `@sveltejs/kit` peer, or other dependency floors, as a
  side effect of a Svelte-floor move

### Runtime dependency range rule

Underlay declares every runtime dependency as a semver range, never an exact
pin. Consumers that already satisfy the same range resolve one copy of each
package instead of carrying a duplicate next to Underlay's, so a Patch or
minor-level move in a shared dependency is not forced through a new Underlay
tag.

Operator ruling 2026-09-27 (Longhorn planning thread): Underlay moves all its
dependencies to ranges, including Poodle and Nightfire, and ships it as
`v0.10.2`.

Rules:

- every entry in `package.json` `dependencies` is a semver range; no exact
  versions
- the Poodle range is `>=0.6.2 <0.9` and the Nightfire range is
  `>=0.7.1 <0.8 || >=1.0.0-rc.1 <2`; both floors are breaking. Only the
  `@inflatable-cookie/underlay/nightfire/*` subpaths require Nightfire 0.7:
  an app that uses none of them may install Nightfire 1.x, including
  `1.0.0-rc.1`, which drops the `/utils` and `/editor-registry` exports those
  subpaths use. The 1.x arm of the range lets installers resolve; it does not
  make `underlay/nightfire/*` work on Nightfire 1.0. Earlier Poodle versions can load
  an embed host outside its allow-list, and Poodle 0.6.2 adds the interactive
  menu trigger state and returns focus from menus and their dialogs.
  Nightfire 0.7.1 supports Poodle 0.6 and validates embed hosts. Underlay
  develops against the Nightfire 0.7.8 npm package, whose Poodle peer range
  `>=0.4.4 <0.9` accepts Poodle 0.8.3. Nightfire 0.7.8 restyles the editors
  with framed blocks, tinted toolbars and a focus ring that matches Poodle's
  inputs, with no API change; Poodle 0.8.3 is a small fix. Nightfire 0.7.3
  fixes dark text in dark themes;
  0.7.4 closes the slash command palette on an outside press and returns focus
  after a table confirmation is cancelled. The package styles its editor colours
  from the surrounding Poodle theme, so apps import no Nightfire stylesheet.
  The Rust `nightfire` tag stays at `v0.7.2`. Underlay shares Nightfire types
  with its consumers, so a direct Rust `nightfire` dependency must use the same
  tag as Underlay; moving the tag is breaking. Underlay develops against Poodle
  0.8.3, which makes `IconButton` with no `variant` ghost instead of primary and
  flattens buttons, pills, switches, checkboxes, radios, tabs and toggle groups.
  Poodle 0.8.0 removes no props or recipe hooks. Underlay sets an explicit
  `variant` on every `IconButton`, so the new default changes none of them. See
  the [Poodle 0.8.0 release notes](https://github.com/inflatable-cookie/poodle/blob/main/docs/release-notes/0.8.0.md).
  Poodle 0.7.1 moved section titles, table headers and small labels to sentence
  case. Poodle 0.7.0 restyled ListCard, NavCard, SidebarNav, Callout,
  RemediationBanner, EmptyState, ToastStack and OrderBy and retired 11 CSS recipe
  hooks. Underlay sets none of the retired hooks; the `EntityListCard`
  min-width rule and `EntityListToolbar` OrderBy secondary placeholder text rule
  remain compatible with the new look. See the [Poodle 0.7.1 release
  notes](https://github.com/inflatable-cookie/poodle/blob/main/docs/release-notes/0.7.1.md)
  and the [Poodle 0.7.0 release
  notes](https://github.com/inflatable-cookie/poodle/blob/main/docs/release-notes/0.7.0.md).
  Poodle 0.6.6 fixes pages that returned a 500 under `vite dev` when they were
  server-rendered and passed elements into a Poodle component; apps that
  server-render should use 0.6.6 or later. Poodle 0.6.6 also makes muted text
  meet contrast at full opacity in every built-in theme. Focus returns from
  menus, popovers and pickers just after they close in 0.6.5, on top of 0.6.4's
  focus returns for removed dialogs and `ListCard` menus. Underlay does not dim
  Poodle text with its own opacity, and tests that expect focus back after an
  overlay closes wait for it. `createRetainedDialog` stays
  because Poodle 0.6.2 and 0.6.3 still need it. The Poodle peer floor stays at
  0.6.2, so `check:poodle-floor` runs against 0.6.2.
- Underlay components read colours as
  `var(--underlay-color-NAME, <Poodle colour>)` and define no
  `--underlay-color-*` defaults, so Poodle themes and nested `[data-theme]`
  scopes resolve them. Apps delete `--underlay-color-*` mappings onto Poodle,
  replace their own reads of the removed names with the Poodle colour, and keep
  an override only for a deliberate difference using the current names in the
  [upgrade guide](../../guides/190-upgrade-compatibility.md#upgrading-to-0210).
  Fixed colours in component styles fail `effigy health`.
- consumers upgrading must reparse stored Poodle embed results from their
  original input and apply their allow-list again before rendering, because
  results parsed before Poodle 0.6.2 can carry an incorrect provider label
- `bun.lock` holds the newest supported Poodle; `effigy check:poodle-floor`,
  part of `validate`, type checks and component tests the Poodle floor and
  skips the duplicate run when the floor equals the development version
- Poodle and Nightfire are peers; consumers install compatible versions
- Underlay's own `bun.lock` and `Cargo.lock` keep exact resolutions; only the
  declared ranges widen
- the Rust `nightfire` crate follows the matching released Nightfire tag

### Release-note rule

Every consumer-affecting shared batch must ship release-facing upgrade notes.

Minimum output:

- impact class
- affected train tags and the wire or config contract versions they provide or require
- exact consumer actions
- deprecation window or cutoff date when relevant
- validation commands
- links to the changed guides, contracts, roadmap, or logs

Rules:

- use the existing upgrade templates instead of ad hoc rollout prose
- keep the compact release-log block brief and link out when the rollout has
  more than one step
- keep recurring fleet policy in the guide layer, not only in logs

### Validation-before-retirement rule

Do not retire a compatibility surface until the replacement is already proved.

Minimum proof:

- the active callers already use the replacement path, export, config key, or
  template
- the owning repo batch ran the normal validation commands
- the roadmap or inventory records the retirement

Stronger proof when the change is broad:

- one reference consumer proof
- one additional live consumer proof
- explicit upgrade note showing the replacement steps

### Mutation-first and narrow-first rule

Prefer retiring the safest narrow compatibility surface first.

Typical order:

- admin-only writes before mixed reads
- exports/import paths before larger product-flow changes
- thin shell retirements before inner workflow redesigns

Rules:

- keep retirements narrow and legible
- do not mix path, payload, auth, config, and product-flow redesign into one
  opaque batch unless the redesign is truly intentional

## Release Posture And Consumer Pin

The root JavaScript package is npm-private (`package.json` has
`private: true`). Underlay distributes both language surfaces to consumers
through immutable Git tags. The independently versioned Nightfire repository
publishes the TypeScript package `@inflatable-cookie/nightfire` to npm and
exposes the Rust crate `nightfire` from immutable Git tags; neither remains an
Underlay implementation.

The [release procedure](release.md) defines the Rust and TypeScript trains.
From 0.18.0 onward, pin both trains to the same released version where both
are used. Existing pins on the combined 0.13.x releases remain usable.

Use the TypeScript train tag for the root package:

```json
"@inflatable-cookie/underlay": "git+ssh://git@github.com/inflatable-cookie/underlay.git#ts-vX.Y.Z"
```

The only committed standalone Nightfire TypeScript form is the released npm
version:

```json
"@inflatable-cookie/nightfire": "X.Y.Z"
```

The committed standalone Nightfire Cargo form for consumers is:

```toml
nightfire = { git = "ssh://git@github.com/inflatable-cookie/nightfire.git", tag = "vX.Y.Z" }
```

Underlay's own root [`Cargo.toml`](../../../Cargo.toml) intentionally uses the
public HTTPS URL (`https://github.com/inflatable-cookie/nightfire.git`,
allow-listed in [`deny.toml`](../../../deny.toml)) so hosted GitHub Actions CI
can fetch `nightfire` without SSH deploy keys.

Consumers with a local package also named `nightfire` use an explicit key such
as `nightfire-core` plus `package = "nightfire"`.

Bun workspaces import `loadConfig`, `generatePublicConfig` and
`resolveServerApiBaseUrl` from `@inflatable-cookie/underlay/config`.
See the [TypeScript package layers](090-ts-runtime-and-client-orchestration.md#typescript-package-layers)
for peer declarations.

Use one Rust train tag across the Underlay crates in the Cargo workspace:

```toml
underlay-core = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", tag = "rust-vX.Y.Z" }
```

Rules:

- use the paired Underlay tags, and use one released Nightfire npm version
  and one released Nightfire Cargo tag in the consumer
- consume the Nightfire TypeScript package from its released npm version, not
  from a `git+ssh` tag: Bun does not resolve the Nightfire repository's
  annotated tags, so a `...nightfire.git#vX.Y.Z` dependency fails lock
  regeneration
- a consumer cannot pin an unreleased shared commit, branch, or local checkout,
  except under the [temporary commit-pin exception](#temporary-commit-pin)
- holding a consumer back means retaining its previous proven tag (or, during
  the temporary commit-pin window, its previous pin)
- when upgrading, update both train pins where used and refresh their lockfiles, then
  validate from the consumer root
- when Bun cannot find a newly published tag, verify the exact upstream tag
  before using the isolated-cache install procedure in
  [the upgrade guide](../../guides/190-upgrade-compatibility.md#fresh-tags-missing-from-buns-cache);
  preserve the selected tag and review the resolved commit in the root lock
- rollback means retaining or returning to a known-good released tag; during
  the temporary commit-pin window, it means returning to the previous pin
- committed Cargo `path` and JavaScript `file:` edges to Underlay are
  unsupported
- sibling Underlay checkouts remain read-only QA or tooling inputs, or
  untracked local Cargo `[patch]` links. They must never become the committed
  dependency shape
- standalone Nightfire consumers pin a validated Nightfire release directly,
  npm version for TypeScript and Git tag for Rust; they do not depend on
  Underlay merely to reach Nightfire
- the 14 `@inflatable-cookie/underlay/nightfire/*` shims are retired and are no
  longer an active `g12` facade; only `@inflatable-cookie/underlay/nightfire/editor`,
  `@inflatable-cookie/underlay/nightfire/media`, and
  `@inflatable-cookie/underlay/nightfire/content-card` remain exported. They resolve to
  the same released Nightfire implementation and cannot become a fork
- the historical Rust `underlay-nightfire` facade is retired; consumers import
  `nightfire` directly

### Temporary commit pin

Operator ruling, 2026-12-22: while sign-in, messaging, payments, privacy, the
save queue and the API client move into Underlay (lane
`app-plumbing-before-launch`), a consumer may pin an Underlay commit instead of
waiting for a release per piece. This avoids version churn, and Tom does not
need to approve each piece. One Underlay release follows when they have all
landed; the exception ends with that release, and consumers then return to the
tags.

Rules:

- this pin is allowed only for lane `app-plumbing-before-launch`, and it ends
  with that lane's closing release; consumers then return to the tags
- pin only a commit that is on `main` with its CI green; never a branch or a
  local checkout
- write the full commit hash, and pin the same commit on both surfaces:

```toml
underlay-core = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", rev = "<full commit hash>" }
```

```json
"@inflatable-cookie/underlay": "git+ssh://git@github.com/inflatable-cookie/underlay.git#<full commit hash>"
```

- rolling back means returning to the previous pin
- A shared library may depend on `underlay-storage` by release tag over https. A
  consumer using both must redirect that dependency to its own commit, or Cargo
  builds two copies whose types do not match and the workspace contract check fails:

```toml
[patch."https://github.com/inflatable-cookie/underlay.git"]
underlay-storage = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", rev = "<same hash>" }
```

This was tested: with the redirect the lockfile holds one Underlay source;
without it, two.

### Installed contract compatibility

The Rust wire epoch must match the root TS package's wire epoch. The Rust
revision must be at least the TS package's declared `requires`. Rust and any
installed config implementation must share a config epoch. Config revisions
are additive within the same epoch.

In a mixed workspace, install the pinned JS dependencies and resolve the Cargo
lockfile. Run `bun run underlay-workspace-shape . --check-contracts` from the
consumer root. The command reads Cargo metadata and the installed
`@inflatable-cookie/underlay` manifest. It also recognizes historical
standalone config installs during migration.
It discovers a root Cargo manifest or a single Cargo workspace under `apps/`.
Use `--manifest-path apps/api/Cargo.toml` to select the Rust workspace when
needed. Contract declarations first ship with the train tags. Move legacy
Rust and TypeScript pins together when adopting the contract check.

Contract `024` owns the workspace and bootstrap rule that this pin posture
implements. Do not treat a local sibling checkout as a supported application
dependency.

## When A Broad Rollout Plan Is Not Required

An explicit fleet rollout plan is usually not required when the change is:

- additive and unused by existing consumers
- docs-only with no consumer obligation change
- internal refactoring with no export, behavior, or integration drift
- a local consumer fix with no shared-surface impact

Rules:

- still classify the change honestly
- do not claim "internal only" when the public surface or recommended pattern
  changed

## What Good Looks Like

Good outcomes:

- roadmap batches name the impact class and rollout posture clearly
- compatibility aliases are time-boxed and documented
- shared changes move through a visible repo order instead of surprise breakage
- consumers pin train releases whose installed contracts are compatible
- Underlay's Svelte peer matches Poodle's, so installing both is not a peer
  conflict
- hold-back and rollback stay on known released tags (or, during the temporary
  commit-pin window, on the previous pin)
- retirements happen only after caller proof exists
- release logs and upgrade notes tell consumers exactly what to do

Bad outcomes:

- treating npm `private: true` as unreleased
- committed Cargo `path` or JavaScript `file:` Underlay edges
- consumers pinning branches or local checkouts, or unreleased commits outside
  the [temporary commit-pin exception](#temporary-commit-pin)
- Underlay's Svelte peer lagging Poodle's floor
- shared breakage lands with no upgrade note
- aliases stay live with no sunset or inventory
- retirements happen before consumer callers are moved
- broad shared changes are merged with only local-repo proof and no fleet read
