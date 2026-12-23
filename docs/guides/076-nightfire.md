# 076 - Nightfire Integration

Nightfire is the standalone structured-content system at
`github.com/inflatable-cookie/nightfire`. That repository owns the Rust
protocol, TypeScript/Svelte editor and renderer, schemas, fixtures, generic
blocks, registries, validation, and package documentation.

Underlay owns integration around that package:

- Rust media traversal in `underlay_storage::media::nightfire`
- Nightfire validation-to-HTTP adaptation in `underlay_core::validation`
- the Svelte media-picker context (`@inflatable-cookie/underlay/nightfire/media`)
  and historical `media` block editor (`@inflatable-cookie/underlay/nightfire/editor`)
  used by Underlay-based apps

Do not add generic Nightfire implementations here. Add them to Nightfire and
consume a released tag.

## Install Nightfire

Underlay develops against the Nightfire `0.7.8` npm package and the Rust
`v0.7.2` tag. Apps share the Rust tag's types with Underlay, so the tag stays
put.
Underlay declares Nightfire and Poodle as peer ranges
(`>=0.7.1 <0.8 || >=1.0.0-rc.1 <2` and `>=0.6.2 <0.9`). Consumers must provide
versions within those ranges; see
[contract 023](../knowledge/contracts/023-release-and-compatibility-rollout.md).
Use Nightfire 0.7.1 or later: 0.7.0 can load an unexpected host for YouTube,
Vimeo and Audioboom embeds, and does not support Poodle 0.6. Underlay develops
against Nightfire 0.7.8, whose Poodle peer range (`>=0.4.4 <0.9`) accepts
Poodle 0.8.3. Nightfire 0.7.8 restyles the editors with framed blocks, tinted
toolbars and a focus ring that matches Poodle's inputs; its API is unchanged.
It includes Nightfire 0.7.3's dark-theme text fix and 0.7.4's
outside-press palette dismissal and focus return after a cancelled table
confirmation. Keep a direct Rust `nightfire` dependency on `v0.7.2`, the tag
Underlay uses: Underlay shares Nightfire types with your app, and two tags will
not compile together. Use Poodle 0.6.2 or later: earlier versions can load an
embed host outside its allow-list, and 0.6.2 adds interactive menu triggers and
returns focus from menus and their dialogs. Apps that server-render pages
should use Poodle 0.6.6 or later: earlier versions return a 500 under `vite dev`
for a server-rendered page that passes elements into a Poodle component. Underlay
develops against Poodle 0.8.3. In 0.8.0, `IconButton` with no `variant` is ghost
instead of primary, so pass `variant="primary"` to keep a solid icon button.
Poodle 0.8.0 also flattens buttons, pills, switches, checkboxes, radios, tabs and
toggle groups, and removes no props or recipe hooks. See the
[Poodle 0.8.0 release notes](https://github.com/inflatable-cookie/poodle/blob/main/docs/release-notes/0.8.0.md).
Poodle 0.7.1 moved section titles, table headers and small labels to sentence
case. Poodle 0.7.0 restyled ListCard, NavCard, SidebarNav, Callout,
RemediationBanner, EmptyState, ToastStack and OrderBy, and retired 11 CSS recipe
hooks. Underlay sets none of those hooks; its ListCard min-width rule and OrderBy
secondary placeholder text rule remain compatible with the new look. See the
[Poodle 0.7.1 release notes](https://github.com/inflatable-cookie/poodle/blob/main/docs/release-notes/0.7.1.md)
and the [Poodle 0.7.0 release notes](https://github.com/inflatable-cookie/poodle/blob/main/docs/release-notes/0.7.0.md).

Nightfire 0.7.3 takes its editor colours from the Poodle theme around it and
loads its own stylesheet. Apps need no `nightfire/styles.css` import and no
dark-theme overrides. An app's own `--nightfire-*` overrides still win, but
those values are no longer defined on `:root`, so do not rely on them as
defaults.

Only the `@inflatable-cookie/underlay/nightfire/*` subpaths require Nightfire
0.7. An app that uses none of them may install Nightfire 1.x, including
`1.0.0-rc.1`; the 1.x arm of the peer range exists so installers resolve. It
does not make `underlay/nightfire/*` work on Nightfire 1.0, which drops the
`/utils` and `/editor-registry` exports those subpaths use.

Upgrading from Underlay 0.18 requires both new peer floors. Update the
Nightfire (`>=0.7.1 <0.8 || >=1.0.0-rc.1 <2`, developing against `0.7.8` / Rust
tag `v0.7.2`) and
Poodle (`>=0.6.2 <0.9`) pins together, then reparse stored embed results from
their original input and apply your allow-list again before rendering them;
results parsed before Poodle 0.6.2 can carry an incorrect provider label.
`originalEmbed` remains raw, untrusted input, and generic embed markup must be
sanitized before display. A clean install of Underlay with the floor versions
needs no overrides.

Nightfire 0.7.1 no longer preserves embed width, height, allow, referrerpolicy
or title. Size frames in CSS and give the block a title. Nightfire rendering on
Bun below 1.5.0 requires jsdom 31.0.1; jsdom 31.1.0 and later fails.

```toml
[dependencies]
nightfire = { git = "ssh://git@github.com/inflatable-cookie/nightfire.git", tag = "v0.7.2" }
```

```json
{
  "dependencies": {
    "@inflatable-cookie/nightfire": "0.7.8"
  }
}
```

Use Nightfire's repository documentation for generic setup and APIs. The Rust
crate uses the immutable `v0.7.2` Git tag; the TypeScript package uses the
released npm version `0.7.8`. New code imports `nightfire` in Rust and
`@inflatable-cookie/nightfire/*` in TypeScript.

The historical `underlay-nightfire` Rust facade and the 14 pass-through
`@inflatable-cookie/underlay/nightfire/*` TypeScript shims are retired. Only
`@inflatable-cookie/underlay/nightfire/editor`,
`@inflatable-cookie/underlay/nightfire/media`, and
`@inflatable-cookie/underlay/nightfire/content-card` (the `ContentCard`
component, moved out of `templates`) remain exported by Underlay.

## Underlay Media Picker Context

Nightfire has no `./media` subpath. Underlay retains
`@inflatable-cookie/underlay/nightfire/media` because it is an Underlay media
library integration, not generic Nightfire runtime.

Provide the picker in an app layout:

```svelte
<script lang="ts">
  import {
    createNightfireMediaContext,
    type NightfireMediaPickResult,
  } from "@inflatable-cookie/underlay/nightfire/media";

  createNightfireMediaContext({
    async pickMedia(): Promise<NightfireMediaPickResult | null> {
      // Open the app's Underlay media-library picker.
      return null;
    },
  });
</script>
```

Consume it from an app-owned block editor:

```svelte
<script lang="ts">
  import { useNightfireMedia } from "@inflatable-cookie/underlay/nightfire/media";

  const media = useNightfireMedia();
</script>
```

Apps own their domain block editors and registration. Under `vite dev`, apps
must also exclude `@inflatable-cookie/nightfire` from dependency pre-bundling
so those registrations reach Underlay's editor; see
[100-frontend-web.md §5](./100-frontend-web.md#5-vite-dedupe--underlay-excludes-viteconfigts).
Underlay keeps a wildcard
`media` editor adapter because it binds the historical Nightfire block payload
to the Underlay media-library picker. Strategy data still decides whether the
block is available for a field.

Nightfire's separate `./media-source` API is the generic source-registration
surface. Import it directly from `@inflatable-cookie/nightfire/media-source`.

## Rust Media Traversal

Enable `underlay-storage`'s `nightfire` feature when an app needs media-reference
extraction from `NightfireValue`:

```toml
[dependencies]
underlay-storage = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", tag = "rust-vX.Y.Z", features = ["nightfire"] }
nightfire = { git = "ssh://git@github.com/inflatable-cookie/nightfire.git", tag = "v0.7.2" }
```

Underlay supplies:

- `NightfireBlockMediaUsageExtractor`
- `NightfireBlockMediaHandler`
- `NightfireBlockMediaHandlerRegistry`
- `NightfireMediaVisitContext`

The shared walker owns traversal. App-local handlers own the media semantics of
their block payloads and declare nested Nightfire values where needed. Prefer
registered handlers over field-name matching.

## Validation-To-HTTP Adaptation

Enable `underlay-core`'s `validation-nightfire` feature when an HTTP API needs to
map `nightfire::NightfireValidationError` into Underlay field-validation
responses:

```toml
[dependencies]
underlay-core = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", tag = "rust-vX.Y.Z", features = ["validation-nightfire"] }
nightfire = { git = "ssh://git@github.com/inflatable-cookie/nightfire.git", tag = "v0.7.2" }
```

Nightfire remains the validation authority. Underlay only converts errors at
the API boundary.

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
must remain verbatim. Underlay media handlers and Nightfire block logic inspect
that stored payload.

## Compatibility Posture

The legacy `underlay-nightfire` Rust crate and the 14 pass-through
`@inflatable-cookie/underlay/nightfire/*` TypeScript shims are retired.
Consumers depend on `nightfire` and `@inflatable-cookie/nightfire/*` directly
(matching Underlay's pinned release) and use Underlay only for
`@inflatable-cookie/underlay/nightfire/editor`,
`@inflatable-cookie/underlay/nightfire/media`, and
`@inflatable-cookie/underlay/nightfire/content-card`. Further surface changes follow
[`023-release-and-compatibility-rollout.md`](../knowledge/contracts/023-release-and-compatibility-rollout.md).

## See Also

- [`070-nightfire-and-migration-systems.md`](../knowledge/contracts/070-nightfire-and-migration-systems.md)
- [`050-media-library-and-usage.md`](../knowledge/contracts/050-media-library-and-usage.md)
- [`075-validation.md`](./075-validation.md)
- [`190-upgrade-compatibility.md`](./190-upgrade-compatibility.md)
