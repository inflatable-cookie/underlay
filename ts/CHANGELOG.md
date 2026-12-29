# TypeScript changelog

Earlier releases are in the [combined changelog](../CHANGELOG.md).

## [Unreleased]

## [0.23.0] - 2026-12-29

### Breaking

- **Breaking:** Generated operation inputs no longer include `X-Api-Version`, `X-Request-Id`, `If-Match`, `If-None-Match`, `Idempotency-Key`, `x-csrf-token` or `Authorization` header parameters, which the transport sets from `apiVersion` and `CallOptions`. An operation whose only headers were those has no `headers` field. After regenerating, remove these from `input.headers` and pass conditionals once through `CallOptions`, or set `transportManagedHeaders: []` to keep the old inputs. Impact class: `breaking` for regenerated clients, `additive` for the transport. See the [combined changelog](../CHANGELOG.md) and the [TypeScript client guide](../docs/guides/080-typescript-client.md).

### Added

- `createApiTransport` accepts an optional `onWriteSettled` hook that observes each settled non-GET call once, after internal retries, with the operation and its outcome or (mapped) error. It cannot change the result, and costs nothing when unset.
- `mapError` receives the failing operation descriptor as an optional second argument, so one mapper can cover every generated domain. Existing one-argument mappers keep working.
- `underlay-generate-client` takes a `transportManagedHeaders` config key to replace the list of headers it leaves out of generated inputs; `defaultTransportManagedHeaders` is exported from `tools/client-gen`.
- Added per-template subpath exports (`@inflatable-cookie/underlay/templates/<Name>`, default export) for every component the `templates` barrel exports, so a route that uses one template no longer pulls the whole barrel. The barrel export is unchanged, and a test keeps the subpaths in step with it and keeps templates from importing it.

### Fixed

- Fixed `EntityInlineListModule` double-fetching on mount: the uncontrolled internal query now initializes its `limit` from `pageSize` instead of the default page size, so mounting with a non-default `pageSize` performs a single fetch at that limit in each of the module and its managed list, with no mount-time mutation cycle.

### Changed

- Documented subpath exports, not a root barrel, for generated domains in contract 095 and the TypeScript client guide.

## [0.22.0] - 2026-12-26

### Breaking

