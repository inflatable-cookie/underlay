# 080 - TypeScript Client

> **Reference Implementation**: See the client workspace package in the
> `underlay-reference` fixture for a complete example of the TypeScript client
> patterns described here. Copy the package role, not the fixture's old path.
>
> **Additional Examples**: This guide includes patterns from production TypeScript API clients built with Underlay.

This document covers creating a typed API client for the Rust backend.

The client is a workspace package at `packages/client`. The root
`package.json` owns the explicit workspace list, and all JavaScript packages
install once from the workspace root.

This guide aligns with Underlay's TypeScript client primitives and error envelope shape.

## Client Structure

A minimal but scalable layout (using generic naming):

```
packages/client/
├── package.json
├── tsconfig.json
└── src/
    ├── index.ts              # Exports commands, types, utilities
    ├── utils/
    │   ├── http-client.ts    # HttpClient wrapper around Underlay
    │   └── client-factory.ts # configureClient + getHttpClient
    ├── types/
    │   ├── common-types.ts   # Domain DTOs
    │   └── auth-types.ts     # Auth DTOs
    └── commands/
        ├── auth-commands.ts     # Auth: register, login, refresh, logout, me
        ├── security-commands.ts # TOTP, sessions, passkeys, OAuth
        ├── core-commands.ts     # Domain commands
        ├── billing-commands.ts  # Billing commands
        └── admin-commands.ts    # Admin commands
```

## Underlay Types and Errors

For TypeScript client code, import from the explicit `client/*` surface. The
root `@inflatable-cookie/underlay` barrel is retired.

### Core HTTP Client

- `createHttpClient(options: HttpClientOptions): HttpClient` - Low-level fetch wrapper with automatic token management, status retry for idempotent requests, and timeout support
- `HttpClient` - Interface for making HTTP requests
- `HttpClientOptions` - Configuration for the HTTP client (includes `maxRetries`, `retryStatuses`, `timeoutMs`, `debug`)
- `HttpRequest` - Request shape for custom requests

**Built-in Features** (as of v0.1.0):
- ✅ **Status retry** with exponential backoff for idempotent requests (defaults: 502, 503, 504)
- ✅ **Timeout support** via AbortController for idempotent requests (default: 8000ms)
- ✅ **Configurable retry statuses** (e.g., add 429 for rate limiting)
- ✅ **Debug logging** option for request tracing
- ✅ **Token refresh** integration (401 auto-retry)

See "Advanced: Retry and Timeout" section below for configuration details.

### Error Handling

- `UnderlayHttpError` - Error class thrown on non-2xx responses
  - `.status` - HTTP status code
  - `.message` - Error message
  - `.envelope` - Full error envelope (if available)
  - `.code` - Error code from envelope (e.g., `auth.session_revoked`)
  - `.isAuthError()` - Returns `true` for 401 errors
- `ErrorEnvelope` - Error response shape: `{ error: { code, message, fieldErrors? } }`
- `isErrorEnvelope(value: unknown): value is ErrorEnvelope` - Type guard for error envelopes
- `isAuthError(error: unknown): boolean` - Check if any error is an auth error (401)

### Response Types

- `SingleResponse<T>` - Single item response: `{ data: T }`
- `ListResponse<T>` - Bounded helper list response: `{ data: T[] }`
- `PagedListResponse<T>` - Page-shaped admin list response:
  `{ data: T[]; total: number; hasMore: boolean }`

Use `ListResponse<T>` for small bounded helper collections. Use
`PagedListResponse<T>` for admin root lists and detail-tab child collections
that feed `EntityListPage` / `EntityList`.

> **Generated page shapes keep the wire spelling.** `hasMore` above is the
> handwritten client boundary. Generated commands return the raw wire body,
> so a page result carries `has_more` exactly as the API sent it. Map
> explicitly where a generated result feeds a template expecting `hasMore`;
> never rename wire fields in the schema or generator to bridge the two.
> Contract `095` owns this rule.

For canonical resource collection routes, prefer one route family per resource.
You may still keep separate exported wrappers for page and filter consumers when
they are thin typed wrappers over that same route family. Selector and filter
consumers should not require separate path variants just to get a narrower DTO.

### Token Management

