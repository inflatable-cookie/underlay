# Contract: Auth and Session Systems

Status: active
Owner: repo maintainers
Depends on: `020-http-transport-and-server-boundary.md`

## Purpose

Define the shared auth and session contract Underlay owns across Rust and
TypeScript.

This contract covers:

- generic auth-provider and extractor seams
- shared auth domain types and stable auth error codes
- JWT issuance, verification, session rotation, and token fingerprinting
- password auth, TOTP, email OTP, WebAuthn, and OAuth primitives
- shared auth state persistence seams
- browser auth commands, token/session stores, and retained auth workflow shells

It does not define app-local route structure, role policy, user-profile shape,
or product-specific account UX. Those depend on this layer and belong elsewhere.

## Sources of Truth

Primary:

- [`rust/crates/underlay-auth/src/lib.rs`](../../../rust/crates/underlay-auth/src/lib.rs)
- [`rust/crates/underlay-auth/src/provider.rs`](../../../rust/crates/underlay-auth/src/provider.rs)
- [`rust/crates/underlay-auth/src/extractors.rs`](../../../rust/crates/underlay-auth/src/extractors.rs)
- [`rust/crates/underlay-auth/src/principal.rs`](../../../rust/crates/underlay-auth/src/principal.rs)
- [`rust/crates/underlay-auth/src/types.rs`](../../../rust/crates/underlay-auth/src/types.rs)
- [`rust/crates/underlay-auth/src/errors.rs`](../../../rust/crates/underlay-auth/src/errors.rs)
- [`rust/crates/underlay-auth/src/repository.rs`](../../../rust/crates/underlay-auth/src/repository.rs)
- [`rust/crates/underlay-auth/src/state_postgres/mod.rs`](../../../rust/crates/underlay-auth/src/state_postgres/mod.rs)
- [`rust/crates/underlay-auth/src/jwt/mod.rs`](../../../rust/crates/underlay-auth/src/jwt/mod.rs)
- [`rust/crates/underlay-auth/src/jwt/service.rs`](../../../rust/crates/underlay-auth/src/jwt/service.rs)
- [`rust/crates/underlay-auth/src/jwt/claims.rs`](../../../rust/crates/underlay-auth/src/jwt/claims.rs)
- [`rust/crates/underlay-auth/src/session/mod.rs`](../../../rust/crates/underlay-auth/src/session/mod.rs)
- [`rust/crates/underlay-auth/src/session/service.rs`](../../../rust/crates/underlay-auth/src/session/service.rs)
- [`rust/crates/underlay-auth/src/session/repository.rs`](../../../rust/crates/underlay-auth/src/session/repository.rs)
- [`rust/crates/underlay-auth/src/session/types.rs`](../../../rust/crates/underlay-auth/src/session/types.rs)
- [`rust/crates/underlay-auth/src/password/service.rs`](../../../rust/crates/underlay-auth/src/password/service.rs)
- [`rust/crates/underlay-auth/src/totp/mod.rs`](../../../rust/crates/underlay-auth/src/totp/mod.rs)
- [`rust/crates/underlay-auth/src/email_totp/mod.rs`](../../../rust/crates/underlay-auth/src/email_totp/mod.rs)
- [`rust/crates/underlay-auth/src/webauthn/mod.rs`](../../../rust/crates/underlay-auth/src/webauthn/mod.rs)
- [`rust/crates/underlay-auth/src/oauth/mod.rs`](../../../rust/crates/underlay-auth/src/oauth/mod.rs)
- [`ts/src/client/auth.ts`](../../../ts/src/client/auth.ts)
- [`ts/src/client/session.ts`](../../../ts/src/client/session.ts)
- [`ts/src/client/refresh-errors.ts`](../../../ts/src/client/refresh-errors.ts)
- [`ts/src/client/useAuth.ts`](../../../ts/src/client/useAuth.ts)
- [`ts/src/runtime/auth.ts`](../../../ts/src/runtime/auth.ts)
- [`ts/src/patterns/auth.ts`](../../../ts/src/patterns/auth.ts)
- [`ts/src/patterns/auth-workflows.ts`](../../../ts/src/patterns/auth-workflows.ts)
- [`ts/src/patterns/passkey.svelte.ts`](../../../ts/src/patterns/passkey.svelte.ts)
- [`ts/src/utils/webauthn.ts`](../../../ts/src/utils/webauthn.ts)

