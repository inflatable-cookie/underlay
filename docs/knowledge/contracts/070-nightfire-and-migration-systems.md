# Contract: Nightfire and Migration Systems

Status: active
Owner: repo maintainers
Depends on: `040-storage-blob-and-media-systems.md`, `050-media-library-and-usage.md`, `060-jobs-events-and-operator-systems.md`

## Purpose

Define the shared structured-content contract Nightfire owns and the migration
and integration contract Underlay owns across:

- the durable Nightfire value and block protocol
- the generic Nightfire strategy, registry, and validation seams
- the generic TS editor, renderer, validator, and strategy-loading shell
- the deterministic migration-core pipeline, bundle, replay, and governance
  model

This contract does not define app-local block types, editorial flows, field
inventories, migration mappings, or product-specific content UX. Those sit on
top of this shared protocol and are owned by consuming apps.

## Sources of Truth

Primary:

- standalone repository `github.com/inflatable-cookie/nightfire`, root npm
  package `@inflatable-cookie/nightfire`, and Rust crate `nightfire`
- [`rust/crates/underlay-devtools/src/migration/mod.rs`](../../../rust/crates/underlay-devtools/src/migration/mod.rs)
- [`rust/crates/underlay-devtools/src/migration/pipeline.rs`](../../../rust/crates/underlay-devtools/src/migration/pipeline.rs)
- [`rust/crates/underlay-devtools/src/migration/plugin.rs`](../../../rust/crates/underlay-devtools/src/migration/plugin.rs)
- [`rust/crates/underlay-devtools/src/migration/context.rs`](../../../rust/crates/underlay-devtools/src/migration/context.rs)
- [`rust/crates/underlay-devtools/src/migration/manifest.rs`](../../../rust/crates/underlay-devtools/src/migration/manifest.rs)

Supporting:

- [`docs/usage/migration/000-state-layout-and-effigy.md`](../../usage/migration/000-state-layout-and-effigy.md)
- [`040-storage-blob-and-media-systems.md`](040-storage-blob-and-media-systems.md)
- [`050-media-library-and-usage.md`](050-media-library-and-usage.md)
- [`docs/knowledge/architecture/010-package-map.md`](../architecture/010-package-map.md)

The standalone Nightfire repository owns both the Rust wire model and
TypeScript/Svelte implementation. Their shared conformance fixtures must agree.
Underlay compatibility facades never become another authority.

## Contract Goal

Nightfire should provide one reusable content system while Underlay provides
its media, HTTP, and migration integration with clear seams:

- content values have a stable durable wire shape
- block strategies constrain what a field may contain without hard-coding
  product schemas into the shared layer
- editor and renderer runtime is pluggable by schema and block type
- migration runs are deterministic, resumable, auditable, and replayable
- AI or human decisions made during migration become durable run artifacts, not
  hidden side effects

The goal is shared protocol and discipline, not a universal CMS.

## Shared Boundary

### Nightfire durable value protocol

Standalone Rust crate `nightfire` owns the canonical structured-content value
model. The `underlay-nightfire` Rust facade is retired.

Core pieces:

- `SchemaId`
- `NightfireValue`
- `BlockData`
- `Block`
- `BlockVersions`

Rules:

- every stored Nightfire value carries a `schema` and a `blocks` array
- the durable envelope is `{ schema, blocks: [ { id, type, version, data } ] }`
- cardinality is a strategy rule (`len == 1` for singles), not a field shape
- there is no sibling `block` field and no envelope `hash`
- block ids are auto-assigned `nf_<uuid7>`
- schema ids are unversioned: `<namespace>:<context>/<field>`
- readers resolve stored values with exactly two lookups: strategy →
  cardinality + allowed types; block type+version → current implementation
- unknown block types and unknown versions fail closed

### Nightfire block and version seam

Block implementations are app-extensible but must fit one shared export model.

Rules:

