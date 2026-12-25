# TypeScript API Client

The TypeScript client layer connects consumer apps to the API.

## Principles

- Centralise HTTP concerns (base URL, headers, auth token, error parsing).
- Expose app-specific *commands* grouped by domain: generated commands call
  the shared `ApiTransport`; handwritten commands call `http.get()`/
  `http.post()` directly.
- Keep DTOs aligned with the API contract by generating commands and types
  from OpenAPI (contract `095`).
- **Avoid duplicating client wrappers** across frontend apps.

## Underlay exports

- `@inflatable-cookie/underlay/client/types` provides DTO envelope types like
  `ListResponse`, `SingleResponse`, and `ErrorEnvelope`.
- `@inflatable-cookie/underlay/client/http` provides the small `HttpClient`
  abstraction used to build command modules.
- `@inflatable-cookie/underlay/client/transport` provides `createApiTransport`,
  the instance-scoped execution layer generated commands call.
- `@inflatable-cookie/underlay/client/cache` provides the opt-in
  `createResponseCache` the transport can compose.
- `@inflatable-cookie/underlay/tools/client-gen` provides in-memory
  generation (`generateClient`) for build tools.

Contract [`095`](../contracts/095-generated-api-client-and-transport.md) is
the normative owner for this layer. This page summarises it.

## Generated commands

Use `underlay-generate-client --config client-gen.yaml` to generate TypeScript
commands from a bundled OpenAPI 3.0 or 3.1 document. The config and OpenAPI file
can use JSON or YAML. Input and output paths resolve from the config file.
Commit the generated files and use the same command with `--check` in CI.
Check mode reports missing, changed, and stale files with a nonzero exit
status and does not modify the output directory.

```yaml
input: ./openapi.yaml
outputDir: ./src/api/generated
include:
  tags: [widgets]
exclude:
  pathPrefixes: [/internal/]
envelopes:
  browseWidgets: page
csrf:
  createWidget: fresh
cache:
  browseWidgets: { ttlMs: 5000, tags: [widgets] }
invalidates:
  createWidget: [widgets]
renames:
  browseWidgets: { name: browse, domain: catalog }
schemaOverrides:
  WidgetId: { type: string, format: uuid }
```

Each filter matches any listed tag, literal path prefix, or operation ID.
Exclude takes precedence. Commands are grouped by their first tag and use
their operation ID as the method name unless renamed. Untagged commands use
the default domain. The generator recognizes conventional single and bounded
list envelope component names and unwraps their required `data` field.
Set an operation's envelope to `single`, `list`, `page`, or `raw` to override
inference from schema names and paging fields. Paged responses retain their
wire fields, including `has_more`: generated types preserve OpenAPI property
names exactly (no camelCase conversion), unlike the handwritten
`PagedListResponse<T>` boundary which exposes `hasMore`.
The schema override replaces a named OpenAPI component everywhere it is
referenced. Use `allowUntyped` with an operation ID only for a temporary
exception to [contract 032](../contracts/032-openapi-quality-and-declaration.md).

Import the factory from `index.generated.ts` and pass a transport from
`@inflatable-cookie/underlay/client/transport`. A command takes one input
object with the declared `path`, `query`, `headers`, or `body` groups, plus
optional transport call options. Supply `{}` if there are no input fields.
Security inherits from the OpenAPI document unless overridden by the operation.
Anonymous (`auth: "none"`) operations omit credentials; operations without a
security requirement may also be called without a session (`auth: "optional"`).
The config can set Fetch `credentials` per operation, and `credentials: "omit"`
on an authenticated operation isolates cookies while keeping bearer auth,
session renewal, and CSRF active. Cache and invalidation metadata use the
transport's existing policies.

Generation covers the transport's GET, POST, PUT, PATCH, and DELETE methods,
JSON bodies, and empty success responses such as 204. Each operation needs
one consistent success body mode. Path and header parameters use simple
serialization. Query parameters support form and flat deep-object serialization.
Bundle references before generation. The tooling export
`@inflatable-cookie/underlay/tools/client-gen` also exposes in-memory generation
for build tools. Generated commands depend on the framework-free transport.