Supporting:

- [`docs/knowledge/architecture/050-auth-database-schema.md`](../architecture/050-auth-database-schema.md)
- [`docs/knowledge/architecture/055-account-database-schema.md`](../architecture/055-account-database-schema.md)

If these diverge, the shared code wins. The schema docs are evidence, not
current authority.

## Contract Goal

Underlay should provide one reusable auth system with clear seams:

- apps choose identity and permission policy
- Underlay supplies shared credential/session mechanics
- browser and server callers share stable auth vocabulary
- second-factor and federated-login flows stay generic rather than product-bound

The system should be composable enough for different apps without turning into
an app framework.

## Shared Boundary

### Generic provider and extractor seam

`underlay-auth` owns the app-agnostic auth boundary.

Core types:

- `AuthProvider`
- `HasAuthProvider`
- `Authenticated`
- `OptionalAuthenticated`
- `Principal`
- `RoleSet`

Rules:

- apps provide bearer-token authentication through `AuthProvider`
- shared extractors depend only on `HasAuthProvider`, not a specific app state
  shape
- `Principal` is the shared authenticated identity: `user_id` plus roles
- `RoleSet` is a stable order-independent set, not a policy engine
- shared extractors map auth errors into canonical HTTP statuses and auth error
  envelopes

Underlay owns the seam, not the app’s route authorization policy.

### Shared auth domain model

`underlay-auth` also owns the shared auth record model:

- `User`
- `Credential`
- `Session`
- `AuthEvent`
- related enums and metadata types

Rules:

- auth domain records are app-agnostic baseline shapes
- `User` is an authentication account, not the full profile/identity model
- `display_name` is optional in the shared type and should not become the place
  where app profile semantics quietly accumulate
- `CredentialType` and `CredentialMetadata` define the shared credential-family
  vocabulary
- `Session` is a first-class retained auth concept, not a hidden JWT detail
- auth events form a stable audit vocabulary for auth-specific activity

### Stable auth error vocabulary

`AuthError` is the shared auth error family.

Rules:

- `auth.*` codes are part of the public compatibility surface
- shared auth crates map their local failures into `AuthError`
- transport status mapping follows the extractor boundary:
  - unauthorized/session/token failures -> `401`
  - forbidden -> `403`
  - bad request -> `400`
  - rate limited -> `429`
  - internal -> `500`
- user-facing messages may be revised carefully, but stable error codes should
  not churn casually

### Repository and state seams

Underlay owns repository interfaces. `underlay_auth::state_postgres` owns the
concrete short-lived auth-state storage adapter - and only that.

Core repository interfaces:

- `UserRepository`
- `CredentialRepository`
- `SessionRepository`
- `AuditLogRepository`
- `AuthRepository`

Shared Postgres state storage:

- `AuthStateStore` in `underlay_auth::state_postgres`

Rules:

- apps implement the user/credential/session/audit repository traits with
  their own persistence stack. Underlay deliberately ships **no** Postgres
  repository adapter for them: the g08.018 survey found consumers' auth
  schemas are genuinely divergent (e.g. `auth.users` with a `role` column vs
  `accounts.admin_users` keyed on `artist_id`, singular `credential`/`session`
  tables, a separate `totp_credential` table), and four of the six consumers
  surveyed then did not implement these traits at all. A single centralized
  adapter would fit none of them
- set the workflow state table with `AuthStateStore::with_table` for consumers
  whose auth-state table is not in the `auth` schema (default
  `auth.auth_state`)
- shared auth workflows depend on repository behavior
- short-lived auth state exists for cross-request flows such as OAuth and
  WebAuthn start/finish handoff
- `AuthStateStore` is for expiring auth workflow state, not for durable account
  or session storage

### JWT and session contract

Underlay owns both the JWT token primitives (`underlay_auth::jwt`) and the
canonical session lifecycle state machine (`underlay_auth::session`).

Core components:

- `underlay_auth::jwt`:
  - `JwtConfig`
  - `JwtService`
  - `KeyPair`
  - `AccessTokenClaims`
  - `RefreshTokenClaims`
  - `token_fingerprint()`
- `underlay_auth::session`:
  - `SessionService`
  - `SessionServiceConfig`
  - `SessionRepository`
  - `AccountProvider`
  - `SessionRecord`
  - `SessionFingerprint`
  - `Tokens`
  - `RefreshOutcome`

