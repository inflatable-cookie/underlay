# Contract: Hybrid Collection Shells

Status: active
Owner: repo maintainers
Depends on: `100-shared-patterns-and-workflow-shells.md`, `110-admin-template-system.md`, `115-admin-resource-api-shapes.md`, `116-canonical-collection-routes-and-query-profiles.md`

## Purpose

Define the missing shared shape between:

- plain page-shaped child collections that fit `EntityList`
- heavier workflow composites that are not really list-shell problems

This contract exists for collection surfaces that are still real browse/manage
lists, but carry enough extra behavior that forcing them onto today's
`EntityList` would either drop capability or produce opaque app-local hacks.

Typical examples:

- root-and-tab hybrid list shells
- constrained list shells with scoped filters and page-vs-tab posture
- list shells that combine browse state with reorder, batch delete, or small
  transform-launch actions

The goal is predictable shared implementation across sites without reducing
function.

## Sources of Truth

Primary shared sources:

- [`100-shared-patterns-and-workflow-shells.md`](100-shared-patterns-and-workflow-shells.md)
- [`110-admin-template-system.md`](110-admin-template-system.md)
- [`115-admin-resource-api-shapes.md`](115-admin-resource-api-shapes.md)
- [`116-canonical-collection-routes-and-query-profiles.md`](116-canonical-collection-routes-and-query-profiles.md)

If these diverge, the shared contract wins. Consumer wrappers are evidence, not
authority.

## Contract Goal

Underlay should support one retained shared collection-shell family for list
surfaces that sit between plain `EntityList` and full app-specific workflow
pages.

This family should cover predictable combinations such as:

- root-page and detail-tab reuse over the same resource family
- constrained scoped browsing, such as category-only or project-only slices
- batch selection and batch actions
- reorder sessions over the same underlying collection
- small transform-launch actions that still behave like list-level actions

The goal is not another generic everything-shell. The goal is one explicit
shared answer for a recurring hybrid capability set.

Current retained shared lower-helper surface:

- `@inflatable-cookie/underlay/runtime/data`
- `createSelectionModeController(...)`
- `buildSelectionTransformState(...)`
- `createLocalReorderSession(...)`
- `createLoadedReorderSession(...)`

Copyable usage reference:

- [`docs/guides/097-autonomous-list-components.md`](../../guides/097-autonomous-list-components.md)
- [`docs/guides/code/097-autonomous-list-components/list-workflow-helpers.ts`](../../guides/code/097-autonomous-list-components/list-workflow-helpers.ts)

## Scope Boundary

In scope:

- hybrid collection shells that are still fundamentally browse/manage list
  surfaces
- root-and-tab shared list components
- list shells that combine:
  - collection browsing
  - selection/batch work
  - reorder
  - small list-level transform launches

Out of scope:

- workflow-heavy composites like activity orchestration pages
- detail pages that only contain one embedded list and otherwise fit
  `EntityList`
- full page-shell concerns already owned by `EntityListPage`
- app-specific domain dialogs or composite workspaces

If a surface is really an app-owned workflow page with multiple interacting
datasets, this contract does not try to absorb it.

## Shared Boundary

### Problem class

The hybrid collection-shell problem appears when all of these are true:

- the surface is still a list, not a bespoke workflow page
- plain `EntityList` does not express the needed behavior cleanly
- more than one consumer is likely to need the same extra behavior mix

Signals:

- root and tab modes share one component
- route/query posture differs by context
- selection, reorder, or transform actions live at list-shell level
- the component owns shell logic, not just card/table rendering

### Capability set

The retained hybrid shape may include:

- shared list content presentation
- scoped constraint inputs from the parent:
  - `categoryId`
  - `projectId`
  - similar resource-family constraints
- optional root-shell header behavior
- optional tab-shell header behavior
- batch selection and batch actions
- reorder sessions and reorder conflict recovery
- small transform-launch actions derived from current selection

It must not assume all of these are always present. The point is one predictable
family, not one mandatory kitchen sink.

### Data posture

Preferred target:

- canonical collection route family
- converged query vocabulary from `116`
- page-shaped collection response from `115`

Compatibility allowed:

- temporary cursor-style runtime pagination where the backend still carries that
  debt explicitly

Rules:

- compatibility posture must stay explicit
- do not hide route/query divergence behind convenience props
- if a hybrid shell still depends on cursor semantics, that should be a named
  input, not an invisible fallback

### Fetch-boundary typing rule

Hybrid wrappers should narrow broad transport DTOs at the fetch boundary before
those values enter shell state.

Rules:

- if an API response carries a broader domain union than the shell actually
  owns, narrow it in the fetch layer with explicit predicates
- do not carry broad API unions through shell-local filters, reorder state, and
  presentation helpers when the shell only supports a smaller domain family
- prefer one typed shell-local entity alias over repeated casts in derived state

Typical shape:

- transport/API layer:
  broad DTO union
- fetch layer:
  explicit domain narrowing