- block types are stable string ids, not Rust type names
- block version support is explicit through `VERSIONS` / `BlockVersions`
- the first `VERSIONS` entry is the current implementation; remaining entries
  stay readable via registry-declared coercion
- export shape must stay serializable and portable across Rust and TS callers
- Nightfire owns the generic `BlockData` envelope, not the application block
  payload schema inside `data`

### Nightfire strategies and registries

Nightfire owns the generic field-strategy model.

Core pieces:

- `NightfireStrategy<C>`
- `StrategyCardinality`
- `MultiConfig`
- `BlockRegistry<C>`
- `StrategyRegistry<C>`

Rules:

- strategies define allowed block universe for a field, not editorial policy
- cardinality is first-class shared state: `Single` or `Multi`
- multi-block limits belong in strategy metadata, not ad hoc editor code
- strategies may constrain by allowed block types and allowed categories
- apps register concrete schemas, block builders, and strategies into the
  shared registries

### Nightfire validation seam

Nightfire owns the generic structural validation path.

Core pieces:

- `validate_nightfire_value()`
- `NightfireValidationError`

Rules:

- validation checks unknown strategy, cardinality, allowed categories, allowed
  types, block registration presence, and supported block versions
- validation is structural and strategy-bound
- v1 envelopes (`block`, `hash`, `document: []`) are rejected, not converted
- app-specific semantic rules inside block payloads belong in block-local
  validators, not in the shared Nightfire core

### Nightfire block media extraction seam

Underlay no longer wraps Nightfire or ships a Nightfire-specific media walker.
`underlay_storage::media::nightfire` and the `nightfire` feature on
`underlay-storage` are removed.

Rules:

- `underlay-storage` keeps the format-agnostic
  `StructuredContentMediaExtractor`, `StructuredContentWalker`, and
  `sync_media_usages_for_record(...)` seams
- consumer apps using Nightfire 1.0 walk documents directly via
  `Opened::walk` / `Checked::walk`, emit `MediaUsageEdgeInput` values, and
  reconcile them through `sync_media_usages_for_record(...)`
- consumer apps keep block-specific media extraction beside their block
  definitions instead of scattering payload-specific JSON heuristics through API
  layers

### Standalone Nightfire language tranches

The standalone Nightfire repository owns the Rust durable protocol and generic
TypeScript/Svelte surface together. It separates implementation under `rust/`
and `ts/`, with shared root wire fixtures. During migration, Underlay re-exports
both released implementations from historical surfaces without changing
behavior.

Core pieces:

- `NightfireEditor`
- `NightfireRenderer`
- `SlashCommandPalette`
- `registerSchema()`
- `registerBlockEditor()`
- `registerBlockRenderer()`
- `registerBlockValidator()`
- `configureNightfireStrategies()`
- `createNightfireStrategiesContext()`
- `getStrategy()`
- `validateNightfireValue()`
- `prepareNightfireForSave()`

Rules:

- TS editor and renderer runtime is registry-driven by `schema` and `type`
- the TypeScript root package is published to npm from its own repository;
  consumers pin the released npm version, not a Git tag
- the root Cargo workspace exposes crate `nightfire` from an immutable Git
  tag; Rust and npm manifest versions stay synchronized
- focused subpaths separate core, renderer, editor, markdown, registries,
  strategies, validation, and media helpers without creating multiple sibling
  packages that the Git dependency model cannot install independently
- `core` and pure validation subpaths are framework-free; registry modules may
  use erased Svelte component types, while strategy context, renderer, and
  editor subpaths may use Svelte. Renderer imports cannot pull editor code or
  registration side effects
- the package has no dependency or peer dependency on Underlay, SvelteKit,
  Vite, bits-ui, lucide-svelte, zod, or `smol-toml` unless extraction evidence
  proves a direct generic need and planning is reopened
- apps own actual block editors, renderers, and validator functions
- strategy loading is an app-supplied fetch seam with shared caching/context
  behavior