Rules:

- access and refresh tokens are distinct token-use classes
- JWT claims are EdDSA-signed and carry issuer, subject, lifetime, session id,
  and token id
- refresh tokens rotate; replay detection is part of the shared contract
- session validity is checked against both JWT validation and retained session
  state
- token fingerprints are used for lookup/revocation checks instead of storing
  raw tokens
- roles are carried in access-token claims as transportable authorization hints,
  not as the full policy model; `SessionService::verify_access_principal`
  returns roles from the session record so a role change picked up by any
  refresh reaches every tab

Operator rulings (Tom, 2026-12-20):

- For 10 seconds after a rotation, the server accepts the immediately previous
  refresh token and returns the same current one.
- An access token works until it expires or its session ends. A later refresh
  no longer invalidates it.
- Cost of the refresh window: a stolen previous refresh token is usable inside
  the window and is caught at the next refresh after it.
- Cost of session-scoped access tokens: a stolen access token can last its
  full lifetime, until it expires or the session ends.

Refresh replay window:

- `SessionServiceConfig::refresh_replay_window` defaults to 10 seconds, zero
  disables previous-token acceptance, and the window is clamped to at most 60
  seconds
- a verified refresh token for an active session whose version is exactly one
  behind the stored version, presented inside the window, is accepted as a
  benign concurrent-tab or reload replay
- the window is measured from when the current refresh token was issued,
  derived from its stored expiry and configured JWT refresh lifetime; it must
  not use `updated_at`, which apps may change, and replaying must not extend
  the window
- the replay reply returns the current refresh token itself, never a further
  rotation, with a fresh access token and no session write
- the current refresh token is rebuilt from the stored session, because EdDSA
  signing is deterministic; the rebuild result is checked against the stored
  fingerprint and a mismatch (for example after a key or lifetime change)
  refuses without ending the session; issue and expiry times that straddle a
  second boundary are tolerated; raw tokens are never stored
- every other check runs before replay classification: active session,
  subject, absolute timeout, strict client fingerprint, and account status
- an older version, a token outside the window, or any other mismatched token
  still revokes the whole session family
- a replay is logged at info level with the session id; tokens are never logged
- the refresh replay window causes no `SessionRepository` or database change

Logout during refresh rotation:

- `SessionService::logout` ends an active session when given its current
  refresh token or the immediately previous token inside the configured replay
  window; it returns no token
- logout uses the same previous-token version, rebuilt-fingerprint, and
  issued-at window classification as refresh, but an invalid logout token does
  not revoke the session
- if the session rotates after logout reads it but before its conditional
  revoke, logout re-reads and retries with the same bounded CAS retry limit as
  refresh; a token that is then more than one version behind is refused
- a zero replay window, a previous token outside the window, or a token two or
  more versions old is refused; a logout for an already-ended session still
  returns `SessionRevoked`

Access-token verification:

- `verify_access_principal` checks the JWT, the active session, and the
  subject, not the stored access-token fingerprint
- the access-token fingerprint is still written on issue and rotation so
  rolling back is safe
- logout, session revocation, account-suspension revocation, and
  password-change session revocation stop access immediately because the
  session is no longer active

Refresh rotation is a compare-and-swap operation:

- `SessionRepository::rotate_session_if_current` must check the active retained
  session, previous refresh-token ID, and previous refresh-token version before
  accepting a rotation
- that check and the new retained session write are one atomic persistence
  operation
- `Ok(true)` means the expected old refresh state still matched and the new
  session state has been persisted
- `Ok(false)` means a concurrent refresh rotated first (a benign double-submit
  race, not reuse); the loser re-reads the session and takes the same path,
  which accepts the token as the immediately previous one inside the replay
  window instead of returning `auth.token_invalid`
- refresh paths must not use a blind update write because that can accept
  concurrent or replayed refresh attempts
- reuse of a superseded refresh token (mismatched token id/version, older than
  the immediately previous version, or outside the replay window) revokes the
  whole session family, so a stolen token and the legitimate current token both
  die (RFC 6819 / OAuth 2.0 Security BCP)

The legacy `SessionStore` and `SessionManager` types in `underlay-auth-jwt`
were retired in `0.11.0`; `underlay_auth::session` owns the canonical session
service and repository boundary.