- shell layer:
  typed local entity family such as `Draft | Published | Archived`

This keeps the shell honest after domain splits and stops stale compatibility
branches from surviving in type signatures after the behavior has already
split.

### Relationship to `EntityListPage` and `EntityList`

`EntityListPage` remains the default answer for real browse/manage list
surfaces, including tab lists.

`EntityList` remains the lower-level engine for:

- inline utility lists
- dialog/picker lists
- subordinate embeds where page-shell chrome would be artificial

The hybrid shell family exists only when `EntityList` would otherwise need
unclear or leaky extension points.

Rules:

- do not fork card/table rendering rules unnecessarily
- prefer expanding `EntityListPage` with small honest mode props before
  introducing app-local root-vs-tab divergence
- reuse `EntityList` behavior underneath `EntityListPage` where it still fits
- extract a second retained shape only for the extra shell/workflow layer, not
  for duplicated list primitives

### Root-vs-tab split rule

The first design question for a hybrid wrapper is always:

- should this become:
  - one root shell plus one child shell
- or is there still one legitimate shared shell with context-driven behavior

Rules:

- prefer split shells when root and tab concerns are only loosely related
- keep a shared hybrid shell only when the behavior set is truly the same
  collection capability family in both contexts

### Transform action rule

Transform-launch actions are allowed only when they are still list-level
workflow, for example:

- copy selected items
- move selected items
- open a scoped transform form for current selection

Rules:

- these actions must derive from current list selection or list scope
- they must not pull the shell into a broader multi-step workspace model

## Invariants

- behavior preservation is the acceptance bar
- `EntityList` stays the default for plain child collections
- hybrid collection shells must stay explicitly smaller than workflow-heavy
  composite pages
- route/query convergence still matters even when UI shell behavior is richer
- repeated compatibility wrappers with the same capability set are pressure to
  extract a shared shape, not to tolerate drift indefinitely

## Ownership Split

Templates own:

- shared list-shell composition
- page-vs-tab shell decisions above the raw controllers
- retained shared collection-shell surfaces

Patterns own:

- lower list, pagination, selection, and reorder controllers
- reusable workflow mechanics that the shell composes

Current retained lower helpers in that layer:

- `createSelectionModeController(...)`
- `buildSelectionTransformState(...)`
- `createLocalReorderSession(...)`
- `createLoadedReorderSession(...)`

Apps own:

- resource DTOs
- route wording
- permission policy
- domain-specific transform targets

## Current judgment

Shared lower layer, converged and worth keeping shared:

- selection-mode transition rules and Escape-key exit behavior
- selection-derived transform-launch state
- constrained and loaded reorder session lifecycle and conflict recovery
- constrained collection query assembly (scope ids, search, page/cursor params)
- selection and batch-delete wiring
- list content composition (card grid, reorder list, empty/loading/error
  states)

Not converged, so not shared yet:

- constrained query/filter posture
- root-vs-tab shell composition
- reorder item shaping and presentation-specific display helpers
- heavier autonomous workflow shells

An autonomous workflow shell that multiplexes several domains is out of lane
for this helper adoption wave. Its data loading is domain-specific and
stitched, filtering and client pagination are local, reorder targets vary by
domain and scope, and transform launch depends on both domain and selection.
Do not force such a shell onto `EntityList`, and do not keep treating the
domains as one shell: split at the real shell boundary and keep the remaining
shell for the domains that still share a capability set.

Shell judgment:

- keep extracting shared lower controllers and helpers
- keep `EntityList` as the retained shared shell for plain child collections
- split root shell and child shell over shared lower controllers
- do **not** add a second retained hybrid template shell until at least one
  more consumer family proves the same capability set after lower-controller
  convergence
- treat cursor-style pagination as compatibility debt to reduce, not as a new
  shared default posture

Remaining wrapper differences are app-owned shell concerns: constrained
query/filter combinations, add-link derivation from scoped filters,
page-vs-tab header posture and back-link wording, resource-specific reorder
item shaping, and delete-dialog variants.

### Root-shell concerns

Root-page specific, not child-tab requirements by default:

- page header section and back-link posture
- unconstrained scope filter dropdown
- root-level default source context and "all items" browsing posture
- root-page trash entrypoint wording

### Child-shell concerns

Legitimate in tabs, but explicitly child-scoped:

- parent-provided scope constraint
- child-shell title/count posture
- parent-provided source context
- add actions scoped to the current parent context
- selection and reorder visibility only when the scoped collection supports
  them

### What should not be extracted first

- page header wording
- source-context labels
- route strings for add/copy/move forms
- entity-specific card details

Those are app-facing leaves, not the shared shape.

## Assessment Questions

- which wrappers really share the same capability set
- where cursor compatibility blocks convergence versus where it is only a
  local implementation habit
- how much of the hybrid behavior belongs in templates versus patterns

## Next Task

Reassess the remaining child shell after the lower helpers are shared: can it
sit on `EntityList` plus shared lower helpers, or does it still justify a
retained hybrid child shell?
