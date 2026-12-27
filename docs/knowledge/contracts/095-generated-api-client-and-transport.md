# Contract: Generated API Client and Transport

Status: active
Owner: repo maintainers
Depends on: `010-foundation-primitives-and-envelopes.md`, `020-http-transport-and-server-boundary.md`, `030-auth-and-session-systems.md`, `032-openapi-quality-and-declaration.md`, `090-ts-runtime-and-client-orchestration.md`, `115-admin-resource-api-shapes.md`

## Purpose

Define the generated TypeScript API client contract Underlay owns:

- the OpenAPI-to-TypeScript command generator and its config
- the instance-scoped `ApiTransport` that generated commands call
- the strictly opt-in `ResponseCache` the transport can compose
- the CSRF, credentials, rate-limit, and wire-naming rules those layers share

This contract sits above the lower HTTP transport in `020` and beside the TS
runtime orchestration in `090`. It does not redefine envelope meaning (`010`,
`115`), OpenAPI declaration quality (`032`), or session/token ownership
(`030`). It fixes how a declared API becomes typed commands, and how those
commands behave on the wire.

Adoption steps and wire-parity checks live in
[`docs/guides/080-typescript-client.md`](../../guides/080-typescript-client.md).
The architecture summary lives in
[`docs/knowledge/architecture/030-ts-api-client.md`](../architecture/030-ts-api-client.md).

## Sources of Truth

Primary:

- [`ts/src/client/transport.ts`](../../../ts/src/client/transport.ts)
- [`ts/src/client/cache.ts`](../../../ts/src/client/cache.ts)
- [`ts/src/client/errors.ts`](../../../ts/src/client/errors.ts)
- [`ts/src/client/refresh-errors.ts`](../../../ts/src/client/refresh-errors.ts)
- [`ts/src/client/http.ts`](../../../ts/src/client/http.ts)
- [`ts/src/tools/client-gen/config.ts`](../../../ts/src/tools/client-gen/config.ts)
- [`ts/src/tools/client-gen/index.ts`](../../../ts/src/tools/client-gen/index.ts)
- [`ts/src/tools/client-gen/operations.ts`](../../../ts/src/tools/client-gen/operations.ts)
- [`ts/src/tools/client-gen/openapi.ts`](../../../ts/src/tools/client-gen/openapi.ts)
- [`ts/src/tools/client-gen/emit.ts`](../../../ts/src/tools/client-gen/emit.ts)
- [`ts/bin/underlay-generate-client.ts`](../../../ts/bin/underlay-generate-client.ts)
- [`package.json`](../../../package.json) (`./client/transport`, `./client/cache`,
  `./tools/client-gen` exports and the `underlay-generate-client` bin)

Supporting proof:

- [`ts/tests/tools/client-gen.test.ts`](../../../ts/tests/tools/client-gen.test.ts)
- [`ts/tests/tools/client-gen-projects-proof.test.ts`](../../../ts/tests/tools/client-gen-projects-proof.test.ts)
- [`ts/tests/client/cache.test.ts`](../../../ts/tests/client/cache.test.ts)
- [`ts/tests/client/transport-cache.test.ts`](../../../ts/tests/client/transport-cache.test.ts)
- [`rust/crates/underlay-http/src/tests/round_trip_tests.rs`](../../../rust/crates/underlay-http/src/tests/round_trip_tests.rs)
- [`032-openapi-quality-and-declaration.md`](032-openapi-quality-and-declaration.md)

If these diverge, the shared code wins. Architecture and guide docs must
catch up.

## Contract Goal

Underlay should give consuming apps one generated command layer with
predictable wire behaviour:

- commands are generated from the declared OpenAPI document, never hand-edited
  after generation
- every command goes through the same `ApiTransport` seams for auth, CSRF,
  credentials, caching, and rate limiting
- the wire shape the server sends is the shape the generated types expose
- adoption is incremental: one domain at a time, verified against the
  handwritten commands it replaces

The goal is drift you can check in CI, not a runtime metaprogramming layer.

## Shared Boundary

### Generator contract

Generation runs through the `underlay-generate-client` CLI or the in-memory
`generateClient()` / `runClientGenerator()` API exported from
`@inflatable-cookie/underlay/tools/client-gen`.

Rules:

- input is a bundled OpenAPI 3.0 or 3.1 document in JSON or YAML; bundle
  external `$ref` files before generation, because only local `#/...`
  references resolve
- config requires `input` and `outputDir`; both resolve relative to the
  config file, not the process working directory
- output is `types.generated.ts`, `helpers.generated.ts`,
  `operations.generated.ts`, `domains/<domain>.generated.ts`, and
  `index.generated.ts`, each carrying the generated-file header; commit the
  generated files