The session system is shared. The app’s session endpoints and cookie strategy
build on it but are not defined here.

### Password auth

`underlay_auth::password` owns reusable password-auth mechanics.

Core contract:

- Argon2-based hashing and verification
- password-strength analysis
- optional compromised-password checks
- login attempt lockout and rate-limiting hooks
- password credential set/change/verify flow

Rules:

- apps provide persistence through `PasswordAuthRepository`
- Underlay owns the credential mechanics and safety defaults
- compromised-password checking is optional and strategy-driven
- rate limiting is part of the shared password auth contract, not a caller
  afterthought
- the login miss paths (unknown email, no password credential) run one KDF
  pass so their timing matches a real verify - no account-existence oracle
- lockout is an account-existence oracle too, so every attempt on a real
  account runs the verify before lockout state is read. A wrong password
  returns `WrongPassword` whether or not the account is locked, including the
  attempt that trips the lockout. `AccountLocked` with retry-after is returned
  only for the correct password, and it still blocks sign-in

### TOTP and recovery codes

`underlay_auth::totp` owns reusable second-factor primitives.

Core contract:

- TOTP secret generation
- otpauth URI and QR SVG generation
- code verification with configurable skew window
- backup code generation and verification
- TOTP metadata shape

Rules:

- storage and encryption of TOTP secrets remain app-owned or repo-implemented
  through surrounding auth services
- replay resistance and time-window rules are part of the shared primitive
  contract
- second-factor verification results map into shared `AuthError` vocabulary
- second-factor verify offers a throttled entrypoint
  (`verify_second_factor_throttled`) that caps per-user attempts against a
  `RateLimitBackend` before verifying and resets the counter on success;
  the small 2FA keyspace makes an unthrottled path brute-forceable

### Email OTP

`underlay_auth::email_totp` owns reusable email verification flows for
auth-adjacent actions.

Core contract:

- verification-code generation
- request throttling and attempt limiting
- send slots reserved before a code is sent, so concurrent requests cannot
  exceed the hourly cap and failed sends still count
- verification-session creation/consumption
- email-sender and repository seams
- purpose-scoped flows such as login fallback, password reset, and sensitive
  actions

Rules:

- purpose strings are part of the workflow boundary
- apps supply delivery and persistence
- email OTP is a shared verification workflow primitive, not just a login trick

### WebAuthn and passkeys

`underlay_auth::webauthn`, `ts/src/utils/webauthn.ts`, and
`ts/src/patterns/passkey.svelte.ts` together define the shared passkey system.

Rust side owns:

- registration/authentication challenge generation
- response verification
- discoverable-auth support
- stored passkey encoding helpers
- counter-regression detection

TS side owns:

- browser capability detection
- challenge/credential JSON <-> WebAuthn API conversion
- normalized browser error mapping
- retained passkey registration/authentication hooks

Rules:

- apps persist the between-step state and stored credentials
- shared TS helpers normalize browser/WebAuthn format mismatch
- passkey flows may be UI-assisted, but the underlying browser interaction and
  JSON conversion stay shared
- discoverable/conditional mediation support is an explicit shared capability
- ordinary passkey registration prefers, but does not require, discoverable
  credentials; previously registered passkeys may need an email to sign in.
  Register again to request a discoverable credential on a capable authenticator
- attested passkeys use an explicit credential list for authentication and do
  not support the discoverable sign-in flow

### OAuth

`underlay_auth::oauth` owns reusable federated-login primitives.

Core contract:

- authorization URL start flow with CSRF state + PKCE
- code exchange
- provider token refresh
- provider userinfo fetch
- generic app service for linking/finding/creating users through OAuth results
- token cipher support for stored provider secrets

Rules:

- shared OAuth support is provider-agnostic at the boundary, even if Google is
  the first implementation
- apps persist OAuth state between steps
- apps own linking policy beyond the shared default service path
- Underlay owns the PKCE/state/token exchange mechanics and shared error
  mapping

### Browser command and auth-store contract

The shared TS client/runtime auth layer is retained Underlay surface.

Core pieces:

- `createAuthCommands()`
- `createAuthStore()`
- `configureAuth()`
- `getAuthConfig()`
- `isAuthenticated()`
- `requireAuth()`
- `requireRole()`
- `getAuthState()`

