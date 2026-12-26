# 076 - Nightfire Integration

Nightfire is the standalone structured-content system at
`github.com/inflatable-cookie/nightfire`. That repository owns the Rust
protocol, TypeScript/Svelte editor and renderer, schemas, fixtures, generic
blocks, registries, validation, and package documentation.

Underlay carries **no** dependency, peer dependency, Rust feature, or
TypeScript subpath export for Nightfire. Consumer apps depend on Nightfire 1.0
directly in both Rust (`nightfire`) and TypeScript
(`@inflatable-cookie/nightfire/*`).

Do not add generic Nightfire implementations or wrappers to Underlay.

## Install Nightfire Directly

Install Nightfire 1.0 directly in the consumer app's Rust and TypeScript
manifests:

```toml
[dependencies]
nightfire = { git = "ssh://git@github.com/inflatable-cookie/nightfire.git", tag = "vX.Y.Z" }
```

```json
{
  "dependencies": {
    "@inflatable-cookie/nightfire": "1.x"
  }
}
```

Use Nightfire's repository documentation for setup, registries, editor,
renderer, and API details.

## Media Extraction and Usage Sync

Underlay's `underlay-storage` crate no longer includes a `nightfire` feature or
`underlay_storage::media::nightfire`. It keeps the format-agnostic usage-edge
contracts (`MediaUsageEdgeInput`, `StructuredContentMediaExtractor`,
`StructuredContentWalker`, and `sync_media_usages_for_record(...)`).

Consumer apps using Nightfire 1.0 walk documents directly with Nightfire's
`Opened::walk` / `Checked::walk`, emit `MediaUsageEdgeInput` values (with
`block_id` or `path` locators per
[`050-media-library-and-usage.md`](../knowledge/contracts/050-media-library-and-usage.md)),
and reconcile them with `sync_media_usages_for_record(...)`.

## Validation-To-HTTP Adaptation

Underlay's `underlay-core` crate no longer includes the `validation-nightfire`
feature or `nightfire_validation_to_app_error`. Consumer apps convert Nightfire
1.0 validation errors into `AppError` / HTTP field-validation responses
directly at their API boundary.

## Media Picker Context, Block Editor, and ContentCard

All `@inflatable-cookie/underlay/nightfire/*` subpaths are retired:

- `@inflatable-cookie/underlay/nightfire/editor`
- `@inflatable-cookie/underlay/nightfire/media`
- `@inflatable-cookie/underlay/nightfire/content-card`

Consumer apps import Nightfire 1.0 directly and own their app-local media
picker context, media block editor registration, and card wrappers.

## Payload Boundary

Nightfire values keep the canonical envelope:

```json
{
  "schema": "app:content/body",
  "blocks": [
    {
      "id": "nf_...",
      "type": "markdown",
      "version": "initial",
      "data": { "text": "Hello" }
    }
  ]
}
```

Outer DTO fields may be mapped to API `snake_case`. Keys inside block `data`
must remain verbatim.

## Compatibility Posture

The legacy `underlay-nightfire` Rust crate, the `nightfire` feature and media
walker in `underlay-storage`, the `validation-nightfire` feature and error
converter in `underlay-core`, the 14 pass-through
`@inflatable-cookie/underlay/nightfire/*` TypeScript shims, and the final three
retained exports (`./nightfire/editor`, `./nightfire/media`, and
`./nightfire/content-card`) are all retired. Consumer apps use Nightfire 1.0
directly with no Underlay Nightfire dependency or peer requirement. Further
surface changes follow
[`023-release-and-compatibility-rollout.md`](../knowledge/contracts/023-release-and-compatibility-rollout.md).

## See Also

- [`070-nightfire-and-migration-systems.md`](../knowledge/contracts/070-nightfire-and-migration-systems.md)
- [`050-media-library-and-usage.md`](../knowledge/contracts/050-media-library-and-usage.md)
- [`075-validation.md`](./075-validation.md)
- [`190-upgrade-compatibility.md`](./190-upgrade-compatibility.md)
