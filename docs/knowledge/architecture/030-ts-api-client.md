# TypeScript API Client

The TypeScript client layer connects consumer apps to the API.

## Principles

- Centralise HTTP concerns (base URL, headers, auth token, error parsing).
- Expose app-specific *commands* as standalone functions grouped by domain.
- Commands call `http.get()`/`http.post()` directly - no intermediate abstraction.
- Keep DTOs aligned with the API contract (ideally generated from OpenAPI).
- **Avoid duplicating client wrappers** across frontend apps.

## Underlay exports

- `@inflatable-cookie/underlay/client/types` provides DTO envelope types like
  `ListResponse`, `SingleResponse`, and `ErrorEnvelope`.
- `@inflatable-cookie/underlay/client/http` provides the small `HttpClient`
  abstraction used to build command modules.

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
wire fields, including `has_more`.
The schema override replaces a named OpenAPI component everywhere it is
referenced. Use `allowUntyped` with an operation ID only for a temporary
exception to [contract 032](../contracts/032-openapi-quality-and-declaration.md).

Import the factory from `index.generated.ts` and pass a transport from
`@inflatable-cookie/underlay/client/transport`. A command takes one input
object with the declared `path`, `query`, `headers`, or `body` groups, plus
optional transport call options. Supply `{}` if there are no input fields.
Security inherits from the OpenAPI document unless overridden by the operation.
Anonymous operations omit credentials. The config can also set Fetch
`credentials` per operation. Cache and invalidation metadata use the transport's
existing policies.

Generation covers the transport's GET, POST, PUT, PATCH, and DELETE methods,
JSON bodies, and empty success responses such as 204. Each operation needs
one consistent success body mode. Path and header parameters use simple
serialization. Query parameters support form and flat deep-object serialization.
Bundle references before generation. The tooling export
`@inflatable-cookie/underlay/tools/client-gen` also exposes in-memory generation
for build tools. Generated commands depend on the framework-free transport.

## Handwritten commands

Commands are standalone async functions that:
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