Rules:

- `AuthCommands` define the shared browser-facing auth endpoint vocabulary:
  register, password login, passkey login, logout, refresh, session
- `AuthSession` is the shared browser session payload shape for token-issuing
  endpoints (register, login, refresh); `SessionInfo` is the token-free shape
  for session read
- token-exposure boundary: access and refresh tokens are handed out only by
  the login/register and refresh endpoints. Session GET must never return a
  refresh token, and in cookie mode must carry no token fields at all. The
  shared client strips any token fields a server still echoes on session read
  and never writes to the `TokenStore` from a session read.
- `createAuthStore()` owns the baseline browser auth state machine:
  `unknown`, `anonymous`, `authenticated`
- token persistence is delegated to a `TokenStore`
- initialization may attempt refresh-on-401 to recover a browser session
- retained runtime helpers may depend on global auth configuration, but they
  must not assume any one app’s store implementation
- `AuthConfig` requires `getToken`; `onRefresh` is optional. Without a refresh
  handler, a 401 is surfaced as the original error and the request is not
  retried. When a fetcher uses a bound session coordinator's HTTP client, it
  can omit `onRefresh`; a request with its own `Authorization` header bypasses
  the coordinator and still needs a handler or must drop that header.

### Client session coordinator

`@inflatable-cookie/underlay/client/session` owns the framework-free browser
session coordinator. App login, registration, 2FA, route, and user types stay
in app callbacks.

Core pieces:

- `createSessionCoordinator()`
- `SessionCoordinator`
- `configureSessionCoordinator()` / `getSessionCoordinator()`
- `SessionRefreshOutcome` with `success`, `replaced`, `temporary`, `revoked`,
  and `stale`
- `SessionState`, `SessionTokens`, `SessionRefreshContext`, and
  `SessionReplacedEvent`

Rules:

- the coordinator owns the access token and its expiry, keeps app user/session
  types in callbacks, and supports both cookie mode and body-token mode
- one refresh promise is shared across every caller on the page; where Web
  Locks exist, tabs take turns under a configurable lock name that differs
  between apps on one origin
- a refresh failure is `revoked` only for HTTP 400, 401, and 403 except
  `403 auth.csrf.invalid`; every other
  failure - including statusless transport, abort, or app errors as well as
  network/status 0, 5xx, 429, and other non-revoked statuses - is `temporary`,
  keeps the session, and lets the caller retry. `isTransientRefreshError()`
  (exported from `client/http` and `client/session`) is the one classification
  rule, and 429 is exposed separately through `rateLimited`
- body mode retains its refresh token across a same-session refresh that omits
  it, but a replacement login/session clears it when the new result omits it so
  one user cannot inherit another user's refresh token
- a request whose session is logged out or replaced while obtaining its token
  or during a proactive refresh is rejected before sending; a delayed 401 from
  a logged-out or replaced session is rejected instead of triggering a refresh
  or replaying with the next session's token
- a synchronously failed refresh (such as a missing refresh callback) cannot
  leave a settled promise cached; a later refresh with an explicit operation
  still runs
- a refresh that fails with `401 auth.token_invalid` or `403 auth.csrf.invalid`
  retries once in the same lock. A second refusal is classified normally; CSRF
  remains temporary. The app must discard its cached CSRF token on refusal so
  the next refresh call fetches a fresh token
- a refresh that finishes after login, logout, or session replacement resolves
  `stale` and must not mutate the new session or fire extra logout callbacks
- `SessionTokens` may carry an optional stable `sessionId`. The first id seen
  is not a replacement, and omitting ids keeps the existing behaviour. When a
  refresh returns a different id from the known one, the coordinator treats it
  as a replaced session: it bumps the session generation so waiting callers
  (including parallel callers sharing one refresh and proactive token provider
  callers) reject their old request without replaying it, holds the new
  session's tokens (clearing an omitted body-mode refresh token), calls
  `onSessionReplaced`, and resolves `replaced`
- a slow or missing Web Lock must not block login or logout; login and logout
  invalidate waiting refreshes without taking the lock. Waiting to acquire the
  lock is bounded by `lockWaitTimeoutMs` (default 10 seconds), after which the
  lock wait is cancelled and the refresh proceeds without the lock; a refresh
  that has already started is never cut short