- when strategy data is available, it is the primary authority for field mode
  and default block behavior
- local schema registration is only a compatibility/editor-bootstrap fallback
  and must not override fetched strategy truth
- TS validation may normalize or scrub block payloads before save, but it does
  not replace server-side structural validation
- markdown and media helpers are retained convenience registrations over the
  same registry model, not a separate content protocol
- browser, SSR, and Tauri sanitization must remain safe and equivalent; the
  extraction may change sanitizer packaging only after explicit malicious-HTML
  and dependency-graph proof

### Extraction and compatibility rules

- Underlay has zero Nightfire dependency, peer dependency, Rust feature, or
  TypeScript subpath export
- `underlay-nightfire`, `underlay_storage::media::nightfire`,
  `underlay_core::validation::nightfire_validation_to_app_error`, and all
  `@inflatable-cookie/underlay/nightfire/*` subpaths (including `editor`,
  `media`, and `content-card`) are retired
- consumer apps depend on Nightfire 1.0 directly (`nightfire` and
  `@inflatable-cookie/nightfire/*`), own their media-picker context, block
  editor, `ContentCard`-style wrapper, error conversion, and `Opened::walk` /
  `Checked::walk` media extraction

### Ownership split for content features

Nightfire owns:

- the durable value shape
- block export envelope
- schema/strategy/registry model
- generic editor/renderer/validator registration seams
- strategy-loading runtime shell
- document walking (`Opened::walk` / `Checked::walk`)

Underlay owns only the format-agnostic media usage-edge sync contract
(`underlay_storage::media`) and the deterministic migration pipeline
(`underlay_devtools::migration`).

Apps own:

- direct Nightfire 1.0 dependencies (`nightfire` and `@inflatable-cookie/nightfire/*`)
- schema inventory and block payload schemas
- concrete block editors/renderers, media-picker context, and display wrappers
- error mapping from Nightfire validation errors to `AppError`
- `Opened::walk` / `Checked::walk` extraction into `MediaUsageEdgeInput`
- slash-command sets, editorial workflow, publish rules, and moderation rules

## Migration-core boundary

### Pipeline model

`underlay_devtools::migration` owns the shared deterministic migration discipline.

Core pieces:

- `MigrationOrchestrator<S, P, D, A>`
- `LegacySource`
- `MigrationPlugin`
- `DecisionResolver`
- `AssetResolver`
- `MigrationContext`
- `RunMetadata`
- `PipelinePolicy`

Pipeline stages:

- `Extract`
- `Normalize`
- `Transform`
- `Decide`
- `Materialize`
- `Assets`
- `Verify`

Rules:

- the stage order is shared contract, not app convention
- plugins supply domain-specific mapping logic inside the shared orchestration
  model
- orchestration owns stage sequencing, checkpointing, and run lifecycle
- migration code must remain replayable and evidence-producing, not one-shot
  import glue

### Stage artifact contract

Underlay owns the shared stage handoff model.

Core pieces:

- `LegacyRecordBatch`
- `NormalizedBatch`
- `TransformBatch`
- `DecisionOutcome`
- `MaterializeResult`
- `AssetResolution`

Rules:

- each stage produces durable artifacts that the next stage can consume or
  audit
- stage artifacts must be serializable enough to support run stores, recovery,
  and bundle output
- decision and asset stages are explicit shared phases, not hidden callbacks

### Decision governance and provenance

Migration decisions are first-class shared artifacts.

Core pieces:

- `DecisionReusePolicy`
- `DecisionFingerprintInput`
- `DecisionProvenance`
- `AiThresholdPolicy`
- decision memory, journals, and integrity/reporting exports from the crate

Rules:

- reuse policy is explicit: `Strict` or `Compatible`
- decisions must retain provenance such as `Rule`, `Ai`, or `Human`
- AI acceptance thresholds belong in run policy, not scattered caller code
- decision artifacts must be stable enough for replay, audit, and later review

### Bundle, manifest, and replay contract