- `ContentCard` and `@inflatable-cookie/underlay/nightfire/content-card` were removed. Own a `ContentCard`-style wrapper in app code; see the [upgrade guide](../docs/guides/190-upgrade-compatibility.md#unreleased-nightfire-07-removed-from-underlay).

- **Breaking:** Nightfire 0.7 integrations and wrappers were removed; use Nightfire 1.0 directly. See the [upgrade guide](../docs/guides/190-upgrade-compatibility.md).

### Fixed

- A refresh after revocation detects a replacement session, and password refusals do not start the resend timer.

- **A used emailed-code note is cleared when the page closes the form on success.**
  When the component that made a flow is destroyed while its request is in flight, a reply
  that succeeds or a refusal that ends the attempt still removes the note its run started
  with, including after the session was replaced or ended. A newer note saved in the tab for
  a new code or another action survives, a torn-down reply reaching `SignIn`'s
  `second_factor` keeps its note, and a request aborted with an unknown result keeps its
  note. A torn-down flow changes no step, refusal, timer or note otherwise. Impact class:
  `additive`. See
  [contract 030](../docs/knowledge/contracts/030-auth-and-session-systems.md#web) and the
  [upgrade guide](../docs/guides/190-upgrade-compatibility.md#unreleased-shared-browser-code).
- The job runs page number on `SystemScheduledTaskDetailPage` now changes only
  when that page's rows arrive. While a page was loading, or after it failed, the
  old rows were shown under the new page number. Retry still asks for the page
  that failed. Impact class: `additive`.

### Added

- **Emailed codes survive a page reload.** `SignIn` and `PasswordReset` save one
  `sessionStorage` note per flow on reaching `code` (method, address if known, attempt ID
  and send time, never a code, password, proof, token or sign-up answers) and gain `resume()`
  to return a fresh flow to that step without a request. Resent codes replace the note and
  restore the rest of the resend wait; `done`, `leave()`, an attempt-ending refusal and a
  reset reaching its `password` step after verification consumes the code remove it, while a
  reload or component teardown keeps it. A Google-sent code resumes too. Malformed or unknown
  notes, notes older than the server's 15-minute maximum code life, and storage that throws
  lose only the resume. `LoginPage` and `ForgotPasswordFlow` resume a passed flow on mount.
  Impact class: `additive`. See
  [contract 030](../docs/knowledge/contracts/030-auth-and-session-systems.md#web) and the
  [upgrade guide](../docs/guides/190-upgrade-compatibility.md#unreleased-shared-browser-code).
- **Emailed codes inside a session survive a page reload too.** `VerifyEmail`, `Raise`,
  `ChangeEmail` and every `ActionProof` (`AddPasskey`, `RemoveMethod` and the others) gain
  `resume()` with the rules of `SignIn` and `PasswordReset`. Each note is tied to the session
  ID and resumes only for that session: another session drops it, and with no session restored
  `resume()` does nothing and keeps the note, so call it once the session is there. An
  `ActionProof` note also holds its purpose and target and resumes only for the same two;
  `ChangeEmail` at `code` keeps the new address and `challenge_id`. `proved` is not resumed,
  and no code, password, proof ID, token, authenticator secret or recovery code is saved.
  Destroying the component that made a `SignIn` now also clears the code and answers it held
  for a second factor, keeping the note. Impact class: `additive`. See
  [contract 030](../docs/knowledge/contracts/030-auth-and-session-systems.md#web) and the
  [upgrade guide](../docs/guides/190-upgrade-compatibility.md#unreleased-shared-browser-code).
- **Shared browser code for accounts.** `client/accounts` has a typed call for each shared
  account handler, and `runtime/accounts` the state of each flow: step, busy, refusal and
  resend timer. `LoginPage` and `ForgotPasswordFlow` take one in a new `flow` prop, and their
  callback props still work. `UnderlayHttpError` gains `retryAfter`, and
  `SessionCoordinator` gains `renew`. Impact class: `additive`. See the
  [upgrade steps](../docs/guides/190-upgrade-compatibility.md#unreleased-shared-browser-code).
- `createSerializedAutosave` in `@inflatable-cookie/underlay/runtime/forms`
  saves edits to a server one at a time. It retries failures, resends a save
  whose outcome is unknown before anything newer, and stops on a conflict. It
  has no SvelteKit dependency and is not exported from
  `@inflatable-cookie/underlay/patterns`; `@sveltejs/kit` is optional in
  `peerDependenciesMeta`. Impact class: `additive`. See the
  [form helpers guide](../docs/guides/096-form-helpers.md#autosaving-to-a-server)
  and [contract 090](../docs/knowledge/contracts/090-ts-runtime-and-client-orchestration.md#sveltekit-requirement-by-subpath)
  for which subpaths require SvelteKit 3.

  To adopt it in a consumer app that has its own copy:

  - Import `createSerializedAutosave` from
     `@inflatable-cookie/underlay/runtime/forms` and delete the local copy. Keep
     `isDefinitiveRefusal`, `provesNotCommitted` and `leavesDraftUnsettled`;
     they are now app rules.
  - Pass `provesNotCommitted` in the options of both callers. Without it, a
     refused invalid answer is retried.
  - Replace `resume(null)` with `drop()`. Where the argument may be `null`, call
     `resume(value)` or `drop()` to match.
  - Read `held()?.value` where the code read `held()`.
  - Expect `resume(value)` after `stop()` to send once. It used to discard the
     value without an error.
  - Drop the tests that cover only the queue, and run the mock exam and
     spreadsheet draft suites.

### Changed

- The config contract moves from 3.0 to 3.1 because only sample values in the
  `origin-rewrite` config fixture changed; no config keys, bindings, or loader
  behaviour changed, and consumers need do nothing. Impact class: `additive`.
  See the [combined changelog](../CHANGELOG.md).

## [0.21.5] - 2026-12-21

### Added

- `SystemScheduledTaskDetailPage` takes `jobHref`, for apps that mount jobs
  somewhere other than `/system/jobs`. It is used after a trigger and for row
  clicks, where `navigateToJob` still wins. Impact class: `additive`.
- `SystemScheduledTaskDetailPage` takes `jobRunsPageSize`. When set,
  `jobRunsLoader` receives `{ page, limit }` as a fourth argument and the tab
  shows page controls. Without it, the loader is called as before. The tab now
  shows the total whenever the loader returns one. Impact class: `additive`.

### Fixed

- A failed job runs load on `SystemScheduledTaskDetailPage` no longer repeats
  itself in a loop. It shows the error with a Retry button. A refresh now loads
  the runs once, even when the task detail is slow. Impact class: `additive`.

### Changed

- Additive release. Adopt `rust-v0.21.5` and `ts-v0.21.5` together. To roll
  back, pin `rust-v0.21.4` and `ts-v0.21.4`.
- Develop against `@inflatable-cookie/nightfire` `0.7.8`. Nightfire 0.7.8
  restyles the editors with framed blocks, tinted toolbars and a focus ring
  that matches Poodle's inputs; its API is unchanged, and the existing peer
  range (`>=0.7.1 <0.8`) already accepts it. The Rust `nightfire` tag stays
  at `v0.7.2`, and consumers change nothing. Guide 100 now documents
  excluding Nightfire from Vite pre-bundling in development. Impact class:
  `additive`.

## [0.21.4] - 2026-12-21

### Fixed

- Keep the session when a refresh is refused with `403 auth.csrf.invalid`. That
  refusal happens before the refresh token is checked, but it used to sign the
  user out, for example when two apps sharing a login started at the same time
  without a CSRF cookie. The session coordinator now retries once in the same
  lock, and a second CSRF refusal is `temporary`. The direct HTTP client keeps
  its tokens too, without a retry. Other 403 refusals still end the session.
  Apps must drop their cached CSRF token on this error, or the retry sends the
  same token again. Impact class: `additive`.

### Added

- Export `isCsrfInvalidError` from the client `http` and `session` modules, so
  apps can tell when to drop a cached CSRF token. Impact class: `additive`.

### Changed

- Additive release. Adopt `rust-v0.21.4` and `ts-v0.21.4` together. To roll
  back, pin `rust-v0.21.3` and `ts-v0.21.3`.
- Develop against `@inflatable-cookie/poodle-svelte` `0.8.3` and
  `@inflatable-cookie/nightfire` `0.7.7`. Poodle 0.8.3 fixes tables, text inputs
  with character counts, calendars and split buttons; Nightfire 0.7.7 is a
  small fix. The existing peer ranges
  (`>=0.6.2 <0.9` and `>=0.7.1 <0.8`) already accept both; the
  Rust `nightfire` tag stays at `v0.7.2`, and consumers change nothing. Impact
  class: `additive`.

## [0.21.3] - 2026-12-21

### Changed

- Additive release. Adopt `rust-v0.21.3` and `ts-v0.21.3` together. Apps may
  stay on Poodle 0.6.x or 0.7.x, or move to 0.8.x with npm Nightfire 0.7.6. To
  roll back, pin `rust-v0.21.2` and `ts-v0.21.2`, with Poodle below 0.8.
- Develop against `@inflatable-cookie/poodle-svelte` `0.8.0` and
  `@inflatable-cookie/nightfire` `0.7.6`, which accepts Poodle 0.8.0. The Poodle
  peer range widens to `>=0.6.2 <0.9`; the Nightfire peer range stays
  `>=0.7.1 <0.8`, and the Rust `nightfire` tag stays at `v0.7.2`. Poodle 0.8.0
  makes `IconButton` with no `variant` ghost instead of primary, and flattens
  buttons, pills, switches, checkboxes, radios, tabs and toggle groups. Every
  `IconButton` in Underlay sets a `variant`, so Underlay's own icon buttons keep
  their look. The metadata dialog trigger now takes Poodle's ghost hover fill.
  Before taking Poodle 0.8, apps should set `variant="primary"` on any
  `IconButton` they want solid. Impact class: `additive`.
- Flatten the entity list toolbar to match. The saved-view cards drop their
  shadow and outline and use the same fill as the filter controls. The filter
  summary pills use sentence case. Impact class: `additive`.

## [0.21.2] - 2026-12-21

### Changed

- Additive release. Adopt `rust-v0.21.2` and `ts-v0.21.2` together. App tests
  that match Underlay's old label text need updating. To roll back, pin
  `rust-v0.21.1` and `ts-v0.21.1`.
- Match Poodle's sentence-case labels. Section titles, table headers and small
  labels in the entity inline list, error log, media renditions, system job and
  scheduled task pages no longer use `text-transform: uppercase` or the letter
  spacing that went with it. Media rendition kinds show their first letter in
  upper case; the value itself is unchanged. The `RelationLink` copy button uses
  `variant="ghost"`, so it no longer reads as a solid button beside a link.
  Data values and public props are unchanged. Impact class: `additive`.
- Develop against `@inflatable-cookie/poodle-svelte` `0.7.1`, which moves
  section titles, table headers and small labels to sentence case. Underlay
  labels now match: "Display name", "Last updated", "Error code", "Total
  errors" and similar, with acronyms such as ID unchanged. Apps whose tests
  match the old Title Case label text, such as `getByLabelText(/^Display Name/)`
  or a column header, need updating. The peer range is unchanged. Impact class:
  `additive`.

### Fixed

- The `tracked-secrets` consumer security check now allows a tracked file
  ending in `.schema` (such as `.env.schema`, which names keys and holds no
  secrets) the same way it already allowed one ending in `.example`. The
  check still judges filenames only and does not inspect file contents.
  Every other tracked name still fails, including `.env`, `.env.local`,
  `.env.schema.local`, and `config/local.toml`. Impact class: `additive`;
  consumers need no code change.

## [0.21.1] - 2026-12-21

### Changed

- Additive release. Adopt `rust-v0.21.1` and `ts-v0.21.1` together. Apps may
  stay on Poodle 0.6.x or move to 0.7.x. To roll back, pin `rust-v0.21.0` and
  `ts-v0.21.0`, with Poodle below 0.7.
- Develop against `@inflatable-cookie/poodle-svelte` `0.7.0` and
  `@inflatable-cookie/nightfire` `0.7.5`. The Poodle peer range is now
  `>=0.6.2 <0.8`; the Nightfire peer range stays `>=0.7.1 <0.8`, and the Rust
  `nightfire` tag stays at `v0.7.2`. Poodle 0.7.0 restyles ListCard, NavCard,
  SidebarNav, Callout, RemediationBanner, EmptyState, ToastStack and OrderBy and
  retires 11 CSS recipe hooks. Underlay sets none of them; the EntityListCard
  `min-width: 0` rule and EntityListToolbar OrderBy placeholder text color still
  fit the new look. Nightfire 0.7.5 widens its Poodle peer range to include
  Poodle 0.7.0. `check:poodle-floor` still checks Poodle 0.6.2, and
  `check:poodle-variables` needs no range-specific change. Apps that take
  Poodle 0.7 need Nightfire 0.7.5 or later, whose peer range accepts it.
  Impact class: `additive`.

### Fixed

- The `build-env-read` consumer security check ignores a matching line in
  `vite.config.*`, `svelte.config.*`, and `*generate-public-config*` files
  only when its first non-space characters are `//` and it contains none
  of `*/`, `${`, or `process.env`, so comments mentioning `ENVIRONMENT`
  no longer need rewording. Every other matching line still fails,
  including code with a trailing comment and text inside a block comment,
  and the per-line `conformance: allow` waiver and report format are
  unchanged. This is a plain per-line test with no state between lines:
  a `//`-led line inside a template, string, or block comment opened on
  an earlier line can pass if it has none of those markers. Impact
  class: `additive`; consumers need no code change.

## [0.21.0] - 2026-12-20

### Breaking

- Underlay components now read colours as
  `var(--underlay-color-NAME, <Poodle colour>)` instead of defining
  fixed light and dark `--underlay-color-*` values in `tokens.css`. Underlay
  defines no `--underlay-color-*` defaults, so Poodle themes and nested
  `[data-theme]` scopes resolve every component colour. Remove any app
  `--underlay-color-*` mapping onto Poodle, replace the app's own reads of
  removed names with the Poodle colour, and keep an override only for a
  deliberate difference using the current names. Component script colours now
  use Poodle variables too, and `effigy health` rejects fixed component colours.
  Impact class: `breaking`. See the
  [0.21.0 upgrade note](../docs/guides/190-upgrade-compatibility.md#upgrading-to-0210),
  [contract 023](../docs/knowledge/contracts/023-release-and-compatibility-rollout.md),
  and the [auth](../docs/guides/062-auth-ui-components.md),
  [pagination](../docs/guides/093-pagination.md),
  [shared admin patterns](../docs/guides/098-shared-admin-patterns.md), and
  [admin](../docs/guides/110-admin.md) guides.

### Changed

- Develop against Poodle `0.6.6`, keeping the peer range at `>=0.6.2 <0.7`
  and keeping `createRetainedDialog` for Poodle 0.6.2 and 0.6.3. Poodle 0.6.6
  fixes pages that returned a 500 under `vite dev` when they were
  server-rendered and passed elements into a Poodle component. Apps that
  server-render pages should use Poodle `0.6.6` or later; apps that do not
  server-render can stay on any version in the peer range. Impact class:
  `additive`. See
  [contract 023](../docs/knowledge/contracts/023-release-and-compatibility-rollout.md)
  and the [Nightfire guide](../docs/guides/076-nightfire.md).
- Adopt `rust-v0.21.0` and `ts-v0.21.0` together. Peer ranges, wire 1.0 and
  config 3.0 are unchanged. To roll back, pin `rust-v0.20.3` and `ts-v0.20.3`
  and restore the app's `--underlay-color-*` mapping.

## [0.20.3] - 2026-12-20

### Changed

- The development dependency `@inflatable-cookie/nightfire` moves to `0.7.3`.
  The peer range `>=0.7.1 <0.8` is unchanged. Nightfire 0.7.3 fixes dark text
  in dark themes and needs no stylesheet import or dark overrides. Impact
  class: `additive`; consumers change nothing. See the
  [Nightfire guide](../docs/guides/076-nightfire.md).
- Adopt `rust-v0.20.3` and `ts-v0.20.3` together. Peer ranges, wire 1.0 and
  config 3.0 are unchanged. To roll back, pin `rust-v0.20.2` and `ts-v0.20.2`.

## [0.20.2] - 2026-12-20

### Added

- The unsaved-changes guard covers saves, uploads and several drafts. `busy`
  blocks leaving while a save can't be taken back and calls `onBlocked`;
  `onDiscard` runs when the user discards. A guard created without `form` (now
  optional) shares one check and dialog with every guard below it, and
  `isClean(except?)` queries them. `UnsavedChangesDialog` takes `title`,
  `description`, `confirmLabel` and `cancelLabel`. `SpaFormShell` and
  `EntityFormPage` take `busy`, `onBlocked`, `onDiscard` and
  `unsavedChangesDialog`, and expose `unsavedChanges`. New types:
  `UnsavedChangesGuard`, `UnsavedChangesDialogCopy`. Existing callers behave as
  before. Impact class: `additive`. See the
  [admin guide](../docs/guides/110-admin.md#a-form-with-an-upload).

### Changed

- `AuthConfig.onRefresh` is now optional. When a `client/session` coordinator
  handles the request, configure `configureAuth()` with the token getter alone;
  a 401 without a handler preserves the original error and does not retry. A
  command with its own `Authorization` header bypasses the coordinator and
  still needs a refresh handler or must drop that header. Impact class:
  `additive`. See the
  [session guide](../docs/guides/065-session-management.md#shared-browser-session-coordinator-client-session),
  [admin guide](../docs/guides/110-admin.md), and
  [upgrade note](../docs/guides/190-upgrade-compatibility.md#shared-client-session-coordinator-2026-12-20).
- Adopt `rust-v0.20.2` and `ts-v0.20.2` together. Peer ranges, wire 1.0 and
  config 3.0 are unchanged. To roll back, pin `rust-v0.20.1` and `ts-v0.20.1`,
  and undo any use of the new guard options or a missing `onRefresh`.

## [0.20.1] - 2026-12-20

### Added

- Shared client session coordinator from
  `@inflatable-cookie/underlay/client/session`: `createSessionCoordinator()`,
  `configureSessionCoordinator()`, `getSessionCoordinator()`, and the
  `SessionCoordinator`/`SessionRefreshOutcome` types. It is framework-free,
  owns the access token and expiry, shares one refresh per page, uses a
  configurable Web Locks name for tab turn-taking (bounding the lock wait to
  `lockWaitTimeoutMs`, default 10 seconds, before refreshing without it),
  retries once on `auth.token_invalid`, and returns `success`, `replaced`,
  `temporary`, `revoked`, or `stale` outcomes. Optional `sessionId` lets a
  refresh returning a different id bump the generation, reject waiting callers
  without replaying, hold the new session's tokens (clearing an omitted
  body-mode refresh token), and invoke `onSessionReplaced`. App login,
  registration, 2FA, route, and user types stay in app callbacks; cookie and
  body-token transport are both supported.
  `configureSessionCoordinator(session, { origins })` binds the coordinator
  only for clients whose parsed `baseUrl` origin matches the required non-empty
  `http:`/`https:` origin list (explicit `session` still works for any
  `baseUrl`), with `session: false` (or `auth: false`) opt-outs for
  public/auth endpoints. Aborting a request stops it waiting for its token
  without cancelling the shared refresh. The binding throws during SSR and
  server renders use per-request coordinators or token stores instead of
  module-global state. Impact class: `additive` for `underlay-reference` and
  one other consumer app; existing `client/http` exports and app auth managers keep working.
  See the
  [session coordinator guide](../docs/guides/065-session-management.md#shared-browser-session-coordinator-client-session)
  and the [upgrade note](../docs/guides/190-upgrade-compatibility.md#shared-client-session-coordinator-2026-12-20).
  - Consumer app migration: in the app's `auth-manager.ts` and
    `client-factory.ts`, replace the token store, per-page refresh promise,
    Web Locks wrapper, generation guard, and `auth.token_invalid` retry with a
    cookie-mode coordinator using an app-unique lock name (for example
    `"acme-auth-refresh"`). Keep `authCommands`, user/session types, and
    login/register/2FA/passkey callbacks in the app through
    `login()`/`setSession()`/`logout()`; bind once in the browser with API
    origins (`configureSessionCoordinator(session, { origins: [apiBaseUrl] })`),
    keep per-call clients on the binding, give `credentials: "include"`
    auth/CSRF clients `session: false`, map `sessionId: response.session_id`
    in `extractTokens` with `onSessionReplaced` to reload or reset user state,
    and surface the separately exposed 429 state/outcome.
  - underlay-reference migration: in `packages/acme-client/src/utils/auth-manager.ts`
    and `client-factory.ts`, replace the token store, `refreshOnce`, and
    `sharedRefreshInFlight` with a coordinator bound for browser clients with
    API origins (`configureSessionCoordinator(session, { origins: [apiBaseUrl] })`)
    and `session: false` on login/register/refresh/public clients. Keep
    `AuthSession`/user types and app callbacks in the app, map
    `sessionId: response.session_id` in `extractTokens` with
    `onSessionReplaced` to reload or reset user state, use cookie mode in the
    browser and body mode where refresh tokens are app-managed, and keep
    temporary failures (including 429) from signing the user out.

### Fixed

- Refresh failure classification now treats only HTTP 400, 401, and 403 from
  the refresh endpoint as revoked; every other failure, including statusless
  transport, abort, or app errors as well as network errors, 5xx, 429, and
  other non-revoked statuses, is transient and preserves the session.
  `isTransientRefreshError()` is the single shared rule, and
  `isRefreshRateLimitedError()` exposes 429 separately. Impact class:
  `additive`.
- A request whose session is logged out or replaced while obtaining its token
  or during proactive refresh is rejected before sending, and a delayed 401
  from a logged-out or replaced session is rejected instead of refreshing or
  replaying against the next session. Body-token mode retains its refresh token
  across a same-session refresh that omits it, but clears it when a replacement
  login/session omits it so one user cannot inherit another user's refresh
  token. A synchronously failed refresh cannot leave a settled promise cached.
  Impact class: `additive`.
- Adopt `rust-v0.20.1` and `ts-v0.20.1` together: the 10-second lock wait relies
  on the server accepting overlapping refreshes. Peer ranges, wire 1.0 and
  config 3.0 are unchanged. To roll back, pin `rust-v0.20.0` and `ts-v0.20.0`,
  and undo any move to `client/session`.

## [0.20.0] - 2026-12-19

### Breaking

- `SystemMediaTrashListPage` no longer links each trashed-media card to
  `/media/{id}` by default. The media detail API returns 404 for trashed
  items, so the link opened a page that could not load. Impact class:
  `breaking`.
  - Apps whose media detail page can load trashed items must pass
    `getMediaHref` to keep the card link. Without it, their cards stop linking.
  - Apps that already pass `getMediaHref` or `onMediaClick` need no change.
    `onMediaClick` still takes precedence over `getMediaHref`.
  - A card without a link is not a tab stop, does not look clickable and does
    not react to Enter. Restore and Delete still work.
- Adopt `rust-v0.20.0` and `ts-v0.20.0` together. Underlay-reference needs no
  code change, and the other consumer app doesn't use this page. Poodle `>=0.6.2 <0.7`, wire
  1.0 and config 3.0 are unchanged. To roll back, pin `rust-v0.19.2` and
  `ts-v0.19.2`; Poodle 0.6.5 can stay.

### Changed

- Develop against Poodle `0.6.5`, keeping the peer range at `>=0.6.2 <0.7`
  and keeping `createRetainedDialog` for Poodle 0.6.2 and 0.6.3. Poodle 0.6.5
  makes `ListCardCounter`, `ToolCall`, not-live `ListCard`, `Pagination`,
  `Tree` and other muted text readable at full opacity in every built-in
  theme, and returns focus from menus, popovers and pickers just after they
  close.
- `EntityListToolbar` no longer dims its filter controls with opacity, which
  faded the text of the Poodle inputs and selects inside them. Active and
  placeholder states keep their colour.
- The component test that checks focus after a retained card dialog closes now
  waits for the deferred focus return, so it passes on Poodle 0.6.2 and 0.6.5.
- Consumer tests that assert focus right after closing a menu, popover or
  picker should wait for the deferred focus return, as the Poodle 0.6.5 release
  notes ask.

## [0.19.2] - 2026-12-19

### Changed

- Develop against Poodle `0.6.4`, keeping the peer range at `>=0.6.2 <0.7` and
  keeping `createRetainedDialog` for Poodle 0.6.2 and 0.6.3. Poodle 0.6.4 also
  returns focus when an open dialog is removed and when a `ListCard` menu
  closes; both leave focus alone once `keepListFocus` has moved it, and
  `keepListFocus` leaves focus alone when Poodle restores it to a connected
  control.
- Impact class is additive for underlay-reference and one other consumer app. Adopt
  `rust-v0.19.2` and `ts-v0.19.2` together. Poodle 0.6.2 and 0.6.3 are still
  supported. Wire 1.0 and config 3.0 are unchanged. To roll back, pin
  `rust-v0.19.1` and `ts-v0.19.1`; Poodle 0.6.4 can stay.

### Fixed

- `keepListFocus` moves focus to a row's first tabbable control (or the row
  itself) when the focused control is removed while its row stays in place,
  such as revoking a session in `UserSessionsList` where the row becomes
  `revoked` and its actions menu button is replaced by `Copy Session ID`. A
  control that is only disabled while every item stays does not move focus,
  and focus moved by the user or a closing dialog is left alone.

## [0.19.1] - 2026-12-19

### Changed

- Develop against Poodle `0.6.3`, keeping the peer range at `>=0.6.2 <0.7`.
  Poodle 0.6.3 keeps custom-accent pill text readable in every theme, sets
  `color-scheme` per theme, and stops the `derived_inert` warning when a
  dialog is unmounted by its own `onConfirm`. No Underlay source changes are
  needed: the retained-dialog helper from 0.19.0 stays, because focus return
  for a dialog unmounted while open is not in 0.6.3. Underlay's own pill
  accents (`AdminPill` kinds and media version states) were checked at 4.5:1
  or better in light and dark Poodle themes under the 0.6.3 pill rules.
  `check:poodle-floor` runs against Poodle 0.6.2 again in `validate`, because
  the floor now differs from the development version.
- Impact class is additive for underlay-reference and one other consumer app. Adopt
  `rust-v0.19.1` and `ts-v0.19.1` together. Poodle 0.6.2 is still supported.
  Wire 1.0 and config 3.0 are unchanged. Check anything that relied on
  `AdminUserMenu` calling `onNavigate` as soon as Log out is pressed. To roll
  back, pin `rust-v0.19.0` and `ts-v0.19.0`; Poodle 0.6.3 can stay.

### Fixed

- `AdminUserMenu`'s trigger is a real button: one tab stop, `aria-expanded` on
  the control, and focus returns to it after Escape or cancelling Log out.
- `AdminUserMenu` calls `onNavigate` after a confirmed log out instead of when
  Log out is pressed. A mobile overlay that closed on that call unmounted the
  confirm dialog, so mobile users could not log out.
- Shared lists keep focus when the focused item is trashed, restored, purged,
  revoked or batch-removed: it moves to the next item, else the previous one,
  else the empty state or heading. Focus the user has moved is left alone.
- `SystemMediaTrashListCard`'s Restore and Delete buttons no longer also follow
  the card's link, which navigated away before either could finish.

## [0.19.0] - 2026-12-19

### Breaking

- Raise the peer floors to Poodle `>=0.6.2 <0.7` and Nightfire
  `>=0.7.1 <0.8`. Impact class is breaking for `underlay-reference` and
  one other consumer app. Poodle 0.5 and 0.6.0/0.6.1 can load an embed host outside its
  allow-list and lack the interactive menu trigger state; Nightfire 0.7.0
  does not support Poodle 0.6 and lacks its embed host fix. Update both peer
  pins and run one root install; a clean install of the packed Underlay at both
  floors needs no overrides. Underlay develops against Nightfire `0.7.2` and
  the Rust `nightfire` `v0.7.2` tag, which keeps start times and unlisted Vimeo
  hashes on videos pasted as page links; consumers with a direct Rust
  `nightfire` dependency move it to `v0.7.2` too. Reparse stored Poodle embed
  results from their original input and apply your allow-list again before
  rendering them, because results parsed before Poodle 0.6.2 can carry an
  incorrect provider label; `originalEmbed` is still raw, untrusted input and
  generic embeds need sanitizing before display. Custom action-menu trigger
  snippets must render a focusable button and now receive
  `{ expanded, hasPopup }`. Validation: `effigy validate` and
  `effigy qa:docs`. See the [Nightfire guide](../docs/guides/076-nightfire.md)
  and [contract 023](../docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

### Changed

- Impact class: `breaking` (consumer rollout).
- Affected consumers: underlay-reference and one other consumer app.
- Train pins and contract versions: `rust-v0.19.0` and `ts-v0.19.0`, wire 1.0
  and config 3.0.
- Required actions:
  - Pin both release tags where both trains are used.
  - Install Poodle 0.6.2 or later and Nightfire 0.7.1 or later first.
  - Move any direct Rust `nightfire` dependency to `v0.7.2`.
  - Make sure custom action-menu trigger snippets render a focusable button.
  - Reparse stored Poodle embed results, if you keep any.
- Validation: run the consumer's normal validation, and check menus and their
  dialogs by keyboard.
- Rollback: pin `rust-v0.18.6` and `ts-v0.18.6`, and Rust `nightfire` `v0.7.1`.
  Keep Poodle 0.6.2 and Nightfire 0.7.1 or later for the embed fixes; 0.18.6
  supports both.

- `EntityActionsMenu`, `MediaActionsMenu`, and `EntityDetailPage` opt into
  Poodle's `triggerIsInteractive` Menu trigger mode, so the real button is the
  one tab stop and carries `aria-expanded` and `aria-haspopup`. Custom `trigger`
  snippets now receive `{ expanded, hasPopup }`; zero-argument snippets still
  work. A custom snippet must render a focusable button because the wrapper no
  longer supplies the tab stop.
- Develop against Poodle `0.6.2` and Nightfire `0.7.2` (keeping the Nightfire
  peer floor at `0.7.1`); `check:poodle-floor` skips the duplicate floor run
  when the floor equals the development version.

### Fixed

- Dialogs opened from menus stay mounted until Poodle reports them closed, so
  focus returns to the trigger after Escape, after an action, and after
  cancelling a dialog instead of dropping to `body`. Shared confirm dialogs
  use one retained-dialog state helper across `EntityActionsMenu`,
  `MediaActionsMenu`, `EntityDetailPage`, `MediaListCard`,
  `SystemMediaTrashListCard`, `UserSessionsList`, `EntityListBatchControls`,
  and `AdminUserMenu`.

## [0.18.6] - 2026-12-19

### Changed

- Develop against Nightfire 0.7.1, which supports Poodle 0.6 and fixes embed
  host validation. The peer floor remains 0.7.0 because raising it is breaking;
  consumers should upgrade to 0.7.1. YouTube, Vimeo and Audioboom embeds no
  longer retain width, height, allow, referrerpolicy or title; size frames in
  CSS and give the block a title. Bun below 1.5.0 needs jsdom 31.0.1 for
  Nightfire rendering.
- Adopt `rust-v0.18.6` and `ts-v0.18.6` together, and move any direct Rust
  `nightfire` dependency to `v0.7.1` in the same change. Wire 1.0 and config
  3.0 are unchanged. To roll back, pin `rust-v0.18.5` and `ts-v0.18.5`.

### Fixed

- Table row links (`rowHref`) wrap the first row-header cell's content instead
  of covering the whole row, so row text can be selected and tooltips show. A
  cell with its own controls gets a separate `View` link beside them.
  `ErrorLogListPage` links the request cell. The
  `underlay-entity-list__row-link` class is gone; apps that styled it or relied
  on clicking anywhere in a row need to adjust.
- `tokens.css` applies its dark values under Poodle's dark themes (`cobalt`,
  `eclipse`, `forest`, `graphite`, `hornet`, `midnight`, `nord`, `rose`,
  `solarized`), not only `dark`. This changes every Underlay colour token in
  apps on those themes, and makes `Log out` and danger nav links readable.
- Trashing or purging media from a list no longer logs Svelte's
  `derived_inert` warning. Other shared confirm dialogs now unmount only after
  they close.
- `SystemJobDetailPage`, `SystemScheduledTaskDetailPage`,
  `ErrorLogDetailPage`, `UserSessionsList` and `UserActivityList` reload when
  their id changes and never show a late response for the previous one.

## [0.18.5] - 2026-12-19

### Changed

- The `@inflatable-cookie/poodle-svelte` peer range is now `>=0.5.0 <0.7`.
  No Underlay source changes are needed. Impact class is additive. Apps moving
  to Poodle 0.6 follow its
  [migration guide](https://github.com/inflatable-cookie/poodle/blob/v0.6.1/docs/release-notes/0.6.0.md)
  for their own imports. Nightfire `0.7.0` still declares Poodle below `0.6`,
  so npm refuses that pair and Bun installs it outside Nightfire's range.
- Shared table lists accept optional `rowHref`, `rowLinkLabel`, and `rowNavigate`
  props for real row links. `SystemJobListPage` exposes each job row's visible
  `View details` link, and `UsersListPage` plus `ErrorLogListPage` link rows to
  their detail pages. Links preserve modified clicks and custom navigators while
  leaving row actions and selection intact.
- Impact class is additive for underlay-reference and one other consumer app. Adopt
  `rust-v0.18.5` and `ts-v0.18.5` together. Wire 1.0 and config 3.0 are
  unchanged. To roll back, pin `rust-v0.18.4` and `ts-v0.18.4`.

### Fixed

- Moving media to trash no longer logs a Svelte `derived_inert` warning from
  the shared actions menu.
- Template styles now use supported Poodle theme variables for colours, spacing and typography.

## [0.18.4] - 2026-12-19

### Changed

- `EntityFormPage` and `SpaFormShell` now prompt by default before leaving
  with unsaved changes. Set `warnOnUnsavedChanges={false}` to opt out.
  Successful saves now use SvelteKit navigation by default.
- Impact class is additive for underlay-reference and one other consumer app. Adopt
  `rust-v0.18.4` and `ts-v0.18.4` together. Wire 1.0 and config 3.0 are
  unchanged. To roll back, pin `rust-v0.18.3` and `ts-v0.18.3`. Run `effigy test:components` in Underlay and check the
  affected forms in each consumer. See the [admin guide](../docs/guides/110-admin.md#createedit-page-pattern).

### Fixed

- Media actions menu triggers and `EntityDetailPage` error retry actions render
  correctly.

## [0.18.3] - 2026-12-19

### Changed

- Shared system and media workflow pages use SvelteKit navigation by default. Scheduled task links navigate once and preserve modified clicks; custom navigators still handle ordinary clicks.

## [0.18.2] - 2026-12-18

### Added

- Shared list wrappers forward `emptyTitle`, `emptyMessage`, and `emptyActions`.
  `UsersListPage` also accepts `canAdd` to hide its add action in the header and
  empty state; it defaults to `true`.

## [0.18.1] - 2026-12-17

### Changed

- Impact class: `additive`; the filter default and filtered empty-state copy
  change existing visible behavior, but consumers do not have to change code.
- Affected consumers: underlay-reference and one other consumer app, where they use these
  admin list templates.
- Train pins and contracts: `rust-v0.18.1` and `ts-v0.18.1`; wire 1.0 and
  config 3.0 are unchanged.
- Consumer actions:
  - Set `filterToolbarCollapsed={true}` on `EntityListPage` or `MediaListPage`
    to retain collapsed filters; otherwise filters now open by default.
  - Review filtered empty states: their default message now reads “Try adjusting
    your filters or add a new item.” instead of “Try adjusting your filters or
    create a new item.”
  - After the paired tags are published, update the consumer's Underlay pins
    and lockfiles, then validate its affected list pages.
- Validation: run `effigy test:components` in Underlay and the consumer's normal
  checks after upgrading; in mixed workspaces also run
  `bun run underlay-workspace-shape . --check-contracts`.
- Release and rollout guidance: [release procedure](../docs/knowledge/contracts/release.md)
  and [compatibility rollout](../docs/knowledge/contracts/023-release-and-compatibility-rollout.md).

### Added

- `EntityList` and `EntityListPage` accept `emptyTitle`, `emptyMessage`, and
  `emptyActions` for empty results, including filtered results. Admin
  navigation links and children accept `endLabel`.

## [0.18.0] - 2026-12-13

### Breaking

- The standalone `@inflatable-cookie/underlay-config` package is retired.
  The config loader, env-authority tooling and bin ship in
  `@inflatable-cookie/underlay`. All eight Svelte-layer peers are optional
  at install time. Consumers declare the peers their imports use.

### Changed

- Impact class: `breaking` (consumer rollout).
- Affected consumers: underlay-reference and one other consumer app.
- Train pins and contract versions: `rust-v0.18.0` and `ts-v0.18.0`, wire 1.0
  and config 3.0.
- Required actions:
  - Pin both release tags where both trains are used.
  - Replace standalone config pins with `@inflatable-cookie/underlay` and
    import config helpers from `@inflatable-cookie/underlay/config`.
  - Declare any missing Svelte peers listed in the upgrade note.
- Validation:
  - Run the consumer's normal validation, including config checks where used.
  - In mixed workspaces, run `bun run underlay-workspace-shape . --check-contracts`.
- Removal date: 2026-12-13.
- Rollback: pin `rust-v0.16.0`, `ts-v0.17.1`, and `config-v0.16.0` where used.
- Reference docs:
  - [Upgrading to 0.18.0](../docs/guides/190-upgrade-compatibility.md#upgrading-to-0180).

- Standalone config release history:
  - `config-v0.16.0` (2026-12-13) shipped config 3.0 and removed the deprecated
    `PUBLIC_HOST`, `PUBLIC_PORT` and `PUBLIC_SCHEME` bridge. Use
    `app.urls.api_base_url` or Effigy's `EFFIGY_PROFILE_API_PUBLIC_URL`.
  - `config-v0.15.0` (2026-12-11) shipped config 2.0. The loader rejects
    `statement_cache_capacity = 0` for PostgreSQL transaction pooling.
    Omit the value or set a positive one.
  - `config-v0.14.0` (2026-12-11) declared config 1.2, supported service
    requirements in deployed checks, and resolved Rust string constants in
    env-authority scans. Effigy profile config gained
    `EFFIGY_PROFILE_BUCKET` support for the S3 bucket and its public URL.

### Fixed

- Consumer security exclusions now match repo-relative paths. Consumers checked
  out under directories named `underlay`, `test` or `bin` may see findings that
  were hidden before.

## [0.17.1] - 2026-12-13

### Fixed

- The `row-enrichment-loop` consumer check recognizes borrowed iterables and
  iterator methods, and explains when an allowance has no matching loop on the
  following statement.
  Loops over `&xs`, `&mut xs`, `xs.iter()` or `xs.iter_mut()` that contain an
  `.await` are now detected, so consumers may see new findings where the check
  used to miss them. An existing allowance above such a loop now matches it.
  Rollback: pin `ts-v0.17.0`.

## [0.17.0] - 2026-12-13

### Changed

- Impact class: `breaking`
- Affected consumers: underlay-reference and one other consumer app.
- Train pins and contract versions: `rust-v0.16.0`, `ts-v0.17.0` and `config-v0.16.0`, with wire 1.0 unchanged and
  config 3.0.
- Required actions:
  - Delete `PUBLIC_HOST`, `PUBLIC_PORT` and `PUBLIC_SCHEME` declarations from
    `config/env.toml` and any docs that list them.
  - Set `app.urls.api_base_url` in config. Effigy profiles already set
    `EFFIGY_PROFILE_API_PUBLIC_URL`.
  - Upgrade `rust-v0.16.0`, `ts-v0.17.0` and `config-v0.16.0` together.
- Validation:
  - The app's config checks (`qa:env-authority` or equivalent) and a normal
    API start with no `PUBLIC_*` variables set.
- Deprecation/removal date: deprecated in 0.13; removed 2026-12-13.
- Rollback: pin `rust-v0.15.2`, `ts-v0.16.1` and `config-v0.15.0` together.

### Breaking

- The deprecated `PUBLIC_HOST`, `PUBLIC_PORT` and `PUBLIC_SCHEME` URL bridge
  has been removed. Delete `PUBLIC_*` declarations from `config/env.toml` and
  set `app.urls.api_base_url`. Effigy profiles already provide
  `EFFIGY_PROFILE_API_PUBLIC_URL`. The config contract moves from 2.0 to 3.0;
  upgrade Rust, embedded TypeScript config and standalone config together.

## [0.16.1] - 2026-12-11

### Changed

- Consumer security checks recognize Tauri CSP and directly imported workspace
  CSP helpers, and count HTML CSP only in app entry files. SVG blacklist checks
  scan application source rather than QA scripts. A consumer's desktop app and
  shared helper layouts may therefore report different results.
  underlay-reference and one other consumer app both pass every check at their
  current `main`.
- `effigy test:coverage` runs the TypeScript coverage gate. Runtime code keeps
  its thresholds, and tools and config/CLI code have their own floors.

## [0.16.0] - 2026-12-11

### Breaking

- The embedded config contract moves to 2.0 (was 1.2). The TypeScript config
  loader now fails with `services.postgres.statement_cache_capacity` when
  `services.postgres.pooling = "transaction"` and the capacity is `0`,
  matching the Rust loader. Unset the value or set a positive one. Session
  pooling still accepts zero. Upgrade together with `rust-v0.15.0` (and
  `config-v0.15.0` where the standalone package is used), since every train
  in a consumer must share the config epoch.

### Changed

- Impact class: `breaking`
- Affected consumers: underlay-reference and one other consumer app (its admin,
  front and root, wherever the config contract is checked).
- Train pins and contract versions: `ts-v0.16.0`, config contract 2.0, wire
  contract 1.0 unchanged. Requires `rust-v0.15.0`, plus `config-v0.15.0`
  for standalone config users.
- Required actions:
  - Remove `statement_cache_capacity = 0` under transaction pooling, if set.
  - Bump all three trains together.
- Validation:
  - `underlay-workspace-shape . --check-contracts` reports config 2.0 on
    every train.
  - `underlay-consumer-security .` passes for each web app (CSP is now
    checked per app).
- Deprecation/removal date: `n/a`
- Rollback: pin `ts-v0.15.0` together with `rust-v0.14.2` and
  `config-v0.14.0`.

### Changed

- **Behaviour change:** `underlay-consumer-security` checks CSP per web app;
  workspaces that relied on another app’s CSP configuration can now fail.

## [0.15.0] - 2026-12-11

### Breaking

- In `ts-v0.15.0`, `createCspResolveOptions` stops stamping nonces into rendered
  HTML and forwards the supplied options unchanged. Its return type now makes
  `transformPageChunk` optional. `generateNonce` and `applyCspHeaders` are
  also deprecated. `applyCspHeaders` preserves existing enforcing and
  report-only CSP headers. On a response without either header, its nonce
  argument still adds a CSP source, so standalone callers must supply a
  matching nonce through their own renderer.

  **Migration for underlay-reference (`acme-front`, `acme-admin`) and a consumer
  admin app.** Remove the manual nonce and CSP calls from `src/hooks.server.ts`.
  Pass existing options to `resolve` directly and use `applySecurityHeaders`
  for non-CSP headers. Move the policy to `kit.csp` in Kit 2 or to the
  `sveltekit({ csp })` plugin options in Kit 3. Keep the consumer admin app's existing hash
  mode for its static build. For static output, verify the built hashes and
  the host's CSP together.

  On a dynamically served page, verify that the enforcing CSP header nonce
  matches the script nonces in the HTML and that an injected body script with
  `nonce="%sveltekit.nonce%"` keeps the literal value and stays inert. See the
  [security guide](../docs/guides/068-security.md#content-security-policy-csp).

  The `underlay-consumer-security` `csp-served` check now accepts a `csp`
  option in `svelte.config.*` or `vite.config.*` as a serving-layer source.

### Changed

- Impact class: `breaking`
- Affected consumers: underlay-reference (`acme-front`, `acme-admin`) and
  a consumer admin app, wherever `src/hooks.server.ts` calls `generateNonce`,
  `createCspResolveOptions` or `applyCspHeaders`.
- Train pins and contract versions: `ts-v0.15.0`; wire and config contracts
  unchanged. Pair with `rust-v0.14.2` for the auth security fixes.
- Required actions:
  - Move CSP to `kit.csp` (Kit 2) or `sveltekit({ csp })` (Kit 3) and drop the
    manual nonce calls, per the migration note above.
- Validation:
  - A served page's CSP header nonce matches its script nonces, and an
    injected `nonce="%sveltekit.nonce%"` stays literal.
  - `bunx underlay-consumer-security .` reports `PASS csp-served`.
- Deprecation/removal date: `n/a` (the deprecated helpers remain until a
  later minor).
- Rollback: pin `ts-v0.14.0`. That restores nonce stamping and drops the
  route-protection fix.
- Reference docs:
  - [Security guide](../docs/guides/068-security.md#content-security-policy-csp)

### Security

- Route protection now fails closed on encoded separators and dot segments:
  `isPublicPath` never treats a path containing `%2F`, `%5C` or `%2E` (any
  case, including double-encoded forms) as public, and `normalizePath`
  returns `""` for encoded separators and nested percent escapes. This
  closes bypasses where `/admin/users/..%2F..%2Flogin` or `/%256cogin`
  matched the public `/login` path while SvelteKit routing served a
  protected dynamic route. Matching otherwise mirrors the router's single
  `decode_pathname` pass (`%25` preserved, `decodeURI` per piece).

## [0.14.0] - 2026-12-11

### Security

- HTTP client debug logs now include the method and request pathname only, so
  query strings and their values are not printed.

### Added

- `underlay-migrate-0.14` rewrites Rust imports, Cargo dependencies and
  features, and all three Underlay train pins. Use `--dry-run` to preview the
  diff or `--check` to detect pending edits.

- The root package gets its own `ts-v` tags and declares the minimum wire
  revision it needs. Run `underlay-workspace-shape --check-contracts` against
  the installed dependencies when changing pins.