- `configureSessionCoordinator(coordinator, { origins })` binds one
  browser-wide coordinator to a required, non-empty list of valid
  `http:`/`https:` API origins (compared by parsed `.origin`). Per-call
  `createHttpClient()` instances share it automatically only when their
  `baseUrl` matches one of those origins; any other client behaves as if
  nothing were bound, while passing `session` explicitly works for any
  `baseUrl`. Callers opt public and auth endpoints on a bound origin out with
  `session: false` (or legacy `auth: false`) so a refresh cannot call itself
- aborting a request stops it waiting for its token (proactive or 401 refresh)
  without cancelling the shared refresh for other callers
- the browser binding throws during SSR and `getSessionCoordinator()` returns
  null on the server. Server renders create a per-request coordinator or
  per-request token store; a module-global coordinator must never carry tokens
  between concurrent requests
- `SessionCoordinator` also owns expiry-aware token access and the
  login/logout/session-replacement generation rules, so app auth managers keep
  only their app-specific operations, loading, error, user, and route shape

### Retained auth workflow shells

Underlay still owns a small retained workflow shell surface for auth UI.

Current exported workflow shells:

- `LoginPage`
- `ForgotPasswordFlow`
- `PasswordRequirements`

Supporting workflow/types surface:

- login-page state and shared auth field-error types
- passkey button-start payload and session-list item types

Rules:

- these are workflow shells over the shared auth contract, not app-branded page
  frameworks
- they may orchestrate shared browser auth mechanics and passkey hooks
- app-specific copy, layout, routing, and post-auth destinations stay outside
  the shared contract unless explicitly promoted later

## Invariants

- Underlay auth remains layered: provider/extractor seam, credential/session
  mechanics, then browser/runtime/workflow helpers.
- Auth is separate from full account/profile modeling.
- Stable `auth.*` codes must line up across Rust services and TS callers.
- Sessions are retained server-side state plus tokens, not pure stateless JWTs.
- Token material moves only on login/register/refresh; session read is
  token-free (see the token-exposure boundary rule above).
- Second-factor, passkey, and OAuth flows must keep their start/finish state
  handoff explicit.
- Shared auth UI shells must not absorb product-specific policy or branding by
  stealth.

## Extension Points

Allowed:

- app-specific `AuthProvider` implementations
- app-specific repository implementations and schema details
- app-specific role semantics and authorization policy
- app-local auth routes and post-auth workflow wiring
- provider expansion beyond Google under the shared OAuth seam
- custom password, email OTP, and session settings through the shared config
  knobs

Not allowed:

- collapsing the shared auth contract into one app’s route/controller layout
- treating JWT issuance as the entire auth system while ignoring retained
  session state
- turning shared workflow shells into the authority for auth policy
- widening profile/account semantics into `underlay-auth` types by default

## Known Drift And Assessment Hooks

Current drift worth assessing later:

- none currently. Future auth runtime or workflow shell changes should still be
  assessed against `090` and `100`.

Resolved assessment:

- `g06.182` confirmed
  [`docs/knowledge/architecture/050-auth-database-schema.md`](../architecture/050-auth-database-schema.md)
  now matches the live shared auth schema and Rust type boundary:
  `auth.users` does not store `display_name`, `User.display_name` remains an
  optional projection field, profile data belongs in `account.user_profile`,
  and sessions use `SessionStatus` plus revocation metadata.
- `g06.184` confirmed the TS auth runtime/pattern boundary is intentional:
  `runtime/auth` is the preferred browser auth runtime front door for auth
  config, passkey helpers, profile helpers, and protected data loading, while
  `LoginPage`, `ForgotPasswordFlow`, `PasswordRequirements`, and their
  supporting files remain retained auth workflow patterns under `100`.

These are assessment hooks, not reasons to widen the contract.

## Assessment Questions

Use this contract to judge later implementation work:

- does the auth system keep provider, session, and workflow boundaries clean
- are stable `auth.*` codes and session/token semantics still aligned across
  Rust and TS
- does a proposed feature belong in shared auth mechanics or in app-local auth
  policy
- are retained auth UI shells still generic workflow surfaces rather than app
  pages in disguise
- do repository and state seams still let apps own persistence without
  re-implementing the whole auth model

## Next Task

Execute `g04.006`: write `040-storage-blob-and-media-systems.md`.