- `TokenStore` - Interface for storing access/refresh tokens
- `MemoryTokenStore` - In-memory token store implementation
- `HttpAuthOptions` - Authentication configuration with token refresh support
- `RefreshContext` - Context provided to token refresh callbacks
- `RefreshResult` - Result from token refresh operations
- `createSessionCoordinator()` / `configureSessionCoordinator()` from
  `@inflatable-cookie/underlay/client/session` - Framework-free origin-scoped
  token ownership, expiry, shared page refresh, bounded cross-tab Web Locks,
  session-replacement detection, and
  success/replaced/temporary/revoked/stale outcomes. See
  [Shared Browser Session Coordinator](./065-session-management.md#shared-browser-session-coordinator-client-session).

## Generated API Clients and Incremental Adoption

For new domains — and domain by domain for existing handwritten clients —
generate TypeScript commands from the API's OpenAPI document instead of
writing command wrappers by hand. The normative rules live in contract
[`095`](../knowledge/contracts/095-generated-api-client-and-transport.md);
this section is the rollout procedure.

### Generate and commit

Bundle the OpenAPI document first (external `$ref` files must be inlined;
the generator resolves local references only), then add a config next to it:

```yaml
input: ./openapi.yaml
outputDir: ./src/api/generated
include:
  tags: [widgets]
envelopes:
  browseWidgets: page
csrf:
  createWidget: cached-with-retry
cache:
  browseWidgets: { ttlMs: 5000, tags: [widgets] }
invalidates:
  createWidget: [widgets]
schemaOverrides:
  WidgetId: { type: string, format: uuid }
```

```bash
underlay-generate-client --config client-gen.yaml
```

Commit the generated files (`types.generated.ts`, `helpers.generated.ts`,
`operations.generated.ts`, `domains/*.generated.ts`, `index.generated.ts`)
and run the same command with `--check` in CI. Each domain module keeps its
own operation descriptors and imports only the shared helpers, so importing
one domain factory does not retain descriptors from other domains; the
aggregate `operations` export still composes every domain. Check mode is
read-only and fails on missing, changed, or stale output, so drift between
the document, config, and committed files cannot land silently. Never edit `*.generated.ts` files: fix the document
or the config and regenerate.

### Compose the transport

Generated factories take a transport from
`@inflatable-cookie/underlay/client/transport`. Create one per request in
SSR (never a module-global shared across users), and pass the request's
`fetch` per call where the framework supplies it:

```ts
import { createApiTransport } from "@inflatable-cookie/underlay/client/transport";
import { createResponseCache } from "@inflatable-cookie/underlay/client/cache";
import { createWidgetsCommands } from "./generated/index.generated.js";

const transport = createApiTransport({
  baseUrl,
  apiVersion,
  csrf: { mode: "cached-with-retry", getToken: readCsrfToken },
  cache: createResponseCache(), // optional; see below
  // Optional: map errors once, for every domain, knowing which operation failed.
  mapError: (error, operation) => toAppError(error, operation.method, operation.path),
  // Optional: observe each settled mutation, e.g. for audit or failure reporting.
  onWriteSettled: (event) => reportWrite(event.operation, event.ok ? "ok" : event.error),
});
const widgets = createWidgetsCommands(transport);

const page = await widgets.browseWidgets(
  { query: { page: 2, limit: 10, sort: "title:asc" } },
  { fetch: event.fetch },
);
```

Behaviour to rely on (contract `095` has the full rules):

- **Public calls:** operations with `auth: "none"` (no security requirement)
  are the only anonymous calls. They send `credentials: "omit"` and no
  `Authorization`, `Cookie`, or CSRF headers, even if surrounding config
  would add them.
- **Cookie isolation:** `credentials: "omit"` on an authenticated operation
  is not anonymity. It stops browser cookies from being sent and strips any
  explicit `Cookie` header, while bearer auth (explicit `accessToken` or
  session injection), 401 renewal, CSRF, and session-scoped caching remain
  active. Bearer-authenticated SPAs can therefore omit cookies on normal API
  calls and reserve `credentials: "include"` for cookie-backed endpoints.
- **CSRF:** mutations use the configured mode (`cached-with-retry`, `fresh`,
  or `cookie`); an invalid-CSRF response clears the token and retries once.
  GETs never fetch a token, and `credentials: "omit"` does not disable CSRF.
- **429:** rate-limited calls throw immediately with `retryAfter` parsed
  from `Retry-After` (or the envelope's `retry_after_secs`). Retries happen
  only with an explicit bounded `rateLimitRetry` policy, only for GETs.
  Use `onRateLimit` to show a notice.
- **Cache:** off unless you pass a `createResponseCache()` instance *and*
  the operation opts in via config or per-call `cache`. Cached GETs are
  session-scoped, single-flight deduplicated, ETag-revalidated, and never
  store `no-store` responses. Successful mutations invalidate their declared
  tags. Calls with an `AbortSignal` or explicit token bypass the cache.
- **Transport-managed headers:** `X-Api-Version`, `X-Request-Id`, `If-Match`,
  `If-None-Match`, `Idempotency-Key`, `x-csrf-token` and `Authorization` are
  left out of generated `input.headers`. Set the API version once on the
  transport and pass conditionals through `CallOptions` (`{ ifMatch }`), once.
  If you need the generated input to keep one, list the headers you want
  omitted in `transportManagedHeaders` in the generator config (`[]` keeps
  them all).
- **Errors and write hooks:** `mapError(error, operation)` receives the failing
  operation's descriptor, so a single mapper turns `UnderlayHttpError` into
  your app's error type for every domain. `onWriteSettled` fires once per
  settled non-GET call, after internal retries, with the outcome or error. It
  cannot change the call's result, and a failure inside the hook is ignored.
- **Wire names:** generated types preserve the document's property names
  exactly (`has_more`, `created_at`, …). There is no camelCase conversion;
  see the `PagedListResponse` note above.

### Expose domains as subpath exports

When a package wraps generated clients for other packages or apps to import,
publish each domain behind its own subpath export, not a root barrel:

```json
{
  "exports": {
    "./api/widgets": "./src/api/widgets.ts",
    "./api/billing": "./src/api/billing.ts"
  }
}
```

Each of those modules re-exports one factory (`createWidgetsCommands`). Do
not add an `index.ts` that re-exports every domain from the package root:
bundlers then keep all of them, while with subpath exports an unused domain
adds 0 B to the bundle. This works together with the domain-local descriptors
in each `domains/*.generated.ts` file.

### Roll out domain by domain

Replace handwritten commands one domain at a time. Do not big-bang a whole
client: each domain cuts over only after its parity check passes, and the
handwritten commands stay in place as the rollback path until then.

1. **Scope generation to the domain.** Add an `include` filter for the
   domain's tag (or its operation IDs), generate, and commit. Other domains
   keep their handwritten commands untouched.
2. **Wire the transport** for the generated factory at the same composition
   sites that create the handwritten client, with the domain's CSRF modes,
   cache opt-ins, and invalidation tags declared in config.
3. **Run the wire-parity check below** against the handwritten commands.
4. **Cut the domain over:** point call sites at the generated factory and
   delete the handwritten commands for that domain only. Regenerate and
   re-run `--check` whenever the document or config changes.

### Verify wire parity before cutover

Parity means identical observable behaviour, not just identical types. For
each operation in the domain, run the generated and handwritten commands
against the same stubbed or recorded responses and compare:

- **Requests:** method, path (including encoded path parameters), query
  serialization (`sort=field:asc`, `filter[field]=value`, `page`/`limit`),
  headers (`X-Api-Version`, `X-Request-Id`, conditional and idempotency
  headers), JSON body, and `credentials` mode — public calls must show
  `omit` with no auth headers.
- **Outputs:** unwrapped payloads for single/list envelopes, the full raw
  body for page/raw shapes (assert `has_more`, and that no `hasMore` field
  appears), and `void` for 204s.
- **Errors:** status, envelope code, `requestId`, and field errors for
  4xx/5xx responses; 412 precondition failures surfacing untouched;
  invalid-CSRF retrying exactly once; 401 refreshing through the shared
  session path; 429 surfacing immediately with the parsed retry delay.
- **Cache behaviour** where opted in: a second call within the TTL makes no
  request, a stale call revalidates with `If-None-Match`, a successful
  mutation invalidates its tags, and a session change clears entries.

Record the parity scenarios as tests next to the generated client (the
Underlay proof fixtures in `ts/tests/tools/client-gen-projects-proof.test.ts`
show the pattern: one stub serving both implementations, recorded requests
diffed directly). A domain is done when parity passes and
`underlay-generate-client --check` is green in CI.

## Step 1: Package Setup

Create `packages/client/package.json`:

```json
{
  "name": "@myorg/client",
  "version": "0.0.1",
  "private": true,
  "type": "module",
  "main": "dist/index.js",
  "types": "dist/index.d.ts",
  "scripts": {
    "build": "tsc -p tsconfig.json",
    "check": "tsc -p tsconfig.json --noEmit",
    "test": "vitest"
  },
  "dependencies": {
    "@inflatable-cookie/underlay": "git+ssh://git@github.com/inflatable-cookie/underlay.git#v0.9.5"
  },
  "devDependencies": {
    "@types/node": "^22.0.0",
    "typescript": "^5.0.0",
    "vitest": "^2.0.0"
  }
}
```

## Step 2: HTTP Client Wrapper

## Workspace Imports

Frontend apps consume the client through the workspace package name. Declare
the internal edge as `workspace:*` and import the package normally; do not add
source aliases that reach across package directories.

```json
{
  "dependencies": {
    "@myorg/client": "workspace:*"
  }
}
```

Run the frozen install from the repository root through the workspace's Effigy
task:

```bash
effigy workspace:js:prepare
```

## API Version Header (Generic)

Use the generic API version header:

- `X-Api-Version: <version>`

Ensure:

- the TS client sets it on every request
- the API expects/reads the same header (if you enforce versioning)

**Important:** Do not reimplement HTTP client logic. Use Underlay's
`@inflatable-cookie/underlay/client/http`, `client/errors`, `client/types`, and related subpaths, then wrap them with your app-specific
configuration.

Create `packages/client/src/utils/http-client.ts`:

```ts
/**
 * App-specific HTTP client wrapper around Underlay's createHttpClient.
 */

import { 
  createHttpClient as createUnderlayHttpClient,
  type HttpClient as UnderlayHttpClient,
  type HttpClientOptions,
  UnderlayHttpError
} from '@inflatable-cookie/underlay/client/http';
import { UnderlayHttpError } from '@inflatable-cookie/underlay/client/errors';

export interface ClientConfig {
  baseUrl: string;
  apiVersion: string;
  getToken?: () => Promise<string | null> | string | null;
  timeoutMs?: number;
  maxRetries?: number;
  fetchFn?: typeof fetch;
}

export interface ApiError extends Error {
  status: number;
  code: string;
  details?: Record<string, unknown>;
  requestId?: string;
  raw?: unknown;
}

function convertError(error: unknown): never {
  if (error instanceof UnderlayHttpError) {
    const apiError: ApiError = Object.assign(
      new Error(error.message),
      {
        status: error.status,
        code: error.envelope?.error.code ?? 'unknown_error',
        details: error.envelope?.error.fieldErrors 
          ? { fieldErrors: error.envelope.error.fieldErrors }
          : undefined,
        requestId: (error.envelope?.error as any)?.requestId,
        raw: error.envelope
      }
    );
    throw apiError;
  }
  throw error;
}

export class HttpClient {
  private underlayClient: UnderlayHttpClient;

  constructor(config: ClientConfig) {
    const underlayOptions: HttpClientOptions = {
      baseUrl: config.baseUrl.replace(/\/+$/, ''),
      defaultHeaders: {
        'X-Api-Version': config.apiVersion
      },
      fetch: config.fetchFn,
      timeoutMs: config.timeoutMs ?? 8000,
      maxRetries: config.maxRetries ?? 3,
      auth: config.getToken ? {
        getAccessToken: config.getToken
      } : undefined,
    };

    this.underlayClient = createUnderlayHttpClient(underlayOptions);
  }

  async get<T>(path: string): Promise<T> {
    try {
      return await this.underlayClient.get<T>(path);
    } catch (error) {
      convertError(error);
    }
  }

  async post<T>(path: string, body: unknown): Promise<T> {
    try {
      return await this.underlayClient.post<T>(path, body);
    } catch (error) {
      convertError(error);
    }
  }

  async put<T>(path: string, body: unknown): Promise<T> {
    try {
      return await this.underlayClient.put<T>(path, body);
    } catch (error) {
      convertError(error);
    }
  }

  async delete<T>(path: string): Promise<T> {
    try {
      return await this.underlayClient.delete<T>(path);
    } catch (error) {
      convertError(error);
    }
  }
}
```

### Conditional GET for admin reads

For admin list/detail routes that emit `ETag`, use `getWithMeta` so clients can revalidate with `If-None-Match` and safely handle `304`:

```ts
import type { PagedListResponse } from "@inflatable-cookie/underlay/client/types";

const response = await http.getWithMeta<PagedListResponse<Item>>(
  "/v1/admin/items",
  cachedEtag ? { "If-None-Match": cachedEtag } : undefined,
  { acceptedStatuses: [304] }
);

if (response.status === 304 && cachedPayload) return cachedPayload;
if (response.body == null) throw new Error("Expected response body");

const nextEtag = response.headers.etag;
```

## Step 3: Client Factory

Create `packages/client/src/utils/client-factory.ts`:

```ts
/**
 * Client factory - provides configured HttpClient instances for commands
 */
import { HttpClient } from "./http-client.js";

export interface ClientFactoryConfig {
  baseUrl: string;
  apiVersion: string;
}

export interface HttpClientOptions {
  fetchFn?: typeof fetch;
  accessToken?: string | null;
}

let clientConfig: ClientFactoryConfig | null = null;

/**
 * Configure the client factory with base URL and API version.
 * Must be called once at app startup (e.g., in hooks.server.ts).
 */
export function configureClient(config: ClientFactoryConfig): void {
  clientConfig = config;
}

/**
 * Get an HttpClient instance configured with the app's base URL.
 * @throws Error if configureClient() has not been called
 */
export function getHttpClient(options?: HttpClientOptions): HttpClient {
  if (!clientConfig) {
    throw new Error(
      "Client not configured. Call configureClient() at app startup."
    );
  }

  return new HttpClient({
    baseUrl: clientConfig.baseUrl,
    apiVersion: clientConfig.apiVersion,
    fetchFn: options?.fetchFn,
    getToken: options?.accessToken ? () => options.accessToken! : undefined,
  });
}
```

## Step 4: Commands (Standalone Functions)

Domains covered by generated commands skip this step; handwritten commands
remain for domains not yet cut over. See "Generated API Clients and
Incremental Adoption" above.

**Key principle:** Commands are standalone async functions that call `http.get()`/`http.post()` directly. They accept `fetchFn` and `accessToken` as parameters and unwrap responses.

### Parameter Conventions

- Functions **with payload**: `(payload, fetchFn, accessToken?)`
- Functions **without payload**: `(fetchFn, accessToken)`
- Functions **with ID + payload**: `(id, payload, fetchFn, accessToken)`
- Functions **with ID only**: `(id, fetchFn, accessToken)`

### Example: Auth Commands

Create `packages/client/src/commands/auth-commands.ts`:

```ts
/**
 * Auth commands - authentication operations
 */
import type { SingleResponse } from "../types/common-types.js";
import type {
  AuthSession,
  LoginRequest,
  LogoutRequest,
  RefreshRequest,
  RegisterRequest,
  User,
} from "../types/auth-types.js";
import { getHttpClient } from "../utils/client-factory.js";

export async function register(
  payload: RegisterRequest,
  fetchFn: typeof fetch,
): Promise<AuthSession> {
  const http = getHttpClient({ fetchFn });
  const response = await http.post<SingleResponse<AuthSession>>("/v1/auth/register", payload);
  return response.data;
}

export async function login(
  payload: LoginRequest,
  fetchFn: typeof fetch,
): Promise<AuthSession> {
  const http = getHttpClient({ fetchFn });
  const response = await http.post<SingleResponse<AuthSession>>("/v1/auth/login", payload);
  return response.data;
}

export async function refresh(
  payload: RefreshRequest,
  fetchFn: typeof fetch,
): Promise<AuthSession> {
  const http = getHttpClient({ fetchFn });
  const response = await http.post<SingleResponse<AuthSession>>("/v1/auth/refresh", payload);
  return response.data;
}

export async function logout(
  payload: LogoutRequest,
  fetchFn: typeof fetch,
): Promise<void> {
  const http = getHttpClient({ fetchFn });
  await http.post("/v1/auth/logout", payload);
}

export async function me(
  fetchFn: typeof fetch,
  accessToken: string,
): Promise<User> {
  const http = getHttpClient({ fetchFn, accessToken });
  const response = await http.get<SingleResponse<User>>("/v1/auth/me");
  return response.data;
}
```

**Token-exposure boundary.** Access and refresh tokens are handed out only by
the register/login and refresh endpoints. Session read (`session()` /
`/v1/auth/me`-style endpoints) is token-free: it must never return a refresh
token, and in cookie mode the response body carries no token fields at all.
The shared `AuthCommands.session()` returns `SessionInfo` (user + session,
no tokens), strips any token fields a server still echoes, and the auth store
never writes to the `TokenStore` from a session read. If a flow appears to
need tokens from session read, use the refresh endpoint instead.

### Example: Core Commands

Create `packages/client/src/commands/core-commands.ts`:

```ts
/**
 * Core commands - domain operations
 */
import type { SingleResponse, ListResponse } from "../types/common-types.js";
import type { Artist, Track, Release } from "../types/common-types.js";
import { getHttpClient } from "../utils/client-factory.js";

export async function getArtist(
  artistId: string,
  fetchFn: typeof fetch,
  accessToken: string | null,
): Promise<Artist> {
  const http = getHttpClient({ fetchFn, accessToken });
  const response = await http.get<SingleResponse<Artist>>(
    `/v1/artists/${encodeURIComponent(artistId)}`
  );
  return response.data;
}

export async function listTracks(
  artistId: string,
  fetchFn: typeof fetch,
  accessToken: string | null,
): Promise<Track[]> {
  const http = getHttpClient({ fetchFn, accessToken });
  const response = await http.get<ListResponse<Track>>(
    `/v1/artists/${encodeURIComponent(artistId)}/tracks`
  );
  return response.data;
}

export async function listReleases(
  artistId: string,
  fetchFn: typeof fetch,
  accessToken: string | null,
): Promise<Release[]> {
  const http = getHttpClient({ fetchFn, accessToken });
  const response = await http.get<ListResponse<Release>>(
    `/v1/artists/${encodeURIComponent(artistId)}/releases`
  );
  return response.data;
}
```

### Example: Security Commands

Create `packages/client/src/commands/security-commands.ts`:

```ts
/**
 * Security commands - TOTP, sessions, passkeys, OAuth
 */
import type { SingleResponse, ListResponse } from "../types/common-types.js";
import type {
  TotpStatus,
  TotpSetup,
  SessionSummary,
  PasskeyCredential,
  GoogleOAuthStart,
} from "../types/auth-types.js";
import { getHttpClient } from "../utils/client-factory.js";

// TOTP
export async function totpStatus(
  fetchFn: typeof fetch,
  accessToken: string,
): Promise<TotpStatus> {
  const http = getHttpClient({ fetchFn, accessToken });
  const response = await http.get<SingleResponse<TotpStatus>>("/v1/auth/totp/status");
  return response.data;
}

export async function totpSetup(
  fetchFn: typeof fetch,
  accessToken: string,
): Promise<TotpSetup> {
  const http = getHttpClient({ fetchFn, accessToken });
  const response = await http.post<SingleResponse<TotpSetup>>("/v1/auth/totp/setup", {});
  return response.data;
}

export async function totpEnable(
  fetchFn: typeof fetch,
  accessToken: string,
  setupId: string,
  code: string,
): Promise<void> {
  const http = getHttpClient({ fetchFn, accessToken });
  await http.post("/v1/auth/totp/enable", { setupId, code });
}

// Sessions
export async function listSessions(
  fetchFn: typeof fetch,
  accessToken: string,
): Promise<SessionSummary[]> {
  const http = getHttpClient({ fetchFn, accessToken });
  const response = await http.get<ListResponse<SessionSummary>>("/v1/auth/sessions");
  return response.data;
}

export async function revokeSession(
  fetchFn: typeof fetch,
  accessToken: string,
  sessionId: string,
): Promise<void> {
  const http = getHttpClient({ fetchFn, accessToken });
  await http.post(`/v1/auth/sessions/${encodeURIComponent(sessionId)}/revoke`, {});
}

// Passkeys
export async function listPasskeys(
  fetchFn: typeof fetch,
  accessToken: string,
): Promise<PasskeyCredential[]> {
  const http = getHttpClient({ fetchFn, accessToken });
  const response = await http.get<ListResponse<PasskeyCredential>>("/v1/auth/passkeys");
  return response.data;
}

// Google OAuth
export async function googleOauthStart(
  fetchFn: typeof fetch,
): Promise<GoogleOAuthStart> {
  const http = getHttpClient({ fetchFn });
  const response = await http.post<SingleResponse<GoogleOAuthStart>>(
    "/v1/auth/oauth/google/start",
    {}
  );
  return response.data;
}
```

## Step 5: Index Exports

Create `packages/client/src/index.ts`:

```ts
// Types
export * from "./types/common-types.js";
export * from "./types/auth-types.js";
export type { ApiError, ClientConfig } from "./utils/http-client.js";

// Utilities
export { toUserMessage } from "./utils/api-error.js";

// Client factory (for apps to configure)
export { configureClient, getHttpClient } from "./utils/client-factory.js";
export type { ClientFactoryConfig, HttpClientOptions } from "./utils/client-factory.js";

// Command namespaces (THE public API for apps)
export * as authCommands from "./commands/auth-commands.js";
export * as coreCommands from "./commands/core-commands.js";
export * as securityCommands from "./commands/security-commands.js";
export * as billingCommands from "./commands/billing-commands.js";
export * as adminCommands from "./commands/admin-commands.js";

// Re-export command types for convenience
export type { PricingPlan } from "./commands/billing-commands.js";
export { PRICING_PLANS } from "./commands/billing-commands.js";
```

## Step 6: Frontend Integration

### Configuration for SvelteKit

The client library needs to be configured on **both server and client** to support:
- Server-side rendering (`+page.server.ts`)
- Universal load functions (`+page.ts`)
- Client-side navigation

#### Server Configuration (hooks.server.ts)

Configure the client at module load and set up response header filtering for universal load functions:

```ts
// apps/front/src/hooks.server.ts

import type { Handle } from "@sveltejs/kit/hooks";
import { createCookieTokenStore } from "@inflatable-cookie/underlay/client/sveltekit";
import { configureClient, authCommands } from "@myorg/client";
import { env } from "$env/dynamic/public";

// Configure client once at module load
configureClient({
  baseUrl:
    env.PUBLIC_API_BASE_URL ??
    env.PUBLIC_API_URL ??
    env.VITE_API_URL ??
    "http://127.0.0.1:4100",
  apiVersion: env.PUBLIC_API_VERSION ?? "2025-01-01"
});

export const handle: Handle = async ({ event, resolve }) => {
  const tokenStore = createCookieTokenStore(event, {
    accessTokenCookie: "access_token",
    refreshTokenCookie: "refresh_token",
  });

  let accessToken = await tokenStore.getAccessToken();
  const refreshToken = await tokenStore.getRefreshToken();

  // Refresh session if needed
  if (!accessToken && refreshToken) {
    try {
      const session = await authCommands.refresh({ refreshToken }, event.fetch);
      accessToken = session.accessToken;
      await tokenStore.setAccessToken(session.accessToken);
      await tokenStore.setRefreshToken(session.refreshToken);
    } catch {
      await tokenStore.clear();
    }
  }

  event.locals.isAuthenticated = accessToken != null;
  
  return resolve(event, {
    // IMPORTANT: Allow content-type header to be serialized for universal load functions
    // This is required so the HTTP client can determine response format
    filterSerializedResponseHeaders: (name) => {
      return name === "content-type";
    }
  });
};
```

#### Client Configuration (hooks.client.ts)

**Required for universal load functions** (`+page.ts`) - these run in the browser too:

```ts
// apps/front/src/hooks.client.ts

import { configureClient } from "@myorg/client";
import { env } from "$env/dynamic/public";

// Configure client on the client side
// This is needed for universal load functions (+page.ts) that run in the browser
configureClient({
  baseUrl:
    env.PUBLIC_API_BASE_URL ??
    env.PUBLIC_API_URL ??
    env.VITE_API_URL ??
    "http://127.0.0.1:4100",
  apiVersion: env.PUBLIC_API_VERSION ?? "2025-01-01"
});
```

> **Why is this needed?**
>
> - `hooks.server.ts` only runs on the server
> - Universal load functions (`+page.ts`) run on both server and client
> - When navigating client-side, the load function runs in the browser where `hooks.server.ts` never executed
> - Without `hooks.client.ts`, commands fail with "Client not configured" error

### Use in Server Routes (+page.server.ts)

Server-only load functions have access to cookies directly:

```ts
// apps/front/src/routes/dashboard/+page.server.ts

import type { PageServerLoad } from "./$types";
import { coreCommands } from "@myorg/client";

export const load: PageServerLoad = async ({ fetch, locals, cookies }) => {
  const accessToken = cookies.get("access_token") ?? null;
  const artistId = locals.artistId;

  const [artist, tracks, releases] = await Promise.all([
    coreCommands.getArtist(artistId, fetch, accessToken),
    coreCommands.listTracks(artistId, fetch, accessToken),
    coreCommands.listReleases(artistId, fetch, accessToken),
  ]);

  return { artist, tracks, releases };
};
```

### Use in Universal Routes (+page.ts)

Universal load functions run on both server and client. Get the auth token from parent data:

```ts
// apps/front/src/routes/dashboard/+page.ts

import type { PageLoad } from "./$types";
import { coreCommands } from "@myorg/client";

export const load: PageLoad = async ({ fetch, parent }) => {
  const parentData = await parent();
  const accessToken = parentData.isAuthenticated ? parentData.authToken : null;

  const tracks = await coreCommands.listTracks("artist-123", fetch, accessToken);

  return { tracks };
};
```

> **Note:** Universal load functions require both `hooks.client.ts` and the `filterSerializedResponseHeaders` option in `hooks.server.ts`.

### Use in Form Actions

```ts
// apps/front/src/routes/login/+page.server.ts

import type { Actions } from "./$types";
import { fail, redirect } from "@sveltejs/kit";
import { authCommands } from "@myorg/client";
import { createCookieTokenStore } from "@inflatable-cookie/underlay/client/sveltekit";

export const actions: Actions = {
  default: async ({ request, fetch, cookies }) => {
    const formData = await request.formData();
    const email = formData.get("email") as string;
    const password = formData.get("password") as string;

    try {
      const session = await authCommands.login({ email, password }, fetch);

      const tokenStore = createCookieTokenStore({ cookies }, {
        accessTokenCookie: "access_token",
        refreshTokenCookie: "refresh_token",
      });

      await tokenStore.setAccessToken(session.accessToken);
      await tokenStore.setRefreshToken(session.refreshToken);

      throw redirect(302, "/dashboard");
    } catch (error) {
      return fail(400, { error: "Invalid credentials" });
    }
  },
};
```

## Handling Auth Errors in SvelteKit

When a user's session expires or is revoked, API calls return 401. By default, SvelteKit renders these as generic errors. To redirect users to login instead:

### 1. Add handleError Hook

Convert `UnderlayHttpError` to SvelteKit errors with proper status codes:

```ts
// hooks.server.ts
import { type HandleServerError } from "@sveltejs/kit/hooks";
import { UnderlayHttpError } from "@inflatable-cookie/underlay/client/errors";

export const handleError: HandleServerError = async ({ error: err }) => {
  if (err instanceof UnderlayHttpError) {
    return {
      message: err.message,
      status: err.status,
      code: err.code
    };
  }

  console.error("Unexpected error:", err);
  return { message: "An unexpected error occurred" };
};
```

### 2. Type the Custom Error

```ts
// app.d.ts
declare global {
  namespace App {
    interface Error {
      message: string;
      status?: number;
      code?: string;
    }
  }
}
```

### 3. Create Error Page with Auth Redirect

```svelte
<!-- routes/+error.svelte -->
<script lang="ts">
  import { page } from "$app/state";
  import { goto } from "$app/navigation";
  import { onMount } from "svelte";

  const isAuthError = $derived(
    page.error?.status === 401 ||
    page.error?.code?.startsWith("auth.session_") ||
    page.error?.code?.startsWith("auth.token_")
  );

  onMount(() => {
    if (isAuthError) {
      const returnUrl = encodeURIComponent(page.url.pathname + page.url.search);
      goto(`/login?returnTo=${returnUrl}`);
    }
  });
</script>

{#if isAuthError}
  <p>Session expired. Redirecting to login...</p>
{:else}
  <h1>Error {page.status}</h1>
  <p>{page.error?.message}</p>
{/if}
```

This pattern ensures users are smoothly redirected to login when their session expires, rather than seeing a confusing error page.

## Key Benefits

This pattern provides:

1. **Single layer of abstraction** - Commands call `http.get()`/`http.post()` directly
2. **No intermediate client object** - Import command namespaces directly
3. **Response unwrapping** - Commands return `T` not `SingleResponse<T>`
4. **Clear parameter convention** - `(payload?, fetchFn, accessToken?)`
5. **Type safety** - Full TypeScript support with proper return types
6. **Testability** - Commands are pure functions, easy to mock

## Notes

- Commands call `getHttpClient()` to get a configured HttpClient instance
- The HttpClient handles base URL, headers, auth, status retries for idempotent requests, and idempotent-request timeouts
- On non-2xx responses, Underlay throws `UnderlayHttpError`
- Use `isErrorEnvelope()` to safely check if an unknown value is an error envelope
- Use `isAuthError()` to check if an error should trigger a login redirect
- Use `.code` on `UnderlayHttpError` to get the API error code (e.g., `auth.session_revoked`)
- **Do not** create local `$lib/api/client.ts` wrappers - use the shared library

## Next Steps

Proceed to [100-frontend-web](./100-frontend-web.md) for frontend integration
or [110-admin](./110-admin.md) for admin integration.