- each `domains/<domain>.generated.ts` owns its domain's operation
  descriptors and imports shared parameter helpers from
  `helpers.generated.ts`; it never imports the aggregate
  `operations.generated.ts`, so importing one domain factory does not retain
  another domain's descriptors
- `helpers.generated.ts` holds the shared path and header helpers with no
  operation-descriptor references; `operations.generated.ts` and
  `index.generated.ts` compose and re-export the domain-local descriptors as
  the backward-compatible aggregate `operations` map
- `--check` is read-only: it reports missing, changed, and stale files,
  exits nonzero on any drift, and creates no files or directories
- write mode removes stale domain files only when they carry the generated
  header; other files in the output tree are left alone

Config keys (all operation keys are OpenAPI `operationId` values):

| Key | Effect |
| --- | --- |
| `include` / `exclude` | `tags`, `pathPrefixes`, or `operationIds` filters; a filter matches any listed value, and exclude takes precedence over include |
| `envelopes` | per-operation `single`, `list`, `page`, or `raw` override (see envelope rule below) |
| `credentials` | per-operation Fetch `credentials` for authenticated operations |
| `csrf` | per-operation CSRF mode: `cached-with-retry`, `fresh`, `cookie`, or `false` |
| `cache` | per-operation cache opt-in: `true` or a cache policy object |
| `invalidates` | tags a successful mutation invalidates in the response cache |
| `renames` | per-operation `{ name, domain }` override of the method name or tag domain |
| `allowUntyped` | operation IDs temporarily exempt from the anonymous-schema rejection in `032` |
| `transportManagedHeaders` | header names (case-insensitive) left out of generated `input.headers` because the transport sets them; replaces the default list, and `[]` keeps every declared header |
| `schemaOverrides` | replacement schema for a named `components.schemas` entry (see schema override rule below) |

Generation limits are deliberate failures, not silent skips:

- every included operation needs a unique `operationId`
- supported methods are GET, POST, PUT, PATCH, and DELETE; HEAD, OPTIONS,
  and TRACE fail generation
- paths must be same-origin (`/...`, no `//`, query, or fragment)
- request and success bodies are JSON (`application/json` or one vendor
  `+json` type); unsupported parameter styles fail generation
- query parameters support `form` and flat `deepObject` with `explode`;
  path and header parameters support `simple` serialization
- path parameters must match the placeholders in the path template
- all success responses share one envelope mode and either all declare a
  body or all omit it (empty-body successes such as 204 return `void`)

### Command shape

Commands are grouped by first tag (or the `default` domain), named by
`operationId` unless renamed, and exposed through a per-domain factory such
as `createWidgetsCommands(transport)` imported from `index.generated.ts`.

Rules:

- pass a transport from `createApiTransport()` (`client/transport`) into the
  factory; generated code imports types from that subpath only
- each command takes one input object with the declared `path`, `query`,
  `headers`, and `body` groups, plus optional transport `CallOptions`; pass
  `{}` when the operation declares no input fields