### Adoption and wire parity

Adopt generated commands one domain at a time; handwritten and generated
commands coexist until a domain's cutover is proven. For each domain:

1. Generate with an `include` filter scoped to that domain's tag or
   operations, and commit the output.
2. Run both implementations against the same recorded responses and compare
   wire requests (method, path, query encoding, headers, credentials mode),
   outputs (including envelope unwrapping and `has_more` on page shapes),
   and errors (status, code, request ID, rate-limit and CSRF behaviour).
3. Only then delete the handwritten commands for that domain; other domains
   keep theirs.

The transport supplies the shared behaviour both sides must match: anonymous
(`auth: "none"`) operations send `credentials: "omit"` with no auth headers,
cookie-isolated authenticated operations use `credentials: "omit"` while
keeping bearer auth and CSRF, mutations use the configured CSRF mode with one
retry on invalid CSRF, 429 responses surface immediately unless an explicit
bounded GET-only retry policy is set, and the response cache stays off unless
an operation opts in. Contract `095` states these rules normatively; guide
`080` gives the step-by-step rollout.

## Handwritten commands

Handwritten commands remain the pattern for domains not yet generated, and
the parity reference during a domain's cutover. They are standalone async
functions that:
1. Accept `fetchFn` and `accessToken` as parameters
2. Call `getHttpClient()` to get a configured HttpClient
3. Make HTTP requests directly with `http.get()`/`http.post()`
4. Unwrap responses (return `T` not `SingleResponse<T>`)

### Parameter Conventions

- Functions **with payload**: `(payload, fetchFn, accessToken?)`
- Functions **without payload**: `(fetchFn, accessToken)`
- Functions **with ID + payload**: `(id, payload, fetchFn, accessToken)`
- Functions **with ID only**: `(id, fetchFn, accessToken)`

### Example Command

```ts
export async function login(
  payload: LoginRequest,
  fetchFn: typeof fetch,
): Promise<AuthSession> {
  const http = getHttpClient({ fetchFn });
  const response = await http.post<SingleResponse<AuthSession>>("/v1/auth/login", payload);
  return response.data;
}
```

## Client Factory Pattern

The recommended pattern for frontend integration:

1. **API client library** exports `configureClient()` and command namespaces.
2. **Each frontend** calls `configureClient()` once in `hooks.server.ts`.
3. **Routes** import commands directly from the shared library.

This avoids duplicate `$lib/api/client.ts` files in each frontend.

```ts
// In API client library (api-client/src/index.ts)
export { configureClient } from "./utils/client-factory.js";
export * as authCommands from "./commands/auth-commands.js";
export * as coreCommands from "./commands/core-commands.js";

// In frontend hooks.server.ts
import { configureClient, authCommands } from "@example/api-client";
configureClient({ baseUrl: env.PUBLIC_API_URL, apiVersion: env.PUBLIC_API_VERSION });

// In routes
import { coreCommands } from "@example/api-client";
const item = await coreCommands.getItem(itemId, fetch, accessToken);
```

## Integration (in an app)

- Import `configureClient` and call it once in `hooks.server.ts`.
- Import command namespaces (`authCommands`, `coreCommands`, etc.) in routes and form actions.
- Keep Svelte components declarative: call commands in `load` functions and form actions, not inline in components.
- **Do not** create local `$lib/api/client.ts` wrappers that duplicate the shared library.

## File Structure

```
api-client/
├── src/
│   ├── index.ts              # Exports commands, types, utilities
│   ├── utils/
│   │   ├── http-client.ts    # HttpClient wrapper around Underlay
│   │   └── client-factory.ts # configureClient + getHttpClient
│   ├── types/
│   │   ├── common-types.ts   # Domain DTOs
│   │   └── auth-types.ts     # Auth DTOs
│   └── commands/
│       ├── auth-commands.ts     # register, login, refresh, logout, me
│       ├── security-commands.ts # TOTP, sessions, passkeys, OAuth
│       ├── core-commands.ts     # Domain operations
│       ├── billing-commands.ts  # Billing operations
│       └── admin-commands.ts    # Admin operations
```