Underlay owns the portable migration bundle model.

Core pieces:

- `BundleManifest`
- `SourceTableManifest`
- `AssetManifestItem`
- `StageManifest`
- `DecisionPolicyConfig`
- `ReplayContract`
- OCI validation/layout exports from the crate

Rules:

- bundles are portable evidence for replay and verification, not optional debug
  output
- replay contract must preserve enough identity and policy information to rerun
  materialization without re-scraping mutable legacy systems
- bundle manifests track staged assets, transformed payloads, and decision
  policy inputs together

### Run-store, verification, and recovery contract

Migration runs are resumable and inspectable by contract.

Rules:

- checkpoints, snapshots, and run metadata are retained shared surfaces
- verification and integrity gates are first-class stages, not post-hoc tests
- drift detection and recovery advisories belong to the shared migration layer
  because they govern replayability and safety

### App state layout and Effigy boundary

Underlay owns the shared source-root policy for Underlay-based sites. Effigy
owns execution of the state, artifact, capture, and deploy commands that operate
against that policy.

Canonical usage policy:

- [`docs/usage/migration/000-state-layout-and-effigy.md`](../../usage/migration/000-state-layout-and-effigy.md)

Rules:

- app state inputs and replay artifacts should live under one stable `state/`
  root unless a repo has a documented compatibility reason
- schema migrations, static seeds, dev overlays, legacy imports, captures,
  runtime reports, and scratch tools must be named as separate concerns
- Effigy config may point at app-owned tasks and artifacts, but app semantics
  remain outside Effigy
- generated OCI artifacts may be Effigy-staged and digest-pinned, but the app
  owns the transform/import logic that created them
- Underlay documents the implementation shape for Underlay-based sites; Effigy
  docs document the tool surface
- consumer app docs remain responsible for app-specific migration and
  reconciliation behavior

## Integration Boundaries

### Relationship to storage and media

`040` owns DB/blob/media lower mechanics. `050` owns the higher media library
and usage-graph contract. This contract depends on both but does not redefine
them.

Rules:

- Nightfire may reference media blocks, but media identity and usage-edge sync
  stay governed by `050`
- migration-core may stage assets and bind media replay artifacts, but blob and
  media storage semantics stay governed by `040` and `050`

### Relationship to jobs and operator systems

Long-running migration execution may use the shared operator systems from `060`,
but the migration discipline itself is defined here.

## Invariants

- Nightfire durable content must be schema-tagged
- block identity is the assigned `nf_<uuid7>` id; the envelope carries no content hash
- strategy cardinality must agree with stored value shape
- registry-based extension points must stay app-extensible and project-agnostic
- server-side validation remains authoritative over TS convenience validation
- migration runs must emit durable evidence across stage boundaries
- decision provenance must be explicit whenever a non-trivial decision is
  retained for replay or audit
- replayability beats convenience when pipeline design choices conflict

## Known Drift To Assess Later

- Generic protocol and runtime drift is owned and assessed in the standalone
  Nightfire repository. Underlay has no Nightfire dependency or wrapper surface
  left to assess.

Resolved assessment:

- `g06.183` confirmed `050-media-library-and-usage.md` is now an active
  contract, so the media-linked content authority stack no longer has a stale
  proposed-contract label in active file state.
- Format 5b removed Underlay's Nightfire dependency, Rust media walker,
  validation error converter, and `@inflatable-cookie/underlay/nightfire/*`
  exports once consumer apps adopted Nightfire 1.0 directly.

## Assessment Questions

- is the current format-agnostic media usage-edge sync boundary in
  `underlay_storage::media` sufficient for Nightfire 1.0 consumers using
  `Opened::walk` / `Checked::walk`
- does migration-core still need every retained subsystem it exports, or has
  some of that surface become too broad for a shared foundation crate
- do the decision-memory, audit, and replay artifacts actually fulfil the goal
  of deterministic, reviewable migration runs in practice