- header parameters the transport manages are left out of `input.headers` by
  default: `X-Api-Version` (the transport's `apiVersion`), `X-Request-Id`,
  `If-Match`, `If-None-Match` and `Idempotency-Key` (the matching
  `CallOptions` fields), `x-csrf-token` (the CSRF provider) and
  `Authorization`. An operation whose only headers were transport-managed
  has no `headers` field in its input. Set `transportManagedHeaders` in the
  generator config to replace the list. Callers send a conditional header
  once, through `CallOptions`, never in both places
- `single` and `list` commands unwrap the required `data` field and return
  the payload; `page` and `raw` commands return the wire body unchanged;
  empty-success commands return `void`
- domain and command names must be unique after renaming; collisions fail
  generation instead of overwriting an existing command

### Envelope inference and override

The generator infers the envelope from the response schema, then applies any
per-operation `envelopes` override:

- conventional `SingleResponse` / `ApiSingleResponse` names infer `single`
- conventional `ListResponse` / `ApiListResponse` names infer `list`
- `PageList` / `PagedListResponse` names, or a schema carrying paging fields
  such as `has_more`, `total`, `page`, or `limit`, infer `page`
- anything else infers `raw`

Rules:

- `single` and `list` require a declared, required `data` field in the
  (possibly composed) response schema; a missing or optional `data` fails
  generation unless the operation is overridden to `page` or `raw`
- `page` never unwraps; the command returns the full wire body
- set the override when schema naming and paging fields disagree with the
  wire, rather than renaming server schemas to please the generator
- anonymous `Object` success schemas are rejected with a contract `032`
  diagnostic unless the operation is listed in `allowUntyped`

### Strict wire naming (`snake_case` preservation)

Generated types preserve OpenAPI property names exactly. The generator
performs no camelCase or snake_case renaming in either direction.

Rules:

- a page-shaped wire field stays `has_more` in generated types and at
  runtime; generated `page` commands never expose `hasMore`
- DTO fields such as `created_at` keep their declared spelling end to end
- this differs deliberately from the handwritten `PagedListResponse<T>`
  boundary in `020`, which normalizes `has_more` to `hasMore` for template
  consumers; generated commands return the raw wire shape instead
- consuming code that feeds a generated page result into a template expecting
  `hasMore` must map explicitly at that seam, not by renaming wire fields in
  the generator or schema

### Schema overrides

`schemaOverrides` replaces a named `components.schemas` entry everywhere it
is referenced, before envelope inference and type emission.

Rules:

- the key must name an existing component schema; an unknown name fails
  generation
- the replacement is a complete schema (or boolean schema) for that name; it
  does not merge with the declared schema
- use overrides to pin a wire type the document cannot yet express (for
  example a branded ID), not to diverge generated types from the wire
- after changing an override, regenerate and review the diff like any other
  generated change; `--check` must pass in CI

### Security, credentials, and public calls

The generator derives each operation's auth posture from OpenAPI security:
operation `security` wins over document `security`; an empty requirement
(`{}`) means the operation may be called without a session (`optional`), and
no security requirement means `none`. The transport enforces the posture.
`auth: "none"` is the only anonymous posture; `credentials` is an independent
Fetch cookie-mode choice:

- `auth: "none"` operations are anonymous and always send Fetch
  `credentials: "omit"`, even if config or call options say otherwise. They
  strip any `Authorization`, `Cookie`, and `x-csrf-token` headers, skip
  session and auth binding, and never fetch a CSRF token, even when a session
  coordinator, per-call token, or default headers are present
- authenticated operations (`auth: "required"` or `"optional"`) default to
  `credentials: "include"`; operation config `credentials` overrides the
  transport default, and per-call `CallOptions.credentials` wins over both
- `credentials: "omit"` on an authenticated operation isolates cookies only:
  `fetch` receives `credentials: "omit"` and any explicit `Cookie` header is
  stripped, while bearer auth, session renewal, CSRF, and session-scoped
  caching stay active. Bearer auth comes from an explicit per-call
  `accessToken` or session/auth injection and 401 renewal, and non-GET
  mutations still attach CSRF when `operation.csrf !== false` and a provider
  is configured
- `auth: "optional"` sends a bearer token when signed in and no bearer token
  when signed out, while still using its resolved credentials mode and
  keeping its authenticated CSRF and cache-scoping behaviour
- an explicit per-call `accessToken` is sent as a bearer token only on
  non-anonymous calls, and disables the bound session coordinator for that
  call so tokens never leak across callers
- security requirements shape transport behaviour only; they do not change
  generated types or envelope handling

### `ApiTransport`

`createApiTransport(options)` from `@inflatable-cookie/underlay/client/transport`
is the instance-scoped execution layer every generated command calls through
`transport.execute(descriptor, body, callOptions)`.

Rules:

- one transport instance wraps one `createHttpClient` configuration:
  `baseUrl`, default headers, timeout/retry settings from `020` (including
  the optional `timeoutForMethod` policy, where `null` disables the
  per-attempt client deadline for a method while caller cancellation still
  applies), optional
  `apiVersion` (sent as `X-Api-Version`), optional CSRF provider, optional
  `onRateLimit` hook, optional bounded `rateLimitRetry`, optional `mapError`,
  and optional response cache
- the transport is framework-free and instance-scoped; instantiate it per
  request in SSR instead of sharing module-global state across users
- operation paths resolve under the `baseUrl` mount, with or without a
  trailing slash on the base. For example, `/v1/items?x=1` on
  `https://example.test/api` targets `https://example.test/api/v1/items?x=1`.
  Cross-origin URLs, protocol-relative URLs, and paths that resolve outside
  the mount fail before token lookup or dispatch. A same-origin absolute URL
  must already be inside the mount
- per-call options carry `fetch`, `accessToken`, `signal`, `credentials`,
  extra `headers`, `requestId` (`X-Request-Id`), `ifMatch`, `ifNoneMatch`,
  `idempotencyKey`, cache override, and extra invalidation tags
- authenticated calls capture the bound session coordinator and its generation
  when execution starts. Logout, revocation, or session replacement aborts the call
  with `session_changed` before any CSRF, 401, 429, or transient HTTP retry
  can dispatch. The transport also checks the session after awaiting CSRF
- the HTTP client and session coordinator from `020` own 401 renewal. The
  transport supplies fresh CSRF headers for the renewed attempt
- `mapError(error, operation)`, when supplied, transforms every error leaving
  `execute`, including rate-limit and CSRF errors. `operation` is the
  descriptor of the failing call (with its resolved path), so one mapper set
  at transport creation can serve every generated domain. A mapper that
  declares only `error` keeps working
- `onWriteSettled(event)`, when supplied, observes each settled non-GET call
  exactly once, after any internal CSRF, 401 or rate-limit retry, with
  `{ operation, ok: true, value }` or `{ operation, ok: false, error }`.
  `error` is the error the caller receives, after `mapError`. The hook cannot
  change the outcome: the call still resolves or rejects as it would
  without it, and a throw or rejection from the hook is ignored. With no hook
  the transport does no extra work

### CSRF lifecycle

CSRF applies only to non-GET operations whose auth is not `none` and that
have a configured provider; `credentials: "omit"` does not disable CSRF. GET
requests never fetch a token. Operation config (`cached-with-retry`, `fresh`,
`cookie`) wins over the transport provider mode; `false` disables CSRF for
that operation.

Rules:

- `cached-with-retry` reuses one token per transport instance and shares a
  single in-flight fetch across concurrent mutations
- `fresh` fetches per send (concurrent sends still share one in-flight fetch)
  and does not retain the token afterwards
- `cookie` reads the token through the provider's `getToken` with the same
  single-flight sharing; retention follows the provider, not the transport
- the token is sent as `x-csrf-token`; a missing token deletes the header
  rather than sending an empty value
- an invalid-CSRF response (`auth.csrf.invalid`) clears the cached token and
  retries the operation exactly once with a newly fetched token; a second
  invalid-CSRF response surfaces to the caller
- the transport discards cached and in-flight CSRF tokens when the bound
  session changes. A 401 invalidates the cached token, and its renewed replay
  obtains a fresh token after renewal before dispatch

```ts
const transport = createApiTransport({
  baseUrl,
  apiVersion,
  csrf: { mode: "cached-with-retry", getToken: readCsrfCookie },
});
```

### Rate-limit posture (default no-retry 429)

Rate limiting surfaces immediately by default. The transport strips `429`
from the HTTP client's retry statuses, so no configuration of the lower
client can silently retry a throttled call.

Rules:

- a 429 throws `UnderlayHttpError` with status `429` and `retryAfter` parsed
  from the `Retry-After` header, falling back to the error envelope's
  `retry_after_secs`; `isRateLimitedError()` narrows the error
- `onRateLimit({ error, operation })` fires for every 429 before any retry
  decision, so apps can show a notice even when they never retry
- explicit retries require `rateLimitRetry: { maxRetries, maxRetryAfterSeconds }`
  on the transport, and then apply only to GET operations whose `retryAfter`
  is present and within the bound; the wait is abortable via the call signal
- mutations are never retried after a 429, bounded policy or not; callers
  decide when (or whether) to re-issue them
- 412 precondition failures and other non-429 errors are never retried or
  swallowed by the transport; they surface with status, code, and request ID
  intact

### Opt-in response cache

`createResponseCache(options)` from `@inflatable-cookie/underlay/client/cache`
is an instance-scoped GET response cache the transport composes when one is
supplied via `cache` in `ApiTransportOptions`. It is strictly opt-in:

- with no cache instance, or an operation/call that does not enable `cache`,
  GET requests are never cached; per-operation config `cache` and per-call
  `CallOptions.cache` merge, and `cache: false` on either level disables it
  for that call
- the default policy key is the operation path; policies set `key`, `tags`,
  `ttlMs`, `staleWhileRevalidateMs`, `revalidate` (stored-ETag
  `If-None-Match`, default true), and `partition` explicitly
- fresh lifetime defaults to the cache's `defaultTtlMs` (zero when unset), so
  enabling caching without a TTL still deduplicates concurrent calls and
  revalidates, but serves no entry as fresh; set `ttlMs` in config when
  fresh serving is intended

Rules:

- keys are scoped by the bound session coordinator's generation, identity,
  and authenticated state, plus an optional custom `scope()` callback; a
  bound coordinator automatically clears the cache on logout, revocation,
  and session replacement, and the transport binds its resolved coordinator
  automatically. Authenticated operations with `credentials: "omit"` stay in
  the session-scoped authenticated partition, and the partition includes the
  resolved credentials mode so cookie-isolated and cookie-bearing calls never
  share entries or flights; only `auth: "none"` uses the anonymous partition
- concurrent loads for one scoped key share a single flight; calls carrying
  an `AbortSignal` bypass the cache entirely, so one caller's cancellation
  cannot reject a shared flight
- calls with an explicit bearer token, explicit `Authorization`/`Cookie`
  headers, or an explicit conditional header also bypass the cache
- request or response `Cache-Control: no-store` is never stored or served;
  `no-cache` responses must revalidate before serving
- a stored ETag revalidates with `If-None-Match`; a `304 Not Modified`
  refreshes headers and expiry and returns the cached body
- after the fresh TTL, stale entries are served while one background
  revalidation runs, within the stale-while-revalidate window; the clock is
  injectable (`now`) for tests
- successful mutations invalidate their declared tags (operation
  `invalidatesTags` plus per-call additions) only after success; failed
  mutations invalidate nothing
- `invalidateKey`, `invalidatePrefix`, `invalidateTags`, `clear`, and
  `dispose` are explicit escape hatches; `dispose` also unsubscribes from
  the session coordinator
- entries are capped (`maxEntries`, default 500, oldest evicted first); the
  cache has no framework dependency and must be instance-scoped per request
  in SSR, like the transport

### SvelteKit-free Core layering

`client/transport`, `client/cache`, and `tools/client-gen` are Core-layer
subpaths under contract `090`: they import no Svelte or SvelteKit modules
(including type-only imports), and generated commands import only
`client/transport` types and helpers.

Rules:

- apps without SvelteKit, or on SvelteKit 2, can import the transport, cache,
  generator tooling, and generated clients unchanged
- framework integration (cookies, `fetch` from load functions, session
  binding) stays at the composition site that creates the transport; it never
  moves into generated files
- the layer classification in `090` and the package-layer checker enforce
  this boundary; a SvelteKit import in a Core file is a contract failure, not
  a warning

## Adoption posture

Generated commands replace handwritten commands domain by domain, never by
big-bang rewrite. The normative ownership split is:

- Underlay owns the generator, transport, and cache behaviour in this
  contract, plus the proof fixtures that pin wire parity
- consuming apps own their OpenAPI document, generator config, committed
  generated output, and the decision of when each domain cuts over
- during a domain's cutover, the handwritten commands remain the rollback
  path until parity checks pass (see guide `080`)

Adopting packages expose each generated domain through a package subpath
export (for example `./api/widgets` pointing at a module that re-exports
`createWidgetsCommands`), not through a root barrel that re-exports every
domain. A bundler then drops domains the app never imports, so they cost 0 B
in its output. A root barrel pulls every domain into the closure and defeats
the domain-local descriptors above.

## Invariants

- generated output on disk always matches `--check`; hand-edits to
  `*.generated.ts` files are drift, not customisation
- wire field names reach generated types unchanged; `has_more` stays
  `has_more`
- public (`auth: "none"`) calls are the only anonymous calls and send no
  credentials, bearer token, or CSRF token under any config combination
- `credentials: "omit"` isolates cookies only and never disables bearer auth,
  session renewal, CSRF, or session-scoped caching on an authenticated
  operation
- a 429 surfaces immediately unless an explicit bounded GET-only retry policy
  was configured on the transport
- caching is never implicit: no instance, no opt-in, no cache
- transport and cache instances are per-request in SSR; neither may become
  module-global shared state

## Extension Points

Allowed:

- per-operation config: renames, envelope overrides, credential/CSRF/cache
  metadata, invalidation tags, and `schemaOverrides`
- transport composition: `onRateLimit`, bounded GET `rateLimitRetry`,
  `mapError`, `onWriteSettled`, per-call headers/conditionals/idempotency keys
- cache policy tuning per operation or call, including explicit bypass
- handwritten commands beside generated ones during incremental adoption

Not allowed:

- editing generated files instead of fixing config or the OpenAPI document
- renaming wire fields in generated types (camelCase conversion) at any layer
- adding `429` to lower-client retry statuses to work around the transport
  posture
- enabling the response cache for operations whose responses must never be
  stored (for example `no-store` payloads) instead of fixing server headers
- importing SvelteKit or Svelte modules into transport, cache, generator, or
  generated code

## Assessment Questions

Use this contract to judge later client work:

- does `--check` pass, and does the committed output match the declared
  OpenAPI document?
- do generated and handwritten commands produce identical wire requests,
  outputs, and errors for the domains already cut over?
- are CSRF mode, cache opt-in, and invalidation tags explicit per operation
  in config, rather than implied by defaults?
- does every public call still send `credentials: "omit"` with no auth
  headers attached?
- are transport and cache instances scoped per request wherever SSR shares a
  process across users?
