# 185 - Recipe Map and Testing Matrix

This guide maps each composite recipe to its pattern document and defines
minimum testing expectations.

Ownership rule:
- treat the recipe files in `docs/patterns/` as full-stack/runtime delivery guides
- treat Poodle as the canonical visible UI composition layer for any recipe that
  builds Svelte pages, forms, lists, dialogs, detail headers, or media shells

## Recipe To Pattern Documents

Each recipe has one pattern document that owns its backend, client and UI
shape. Use the layers below as the checklist for where tests belong.

| Recipe | Pattern document | Layers involved |
|---|---|---|
| CRUD Admin Interface | [crud-admin-interface](../patterns/crud-admin-interface.md) | DB, API, client, admin UI |
| Nested Entity Management | [nested-entity-management](../patterns/nested-entity-management.md) | DB, API, client, admin UI |
| Live Validation Endpoint | [live-validation-endpoint](../patterns/live-validation-endpoint.md) | API, client, form UI |
| Autonomous Admin List | [autonomous-admin-list](../patterns/autonomous-admin-list.md) | API, client, list UI |
| Reorderable Collections | [reorderable-collections](../patterns/reorderable-collections.md) | DB, API, client, list UI |
| Trash Lifecycle | [trash-lifecycle](../patterns/trash-lifecycle.md) | DB, API, client, trash UI |
| Delete Batch Cascades | [delete-batch-cascades](../patterns/delete-batch-cascades.md) | DB, API, client, trash UI |
| Media Upload Pipeline | [media-upload-pipeline](../patterns/media-upload-pipeline.md) | API, client, upload UI |
| Relation Selector with Inline Create | [relation-selector-inline-create](../patterns/relation-selector-inline-create.md) | API, client, form UI |
| Context-Preserving Navigation | [context-preserving-navigation](../patterns/context-preserving-navigation.md) | UI (`@inflatable-cookie/underlay/client/navigation`) |
| Synced Hierarchical Selection | [synced-hierarchical-selection](../patterns/synced-hierarchical-selection.md) | API, client, form UI |
| Admin Ops Console | [admin-ops-console](../patterns/admin-ops-console.md) | API, client, ops UI |
| Nightfire Integration | [nightfire-integration](../patterns/nightfire-integration.md) | API, client, editor UI |

## Minimum Testing Matrix (Per Recipe)

| Layer | Minimum expectation |
|---|---|
| DB | Unit/integration test for primary query/mutation and edge case |
| API | Handler test for success + validation error + not found/forbidden path |
| Client | Command test for path/query shape and envelope parsing |
| UI | Component/page test for load state + success path + error state |

## Additional Expectations By Feature Type

| Feature type | Additional minimum tests |
|---|---|
| Reorder | Duplicate ID payload rejection, scope mismatch, conflict behavior |
| Trash | Restore then list visibility, purge irreversibility |
| Upload | Dedup hit, initiate/finalise error handling, progress state transitions |
| Relation selector | Search results, inline create success, inline create duplicate handling |
| Ops console | Filter/query synchronization, status-dependent actions |

## Testing Depth Matrix (By Change Type)

Use this to scale testing effort based on risk.

| Change type | Required depth |
|---|---|
| UI-only visual/content tweak | UI test for rendering + one interaction path |
| Endpoint behavior change | API success/error tests + client command tests + impacted UI flow test |
| Data model / migration change | DB tests + API contract tests + regression tests for listing/filtering |
| Workflow change (reorder/trash/bulk ops) | End-to-end workflow coverage across DB/API/client/UI with failure-path assertions |

## Error Taxonomy and UI Handling

Use consistent error classes and UI behaviors:

| Error class | Typical code | UI behavior |
|---|---|---|
| Validation | `validation.*` | Inline field errors and non-blocking form message |
| Conflict | `conflict.*` | Sticky alert/toast with retry or refresh guidance |
| Authentication | `auth.*` | Re-auth flow / token refresh path |
| Authorization | `forbidden.*` | Access denied state and safe navigation out |
| Not Found | `not_found.*` | Empty/not-found page with return action |
| Infrastructure | `internal.*`, `upstream.*` | Generic failure state + retry affordance + logging hook |

## Admin List Performance Guardrails

Apply to all list-heavy admin pages:

- Default server pagination with explicit page size.
- Maximum page size cap enforced by backend.
- Debounced search input (typically 200-350ms).
- Filter/sort state synced to URL query params.
- Avoid duplicate fetches on mount and navigation transitions.
- Cache key includes pagination/filter/sort context.
- Render loading/skeleton states without blocking filter controls.

## Commands

Use the narrowest relevant checks before merge:

```bash
# Rust
cargo test
cargo clippy --all-targets --all-features -- -D warnings

# TypeScript/Svelte
bun test
bun check
bun lint
```
