# Contract: TS Runtime and Client Orchestration

Status: active
Owner: repo maintainers
Depends on: `020-http-transport-and-server-boundary.md`, `030-auth-and-session-systems.md`, `040-storage-blob-and-media-systems.md`, `080-ai-runtime-and-suggestions.md`, `095-generated-api-client-and-transport.md`

## Purpose

Define the retained TS runtime and client orchestration contract Underlay owns
across:

- the `runtime/*` subpaths that expose curated browser-side controller and
  convenience surfaces
- the client-side auth/session store and SvelteKit auth/cookie integration
- the SvelteKit navigation glue that wraps the lower navigation-context system
- the small set of client-side types and helpers that still sit above raw
  transport but below higher workflow shells

This contract does not redefine the lower HTTP/query/cookie transport boundary
from `020`, and it does not define the higher workflow/pattern behavior from
`100`. It fixes the seam between them.

## Sources of Truth

Primary:

- [`ts/src/runtime/ai.ts`](../../../ts/src/runtime/ai.ts)
- [`ts/src/runtime/auth.ts`](../../../ts/src/runtime/auth.ts)
- [`ts/src/runtime/browser.ts`](../../../ts/src/runtime/browser.ts)
- [`ts/src/runtime/data.ts`](../../../ts/src/runtime/data.ts)
- [`ts/src/runtime/feedback.ts`](../../../ts/src/runtime/feedback.ts)
- [`ts/src/runtime/forms.ts`](../../../ts/src/runtime/forms.ts)
- [`ts/src/runtime/media.ts`](../../../ts/src/runtime/media.ts)
- [`ts/src/runtime/media/detail.ts`](../../../ts/src/runtime/media/detail.ts)
- [`ts/src/runtime/media/types.ts`](../../../ts/src/runtime/media/types.ts)
- [`ts/src/runtime/media/upload.ts`](../../../ts/src/runtime/media/upload.ts)
- [`ts/src/runtime/navigation.ts`](../../../ts/src/runtime/navigation.ts)
- [`ts/src/runtime/relations.ts`](../../../ts/src/runtime/relations.ts)
- [`ts/src/client/auth.ts`](../../../ts/src/client/auth.ts)
- [`ts/src/client/auth-types.ts`](../../../ts/src/client/auth-types.ts)
- [`ts/src/client/envelopes.ts`](../../../ts/src/client/envelopes.ts)
- [`ts/src/client/http.ts`](../../../ts/src/client/http.ts)
- [`ts/src/client/session.ts`](../../../ts/src/client/session.ts)
- [`ts/src/client/transport.ts`](../../../ts/src/client/transport.ts)
- [`ts/src/client/cache.ts`](../../../ts/src/client/cache.ts)
- [`ts/src/client/refresh-errors.ts`](../../../ts/src/client/refresh-errors.ts)
- [`ts/src/tools/client-gen/index.ts`](../../../ts/src/tools/client-gen/index.ts)
- [`ts/src/client/navigation.ts`](../../../ts/src/client/navigation.ts)
- [`ts/src/client/restore.ts`](../../../ts/src/client/restore.ts)
- [`ts/src/client/route-protection.ts`](../../../ts/src/client/route-protection.ts)
- [`ts/src/client/sveltekit.ts`](../../../ts/src/client/sveltekit.ts)
- [`ts/src/client/useAuth.ts`](../../../ts/src/client/useAuth.ts)
- [`ts/src/client/errors.ts`](../../../ts/src/client/errors.ts)
- [`ts/src/client/types.ts`](../../../ts/src/client/types.ts)
- [`ts/src/patterns/ai-routing-ops.svelte.ts`](../../../ts/src/patterns/ai-routing-ops.svelte.ts)
- [`ts/src/patterns/auth.ts`](../../../ts/src/patterns/auth.ts)
- [`ts/src/patterns/navigation.ts`](../../../ts/src/patterns/navigation.ts)
- [`ts/src/patterns/media-upload-flow.svelte.ts`](../../../ts/src/patterns/media-upload-flow.svelte.ts)

Supporting:

- [`docs/guides/176-ai-runtime-routing.md`](../../guides/176-ai-runtime-routing.md)
- [`docs/guides/190-upgrade-compatibility.md`](../../guides/190-upgrade-compatibility.md)
- [`docs/knowledge/architecture/010-package-map.md`](../architecture/010-package-map.md)

If these diverge, the shared code wins.

## Contract Goal

Underlay should provide one retained TS orchestration layer with clear seams:

- framework-agnostic workflow logic can stay in `patterns/*`
- `runtime/*` exposes a narrower, curated browser-facing compatibility surface
- client-side auth, navigation, and SvelteKit integration stay reusable across
  apps
- lower transport helpers do not have to absorb workflow/controller concerns

The goal is not another giant namespace. The goal is a small, honest
orchestration layer between transport and workflows.

## Shared Boundary

### TypeScript package layers

Operator ruling, 2026-12-13. `@inflatable-cookie/underlay` is the sole
TypeScript package. Config lives in its core layer and the standalone
config package is retired at 0.18.0. Every peer in
[`package.json`](../../../package.json) is optional at install time. A
consumer package declares the peers required by the Svelte subpaths it uses.

- **Core** covers `config`, `server`, `utils/*`, `tools/*`, `testing`,
  the CLIs and the framework-free client subpaths, including `client/cache`,
  `client/query`, `client/transport`, and `tools/client-gen`.
- **Svelte** covers `runtime` and `runtime/*`, `patterns`, `templates`,
  `nightfire/*`, `styles`, and the client subpaths `client/navigation`,
  `client/sveltekit` and `client/useAuth`. The `client` barrel also belongs
  to this layer because it re-exports Svelte-dependent modules.

The [file classification](../../../ts/scripts/check-package-layers.ts) is
enforced by `effigy check:guardrails`. Core files may import only core modules
within Underlay and must stay free of Svelte-layer peers, including type-only
imports and re-exports. Framework-free implementations under `patterns` that
back core subpaths are classified as core by file. Svelte files may import
either layer.

#### SvelteKit requirement by subpath

Rule: *code that doesn't navigate or read page state must be importable without
SvelteKit.*

`@sveltejs/kit` (`^3.0.0`) is optional in `package.json`
`peerDependenciesMeta`. Only the five subpaths below import SvelteKit 3
(`$app/*` or `@sveltejs/kit`), enforced by
[`ts/tests/sveltekit-subpath-imports.test.ts`](../../../ts/tests/sveltekit-subpath-imports.test.ts):

| Subpath | SvelteKit 3 imports | Why |
| --- | --- | --- |
| `./client/navigation` | `$app/env`, `$app/navigation` (value) | Navigates with SvelteKit `goto` and checks `browser` |
| `./client/sveltekit` | `@sveltejs/kit`, `@sveltejs/kit/hooks` (type-only) | Types SvelteKit `Cookies`, `RequestEvent`, and `Handle` |
| `./client` | `@sveltejs/kit`, `@sveltejs/kit/hooks` (type-only) | Barrel re-exports `./sveltekit`; its other 14 re-exports are SvelteKit-free |
| `./patterns` | `$app/env`, `$app/navigation`, `$app/state` (value) | Exports `SpaFormShell`, `createEntityListState`, `createPageListQueryState`, `createUnsavedChangesGuard`, and `UnsavedChangesDialog`; its other re-exports are SvelteKit-free |
| `./templates` | `$app/env`, `$app/navigation`, `$app/state` (value) | 10 of 69 re-exports reach SvelteKit (9 via `client/navigation`; `EntityRelationField.svelte` reaches `$app/state` only through the `./patterns` barrel) |

All other public subpaths in `package.json` `exports` import neither `$app/*`
nor `@sveltejs/kit` (including type-only imports):

- **Config and server (3):** `./config`, `./server`, `./server/config-stack`
- **Runtime (17):** `./runtime`, `./runtime/accounts`, `./runtime/ai`, `./runtime/auth`,
  `./runtime/browser`, `./runtime/collections`, `./runtime/data`,
  `./runtime/feedback`, `./runtime/forms`, `./runtime/media`,
  `./runtime/media/detail`, `./runtime/media/types`, `./runtime/media/upload`,
  `./runtime/navigation`, `./runtime/relations`, `./runtime/reorder`,
  `./runtime/selection`
- **Client (19):** `./client/accounts`, `./client/auth`, `./client/auth-types`,
  `./client/cache`, `./client/envelopes`, `./client/errors`, `./client/format`,
  `./client/http`, `./client/media`, `./client/page-lists`,
  `./client/pagination`, `./client/query`, `./client/restore`,
  `./client/route-protection`, `./client/session`, `./client/suggestions`,
  `./client/transport`, `./client/types`, `./client/useAuth`
- **Nightfire and styles (4):** `./nightfire/content-card`,
  `./nightfire/editor`, `./nightfire/media`, `./styles`
- **Testing and tools (8):** `./testing`, `./tools/client-gen`,
  `./tools/env-authority`, `./tools/guardrails`, `./tools/guardrails-config`,
  `./tools/templates/banned-apis`, `./tools/templates/sveltekit-ssr`,
  `./tools/workspace-shape`
- **Utils (5):** `./utils/html`, `./utils/i18n`, `./utils/sequence`,
  `./utils/slug`, `./utils/webauthn`
- **CSS (4):** `./styles/base.css`, `./styles/forms.css`,
  `./styles/optimistic.css`, `./styles/tokens.css`

Apps on SvelteKit 2, or without SvelteKit at all, can import any of the 56
TS/JS subpaths and 4 CSS subpaths above (subject to their other optional peers,
such as Svelte 5, Zod, Poodle, or Nightfire). They cannot import `./client`,
`./client/navigation`, `./client/sveltekit`, `./patterns`, or `./templates`.

### Runtime subpath model

The `runtime/*` surface is retained, but mostly as curated subpath barrels over
pattern-owned implementations.

Subpaths:

- `runtime/accounts`
- `runtime/ai`
- `runtime/auth`
- `runtime/browser`
- `runtime/data`
- `runtime/feedback`
- `runtime/forms`
- `runtime/media`
- `runtime/media/detail`
- `runtime/media/types`
- `runtime/media/upload`
- `runtime/navigation`
- `runtime/relations`

Rules:

- `runtime/*` is a public compatibility/orchestration surface, not necessarily
  the implementation owner
- most runtime modules may re-export pattern-owned controllers and helpers when
  that gives apps a cleaner retained import path
- runtime must stay organized by stable operator-facing domains, not by
  historical convenience dumping
- if a helper is only a pattern concern and gains no runtime-level value, it
  should eventually move down to `patterns/*` authority rather than expanding
  runtime by inertia
- shared auth-token lookup, 401 detection, refresh retry, and auth-ready gating
  belong in an internal runtime helper so `runtime/auth` and `runtime/data`
  controllers do not fork session-refresh behavior

### Client auth command and store seam

Underlay retains a reusable browser auth/controller layer above transport.

Core pieces:

- `createAuthCommands()`
- `AuthCommands`
- `AuthSession`
- `createAuthStore()`
- `AuthStore`
- `AuthState`
- `AuthStatus`

Rules:

- auth commands translate route paths plus HTTP client into typed auth actions
- auth store owns local browser-side session state transitions
- token persistence flows through the `TokenStore` seam from `client/http.ts`
- browser-side auth orchestration stays generic; app-specific auth pages and
  flows live above it
- process-global runtime config setters are browser-only. `configureAuth()`,
  `configureNightfireStrategies()`, and `configureSessionCoordinator()` throw
  when called during SSR (`typeof window === "undefined"`), because their
  state is module-global and shared across concurrent server requests - a
  closure over per-user tokens would leak between users.
  `configureSessionCoordinator(coordinator, { origins })` also requires a
  non-empty list of valid `http:`/`https:` API origins and binds automatically
  only for clients whose parsed `baseUrl` origin matches one of them (explicit
  `session` works for any `baseUrl`). Consumers call them client-only (inside
  `onMount` or a `typeof window` guard). The guardrails scanner flags
  module-scope calls to them, alongside the browser-global checks. (The
  Nightfire `registerSchema`/`registerBlockEditor` registry is app-static
  component config and is safe to populate at module load.)

### SvelteKit auth and cookie integration

Underlay retains one shared SvelteKit integration surface.

Core pieces:

- `createAuthCookieHelpers()`
- `createCookieTokenStore()`
- `createAuthHandle()`
- `SvelteKitAuthOptions`
- `SvelteKitAuthLocals`

Rules:

- SvelteKit integration owns cookie read/write helpers and request-local token
  store wiring
- refresh logic must be able to call the raw refresh path without recursively
  injecting auth headers
- protection hooks and unauthenticated redirects are configurable at app level
- framework integration belongs here, not in the lower transport contract

### Navigation orchestration seam

Underlay retains the SvelteKit wrapper over the lower navigation-context
system.

Core pieces:

- `gotoWithContext()`
- `navigateBack()`
- `navigateOnCancel()`
- `initPageState()`
- `capturePageState()`

Rules:

- framework-agnostic navigation stack/state mechanics belong to pattern-owned
  navigation helpers
- `client/navigation.ts` owns SvelteKit-specific `goto` and browser-history
  integration
- context-aware back navigation is retained shared orchestration because many
  admin apps need the same behavior

### Route protection seam

Underlay retains a generic SvelteKit/server-friendly route-protection helper
layer.

Core pieces:

- `isPublicPath()`
- `shouldProtectRoute()`
- `createLoginRedirect()`
- `createRouteProtection()`

Rules:

- route-protection helpers operate on paths and redirects only
- they do not authenticate users themselves
- authorization and session validity remain app/server concerns using the auth
  contracts

### Runtime subpath contents

The current runtime domains are:

- `runtime/accounts`: the state of each account flow over `client/accounts`, including
  the saved emailed-code notes and `resume()` of every flow that waits for an emailed code,
  owned by
  [contract 030](030-auth-and-session-systems.md#web)
- `runtime/ai`: AI routing ops controller re-export
- `runtime/auth`: auth configuration, auth-state helpers, passkey/authenticated
  data re-exports
- `runtime/browser`: DOM/storage/keyboard/timezone helpers
- `runtime/collections`: list controllers, cursor pagination types/helpers,
  and client/server pagination controllers
- `runtime/data`: selection-history, reorder, synced selection, batch
  selection, list controller, batch actions, pagination helpers; retained as
  the aggregate compatibility path for lower collection workflow helpers
- `runtime/feedback`: toasts, clipboard, banner, optimistic helpers
- `runtime/forms`: form helpers, validated-form exports, and
  `createSerializedAutosave` with its types (free of SvelteKit)
- `runtime/media`: blob/media upload, media DTO, and retained media-detail
  helper surface; retained as the aggregate compatibility path for media
  workflow helpers
- `runtime/media/detail`: media-detail route state, preview, version action,
  and dialog helpers
- `runtime/media/types`: media DTOs, enums, request/response shapes, labels,
  and icon helpers
- `runtime/media/upload`: blob upload helpers, media upload workflow helpers,
  upload flow controller, upload plans, and file validation helpers
- `runtime/navigation`: navigation-context exports
- `runtime/reorder`: reorder controllers, reorder sessions, and conflict
  recovery helpers
- `runtime/relations`: local search, drilldown search, relation-selector
  context/types
- `runtime/selection`: selection history, synced selection, batch
  selection/actions, selection mode, and transform-selection state

Rule:

- this contract recognizes that these domains are public retained subpaths even
  when their concrete logic is implemented under `patterns/*`
- `runtime/data` is retained as an aggregate compatibility barrel; new code can
  prefer the narrower `runtime/collections`, `runtime/reorder`, and
  `runtime/selection` paths where that improves import clarity
- `runtime/media` is retained as an aggregate compatibility barrel; new code
  can prefer `runtime/media/types`, `runtime/media/upload`, and
  `runtime/media/detail` where that improves import clarity

For `runtime/media`, the retained helper surface includes both upload/media
type helpers and the shared route-side media-detail helpers consumed by the
media admin templates:

- `createMediaUploadPipeline()`
- `formatFileSize()`
- `createMediaEditDialogDraft()`
- `createClosedMediaEditDialogState()`
- `createMediaVersionDialogStateController()`
- `isCurrentMediaVersion()`
- `canActivateMediaVersion()`
- `canDeleteMediaVersion()`
- `canPreviewMediaVersion()`
- `getMediaVersionPreviewUrl()`
- `isImageMedia()`
- `isPdfMedia()`

These helpers are retained because they remove repeated app-local orchestration
around the shared media upload/detail templates without dragging app-specific
command execution into Underlay.

`createMediaUploadPipeline()` is the preferred retained seam when multiple apps
share the same upload wrapper shape and only differ in generated client
bindings, auth/fetch context, or `includeHashInInitiate` policy.

### Client-side shared types and error helpers

Underlay retains a browser-facing type/error layer that is still broader than
ideal.

Core pieces:

- `UnderlayHttpError`
- `isErrorEnvelope()`
- `isAuthError()`
- `toUserMessage()`
- `SingleResponse`
- `ListResponse`
- `ErrorEnvelope`
- restore-blocker result guards and related types
- auth-facing user, credential, session, and auth-error DTOs

Rules:

- browser callers need shared envelope and error-shape guards even when the
  canonical lower contract lives elsewhere
- helper messaging may normalize common auth/server failure cases but must not
  invent app-specific wording rules
- `client/envelopes` owns response and error-envelope DTOs
- `client/restore` owns restore-blocker DTOs and guards
- `client/auth-types` owns auth-facing user, credential, session, and
  auth-error DTOs
- `client/types` remains an aggregate compatibility barrel over those focused
  client subpaths

### Generated API client seam

Generated commands, the transport they call, and the opt-in response cache
are Core-layer surfaces owned normatively by contract `095`, not by the
`runtime/*` orchestration surface.

Core pieces:

- `createApiTransport()` and `OperationDescriptor` from `client/transport`
- `createResponseCache()` and `CachePolicy` from `client/cache`
- `generateClient()` / `runClientGenerator()` and the
  `underlay-generate-client` CLI from `tools/client-gen`

Rules:

- generated commands are app-owned output (committed by the consuming app),
  produced by the shared generator; Underlay owns the generator, transport,
  and cache behaviour, apps own their config and generated files
- `runtime/*` controllers may call generated commands like any other command
  module, but generation itself never moves into `runtime/*` — the generator
  is build tooling and must stay importable without Svelte or SvelteKit
- transport and cache instances are created at the app composition site
  (per request in SSR) and passed into generated factories; neither layer
  reads framework globals to find itself
- handwritten commands under `client/*`-consuming app code remain valid
  during incremental adoption; contract `095` fixes the parity bar for
  cutting a domain over

### Internationalization posture

The shared surface is **English-only by decision** (recorded g08.029). Rationale:
`patterns/i18n.ts` provides locale-aware `Intl` formatting (date, number,
currency, plural) and stays — those are useful even in an English UI — but there
is no message catalog or translation seam, and every UI string across templates,
auth, media, and Nightfire is hardcoded English. All five consumers are
English-language admin/product tools; none has a stated second-locale
requirement, so a message-lookup seam would be speculative infrastructure.

Rules:

- shared UI strings are authored in English directly; a message-catalog seam is
  **not** part of the retained contract
- hardcoded English pluralization at string sites (e.g. `count === 1 ? "" : "s"`)
  is acceptable under this posture; prefer `format.plural` only where it already
  reads cleanly, not as a migration driver
- `patterns/i18n.ts` remains scoped to `Intl` formatting; do not grow it into a
  message-lookup layer without first landing a message-seam contract
- if a consumer ever needs a second locale, that is a new contract decision
  (add a message-lookup seam, then compile an implementation card) — not an
  ad hoc per-string change

## Ownership Split

Underlay owns:

- curated `runtime/*` public subpaths
- the generated-client generator, `ApiTransport`, and opt-in response cache
  (contract `095`)
- reusable client auth commands and browser auth store
- SvelteKit auth/cookie and navigation integration
- generic route-protection helpers
- shared browser-facing error/envelope guards and a small set of controller
  types

Patterns own:

- the deeper workflow/controller implementations re-exported by many runtime
  subpaths
- relation selector, navigation-context core, forms, uploads, batch/list
  controllers, and similar workflow mechanics

Transport owns:

- raw HTTP client mechanics, request retries, query/pagination wire syntax, and
  lower cookie/query conventions already fixed by `020`

Apps own:

- page composition, route layouts, auth UI, permission rules, and workflow
  state beyond the retained generic controllers

## Invariants

- `runtime/*` subpaths are stable public domain entrypoints even when they
  re-export pattern-owned implementations
- SvelteKit-specific glue belongs in `client/*`, not in framework-agnostic
  pattern modules
- browser auth state must flow through typed commands plus token-store
  persistence, not ad hoc local state
- contextual navigation must preserve a safe fallback path when no stack state
  exists
- route-protection helpers must stay path/redirect focused and not absorb full
  auth policy

## Known Drift To Assess Later

- most `runtime/*` files are thin re-export barrels, so implementation
  ownership and public authority are split across runtime and patterns in a way
  that is easy to misread
- `runtime/ai.ts` is only a re-export of the AI routing ops controller, which
  raises the question of whether that surface truly belongs in runtime or in
  the later patterns contract
- `runtime/data.ts` remains broad for compatibility; the focused
  `runtime/collections`, `runtime/reorder`, and `runtime/selection` subpaths
  should be proven in consumers before any aggregate retirement is considered
- `runtime/media.ts` remains broad for compatibility; the focused
  `runtime/media/types`, `runtime/media/upload`, and `runtime/media/detail`
  subpaths should be proven in consumers before any aggregate retirement is
  considered
- `client/types.ts` remains broad for compatibility; the focused
  `client/envelopes`, `client/restore`, and `client/auth-types` subpaths should
  be proven in consumers before any aggregate retirement is considered
- the public runtime/client surface still reflects earlier compatibility
  decisions and may be broader than the genuinely retained orchestration layer

## Assessment Questions

- which `runtime/*` subpaths are genuine retained orchestration domains versus
  compatibility barrels that should shrink in a later repair pass
- should browser-facing envelope/error/types keep living in `client/*`, or do
  some of them belong back in lower transport authority only
- does the split between runtime and patterns still help consuming apps, or is
  it now mostly historical packaging residue

`runtime/relations` was re-audited in `g07.017` and remains one coherent
runtime path. Relation selector context, selector types, drill-down contracts,
and local dataset adapters are one workflow contract today.

`runtime/media` was split additively in `g07.018`. Media DTO/type helpers,
upload workflow helpers, and media-detail route helpers now have focused nested
runtime subpaths while the aggregate `runtime/media` path remains valid.

`client/types` was split additively in `g07.020`. Response envelopes,
restore-blocker helpers, and auth-facing DTOs now have focused client subpaths
while the aggregate `client/types` path remains valid.

`client/query` and `client/pagination` were re-audited in `g07.022`.
`client/query` remains the focused TS query-string vocabulary surface.
`client/pagination` remains a compatibility export; page-shaped browse helpers
live in `client/page-lists`.

## Next Task

The `g04.028` repair lane is complete; evidence:
../roadmaps/archive/g04.md.
