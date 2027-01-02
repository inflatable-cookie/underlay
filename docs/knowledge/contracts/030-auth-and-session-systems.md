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
- whole sign-in and account flows, their stored shapes, and how consumers adopt
  them ([Account Flows](#account-flows), being built in steps)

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
- [`rust/crates/underlay-auth/src/accounts/mod.rs`](../../../rust/crates/underlay-auth/src/accounts/mod.rs)
- [`rust/crates/underlay-auth/src/accounts/start.rs`](../../../rust/crates/underlay-auth/src/accounts/start.rs), the one function that starts a session
- [`rust/crates/underlay-auth/src/accounts/authenticator_setup.rs`](../../../rust/crates/underlay-auth/src/accounts/authenticator_setup.rs), turning an authenticator on and off
- [`rust/crates/underlay-auth/src/accounts/password_change.rs`](../../../rust/crates/underlay-auth/src/accounts/password_change.rs), setting, changing and resetting a password
- [`rust/crates/underlay-auth/src/accounts/address_change.rs`](../../../rust/crates/underlay-auth/src/accounts/address_change.rs), an owner's change of address
- [`rust/crates/underlay-auth/src/accounts/support.rs`](../../../rust/crates/underlay-auth/src/accounts/support.rs), what support may do
- [`rust/crates/underlay-auth/src/accounts/http/mod.rs`](../../../rust/crates/underlay-auth/src/accounts/http/mod.rs), the Axum handlers
- [`rust/crates/underlay-auth/migrations/0004_account_stored_shapes.sql`](../../../rust/crates/underlay-auth/migrations/0004_account_stored_shapes.sql)
- [`rust/crates/underlay-auth/migrations/0005_password_cost_index.sql`](../../../rust/crates/underlay-auth/migrations/0005_password_cost_index.sql)
- [`rust/crates/underlay-auth/migrations/0006_create_removed_credential.sql`](../../../rust/crates/underlay-auth/migrations/0006_create_removed_credential.sql)
- [`rust/crates/underlay-auth/migrations/0007_add_user_last_active_at.sql`](../../../rust/crates/underlay-auth/migrations/0007_add_user_last_active_at.sql)
- [`rust/crates/underlay-auth/migrations/0008_session_active_matches_status.sql`](../../../rust/crates/underlay-auth/migrations/0008_session_active_matches_status.sql)
- [`rust/crates/underlay-auth/src/oauth/mod.rs`](../../../rust/crates/underlay-auth/src/oauth/mod.rs)
- [`ts/src/client/auth.ts`](../../../ts/src/client/auth.ts)
- [`ts/src/client/session.ts`](../../../ts/src/client/session.ts)
- [`ts/src/client/refresh-errors.ts`](../../../ts/src/client/refresh-errors.ts)
- [`ts/src/client/accounts.ts`](../../../ts/src/client/accounts.ts), typed calls for the account handlers
- [`ts/src/runtime/accounts.ts`](../../../ts/src/runtime/accounts.ts), the state of each account flow
- [`ts/src/client/useAuth.ts`](../../../ts/src/client/useAuth.ts)
- [`ts/src/runtime/auth.ts`](../../../ts/src/runtime/auth.ts)
- [`ts/src/patterns/auth.ts`](../../../ts/src/patterns/auth.ts)
- [`ts/src/patterns/auth-workflows.ts`](../../../ts/src/patterns/auth-workflows.ts)
- [`ts/src/patterns/passkey.svelte.ts`](../../../ts/src/patterns/passkey.svelte.ts)
- [`ts/src/utils/webauthn.ts`](../../../ts/src/utils/webauthn.ts)

Supporting:

- [`docs/knowledge/architecture/050-auth-database-schema.md`](../architecture/050-auth-database-schema.md)
- [`docs/knowledge/architecture/055-account-database-schema.md`](../architecture/055-account-database-schema.md)

If these diverge, the shared code wins, except in [Account Flows](#account-flows),
which also describes steps not yet written. The schema docs are evidence, not current
authority.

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

- apps implement the user/credential/session/audit repository traits with their
  own persistence stack. Underlay ships **no** Postgres repository adapter for
  them today
- [Account Flows](#account-flows) ends that. The g08.018 survey turned down a
  shared adapter because six consumers had different schemas. Two are left, and
  both schemas come from the same one, so Underlay takes over the tables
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

- storage and encryption of TOTP secrets belong to [Account Flows](#account-flows). An app
  that uses only these parts owns its own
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
- `Accounts` owns the whole [Google flow](#flow-google), and keeps its state itself
- an app still on the older service persists OAuth state between steps, and owns
  linking policy beyond the default path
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
  rule, and 429 is exposed separately through `rateLimited`. A revoked refresh
  advances the session generation as it clears the tokens so pending work can
  detect that its session ended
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
- `renew()` runs a request that gives the same session new tokens, such as a raise. It
  takes the same lock as a refresh, because both replace the refresh cookie and the browser
  must keep the newer one. A 401 refreshes and tries once more. Any other refusal
  leaves the session as it was
- `SessionCoordinator` also owns expiry-aware token access and session
  generation changes, so app auth managers keep
  only their app-specific operations, loading, error, user, and route shape

### Retained auth workflow shells

Underlay still owns a small retained workflow shell surface for auth UI.

Current exported workflow shells:

- `LoginPage`
- `ForgotPasswordFlow`
- `PasswordRequirements`

The `flow` prop is required: `LoginPage` takes `SignIn` and `ForgotPasswordFlow` takes
`PasswordReset` from `runtime/accounts`.

Rules:

- these are workflow shells over the shared auth contract, not app-branded page
  frameworks
- `LoginPage` and `ForgotPasswordFlow` call `resume()` on a passed shared flow when they
  mount, and a page drawing its own steps calls `resume()` in `onMount`; a page drawing a
  flow inside a session calls it once the session is restored
- they may orchestrate shared browser auth mechanics and passkey hooks
- app-specific copy, layout, routing, and post-auth destinations stay outside
  the shared contract unless explicitly promoted later

## Account Flows

Status: decided 2026-12-22. Steps 1 to 10 are built.
[Build steps](#build-steps) gives the order. Until a step lands, the seams above describe the code. When it lands,
its change updates the text above and removes what it replaces.

Underlay owns whole sign-in and account flows, including their tables. The
split between Underlay and products is in
[Product Guardrails](../architecture/product-guardrails.md#who-owns-what).

The behaviour comes from flows adopting products already run. What works there is
kept. Where a rule here is stricter, the rule here wins. What each product
changes, deletes and watches for is kept in its own repository, not in this
public file.

### Words used here

| Word | Meaning |
| --- | --- |
| Proof | Something the person just showed: password, email code, authenticator code, recovery code, passkey or Google |
| Challenge | Short-lived server record waiting for a proof |
| Action proof | One-use permission for one sensitive action, earned with a proof |
| Fresh sign-in | A session whose last full sign-in or raise was at most 15 minutes ago. One [made basic](#when-a-proof-stops-counting) since is not fresh |
| Policy | The product's sign-in rules for one account, worked out from its roles |
| Area | A part of the product, such as its admin pages, that needs a second factor. Only the product knows which |
| Basic, raised | A live session without, or with, a second factor proved recently enough to open areas |
| Second factor | An authenticator, with its recovery codes. Under `Always` and `ForAreas`, a passkey too |
| Set-up window | The limited time in which an account can add its first second factor |
| Security version | A number on the account. Raising it puts every unfinished proof out of date |
| Way in | Methods on the account that together satisfy its policy, by [the proofs table](#which-proofs-start-a-session) |

### Rules every flow follows

1. **One way to start a session.** Every sign-in ends in one function. It locks
   the account row, checks status, reads roles, works out the policy, checks that
   the proofs [still count](#when-a-proof-stops-counting) and satisfy it, writes the
   session and applies the session limit. All of this is one transaction. Tokens
   leave only after commit.
2. **One use.** A code, challenge or action proof is claimed by a conditional
   update in the same transaction as the thing it allows. If that fails, the
   claim rolls back.
3. **Count before checking.** A send or a guess is counted before the email or
   the hash check, so parallel requests cannot pass a limit. The count commits
   before the flow's transaction opens and never rolls back with it. If a limit
   cannot be read, the request is refused, as today.
4. **Same answer for strangers.** Before a proof succeeds, known and unknown
   addresses get the same reply shape and similar timing. Locked, suspended and
   deleted are shown only after a correct password.
5. **One [lock order](#lock-order).**
6. **No secrets at rest or in logs.** Emailed codes and passwords are stored as
   Argon2 hashes. Tokens are stored as fingerprints. Recovery codes are stored as
   SHA-256, which is enough because each holds 80 random bits. Authenticator
   secrets and provider tokens are encrypted. Start-up fails without an encryption
   key.
7. **Codes, not links.** Mail scanners follow links and use them up. (Tom,
   2026-10-08.)
8. **Unknown means strict.** An unknown status cannot sign in. An unknown role, or
   no role, gets the [strictest policy](#one-policy-from-several-roles).
9. **Limits live inside the flow.** A product cannot forget to add them to a
   route. Products may add their own on top. On a public flow, a request with no
   IP counts as coming from one shared address with one IP's limits. It is logged
   and raises an [alert](#flow-lockout), because it means the product is not resolving
   addresses. An IPv6 /64 counts as one address, because one customer holds all of it.

### When a proof stops counting

A proof is checked before the account is locked, and may be used minutes later.
`auth.users.security_version` shows whether it is still good by then.

- Every challenge, code and action proof for a known account stores its `user_id`
  and the version. Codes whose subject is an address
  [are closed instead](#flow-one-time-codes). A password check reads the version in the
  same query as the hash.
- The function that uses the proof compares versions with the account locked. If
  they differ, or the row has none, the proof is refused as if it were wrong or
  used. A password refused this way does not count towards lockout.
- A proof also names what it showed. The passkey or Google link must still be on
  the account. A code or reset proof works only while its address is the account's,
  and a code to a new address only for the change that asked for it.
- A challenge or action proof made in a session needs that session to be live.

These changes raise the version in their own transaction:

| Change | Sessions |
| --- | --- |
| Password changed or reset | All end |
| Password, passkey, authenticator or Google link removed by its owner | Stay. If it was a second factor, the others become basic. So does this one if no second factor is left and the policy is not `WhenEnrolled` |
| Address changed by its owner | Stay |
| Address changed, or two-factor reset, by support | All end |
| [First proof](#unproved-addresses) of an address on an existing account | All earlier ones end |
| Account suspended, deleted or reactivated, or its roles changed | All end |
| Sign out everywhere, or support ending sessions | Those chosen end |

Raising it also closes the account's other unfinished codes, challenges and action
proofs, and every unfinished `entry`, `google_confirm` and `contact_confirm` code sent
to its address. The change claims its own proof first, so that proof has done its
work. Sessions store no version, so a session meant to stay, stays. Anything the
change creates afterwards takes the new version.

**A session made basic is not a fresh sign-in.** Its last sign-in or raise may have been
by the factor just removed, so its `authenticated_at` is set to 1970. Null would fall
back to `created_at`. It is fresh again after a raise. The person can also use an action
proof or sign in again.

Adding a method, raising a session, unlocking and opening set-up do not raise it.
What they affect is read again under the lock.

**One function does this:** `security_changed`, from step 1. From the release that
adopts step 2, a product's own code that makes one of these changes calls it in the
same transaction. It keeps doing so until the shared flow replaces that code.

### Lock order

1. The account. Work on several accounts locks them in ID order.
2. Challenges, then codes, then action proofs, each in ID order.
3. Credentials.
4. Sessions.

- Find the account without a lock, lock it, then check that the address or
  credential still leads to it. If not, start again once, then refuse.
- For a new address, insert the account first. The unique index picks one winner.
  The loser locks the winner's row and starts its checks again.
- The account lock is `FOR NO KEY UPDATE`. Two transactions that have each added a
  row pointing at an account can then still take it in turn, without a deadlock.
- Password hashing and calls to other services happen before the lock.
- Starting a public code locks the folded address and nothing else in this list.
- Refresh and signing out one session wait only for that session. A refresh also
  [notes that the account was used](#when-an-account-was-last-used), but skips that if
  another flow has the account.
- Clean-up skips locked rows.
- A product's admin transaction calls `lock_accounts` before it touches its own
  rows, because product steps write those rows with the account already locked.
- If Postgres stops a flow to break a deadlock, the flow runs its transaction once
  more from the start. An `in_tx` call returns the error to the product.

### Refusal codes

One condition has one shared code:

1. If `AuthError` already has a code for it, that is the code. So every limit,
   whatever it counts, is `auth.rate_limited`.
2. If not, a code an adopting product already sends becomes the shared one.
3. If neither has one, the code is new. These are `auth.recent_sign_in_required`,
   `auth.email_not_verified`, `auth.challenge_invalid`,
   `auth.email_change.not_allowed` and `auth.mfa_enrolment_closed`.

`auth.2fa_*` codes are about signing in. `auth.mfa_*` codes are about a session
that is already live, except that `auth.mfa_enrolment_closed` is also the answer when
[first set-up](#flow-two-factor) cannot finish a sign-in.

Three refusals hide the exact reason on purpose, and count as conditions of their
own:

| Refusal | Covers |
| --- | --- |
| `auth.email_entry.invalid` | Every email entry finish, or code after Google, that fails, except a limit, a storage failure, a missing or wrong second factor, or a product refusal |
| `auth.password_reset.invalid_code` | Every reset code that fails, and an account that may not reset |
| `auth.2fa_invalid` | A wrong authenticator, recovery or emailed code at the second step of sign-in |

Existing shared codes do not change. A product with live clients may already send
a different code or status for a shared condition, and can keep it. Each refusal
carries a reason that is logged but never sent. The product supplies a small
per-route rename table, which matches on code and reason and changes only the
code and status in the reply. The [shared handlers](#web) apply it, and a product's own
handlers do it themselves. `client/accounts` accepts a renamed code as the
same refusal. New products have no renames.

Two kinds of reply are not flow refusals. Checks on the request itself are
`auth.validation_failed`, `validation.*`, `auth.csrf.invalid` and
`resource.precondition_*`. One of them is made with the account locked, so the flow
gives it: `resource.precondition_failed` for an
[address change](#flow-adding-removing-and-changing-methods). A product's own creation refusals, such as age, come
from `may_create`, which can see the proof used.

Shared HTTP status:

| Status | For |
| --- | --- |
| 429, with `Retry-After` | `auth.rate_limited`, including lockout |
| 401 | Session and token refusals, `auth.missing_refresh_token`, `auth.unauthorized` (unknown account status) |
| 403 | `auth.forbidden`, `auth.recent_sign_in_required`, `auth.email_not_verified`, `auth.email_change.not_allowed`, `auth.mfa_required`, `auth.mfa_enrolment_required`, `auth.mfa_enrolment_closed` |
| 404 | `auth.session_not_found` |
| 409 | `auth.password.exists`, `auth.sign_in_method.last_method`, `auth.last_mfa_factor`, `auth.email_change.address_unavailable` |
| 412 | `resource.precondition_failed` |
| 500 | `auth.internal`, `auth.email_send_failed` |
| 400 | Everything else |

A renamed 429 keeps its `Retry-After`.

**Failed sends.** The send still counts, and the code stays live in case the
message arrives. What the person sees depends on who may be asking:

- Email entry start, reset request and sign-in resend are public. They give their
  usual success reply without waiting for the send, so its time shows nothing. A
  failure is only logged.
- After a correct password, or inside a session, the reply is
  `auth.email_send_failed`.
- If the provider cannot say whether it took the message, the person gets the usual
  success reply. The message may arrive, and they can ask for another.

### Which proofs start a session

The policy must allow the method. Its `second_factor` is one of:

- `WhenEnrolled`: asked for at sign-in once an authenticator is on.
- `Always`: asked for at every sign-in.
- `ForAreas`: never asked for at sign-in. The session starts basic, and areas stay
  closed until it is [raised](#flow-raising-a-live-session).

| Proof | Enough when |
| --- | --- |
| Passkey | Always. Underlay requires user verification, so it is device plus PIN or biometric |
| Email code | `ForAreas`; or `WhenEnrolled` with no authenticator on |
| Google | Same as email code |
| Email code plus authenticator or recovery code | Always |
| Password | Same as email code, and the request did not ask for a second factor |
| Password plus authenticator or recovery code | Always |
| Password plus email code | The policy [accepts email](#emailed-code-as-a-second-factor) as this account's second factor |

Under `ForAreas`, a passkey or any row with two proofs starts a raised session and
the rest a basic one. An action proof never starts or raises a session.

Someone who signs in by emailed code and turns on an authenticator needs both under
`WhenEnrolled`. Under `ForAreas` they need the authenticator only for areas.

#### One policy from several roles

The product answers for [one role at a time](#rust) and Underlay combines the
answers. A role the product does not know counts as `SignInPolicy::default()`, and
so does having no role. A product whose ordinary accounts have no role returns a
named base role for them.

| Field | Combined |
| --- | --- |
| Each method, and changing one's own address | Allowed only if every role allows it |
| `second_factor` | `Always`, then `ForAreas`, then `WhenEnrolled` |
| `factor_setup` | `WhileOpen`, then `AnyTime` |
| `email_as_second_factor` | `Never`, then `WhenNoneEnrolled`, then `Always` |
| Session limit | The lowest. No limit counts as highest |

Where a list is given, the first one that any role says wins. So a role that needs a
second factor only in its areas leaves ordinary sign-in as it was, and the area guard
does the rest.

**An app uses `WhenEnrolled` or `ForAreas`, never both.** Someone with a role of each kind
would get `ForAreas`, and sign in without the authenticator the other role asks for.
`Always` goes with either.

Combining can leave no way in, for example one role with only passwords and another
with only email entry. `check_policies` takes the role lists a product has in use. It
names unknown roles, empty lists and combinations with no way in. It also reports an app
whose roles use both `WhenEnrolled` and `ForAreas`, even if nobody has one of each. The
product runs it in its tests, and on real data before it adopts steps 2, 4 and 5.

### Flow: email entry, with or without an account

States: `none` → `code sent` → `signed in` (new or existing account), or
`expired`, `used up`, `replaced`.

1. Start: fold the address, count the send, send a code and return an attempt ID.
   The reply is the same for every address. Codes sent to other browsers keep
   working. A resend passes its attempt ID, and replaces only that code.
2. Finish: takes the attempt ID and code. Count the guess against that attempt,
   check the code, then in one transaction claim it, find or create the account,
   mark the address verified and start the session.
3. If the account has an authenticator that is needed here, finish also takes an
   authenticator or recovery code. Without it the reply is `auth.2fa_required`,
   and the emailed code stays usable.
4. New account: the product's gate runs before any row is written. A refusal
   leaves the code usable, so the person can answer and retry. If the gate refuses and
   the address has an account by then, finish starts again: another request may have
   used up the same invitation.
5. Two finishes with the same code: one wins. The other gets
   `auth.email_entry.invalid` and no session.
6. Two different proofs racing to create one account, such as an email code and
   Google: each is used once. One creates the account. The other finds it and
   signs in under the usual proof rules, or is refused by them.

- **Text that cannot be one address** is refused at start with `auth.bad_request`: a
  space, a control character, a list, or no single `@`. A mail provider may read those
  differently from the product's gate. So is a domain mail cannot go to, such as
  `localhost`. An account with one could never have a notice saved, so nothing about it
  could change. A new address, from its owner or from support, has the same rule.
- **An authenticator or recovery code** sent for an address with no authenticator is
  wrong, so the reply is `auth.2fa_invalid`. An account that may not sign in this way
  gets `auth.email_entry.invalid`, whatever the second code was or however many were tried.
- **An address stored with outer spaces** by older code is still found, by reading every
  account. That happens only after a correct code, when the index finds nobody.

One address can have as many live codes as it can have sends in an hour. Start
counts them under a lock on the folded address, and refuses one more with
`auth.rate_limited`. It never closes someone else's code to make room.

Refusals: `auth.email_entry.invalid` for a wrong, expired or used code, a wrong
attempt ID, a disallowed role, and a suspended or deleted account;
`auth.2fa_required`; `auth.2fa_invalid`; `auth.rate_limited`; the product's own
creation refusals.

| Attack | Stopped by |
| --- | --- |
| Finding out who has an account | Same start reply; one refusal code at finish. The two-factor and creation refusals need a correct code |
| Guessing codes | A guess counts only against its own attempt: 5 per code, 5 sends per address per hour, 10-minute life, per-IP limit |
| Killing someone's code by starting again or guessing wrong | A new start leaves other attempts alone, and guesses need the attempt ID |
| Using up someone's sends | A lower limit per address and IP together, so one source cannot use them all |
| Flooding an inbox | Send count is taken before sending, whether or not delivery works |
| Using a code twice | One conditional claim |
| Old mailbox signing in while the address moves away | The address is checked again once the account is locked |
| Registering someone else's address first, then waiting for them to join | [Unproved addresses](#unproved-addresses) |

**What risk remains.** An attacker with several IP addresses can use up an address's
sends every hour. The person can still use a code already sent, or any other method.
Someone with only email entry has to wait, or ask support. A product that cannot
accept this encourages a passkey.

#### Unproved addresses

An address nobody has proved gives no lasting access:

- An account is created only after a code or Google proves the address. A
  password is added afterwards. There is no other self-service registration.
- No method can be added until the address is verified. That is checked with the account
  locked, together with the session, because a first proof may have just ended it.
- **First proof of an existing account's address.** Email entry, a reset or a
  Google sign-in can be that proof. The same transaction removes what was added
  before it: passwords, Google links, sessions, and passkeys that are not a second
  factor under the account's policy. The reply says so. A Google sign-in then adds,
  or keeps, only the link it just proved.
- **What removing covers.** An authenticator that was never finished goes too. So does
  the stored address of a Google link that went. A product's own kinds of credential are
  its own to remove. Sessions end with the reason `address_first_proved`.
- **It never removes a second factor,** and never opens the
  [set-up window](#flow-first-enrolment-from-an-emailed-code). With one on the
  account, a first proof goes like this:

| First proof by | With a second factor on the account |
| --- | --- |
| Email entry | Refused with `auth.2fa_required`, under `ForAreas` too. With the account's authenticator or recovery code as well, it verifies the address and removes nothing: sessions stay too, and the version is not raised |
| Google | Joining is refused with `auth.2fa_required`. A Google ID already linked signs in as usual, but verifies and removes nothing |
| Reset | Goes ahead and leaves the second factor on. The reply and an email name what stayed, so someone who does not recognise it asks support. A passkey that stays still signs in by itself |

- A refusal verifies, joins and removes nothing. Someone with a passkey signs in with
  it instead, then verifies the address in the session.
- **A code entered by someone already recognised** verifies the address and removes
  nothing, because the same person has shown both. That is a code after a correct
  password, or through `verify_email` in a live session. If the account has a second
  factor, the session must have proved it recently enough to be raised. The email about it
  names every method on the account. If that email is not sent, the address is still
  verified. A session that is gone, or not raised where the account needs it, is refused
  before the code is checked, so it counts no guess at the code.
- One function, `address_proved`, does all this, and every flow that can verify an
  address calls it. A new sign-in method cannot skip it.

Verified means proved by a code, or by Google where Google
[speaks for that address](#flow-google), for the address now on the account. A Google
sign-in whose address differs from the account's proves nothing about it.

**Who may set `email_verified_at`.** From step 1, only `address_proved`, or code that
creates the account in the same transaction. From step 4, a product's own reset and
Google code calls it too, until the product adopts steps 8 and 9. Otherwise a password that
came from the mailbox could later pass for a separate proof, and older methods would
never be cleared. The call says which of the two it was. For Google it also passes the
version read when the account was found, and an old one is refused. Anything that changes
an address clears the column, unless the same transaction proves the new one.

Before adopting this, a product counts older accounts with a password or passkey
and no verified address. Those people may have to set them up again once.

### Flow: one-time codes

One store and one service for every emailed code.

| Purpose | Code | Action proof |
| --- | --- | --- |
| `entry`, `google_confirm` | To an address that may have no account | None |
| `contact_confirm` | To an address someone gives for optional mail. [Counted apart](#limits-on-contact_confirm) | None |
| `login` | Second step after a password | None |
| `email_verify` | Proves the account's address in a session | None |
| `email_new_address` | To the new address in an address change | None |
| `password_reset` | To the account's address | For the new password only |
| `password_set`, `password_change`, `email_change` | To the account's address | For that action |
| `passkey_add`, `authenticator_add`, `google_add` | Same | For that action |
| `passkey_remove`, `authenticator_remove`, `google_remove` | Same | For that action. `passkey_remove` also names the passkey |
| `product.*` | Same | For the product's own action, with a target if it has one |

No purpose covers two actions, so a proof given for something small cannot be spent
on something bigger. `sensitive_action` is not a shared purpose, and no shared action
accepts it. A product's own code may use it until the step that moves that action.

States: `live` → `used`, `expired`, `used up` or `replaced`. The subject is the
address for `entry`, `google_confirm` and `contact_confirm`, and the account for
everything else.

- `entry`, `google_confirm`, `contact_confirm` and `password_reset` can be started
  without signing in. They use attempt IDs and allow several live codes, as [email
  entry](#flow-email-entry-with-or-without-an-account) describes, so nobody can kill
  another person's code by starting again. A reset request returns an attempt ID whether
  or not there is an account.
- Everything else has one live code per purpose and subject.
- A code [stops counting](#when-a-proof-stops-counting) when the account changes.
- `entry`, `google_confirm` and `contact_confirm` codes never store an account or
  version, even if the address has an account: it may be created, or move to another
  address, before the code is used. Raising the version closes them by address instead.
  Finish claims the code with the account locked, and only if it is still open, so one
  already being checked fails too. A code to an address the account has left no longer
  leads to it.
- A correct `contact_confirm` code proves only that the person held that address when
  they used it. It never creates an account, starts or raises a session, verifies an
  account's address or counts as any sign-in proof. The time it was used is the
  `address_proved_at` of a [consent record](061-message-delivery-and-consent.md#consent-change).

#### How a code is counted, checked and used

- **Sends are counted per purpose.** A public start counts per IP, then per address and
  IP, then per address. Everything else counts per account, so strangers cannot use up
  what someone needs in a session or after a password. A reset sent by support or as an
  invitation has its own count per account too.
- **Checking comes first.** The guess is counted and committed, then the hash is
  compared. On a public check the count for the IP commits first, then the one for the
  attempt. If the second fails, the first stands, nothing is compared, and the reply is
  a storage failure whether the code was right or wrong. With no code to compare, a public check hashes against a decoy, so it takes
  as long.
- **Claiming comes last.** A correct code allows nothing until it is claimed in the
  transaction that uses it. The claim checks the account, version, address and expiry
  again, and that the code is for what the transaction is about to do. Outside a
  transaction it is refused.
- **A code for a sensitive action has one way through:** `prove_by_code`, which also
  checks the session and the [account's rules](#flow-adding-removing-and-changing-methods).
- **A reset request replies before it looks for the account.** Finding it, storing the
  code and sending it all happen behind the reply. If the account already has as many
  live reset codes as an hour allows, nothing is sent and the reply does not say so,
  because a refusal would show that there is an account. Codes sent by support count
  among the live ones but are never held back, so there can be twice as many at most.
- **A public code asked for while a change is still committing** counts as asked for after
  it, and works.
- **A crash loses codes being sent.** The person asks again. At shutdown the product
  waits for `finish_sending`.

#### Limits on `contact_confirm`

A public form, such as a newsletter sign-up, sends these codes to any address typed
into it. It must not use up that person's sign-in codes.

- `contact_confirm` has its own hourly counts, per address and per address and IP. No
  `contact_confirm` send counts towards `entry` or any other purpose, and none of theirs
  counts towards it. The numbers are the same.
- Its live codes are counted apart too, so they never fill the places `entry` has.
- So are its sends and guesses per IP.
- Text that cannot be one address is refused at start with `auth.bad_request`, as for
  email entry.
- An overall cap per address or client may still cover both, but only if reaching it
  through `contact_confirm` cannot block a sign-in code. For example, the cap may refuse
  a `contact_confirm` send while `entry` answers only to its own count.

| Refusal | When |
| --- | --- |
| `auth.email_totp.invalid_code` | Wrong code |
| `auth.email_totp.no_active_code`, `.code_expired` | None sent, already used or replaced; too old |
| `auth.email_totp.too_many_attempts` | 5 wrong guesses used up this code. Asking for a new one is the way on, so it is not a limit |
| `auth.rate_limited` | Over the hourly send limit |
| `auth.email_send_failed` | See [failed sends](#refusal-codes) |

The first three rows are shown only inside a session. Sign-in, email entry and
reset [hide the reason](#refusal-codes). `contact_confirm` always answers
`auth.email_totp.invalid_code`, because a code closed by a change to the account would
show that there is one.

| Attack | Stopped by |
| --- | --- |
| Using a code for another purpose, target or account | All three are part of the lookup |
| Locking someone out by asking for codes | A capped request sends nothing and leaves the live code working |
| Using up someone's sign-in codes through a public form | `contact_confirm` is [counted apart](#limits-on-contact_confirm) |
| Database error used to get free guesses, or to burn someone's guesses | The guess counts; on a storage failure the sign-in challenge's attempt is given back |
| Holding a sign-in code from before the owner reset the password or signed out everywhere | That change closed every open code to the address |
| Reading codes from storage or the mail queue | Only a hash is stored. The mail outbox holds no message body |

### Flow: passwords

States of the password: `none` → `set` → `changed` or `removed`. States of a
reset: `requested` → `code proved` (action proof given) → `done`, or `expired`.

- **Sign in.** Always do the same hashing work, even for unknown addresses: as much as
  the strongest stored password hash needs, or a new one if that is more. One query
  reads that and the account's hash, so a hash stored a moment ago counts too. A wrong password is refused the same way
  whatever the account's state, and its count towards lockout commits by itself. Outer spaces are
  ignored, but a password stored with them still works. A hash weaker than new ones is
  replaced after the reply, only if it is still the one that was checked.
- **First password.** Needs a verified address and a fresh sign-in or
  `password_set` proof.
- **Change.** Needs the current password, or a `password_change` action proof.
  Under `ForAreas`, an account with a second factor also needs a raised session.
  With a proof it counts as a password guess too, because the reply says whether the new
  password is the current one.
- **Reset.** Request → code → action proof → new password. Completion locks the
  account, claims the proof, stores the password, clears lockout and ends every
  session, in one transaction. It never starts a session. The proof works only while
  the address it was sent to is still the account's, and it verifies only that
  address, as a [first proof](#unproved-addresses) if it is one. A suspended account
  is refused unless its reason is on the product's list of ones a reset may lift.
  A new password that is the old one is accepted, because saying so would let someone with
  the mailbox guess at it.
- **What risk remains.** As for [email entry](#flow-email-entry-with-or-without-an-account),
  someone with several IP addresses can use up an address's public reset requests every
  hour. A code already sent still works. Codes sent by support, after a password and
  inside a session have their own counts, so they still go out.
- **A reset code sent by support or as an invitation** carries its attempt ID in the
  message, for the link to the reset page. The link alone does nothing: the person
  still types the code.

Policy: trim outer spaces, minimum length and strength from settings, refuse
common passwords, optional breached-password check. Rules are checked before any
write, and only for someone who may set the password. If the breached-password service
does not answer, nothing is stored.

| Refusal | When |
| --- | --- |
| `auth.wrong_credentials` | Sign-in: unknown address, no password or wrong password |
| `auth.account_suspended`, `auth.account_deleted` | Correct password only |
| `auth.rate_limited` | A limit, or a correct password during [lockout](#flow-lockout) |
| `auth.wrong_password` | Change: current password is wrong |
| `auth.wrong_credentials` | Change: the account has no password |
| `auth.password_weak`, `auth.password_compromised`, `auth.password_same_as_current` | New password breaks a rule |
| `auth.password.exists` | First password when there is one |
| `auth.email_not_verified`, `auth.recent_sign_in_required` | First password without what it needs |
| `auth.sensitive_action.proof_invalid` | Missing, old, used or wrong proof. For a reset, also an account that may not reset, or whose policy allows no password |
| `auth.forbidden` | Setting or changing one the policy does not allow |
| `auth.mfa_required` | A basic session, once there is a second factor |

A reset request always gets the same success reply. A reset code that fails gets
`auth.password_reset.invalid_code`, whatever the reason.

| Attack | Stopped by |
| --- | --- |
| Password stuffing | Limits per address plus IP, lockout, IP alerts |
| Reset as an account finder | Same reply for every address |
| Old sessions after a change | Every change ends all sessions in the same transaction |
| Old password checked just before a change, or waiting at the second step | The version no longer matches |
| Reset code proved at an old mailbox, finished after the address changed | The proof names the old address and an old version |
| Killing someone's reset code by asking again | Attempt IDs, as for email entry |
| Guessing the current password from a stolen session | One hourly cap per account on every password guess made inside a session |
| Two changes at once | Update applies only to the password that was checked |

### Flow: passkeys

States of a passkey: `none` → `challenge sent` → `added` → `removed`. States of a
challenge: `open` → `claimed` or `expired`. A failed check uses it up.

- **Add.** Start needs a verified address and a fresh sign-in or action proof.
  The challenge lives 15 minutes and is tied to the account and session. A proof is
  spent at the start. At sign-in the challenge is tied to the
  [set-up challenge](#flow-first-enrolment-from-an-emailed-code) instead, and ends with it.
- **Discoverable passkeys.** A setting makes adding ask for a passkey that the
  picker can find without an address. The default is to prefer one. Passkeys already
  added keep working either way.
- **Sign in.** Start with an address, or without one for the browser's own
  picker. Finish claims the challenge, checks the signature and starts the
  session. If the browser says whose passkey it is, that must be right, and without an
  address it has to say.
- **Confirm an action.** Same check, but it gives an action proof.
- **Raise a session.** Same check, tied to the
  [live session](#flow-raising-a-live-session).

- **Rename.** In a session. No notice, because nothing it protects changes.

**The challenge is claimed on its own,** before the answer is looked at, so an answer that
fails cannot be tried again and no lock is held while a signature is checked. This is the
one exception to [rule 2](#rules-every-flow-follows): if storage fails afterwards, the
person starts again.

**The signature counter.** Once either count is above zero, the new one must be higher. A
passkey that always says zero does not count, and is accepted. The count is compared again
with the account locked.

**Several sites, one RP ID.** Sites such as `example.org` and `admin.example.org`
can share the RP ID `example.org`, so one passkey works on both. Each ceremony
still belongs to one site:

- The challenge stores the origin that started it. Start from an origin not on the
  list is `auth.forbidden`.
- Finish compares that origin with the request's `Origin` header and with the
  origin the browser signed. Being on the allowed list is not enough.
- A mismatch uses the challenge up. Start again on the site in use.
- Changing the RP ID makes every existing passkey useless.

| Refusal | When |
| --- | --- |
| `auth.challenge_invalid` | Challenge is missing, old or used. In a session, also one that belongs to another account, session or site |
| `auth.forbidden` | Start from a site not on the list |
| `auth.passkey_registration_failed` | The new passkey does not check out, or is already registered |
| `auth.passkey_authentication_failed` | Sign-in: everything that fails once the challenge is claimed and before a valid signature, plus a disallowed policy. In a session: bad signature or user verification |
| `auth.passkey_credential_not_found` | In a session only: the passkey is not on this account, also when renaming |
| `auth.passkey_counter_regression` | The counter went backwards |
| `auth.2fa_not_set_up` | Confirming an action, or raising, with no passkey on the account |
| `auth.account_suspended`, `auth.account_deleted` | Only after a valid signature |
| `auth.email_not_verified`, `auth.recent_sign_in_required`, `auth.mfa_required`, `auth.mfa_enrolment_closed` | [Adding](#flow-adding-removing-and-changing-methods) without what it needs |
| `auth.rate_limited` | Too many sign-ins started from one IP |

| Attack | Stopped by |
| --- | --- |
| Fake site | Browser and server check the site origin; origins are an explicit list |
| One of our own sites passing on a ceremony from another | The signed origin must be the one that started it |
| Copied key | Signature counter going backwards is refused |
| Same key on two accounts | Credential ID is unique across the product |
| Passkey removed while a sign-in is being checked | It must still be on the account once the account is locked |
| Stolen session adds a lasting way in | Adding needs a fresh sign-in or action proof |
| Finding out who has passkeys | An address without passkeys gets stable decoy credential IDs made with a server key. Answering with a decoy, an unknown ID or a real ID and a bad signature gets the same refusal after similar work. Decoys are not perfect: ID lengths differ between makers. The picker without an address stays available |

### Flow: two-factor

States of the authenticator: `off` → `setting up` → `on` → `off`. States of a
sign-in: `password proved` → `waiting for code` → `signed in`, or `expired`,
`used up`, `replaced` by an email challenge.

- **Set up an authenticator.** Fresh sign-in or action proof → secret shown once,
  15-minute challenge → one correct code turns it on and returns 10 recovery
  codes once. The challenge is tied to the account and to the session, or the sign-in
  challenge, that opened it. Finish checks the policy, the set-up window and what is
  enrolled again. The first code is then used up. A proof is spent at the start. Starting
  again in a session replaces the challenge. At sign-in it replaces only the secret, and
  the time and tries left stay as they were.
- **On or off.** An authenticator is on once its first code was accepted. One that was
  never finished is off, and the next set-up replaces it. If its replay record is
  missing, the reply is a storage failure, never "off".
- **Turning it on must leave a [way in](#words-used-here).** Under `WhenEnrolled`,
  someone whose only method is Google cannot turn one on until they add another,
  because Google cannot carry the second factor.
- **At sign-in.** Correct password → challenge (5 minutes, 10 for email) → code
  → session. The challenge is tied to a hash of IP and user agent, allows 5
  attempts, and is claimed once.
- **Email fallback.** Swaps the challenge for an email one if the policy allows. If
  email is the only choice, sign-in does this itself. The code works only for that
  challenge. Asking for another keeps the challenge and its count of attempts.
- **First set-up.** For an account that must have a second factor, may not use
  email for it, and has none yet: password plus email code opens a set-up challenge,
  not a session. Adding a method finishes the sign-in. This works only while the
  [set-up window](#flow-first-enrolment-from-an-emailed-code) is open, whatever
  `factor_setup` says. `ForAreas` enrols inside a session instead.
- **Turn off.** Needs an action proof. It takes the recovery codes with it.
- **Recovery code used.** The person is told by email, with how many are left. New ones
  come only with a new set-up: turn it off, then on again.
- **Lost phone.** A recovery code signs the person in, and another earns the proof to turn
  the authenticator off. Where that is refused as the last second factor, they add a
  passkey first, or ask for a support reset.

| Refusal | When |
| --- | --- |
| `auth.2fa_required` | A one-request sign-in without the second factor, or one that cannot carry it |
| `auth.2fa_invalid` | Wrong, old or replayed code, including an emailed one, or a wrong or used recovery code |
| `auth.challenge_invalid` | Challenge is missing, old, used, or from another browser or session; set-up when already on |
| `auth.rate_limited` | 5 attempts used, or an hourly cap on guesses or sends |
| `auth.email_send_failed` | The sign-in code could not be sent |
| `auth.2fa_not_set_up` | Asking to confirm with an authenticator that is off |
| `auth.forbidden` | Email fallback the policy does not allow |
| `auth.email_not_verified`, `auth.recent_sign_in_required`, `auth.mfa_required` | Setting up without what it needs |
| `auth.mfa_enrolment_closed` | The set-up window is closed. At sign-in, only after a correct password |
| `auth.sign_in_method.last_method` | Turning it on would leave no way in |
| `auth.sensitive_action.proof_invalid` | Turning off without a good proof |
| `auth.last_mfa_factor` | Turning off the last second factor when the policy needs one |

A recovery code uses the same field and the same refusal as an authenticator
code, so the reply does not say which kind was tried.

| Attack | Stopped by |
| --- | --- |
| Guessing six digits | 5 per challenge, and one hourly cap per account on every authenticator and recovery guess: at sign-in, in email entry, when raising and in `prove` |
| Using up the hourly cap to keep the owner out | Guessing needs the password, the mailbox or a live session first. A reset or ending sessions takes that away, and a passkey is not affected |
| Replaying a code | Last used time step only moves forward |
| Using a recovery code twice | Hash removed by conditional update |
| Skipping the step with a request flag | A flag can only ask for more, never less |
| Using first set-up to get round the rule | Needs nothing enrolled and an open window. A reset by code opens no window, and leaves a second factor on |
| Finishing an old invitation or set-up | The window closes. Only support opens it again, after an identity check |
| Guessing the first code of a set-up | 5 tries per challenge. A right guess gives nothing that starting it did not |
| Reading stored secrets | Encrypted with a key kept outside the database. Plain text is refused |
| Finishing set-up from another session | The challenge belongs to one session or sign-in |
| Taking over the mailbox | `email_as_second_factor` is `Never` by default, so codes alone cannot stand in for the second factor |

#### Emailed code as a second factor

The policy setting `email_as_second_factor` decides, everywhere a second factor is
asked for: sign-in, raising a session, action proofs and changes to methods.

| Value | An emailed code counts |
| --- | --- |
| `Never`, the default | Never |
| `WhenNoneEnrolled` | Only while the account has no second factor. That means no authenticator and, under `Always` and `ForAreas`, no passkey |
| `Always` | Always |

A product may accept an emailed code for one group of people and refuse it for
another. Accepting it helps someone who lost their authenticator, and makes the
mailbox the only thing that matters. For an account with staff access it stops
counting once a stronger factor is enrolled, so its policy says `Never` or
`WhenNoneEnrolled`. Someone who loses theirs uses a recovery code or a support reset.
(Tom, 2026-12-22.)

### Flow: raising a live session

Under `ForAreas`, everyone signs in the ordinary way and uses ordinary pages. To
open an area, the person proves a second factor in the session they already have.

States: `basic` → `raised` → `basic` again when the raise lapses, or `ended`. A
passkey adds `challenge sent` before `raised`.

1. The person sends an authenticator or recovery code, or answers a passkey
   challenge tied to this account and session. An emailed code counts only if the
   policy accepts email as the second factor and the session began with a
   password.
2. In one transaction: lock the account, check it is active and the session live,
   claim the code or challenge, record the method and time in `auth_methods`, set
   `authenticated_at` and rotate the refresh token.
3. The new tokens leave after commit.

- **How long.** 12 hours from the proof, or until the session ends if sooner. Then
  the session is basic again; it does not end. Proving again restarts the time.
- **Refresh** never writes `auth_methods` or `authenticated_at`, and replies with what
  the row holds. So it cannot extend, end or bring back a raise, and neither can a
  replay.
- **Enrolling** a second factor also raises the session it was enrolled in. Under
  `WhenNoneEnrolled`, a raise that an emailed code gave to any session then stops
  counting.
- **Losing a factor.** Removing a second factor makes the account's other sessions
  basic, and [no longer fresh](#when-a-proof-stops-counting). A support reset ends them. Raising and lowering both lock the session row
  and need it live.
- **One session only.** Other sessions stay as they were. Sites that share a
  session share its raise.
- **The check.** The product's guard on each area calls `require_second_factor`.
  It reads the stored session on every request, never a token claim, and needs the
  session to be [live](#flow-session-limits-and-ending-sessions).

| | Raise | Action proof |
| --- | --- | --- |
| Opens | The product's areas | One sensitive action |
| Earned with | A second factor | Any method the [account's rules](#flow-adding-removing-and-changing-methods) accept |
| Lasts | 12 hours, any number of uses | 5 minutes, one use |
| Kept | On the session | In its own row |

Neither replaces the other. A raise under 15 minutes old does count as a fresh
sign-in.

| Refusal | When |
| --- | --- |
| `auth.mfa_required` | Area: the session is basic and a second factor is enrolled |
| `auth.mfa_enrolment_required` | Area: none is enrolled, and one can be now |
| `auth.mfa_enrolment_closed` | Area: none is enrolled, and the [set-up window](#flow-first-enrolment-from-an-emailed-code) is closed |
| `auth.2fa_not_set_up` | Raising with a method that is not enrolled |
| `auth.2fa_invalid` | Wrong, old or used code |
| `auth.challenge_invalid`, `auth.passkey_*` | As for [passkeys](#flow-passkeys) |
| `auth.forbidden` | An emailed code the policy does not accept here |
| `auth.rate_limited` | The account's [hourly cap on guesses](#flow-two-factor) |
| Session refusals, `auth.account_suspended`, `auth.account_deleted` | The session or account is no longer good |

| Attack | Stopped by |
| --- | --- |
| Stolen mailbox used to open an area | An emailed code alone only starts a basic session. Where the policy accepts email as a second factor, a reset and a code raise it: with `WhenNoneEnrolled` until a factor is enrolled, with `Always` at any time |
| Refresh bringing back a raise after the factor was removed | Refresh does not write those columns |
| Copied tokens used after the owner raises the session | The raise rotates the refresh token, so an old copy ends the session at its next use outside the replay window. A copied access token shares the raise until it expires, 15 minutes by default: the cost already accepted for [session-scoped access tokens](#jwt-and-session-contract) |
| Guessing codes from a basic session | The same hourly cap as sign-in |
| Finishing someone else's challenge | Tied to account, session and site |
| Raising while being suspended or losing a role | Account lock, and the session must still be live |
| Raised session left open | The raise lapses; shared devices also have idle and end times |
| An area without a guard | Underlay cannot see routes. The product tests every route in each area with a basic session |

### Flow: first enrolment from an emailed code

Until someone has a second factor, their mailbox is all that protects adding the
first one. So that is only allowed for a limited time, the **set-up window**. It
applies under `Always`, where set-up [finishes a sign-in](#flow-two-factor), and under
`ForAreas`, where it happens inside a session.

States: `closed` → `open` → `enrolled`, or `closed` again when time runs out.

1. Only `open_factor_setup` opens the window. The product calls it in the same
   transaction when it creates an account that needs a second factor, grants a role
   that does, or resets someone's second factor after checking who they are. Those
   actions never open it on their own, and say in their reply that it is closed.
2. With no second factor on the account, it opens for 7 days and the product emails
   the person. Otherwise it stays closed, and the call returns what is there with
   dates, which the product shows to whoever is granting the role.
3. The person signs in. Under `ForAreas` they enrol an authenticator or passkey
   within the 15 minutes of a fresh sign-in. Under `Always` they do it before the
   session starts.
4. In one transaction, with the account locked: check that the window is open and
   nothing is enrolled, store the factor, close the window and raise or start the
   session.
5. The person is told by email. The product hears through `changed` and must tell
   whoever granted the role, because a mailbox thief can delete the email.
6. If time ran out, support checks identity and calls `open_factor_setup` again.

`factor_setup: AnyTime` lets someone enrol from any fresh sign-in, for people with no
areas or whose policy accepts email as the second factor. It never lets set-up finish
a sign-in outside the window.

**People already there when a product adopts this.** `open_factor_setup_for_existing`
opens the window, one account at a time, for each active account whose policy needs a
second factor, that has none, and whose window was never opened. The product runs it
just before the release that first enforces the window, and again just after for
accounts the old build made in between. Repeating it extends nothing. The product
emails those people first, and gives support a list of who is left when the window
closes. Support can let in anyone who missed it. While it is open, the mailbox is
enough for those accounts, as below.

| Refusal | When |
| --- | --- |
| `auth.mfa_enrolment_closed` | The window was never opened, or time ran out |
| `auth.mfa_required` | Something is enrolled already, so that must be proved |
| `auth.recent_sign_in_required`, `auth.email_not_verified` | As for adding any method |

| Attack | Stopped by |
| --- | --- |
| Mailbox stolen after the person enrolled | A second factor is needed for every later change |
| Mailbox of someone who never enrolled | The window closes after 7 days, for an unfinished invitation too |
| Proving an old account's address to get to first enrolment | A [first proof](#unproved-addresses) leaves the second factor on and opens nothing |
| Thief and owner enrolling at once | Account lock; one wins and the other is refused |
| Factor planted before the role was granted | Existing factors are shown to whoever grants the role |
| Removing the factor to start again | The last one cannot be removed, and removal never reopens enrolment |

**What risk remains.** Someone who holds the mailbox while the window is open, and
acts first, gets what the role opens until somebody acts on the notice. So does
someone whose earlier planted factor is not questioned at the grant. A product
that cannot accept this checks the enrolled factor with the person before it
grants the role.

### Flow: Google

States: `started` (15-minute challenge) → `returned` → `signed in` or `linked`,
or `code sent` → `signed in`, or `refused`, `expired`.

- **Start** gives the browser an `HttpOnly`, `Secure`, `SameSite=Lax` cookie for 30
  minutes, and stores its keyed hash in the challenge. The state and the PKCE verifier are
  not stored: a keyed hash of the state finds the challenge, and the verifier is worked
  out from the state and the cookie. A second start in the same browser reuses the cookie's
  value, so two tabs both work. A link challenge also stores the account and session,
  and claims any proof it needs.
- **Finish** needs the state and the cookie. It claims the challenge, swaps the code
  with Google and reads the profile, once and with nothing locked. The profile comes
  straight from Google's userinfo endpoint over TLS, so no ID token is read. A client that is not a browser holds the
  cookie's value itself, under the rules for [body mode](#web).
- **Known Google ID:** signs in to its account, whatever its address now is. Google's
  account ID is the key, never the address.
- **Unknown Google ID:** joins the account with the same address, or creates one
  through the product's gate.
- **What is kept:** Google's account ID, and the address if Google marks it verified, to
  show the person. The address is encrypted. The ID and the name wait with the challenge
  while a code is out, and only that code's row says where it went. No Google token is kept.
- **What a database dump shows:** two addresses, for every sign-in flow and not only this
  one. They are the account's own, in `auth.users.email`, and where a code went, in
  `auth.email_code.email`. Both stay readable, because accounts and live codes are found by
  them, and hiding them for Google alone would protect nobody. Any other address,
  token, code or state from Google is encrypted, hashed or not stored.

**When Google speaks for an address.** Only if Google marks it verified, and either it
ends in `@gmail.com` or Google also returns a hosted domain (`hd`). Google
[says](https://developers.google.com/identity/gsi/web/guides/verify-google-id-token)
that for any other address the mailbox may have changed hands since, and advises
another check. So joining, creating and first proof then need a code sent to
that address as well. Finish replies with an attempt ID, the same whether or not there
is an account, and `google_confirm` takes the ID and code in the same browser. Without
the code, a known Google ID still signs in, but verifies nothing.

**Joining adds a lasting method.** If the account has a second factor, joining is
refused with `auth.2fa_required`. The person signs in another way and links Google
from a session that has proved it. Every join sends the notice for an added method.

If the address was not yet verified on the account, this is its
[first proof](#unproved-addresses). That runs before the link is checked or added. It
all happens in the sign-in transaction, so a refusal joins, verifies and removes
nothing.

Refusals: `auth.challenge_invalid`, `auth.oauth_error`,
`auth.oauth_access_denied`, `auth.oauth_already_connected`, `auth.2fa_required`
(joining with a second factor on the account, or the policy needs more),
`auth.email_entry.invalid` (the code after Google), `auth.account_suspended`,
`auth.account_deleted`, `auth.rate_limited`, `auth.bad_request` (Google is not set
up), and the product's creation refusals.

| Attack | Stopped by |
| --- | --- |
| Signing someone in to the attacker's account, or linking the attacker's Google account to theirs, by sending them a callback link | Finish needs the cookie from the browser that started. A link also needs the same session. One-use state and PKCE come on top |
| Joining an account through an unverified Google address | Only an address Google speaks for can join or create without a code sent to it |
| Former owner of an address using an old Google account | Google does not speak for that address, so a code to today's mailbox is needed too |
| Mailbox thief joining their own Google account to keep access | Refused if there is a second factor. Otherwise the person is told, and can remove it |
| Setting up an account on someone's address, then waiting for them to use Google | [First proof](#unproved-addresses) removes what was set up before, or is refused if a second factor is on |
| One Google account on two accounts | Google ID is unique across the product |
| Swapping the linked Google account | On a verified address, an existing link must match the Google ID |

**Testing with a scripted Google.** Enable `underlay-auth`'s `testing` feature in tests and use
`underlay_auth::testing::ScriptedGoogle`. It listens on a loopback port, checks the client,
secret, redirect, PKCE verifier and one-use codes, and gives a `GoogleOAuthService` through
`service` to pass to `with_google`. It builds Gmail, Workspace and verified-but-unhosted
people, agrees or denies from a start's authorization URL, and can make the token or profile
call fail. It is for tests only: it holds no real account and calls nothing at Google, and no
production build has a setting for another endpoint.

### Flow: recovery

States: `locked out` → `proved another way` or `identity checked by support` →
`method replaced` → normal sign-in. Recovery itself never gives a session.

| Lost | Way back |
| --- | --- |
| Password | Reset by code |
| Authenticator | Recovery code, passkey, email fallback if allowed, or support reset |
| Passkey | Any other way in. If it was the only second factor, support reset |
| Mailbox | Sign in another way and [change the address](#flow-adding-removing-and-changing-methods), or support |
| Everything | Support, after the product's own identity check |

Support functions: unlock, reset two-factor (optionally passkeys), open the
set-up window, change the address, send a reset code, end sessions. They run inside
the product's admin transaction with the account locked. The product checks who
may do it and writes the reason and audit row in that transaction. Each returns
what it changed. A two-factor reset ends every session and leaves the
[set-up window](#flow-first-enrolment-from-an-emailed-code) closed, so support opens
it in the same transaction if the person must enrol again. There is no function that
signs support staff in as someone else.

A support address change leaves the new address unverified, ends every session and
sends the old address a notice. The person's first proof of it clears older
methods, under the [unproved-address rule](#unproved-addresses). If a second
factor is on that the person no longer has, support resets it too.

Self-service refusals are those of the flow used: passwords, two-factor or codes.
Support functions refuse with:

| Refusal | When |
| --- | --- |
| `auth.user_not_found`, `auth.account_deleted` | No such account, or a deleted one |
| `auth.account_suspended` | Reset code for an account that may not reset. The others work while it is suspended, and leave it so |
| `auth.rate_limited` | Reset code over the account's hourly send limit |
| `auth.email_change.same_address`, `.address_unavailable` | New address is the current one, or cannot be used |

Unlock, two-factor reset and ending sessions succeed when there is nothing to do. A
two-factor reset still ends every session, and writes to the person only if it removed
something. A support function calls no product hook: the product audits what it returns.
The product's admin route decides what its staff see, and keeps its own codes for
"not allowed to do this".

| Attack | Stopped by |
| --- | --- |
| Talking support into a reset | Identity check is the product's job. The reset gives no session, ends existing ones and emails the person |
| Support staff resetting a higher role | The product checks rank before calling, under the same lock |
| Rogue support staff taking an account | They never see a code, password or token. Reason and audit row commit with the change or nothing does |
| Reset by code after stealing a mailbox | Reset gives no session, and the second factor stays on. A policy that accepts email in its place gives that protection up |
| Using something proved before support stepped in | Every support change here except unlocking and opening set-up puts [earlier proofs](#when-a-proof-stops-counting) out of date |
| Guessing or reusing a recovery code | Same limits as authenticator codes; one use |
| Flooding someone with reset codes | Per-address and per-account send limits |

### Flow: adding, removing and changing methods

States of an action proof: `earned` → `used` or `expired`. States of an address
change: `proof claimed, code sent to new address` → `changed`, or `expired`, `used up`.

- **With a second factor on the account,** a fresh sign-in or action proof counts
  only if it was made with a passkey, that second factor, or an emailed code where
  the policy accepts email in its place. Asking for a proof by a method that does
  not count is `auth.forbidden`. A basic session under `ForAreas` is refused with
  `auth.mfa_required`. This covers every change below and a first password. It is checked
  when the proof is earned and again when it is spent. For its own `product.*` actions the
  product decides: from the method the claim returns, and with `require_second_factor` if
  the action belongs to an area.
- **Add:** verified address, plus a fresh sign-in or action proof. The other
  sessions stay. The person is told by email. A first second factor may also need
  an open [set-up window](#flow-first-enrolment-from-an-emailed-code).
- **Remove:** always an action proof, claimed in the same transaction as the
  removal, with the account locked. A refused removal leaves the proof usable.
  The person is told by email. The old method moves to
  [`auth.removed_credential`](#removed-methods-authremoved_credential), where it cannot be
  used. The same goes for a replaced one.
- **Last [way in](#words-used-here):** cannot be removed. What is left must be able to
  satisfy the policy, including any second factor it asks for. Turning off an
  authenticator is exempt, because it is not a way in by itself.
- **Last second factor:** cannot be removed if the policy needs one that email
  cannot replace. Add another first. An emailed code replaces one only beside a password.
- **Change address:** a fresh sign-in, an `email_change` action proof from a method
  already on the account, a code to the new address, and `If-Match` on the account.
  The old address gets a notice. (Tom, 2026-12-22.) The address it has must be verified.
  Otherwise an old password would be enough to take an account that support has just moved,
  before its owner proves the new address.

**The address-change proof.** The request claims the proof before any code is
sent, and opens a 10-minute challenge tied to the session, the new address and the
code. Only that session can confirm, and asking again replaces it. Confirming checks the
policy again, and that the proof still counts.

**A new address that is taken** gets the same reply. Its owner is sent a notice
instead of a code, counted as a send, and a code nobody is told is stored, so confirm
fails like any wrong code. Only someone who enters a correct code learns that the
address cannot be used, because it was taken in the meantime.

- The notice belongs to the account that has the address, and does not say who asked. The
  asker's export must not hold somebody else's address, or show that it has an account.
- The owner of a closed account, which can keep its address for a while, is sent nothing.
- For a free address the same notice is saved, for the asker's own account, and undone in
  the same transaction. So the time it takes, or a failure to save it, is the same for both.
- The reply does not wait for the code, and never says that it could not be sent, because
  only a free address has one. Someone who gets no code asks again.
- Saving it waits for no lock of the owner's, or a busy owner would show. With
  `underlay-delivery` it can wait for [a lock everyone shares](061-message-delivery-and-consent.md#locks),
  and then does so for both.

If two rows fit, the lower one applies.

| The person has | Proof |
| --- | --- |
| Only emailed codes or Google | A code to the old address, then one to the new |
| A password or passkey | Either, or a code to the old address |
| A second factor | A passkey, authenticator or recovery code. A code to the old address only where the policy accepts email in its place |
| No access to the old mailbox | Another method from the row that fits |
| No working method | None. Support checks identity and changes the address |

Action proofs live 5 minutes, work once, and are tied to account,
[purpose](#flow-one-time-codes), target and the session that earned them. An action
with two steps claims its proof at the first, and its challenge carries on from there.
Only a `password_reset` proof may have no session. For any other purpose a missing
session is refused, whoever wrote the row.

| Refusal | When |
| --- | --- |
| `auth.recent_sign_in_required` | Sign-in is not fresh and no proof was sent |
| `auth.sensitive_action.proof_invalid` | A proof was sent, or is required, and is missing, old, used, out of date, or for another account, purpose, target or session |
| `auth.email_not_verified` | Adding a method, or changing the address, before the address is verified |
| `auth.mfa_required`, `auth.mfa_enrolment_closed` | A second factor must be proved first; the set-up window is closed |
| `auth.sign_in_method.last_method` | Removing the last way in |
| `auth.last_mfa_factor` | Removing the last second factor the policy needs |
| `auth.oauth_not_connected` | No Google link to remove |
| `auth.email_change.not_allowed` | The policy says no |
| `auth.email_change.same_address` | At start: it is the current address |
| `auth.email_change.address_unavailable` | At confirm, after a correct code: it was taken meanwhile |
| The [one-time code](#flow-one-time-codes) refusals | Address change: code is wrong, missing, old or used up, or over the send limit |

Removing a passkey or authenticator that is not there succeeds, changes nothing
and leaves the proof usable. Someone else's passkey gets the same reply.

A missing `If-Match` is `resource.precondition_required`, 428. For the header that was sent, the
handler passes the account's `updated_at`, which is compared with the account locked. A
stale one is `resource.precondition_failed`, 412, and leaves the proof usable.
Every write Underlay makes to `auth.users` moves `updated_at`, except counting wrong
passwords and clearing that count. Otherwise a stranger who guesses at a password could
keep making the owner's own change fail.

| Attack | Stopped by |
| --- | --- |
| Stolen session adds, removes or changes a method | Fresh sign-in or a proof the session alone cannot give; notice by email |
| Reusing a proof, or one from another session | One conditional claim tied to account, purpose, target and session |
| Spending a proof for one action on another | Each action has its own purpose |
| Guessing a code or password through `prove` | The same hourly caps as [authenticator](#flow-two-factor) and [password](#flow-passwords) guesses elsewhere |
| Two removals at once leaving no way in | Account lock; the check runs under it |
| Removing another person's passkey | Looked up by account and passkey together |
| Moving the account to a stranger's address | A proof from a method already on the account, a code to the new address, and a notice to the old one |
| Mailbox thief changing methods on an account with a second factor | An emailed code does not count there unless the policy says so |
| Finding accounts through address change | A taken address gets the same reply as a free one, after the same work, and its owner gets a notice; hourly send limit |
| Two people claiming one address | Unique address index; the loser is refused and nothing changes |
| Changing the address with a code sent to an older choice | The code works only for the address it was sent to |

### Flow: session limits and ending sessions

States: `live` → `expired` or `ended` (with a reason). Neither comes back.

- A session is **live** only if all of these hold: `is_active` is true and `status`
  is `active`, its refresh token has not expired, its latest end has not passed, and
  it is inside its idle time. One shared SQL condition says this. Access-token
  checks, `require_second_factor`, raising, refresh, the limit, the session list and
  counts all use it.
- Latest end is `absolute_expires_at`, or `created_at` plus the setting when
  null. Idle time runs from `last_used_at`; null means no idle limit.
- The policy gives a limit per account. Over it, the oldest live session is
  signed out with reason `session_cap_exceeded`. The new one never is. A session
  that is no longer live takes no place and never pushes out a live one.
- Refresh rotates one row and is never a new session. Rotation and replay rules
  are in [JWT and session contract](#jwt-and-session-contract).
- Shared devices set their own latest end and idle time. `last_used_at` moves
  only when the tokens rotate, at a refresh or a raise, so idle time is accurate to one access-token life (15 minutes
  by default). An idle setting must be at least twice that life, or a session in
  use would look idle.
- An access token never outlives the session's latest end.
- Changing roles ends the account's sessions. The product calls `roles_changed`
  in the same transaction. Refresh and the area check read roles without the account
  lock, and this is what keeps that safe. A role may be limited to one part of the product, such
  as one club. Underlay sees only role names: the product adds the limits to its
  replies and enforces them. Changing a limit is a role change too.
- Suspending or deleting an account ends its sessions in the same transaction.
- Clean-up marks sessions that are over as ended in both columns. Nothing here depends
  on it. It keeps code that reads only the columns right.

#### When an account was last used

`auth.users.last_active_at` is set in the transaction that starts a session, or refreshes
or raises one. It moves at most once an hour. Nothing that ends, revokes or cleans up a
session clears it, so it outlives them. Only
[forgetting the account](#forgetting-and-exporting-an-account) does.
`Accounts::last_active_at` reads it.

A refresh holds its session's lock, so it never waits for the account. If another flow
has the account, the next refresh notes it.

| Refusal | When |
| --- | --- |
| `auth.session_expired` | Refresh past the refresh life, latest end or idle time |
| `auth.session_revoked` | The session was ended, by anyone or by the limit |
| `auth.token_invalid`, `auth.token_fingerprint_mismatch` | Bad, reused or mismatched token |
| `auth.account_suspended`, `auth.account_deleted` | Refresh on such an account |
| `auth.missing_refresh_token` | Refresh with no token in the cookie or body |
| `auth.session_not_found` | Ending a session that is not there or not yours |

Going over the limit is not a refusal. The new sign-in succeeds.

| Attack | Stopped by |
| --- | --- |
| Many sign-ins at once to pass the limit | Account row lock |
| Promotion during sign-in | Roles and policy are read under the lock |
| Keeping a stolen refresh token alive | Reuse ends the session; fixed latest end time |
| Picking up a shared tablet left signed in | Idle time, latest end, cookie gone when the browser closes |
| Pushing someone out with repeated sign-ins | Each needs full proof |
| Ending another person's session | Looked up by account and session together; same reply as not found |

### Flow: lockout

States: `open` → `counting` → `locked` → `open`. A correct password, a reset or a
support unlock clears the count. When the wait ends the count stays, so the next
wrong password locks again until one of those clears it.

Five wrong passwords lock password sign-in for 15 minutes. Both are settings.
Lockout covers password sign-in only.

| Refusal | When |
| --- | --- |
| `auth.wrong_credentials` (400) | Wrong password, locked or not, including the one that locks |
| `auth.rate_limited` (429) | Correct password while locked. The `Retry-After` header gives the seconds left |

Status is checked before lockout. Neither shows until the password is right, and an
account whose policy does not allow a password always gets `auth.wrong_credentials`.

There is no separate "locked" code. Rust keeps `AccountLocked`, which already
maps to `auth.rate_limited`.

Every attempt is recorded. These raise an alert, stored after the reply in
`auth.security_alert_event`. The same one is not repeated for 30 minutes:

| `alert_type` | When | `scope_key` |
| --- | --- | --- |
| `login_failures_from_ip` | 20 failures from one IP in 10 minutes | The IP, or IPv6 /64 |
| `multi_account_failures_from_ip` | Failures at 5 accounts from one IP in 10 minutes | The same |
| `suspended_account_password` | A correct password on a suspended account | Account ID |
| `requests_without_ip` | A public request with no IP | Empty |

| Attack | Stopped by |
| --- | --- |
| Guessing one account's password | The lock, on top of the per-address limit |
| Parallel guesses to beat the count | The count is one atomic update. Guesses already being checked can finish, but the per-address limit bounds them |
| Using the lock to find accounts | A wrong password looks the same whether the account is locked, open or missing |
| Locking someone out on purpose | Passkeys, email entry and reset still work where the policy allows them. Staff should have a passkey for this reason |
| One password against many accounts | IP limit and alert on distinct accounts |
| Clearing the count by signing in elsewhere | Only a correct password, reset or support unlock clears it |

### Flow: staff sign-in

"Staff" is not an Underlay idea. The product returns a policy that says a second
factor is always required and email entry, Google and self-service address change
are off. People who also use ordinary pages can have `ForAreas` instead, and then
this flow does not apply.

States: `invited` (no credentials) → `password set by code` → `password proved` →
`second factor proved` → `signed in`. A passkey goes straight to `signed in`.

- Policy comes from stored roles, never from the request.
- An account with several roles gets [one combined policy](#one-policy-from-several-roles).
- Inviting staff is: the product creates the account with no credentials, opens the
  [set-up window](#flow-first-enrolment-from-an-emailed-code), then sends a reset code.
  First use verifies the address. A new code can be sent while the window is open.

| Refusal | When |
| --- | --- |
| `auth.email_entry.invalid` | Email entry. The code is not used up, though the guess counts |
| `auth.2fa_required` | Google, or a one-request password sign-in without a second factor |
| `auth.email_change.not_allowed` | Self-service address change |
| Those of passwords, two-factor and passkeys | Everything else |

| Attack | Stopped by |
| --- | --- |
| Using an ordinary way in for a staff account | The one session function checks the policy, whichever flow calls it |
| Finding out which addresses are staff | Email entry gives staff the same refusal as a wrong code. The second-factor step appears only after a correct password |
| Sending a flag to skip the second factor | Roles are read from storage |
| Promotion or demotion during sign-in or after | Roles are read under the lock; a role change ends sessions |
| A new role nobody wrote a policy for | The product returns nothing for it, and Underlay uses the strictest policy |
| Taking over an invitation | It is a reset code: one use, 10 minutes, to the invited mailbox. The second factor can only be set up while the window is open |
| Taking over a staff mailbox | Once a second factor is enrolled, an [emailed code](#emailed-code-as-a-second-factor) does not stand in for it, and proving the address does not remove it |

### Stored Shapes

These are the hardest to change after launch, so they are fixed first.

**Names.** `auth.users` stays, and the rest are singular: `auth.credential`,
`auth.totp_credential`, `auth.removed_credential`, `auth.session`, `auth.state`,
`auth.email_code`, `auth.verification_session`, `auth.login_attempt` and
`auth.security_alert_event`, plus `auth.rate_limit_counters`. The canonical
migration uses plural names today and renames. There are no table-name settings, so
the SQL can be fixed and tested once.

**Growing safely:**

- New columns are nullable or have a default, so the previous build keeps
  working.
- Lists that will grow, such as purposes and session proofs, are checked in Rust,
  not by a database `CHECK`.
- Product facts go in product tables keyed by account ID. A product column on
  `auth.users` is allowed if it has a default. Underlay never reads or writes it.
- Underlay ships numbered migrations. Products copy them into their own
  migration folder. At start-up a schema check lists anything missing and stops.
- The lists below are complete. A product may keep extra indexes that are not unique,
  and its own length checks.

**Moving to these shapes.** Step 1 does all of this in one migration:

- Rename `credentials`, `sessions`, `auth_state`, `verification_sessions`,
  `login_attempts` and `security_alert_events` where they exist. Create what is
  missing.
- Add the missing columns and indexes below, and loosen what the tables say is
  nullable.
- Replace every existing uniqueness rule on the address with the one below, including
  a plain `UNIQUE` on `email`. First count addresses that would clash, have outer
  spaces, or hold capitals outside `A`–`Z`. SQL that names the old rule in
  `ON CONFLICT` changes first.
- Stop if a Google link or passkey has no ID or shares one, or an account has two
  passwords, authenticators or Google links.
- Delete authenticators that were never finished. Give a finished one with no
  `auth.totp_credential` row an empty one, so it stays on, without recovery codes.
- Where a session's `is_active` and `status` disagree, end it.
- Copy a product's own second-factor columns on the session into `auth_methods`. The
  canonical migration reads `mfa_method` and `mfa_verified_at`; a product with other
  names edits its copy. Drop them once nothing reads them.
- `email_verified_at` starts empty, so the next emailed sign-in counts as a
  [first proof](#unproved-addresses) and clears older passwords and some passkeys.
  Fill it only from evidence that a code was used at that address.
- Report how many accounts have no verified address, and how many of those have a
  passkey as their only second factor. They keep it, and must sign in with it.
- Turn `VARCHAR` columns into `TEXT`, and drop rules that list the values of a growing
  column, tie `is_active` to `status`, or point `session_id` at a session. Migration
  `0008` then adds the one rule that ties them.

A product's own values in the `status` and `type` lists stay allowed, because an unknown
one cannot sign in. A list that lacks one of Underlay's values is widened. Where there is
no list, Underlay's is added, and a row that does not fit stops the migration. A product
that writes values of its own without a list adds one first.

A previous build that writes a login attempt's IP as text, or reads its time from
`created_at`, changes that first, like the `ON CONFLICT` above.

A rename is the one other change here that the previous build cannot run on. A product
with no live users goes back by resetting its data. One with live users agrees
another way back before it starts.

In the tables below, "now" means a default of `now()`. Every `user_id` is a foreign
key to `auth.users (id)` with `ON DELETE CASCADE`. A `session_id` has no foreign key:
the flow checks that the session is live, and deleting an old session then never locks
these rows.

#### Accounts: `auth.users`

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | None | Primary key |
| `email` | `TEXT` | No | None | Trimmed, and only `A`–`Z` folded |
| `status` | `TEXT` | No | `active` | `CHECK`: `active`, `suspended`, `deleted` |
| `suspension_reason` | `TEXT` | Yes | None | Product text |
| `email_verified_at` | `TIMESTAMPTZ` | Yes | None | When the current address was [proved](#unproved-addresses) |
| `provider_verified_email` | `TEXT` | Yes | None | Address on the linked Google account, folded, then encrypted. Shown to the person, never used to find an account. Plain text from an older build is not shown, and the next sign-in with Google replaces it |
| `failed_login_count` | `INTEGER` | No | `0` | |
| `lockout_until` | `TIMESTAMPTZ` | Yes | None | |
| `factor_setup_until` | `TIMESTAMPTZ` | Yes | None | New. The [set-up window](#flow-first-enrolment-from-an-emailed-code) is open until then. Null means never opened. Closing it, or a two-factor reset, sets the time to now |
| `security_version` | `INTEGER` | No | `0` | New. See [When a proof stops counting](#when-a-proof-stops-counting) |
| `last_active_at` | `TIMESTAMPTZ` | Yes | None | Migration `0007`. [When the account was last used](#when-an-account-was-last-used), to the hour. Null means not since that migration |
| `created_at`, `updated_at` | `TIMESTAMPTZ` | No | now | |

Unique index: `lower(email COLLATE "C")`. It is the only uniqueness rule on the
address.

That is the whole Underlay-owned set. `role` and `display_name` are not in it.

**Role.** Underlay's first migration gave `auth.users` a `role` column with a
default and a list of role names from one product. Step 1 drops that default, that
list and the `NOT NULL`. After it, no role name is left in the canonical schema or
in any query a flow or clean-up job runs. Underlay does not drop the column, because
that could lose a product's data, and the schema check does not ask for it.

- A product that keeps its role there owns the column, default and list. Its
  version of the step 1 migration leaves them as they are.
- A product with several roles per person, or limited roles, uses its own table.
  It may have dropped the column.

**Display name.** Its shared home is still `account.user_profile`, as
[the account schema](../architecture/055-account-database-schema.md) says. It is
not a canonical `auth.users` column, and Underlay does not add it. A product may
have one there, null or not, as its own column. If it is required, step 1 gives it
a default of `''` and the creation step fills it in the same transaction. Replies
carry a name only if the product adds it.

Grows by: a second address, phone or staff number gets its own
`auth.identifier` table, with `users.email` staying the main address. An employer
or centre is a product membership table: one person, one account, many
memberships. Accounts without an email address are not supported; adding them
means making `email` nullable, which is a breaking release.

#### Credentials: `auth.credential`, `auth.totp_credential`

`auth.credential`:

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | None | Primary key |
| `user_id` | `UUID` | No | None | |
| `type` | `TEXT` | No | None | `CHECK`: `password`, `totp`, `passkey`, `oauth_google` |
| `secret_encrypted` | `TEXT` | No | None | Password hash, or a value in the `enc:v1:` format |
| `metadata` | `JSONB` | No | None | |
| `verified` | `BOOLEAN` | No | `true` | False means not finished, which every flow reads as not there |
| `display_name` | `TEXT` | Yes | None | The person's label for a passkey |
| `created_at`, `updated_at` | `TIMESTAMPTZ` | No | now | |
| `last_used_at` | `TIMESTAMPTZ` | Yes | None | |

- Two new `CHECK`s: a `passkey` row has a non-empty `metadata->>'credential_id'`, and
  an `oauth_google` row a non-empty `metadata->>'google_user_id'`. Migration `0003`,
  which settles those names, comes first.
- Unique indexes: `user_id` for each of `password`, `totp` and `oauth_google`;
  `metadata->>'credential_id'` for passkeys; `metadata->>'google_user_id'` for Google
  links, new. So an account has at most one password, authenticator and Google link,
  and any number of passkeys.
- Indexes: `user_id`; `type`; and, from migration `0005`, the cost of each password
  hash, strongest first.

`auth.totp_credential`:

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `credential_id` | `UUID` | No | None | Primary key. Foreign key to `auth.credential (id)`, `ON DELETE CASCADE` |
| `last_counter` | `BIGINT` | No | `0` | Last time step used |
| `backup_code_hashes` | `JSONB` | No | None | Recovery codes left, as SHA-256 |

Turning an authenticator on writes both rows in one transaction.

Grows by: a new `type` value and, if needed, a side table like
`totp_credential`. The `enc:` version allows a new key or cipher without a new
column. The password hash carries its own settings, so it can be strengthened at
the next sign-in.

#### Removed methods: `auth.removed_credential`

Built with step 2 of [contract 063](063-privacy-requests-retention-and-audit.md).
It keeps a removed method as evidence for long enough to place a legal hold, and for as
long as one lasts.

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | `gen_random_uuid()` | Primary key. A changed password moves more than once under one `credential_id` |
| `credential_id` | `UUID` | No | None | The `auth.credential` ID it had. No foreign key |
| `user_id` | `UUID` | No | None | |
| `type`, `secret_encrypted`, `metadata`, `verified`, `display_name` | As in `auth.credential` | | None | Copied as they were |
| `added_at` | `TIMESTAMPTZ` | No | None | The old `created_at` |
| `last_used_at` | `TIMESTAMPTZ` | Yes | None | |
| `last_counter`, `backup_code_hashes` | `BIGINT`, `JSONB` | Yes | None | From `auth.totp_credential` |
| `removed_at` | `TIMESTAMPTZ` | No | now | |
| `reason` | `TEXT` | No | None | `CHECK`: `removed`, `replaced`, `reset`, `closed` |

- `CHECK`: `last_counter` and `backup_code_hashes` are both null or both set, and set only
  for `totp`.
- Indexes, not unique: `user_id`; `credential_id`; `removed_at`. With no unique index, the
  same passkey or Google account can be added to another account at once.
- **Every flow that removes a method, or replaces its secret, moves the old one here** in
  the same transaction, with the account and credential locked. That covers removing,
  the first proof of an address, changing a password, new recovery codes, a two-factor reset and closing the account.
  All of these are built except new recovery codes. For those, a product's own code calls `move_to_removed`.
  Strengthening the hash of the same password is not a change. A product with its own
  column on `auth.credential` adds it here too, and it is copied.
- **No sign-in, proof or recovery reads this table.** So a stolen passkey stops working
  the moment it is removed, whether or not a hold is live.
- The clean-up deletes a row a day after `removed_at`, unless a hold covers it. It counts
  no live method as due or undated.

#### Challenges

`auth.email_code`, new. It holds every emailed code and replaces older email-code
tables:

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | `gen_random_uuid()` | Primary key. Also the attempt ID, so it is random, never time-ordered |
| `user_id` | `UUID` | Yes | None | Null for `entry`, `google_confirm` and `contact_confirm`, always. Set for every other purpose |
| `email` | `TEXT` | No | None | Where the code went, folded |
| `purpose` | `TEXT` | No | None | [The list](#flow-one-time-codes) |
| `target_id` | `TEXT` | Yes | None | What the action is on, copied to the action proof |
| `code_hash` | `TEXT` | No | None | Argon2 |
| `security_version` | `INTEGER` | Yes | None | The account's when sent. Null when `user_id` is |
| `attempts` | `INTEGER` | No | `0` | |
| `max_attempts` | `INTEGER` | No | `5` | |
| `expires_at` | `TIMESTAMPTZ` | No | None | |
| `used_at` | `TIMESTAMPTZ` | Yes | None | Used, replaced or put out of date |
| `created_at` | `TIMESTAMPTZ` | No | now | |

- `CHECK`: `user_id` and `security_version` are both null or both set.
- Unique index: `(user_id, purpose)` where `user_id` is not null, `used_at` is null and
  `purpose` is not `password_reset`.
- Indexes, not unique: `(purpose, lower(email COLLATE "C"))` where `user_id` and
  `used_at` are null, which finds, counts and closes `entry`, `google_confirm` and
  `contact_confirm` codes;
  `user_id` where it is not null;
  `expires_at`.

`auth.state` holds sign-in, passkey, authenticator set-up, Google and address-change
steps in progress. It is deleted when claimed:

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | None | Primary key |
| `user_id` | `UUID` | Yes | None | Set whenever the account is known |
| `session_id` | `UUID` | Yes | None | New. The session that started it, if one did |
| `security_version` | `INTEGER` | Yes | None | New. Set with `user_id` |
| `state_type` | `TEXT` | No | None | |
| `state` | `JSONB` | No | None | |
| `created_at` | `TIMESTAMPTZ` | No | now | |
| `expires_at` | `TIMESTAMPTZ` | No | None | |

Indexes: `user_id`; `expires_at`; `state_type`.

`auth.verification_session` holds action proofs:

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | `gen_random_uuid()` | Primary key |
| `user_id` | `UUID` | No | None | |
| `session_id` | `UUID` | Yes | None | New. The session that earned it. Null only for `password_reset` |
| `purpose` | `TEXT` | No | None | |
| `target_id` | `TEXT` | Yes | None | New |
| `method` | `TEXT` | No | None | Now also `password` |
| `verified_email` | `TEXT` | Yes | None | The address, if an emailed code earned it |
| `security_version` | `INTEGER` | Yes | None | New. The account's when earned |
| `created_at` | `TIMESTAMPTZ` | No | now | |
| `expires_at` | `TIMESTAMPTZ` | No | None | |
| `used_at` | `TIMESTAMPTZ` | Yes | None | Used, or put out of date |

- Indexes: `(user_id, purpose, expires_at)` where `used_at` is null; `user_id`;
  `expires_at`.
- Step 1 drops every `CHECK` that lists purposes or methods, or ties `verified_email`
  to one purpose.

The new columns are nullable only so the previous build can still write. Shared flows
refuse a row about a known account that has no version.

`auth.rate_limit_counters` holds all send and guess limits, and replaces older hourly
tables. Addresses in keys are keyed hashes:

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `key` | `TEXT` | No | None | Primary key |
| `window_started_at` | `TIMESTAMPTZ` | No | now | |
| `count` | `BIGINT` | No | `0` | |

Grows by: a new purpose needs no migration. A text-message code would add a
`channel` column with default `email`. Codes, challenges and proofs expire within 15
minutes, so a later redesign loses only those in flight.

#### Sessions: `auth.session`

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | None | Primary key |
| `user_id` | `UUID` | No | None | |
| `roles` | `JSONB` | No | None | Copied from the account at sign-in and refresh |
| `is_active` | `BOOLEAN` | No | None | |
| `status` | `TEXT` | No | `active` | `CHECK`: `active`, `revoked`, `expired` |
| `revocation_reason` | `TEXT` | Yes | None | |
| `revoked_at` | `TIMESTAMPTZ` | Yes | None | |
| `access_token_fingerprint`, `refresh_token_fingerprint` | `TEXT` | No | None | |
| `refresh_token_id` | `UUID` | No | None | |
| `refresh_token_version` | `INTEGER` | No | None | |
| `access_token_expires_at`, `refresh_token_expires_at` | `TIMESTAMPTZ` | No | None | |
| `ip_address`, `user_agent` | `TEXT` | Yes | None | |
| `auth_methods` | `JSONB` | No | `[]` | New. Proofs used, as `{method, at}`: at sign-in, then each raise. A method is `password`, `email_totp`, `totp`, `recovery_code`, `passkey` or `oauth_google`. Empty means an older session, which is basic |
| `authenticated_at` | `TIMESTAMPTZ` | Yes | None | New. Last full sign-in or raise. Null falls back to `created_at`. 1970 once the session was made basic |
| `absolute_expires_at` | `TIMESTAMPTZ` | Yes | None | New. Latest end. Null falls back to the setting |
| `idle_timeout_secs` | `INTEGER` | Yes | None | New. Null means no idle limit. Counted from `last_used_at` |
| `device_kind` | `TEXT` | No | `personal` | New. `personal` or `shared` |
| `created_at`, `updated_at`, `last_used_at` | `TIMESTAMPTZ` | No | now | |

Indexes: `user_id`; `(user_id, is_active)`; `refresh_token_id`;
`refresh_token_expires_at`.

`CHECK (is_active = (status = 'active'))`, from migration `0008`, so the two columns always
agree. It first ends, in both columns, any session where they do not. A write that sets
only one of them is refused and the session stays live, so a product changes its own such
writes before it applies `0008`. Shared code sets both.

Grows by: further nullable columns. Employer or centre choice inside a session is
product state keyed by session ID.

#### Records

`auth.login_attempt`:

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | `gen_random_uuid()` | Primary key |
| `user_id` | `UUID` | Yes | None | Null when no account has the address |
| `ip_address` | `INET` | Yes | None | |
| `attempted_at` | `TIMESTAMPTZ` | No | now | |
| `success` | `BOOLEAN` | No | `false` | |
| `failure_reason` | `TEXT` | Yes | None | |

Indexes: `(user_id, attempted_at DESC)`; `(ip_address, attempted_at DESC)` where the IP
is not null; `attempted_at`. Where the time is in `created_at`, step 1 renames it, and
an IP held as text is converted, or cleared if it cannot be read. Any other column is the product's, and must be
nullable or have a default.

`auth.security_alert_event`:

| Column | Type | Null | Default | Notes |
| --- | --- | --- | --- | --- |
| `id` | `UUID` | No | `gen_random_uuid()` | Primary key |
| `created_at` | `TIMESTAMPTZ` | No | now | |
| `alert_type` | `TEXT` | No | None | |
| `scope_key` | `TEXT` | No | `''` | What the alert is about: an IP, an account ID or empty. Filled from the IP on old rows |
| `ip_address` | `INET` | Yes | None | |
| `window_started_at`, `window_ended_at` | `TIMESTAMPTZ` | No | None | |
| `failed_attempts`, `distinct_user_count`, `lockout_count` | `BIGINT` | No | `0` | |
| `details` | `JSONB` | No | `{}` | |

Indexes: `created_at DESC`; `(alert_type, ip_address, created_at DESC)`;
`(alert_type, scope_key, created_at DESC)`.

A product's own evidence, link and claim tables stay its own, even inside the `auth`
schema. It writes them from its product steps.

How long rows are kept is a product setting. Underlay supplies the batched
clean-up and removes expired challenges on its own. A product with a privacy
register adds `auth.email_code` to it in step 1 and removes the replaced tables in
step 11.

#### Forgetting and exporting an account

[Contract 063](063-privacy-requests-retention-and-audit.md) decides when. These three
calls do the work for the tables above, in its transaction. They came with its step 4, not
with the build steps below, and are functions beside `Accounts`, so they need no product type. [Its export](063-privacy-requests-retention-and-audit.md#export)
needs no call here: it reads the columns that its register marks, and they are the ones in the
last column below.

| Call | Does |
| --- | --- |
| `close_account` | Locks the account, sets `deleted` and calls `security_changed`. Every session ends, every open code closes, and every method moves to `removed_credential`. Nothing is lost |
| `forget_account` | Takes the class to clear: `records`, `methods`, `challenges` or `account`. Deletes and blanks its rows as below, and returns row counts. Refuses an account that is not closed. No class waits for another. A repeat finds nothing and succeeds |
| `remove_shell` | Deletes the shell, by itself in a transaction. Locks it `FOR UPDATE`, so no row can start pointing at it, then looks in every table with a foreign key to it. Refuses if any has a row |

| Table | Class | When forgotten | In an export |
| --- | --- | --- | --- |
| `users` | `account` | Kept as a shell: `id`, `status`, `security_version` and dates. `email` becomes `deleted-<id>@deleted.invalid`, which frees the address. Every other column [listed above](#accounts-authusers) is cleared | Address, dates, status |
| `credential`, `totp_credential`, `removed_credential` | `methods` | Deleted | Kinds, names and dates |
| `session` | `records` | Deleted | Dates, IP, browser |
| `state`, `verification_session` | `challenges` | Deleted | Left out: gone in minutes |
| `email_code` | `challenges` | Rows for the account deleted. Rows with only an address may be someone else's, and go by time | Left out: gone in minutes |
| `login_attempt` | `records` | Rows for the account deleted. Rows for an unknown address have only an IP, and go by time | Dates, IP, result |
| `security_alert_event` | `records` | Rows about the account deleted. Rows about an IP go by time | Dates and kind |
| `rate_limit_counters` | None | Left. A keyed hash that ends with its window | Left out |

- **Why a shell.** Records the law makes a product keep still point at the account, and
  deleting the row would cascade through every table that references it. A late job also
  finds `deleted` instead of nothing.
- A shell cannot sign in or be reactivated. It goes once nothing points at it, so the
  cascades on `user_id` never delete anything.
- A product's own columns on these tables are the product's to register. See
  [Columns on another part's table](063-privacy-requests-retention-and-audit.md#columns-on-another-parts-table).
- **One class at a time,** so a legal hold on `records`, `methods` or `account` stops only
  those rows, and the other two are still cleared. Held methods cannot be used: the account
  is closed, and they are in `removed_credential`. `challenges` cannot be held, because
  using one deletes it.
- `account` runs last, after everything else that is not held, and frees the address.
  Someone who signs up again gets a new account.

### The Seam

| Underlay | Product |
| --- | --- |
| Flows, refusals, limits, tables, clean-up | Which methods and limits apply to which role |
| Tokens, cookies, request and reply types | Route paths, which routes exist, CORS |
| What a message is for, and its code | Wording, templates, sender |
| Asking "may this account be created?" | Age, terms, invitations, allowed domains |
| Telling the product an account or session started | Profiles, claiming old accounts, seats, funnel counts |
| Support functions | Who may use them, reasons, audit rows |
| Whether a session is raised, and until when | Which areas need it, and the guard on each |
| Role names | What a role is limited to |
| Browser session, passkey calls, flow state | Pages, layout, words, where to go next |

#### Rust

It lives in `underlay_auth::accounts`, behind an `accounts` feature. It uses the
existing `session`, `password`, `totp`, `webauthn`, `oauth` and `ratelimit`
modules, and Postgres directly. Names may be tidied while building; the split
may not. Step 1 has the plain types, `check_schema` and `security_changed`. Step 2 has
`AccountProduct`, `Accounts` and its session methods. Step 3 has `AccountMailer` and the
code and action-proof methods. Step 4 has email entry, `verify_email`, `address_proved`,
`may_add_method` and the address helpers, and is the first to call `may_create` and `created`.
Step 5 has password sign-in, its second step, the set-up window and `security_alert`.

```rust
/// What the product supplies. `conn` is the flow's open transaction.
#[async_trait]
pub trait AccountProduct: Send + Sync + 'static {
    /// The product's sign-up answers: age, terms, invitation code.
    type SignUp: DeserializeOwned + Send + Sync;

    /// Current roles. Called with the account row locked, except by refresh
    /// and the area check. If accounts can have no role, return a named base
    /// role instead of an empty list.
    async fn roles(&self, conn: &mut PgConnection, account: Uuid)
        -> AuthResult<Vec<String>>;

    /// Rules for one role, or `None` if the product does not know it. Pure.
    /// Underlay combines the answers.
    fn policy_for(&self, role: &str) -> Option<SignInPolicy>;

    /// The address is already proved. Refuse with the product's own code. Writes nothing.
    async fn may_create(&self, conn: &mut PgConnection, who: &ProvedIdentity,
        answers: Option<&Self::SignUp>) -> Result<(), ProductRefusal>;

    /// Fill product columns, roles, profile and events. An error undoes the account.
    async fn created(&self, conn: &mut PgConnection, account: Uuid,
        who: &ProvedIdentity, answers: Option<&Self::SignUp>) -> AuthResult<()>;

    /// Every new session. For evidence and funnel rows. Default: nothing.
    async fn signed_in(&self, conn: &mut PgConnection, event: &SignedInEvent)
        -> AuthResult<()> { Ok(()) }

    /// Method added or removed, password or address changed, session raised, or
    /// sessions ended by their owner. For audit rows. Default: nothing.
    async fn changed(&self, conn: &mut PgConnection, event: &AccountEvent)
        -> AuthResult<()> { Ok(()) }

    /// A security alert was stored. For audit rows. Runs after the reply.
    /// Default: nothing.
    async fn security_alert(&self, conn: &mut PgConnection, alert: &SecurityAlert)
        -> AuthResult<()> { Ok(()) }
}

/// Who is asking. Every event a request causes carries it.
pub struct Caller {
    pub request_id: String,
    pub ip: Option<IpAddr>,          // already resolved; None is limited strictly
    pub user_agent: Option<String>,
    pub origin: Option<String>,      // needed for passkeys
    pub device: DeviceKind,          // Personal | Shared
}

pub struct ProvedIdentity {
    pub email: String,
    pub method: Method,
    pub display_name: Option<String>, // from Google; a suggestion, not proved
}

pub struct SignedInEvent {
    pub caller: Caller,
    pub account: Uuid,
    pub session: Uuid,
    pub methods: Vec<Method>,
    pub auth_outcome: AuthOutcome,   // Signup | Signin
    pub email_code: Option<Uuid>,    // the emailed code used, if any
}

pub struct AccountEvent {
    pub caller: Caller,
    pub account: Uuid,
    pub change: AccountChange,
}

pub enum AccountChange {
    MethodAdded(Method),
    MethodRemoved(Method),
    PasswordChanged,
    EmailChanged { old: String, new: String },
    Raised { session: Uuid, method: Method },
    SessionsEnded { sessions: Vec<Uuid>, reason: String },
}

/// Takes the messages of the account flows.
#[async_trait]
pub trait AccountMailer: Send + Sync + 'static {
    /// Send a code from memory. Called after commit.
    async fn send_code(&self, code: AccountCode) -> Result<(), MailError>;
    /// Save a notice in the transaction of the change it reports. An error undoes the change.
    async fn save_notice(&self, conn: &mut PgConnection, notice: &AccountNotice) -> AuthResult<()>;
}

pub struct AccountNotice {
    pub account: Uuid,    // whose mail it is
    pub address: String,  // where it goes, even if the account has moved since
    pub content: NoticeContent,
}

/// No text, because a provider's error can quote the message, and so the code.
pub enum MailError {
    NotSent,  // it was not sent, and will not be
    Unknown,  // nobody can say; it may arrive
}

pub struct SignInPolicy {
    pub password: bool,
    pub passkey: bool,
    pub email_entry: bool,
    pub google: bool,
    pub second_factor: SecondFactor,        // WhenEnrolled | Always | ForAreas
    pub factor_setup: FactorSetup,          // WhileOpen (has areas) | AnyTime
    pub email_as_second_factor: EmailFactor, // Never | WhenNoneEnrolled | Always
    pub change_own_email: bool,
    pub session_limit: Option<NonZeroU32>,
}

pub enum SignIn {
    Done(SignedIn),
    NeedsSecondFactor(PendingLogin), // challenge ID and the choices
    NeedsFactorSetup(PendingSetup),  // set-up challenge ID: no session until one is added
    NeedsEmailCode(PendingCode),     // Google only: attempt ID
}

pub struct SignedIn {
    pub account: Uuid,
    pub session: Uuid,
    pub tokens: Tokens,
    pub access_token_expires_at: DateTime<Utc>,
    pub refresh_token_expires_at: DateTime<Utc>,
    pub roles: Vec<String>,
    pub device: DeviceKind,
    pub second_factor: SecondFactorState, // enrolled, proved at, raised until
    pub methods: Vec<Method>,        // every proof this sign-in used
    pub auth_outcome: AuthOutcome,   // Signup | Signin
    pub email_code: Option<Uuid>,    // the emailed code used, if any
    pub first_proof: Option<FirstProof>, // methods removed, factors kept
}

pub enum FlowError {
    Refused(Refusal),         // fixed list: code, reason, HTTP status, retry time
    Product(ProductRefusal),  // the product's code, status and message
    NotSent,                  // the message could not be sent
    Unavailable(AuthError),   // storage or provider failure
}
```

`Accounts<P>` is built once from pool, keys, settings and product. `with_mailer` adds the
mailer and the secret that hides addresses in the limit keys; without it, every code
method is `Unavailable`. `with_authenticator` adds the key and settings that authenticators
use; without it, whatever must set one up or check one is `Unavailable`.
`with_passkeys` adds the RP ID and the sites, and passkeys need `with_mailer` too, whose
secret makes the decoys. `with_google` adds the client and the key for the Google address, and needs `with_mailer` as well. `encrypt_authenticator_secrets` runs at start-up: it encrypts what is stored in plain text,
and fails if the key does not open the rest. Each flow method takes a `Caller`:

- `email_entry_start`, `email_entry_finish`; `verify_email_start`,
  `verify_email_finish`
- `password_sign_in`, `second_factor`, `second_factor_by_email`
- `passkey_start`, `passkey_finish`, `google_start`, `google_finish`,
  `google_confirm`
- `raise_by_authenticator`; `raise_by_email_start`, `raise_by_email_finish`;
  `raise_by_passkey_start`, `raise_by_passkey_finish`; and `require_second_factor` for guards
- `refresh`, `sign_out`, `sign_out_everywhere`, `sessions`, `end_session`
- `request_code`, `request_new_address_code`, `resend_login_code`, `send_reset_code`,
  `check_code`, `contact_confirm_start`, `contact_confirm_check`
- `prove` (gives an action proof), in parts: `prove_by_code`, `prove_by_authenticator`,
  `prove_by_passkey_start`, `prove_by_passkey_finish`, `prove_by_password`
- `set_password`, `change_password`; `reset_start`, `reset_verify`, `reset_finish`.
  `with_breached_passwords` (feature `password-hibp`) adds the optional check
- `start_authenticator`, `finish_authenticator`; `start_authenticator_at_sign_in`,
  `finish_authenticator_at_sign_in`; `remove_authenticator`
- `add_passkey_start`, `add_passkey_finish`; `add_passkey_at_sign_in_start`,
  `add_passkey_at_sign_in_finish`; `rename_passkey`, `remove_passkey`
- `add_google_start`, `add_google_finish`, `remove_google`; `change_email_start`, `change_email_finish`
- `google_status`: linked or not, address and date; never tokens
- `in_tx` forms for the product's admin work: `roles_changed`, `open_factor_setup`,
  `change_email`, `unlock`, `reset_two_factor`, `end_sessions`, `address_proved`.
  `reset_two_factor` and `change_email` save their notice in that transaction. Creating and suspending an account stay the product's own code, with
  `address_is_free` and `security_changed`
- `open_factor_setup_for_existing`, once at [adoption](#flow-first-enrolment-from-an-emailed-code)
- until a product adopts step 7, `add_factor_in_session` or `add_factor_at_sign_in`, then
  `second_factor_added`, around its own code that stores a passkey. `factor_setup_account` says whose set-up challenge it is

The `in_tx` forms return what they changed, so the product can audit it: whether
the account was locked, which factors were removed or found, how many passkeys, the
IDs of the sessions ended, and whether the set-up window is open.

Until a product adopts the step that replaces it, its own code starts and raises sessions like this:

1. Read `security_version` with the password hash, or from the challenge. Pass a null on
   as it is; it is refused.
2. `begin` opens the transaction. Call `lock_accounts`, then claim the code or challenge.
3. `start_session` or `raise_session` takes the transaction and the proofs checked. It
   commits, then returns the tokens. A refusal rolls back, claim included. A deadlock
   comes back as an error, and the caller starts again from 2.

An emailed code is claimed with `claim_code` in step 2 of that list, which returns the
proof to pass on. Code that changes a method calls `claim_proof` in its own transaction,
before the change and before `security_changed`, which closes every proof still open. All
of these lock the account, so they come before anything else of its that is locked.
`claim_contact` does the same for a consent record.

`SignInProofs` and `RaiseProof` can only hold what
[the table](#which-proofs-start-a-session) lists. State a passkey alone, even if the
person gave another proof too.

Exported for a product's own code, beside `address_proved` and
[`may_add_method`](#unproved-addresses): `security_changed`, `lock_accounts`,
`check_policies`, `fold_address`, and `address_is_free`. The last is only for staff who
create accounts: it says who has one, and reads every account when the answer is yes.

Rules:

- Product steps get the open connection for their own writes. They must not
  commit, call out over the network, or lock another account.
- Slow or outside work, such as claiming an old account, runs after commit and
  must be safe to repeat.
- `security_alert` runs in a savepoint. If it fails, that is logged, and neither
  the alert nor the sign-in reply changes.
- There is no call that refreshes a Google token. Nothing here uses one after
  sign-in. A product with such a route retires it once nothing calls it.
- `RateLimitBackend` and its backends stay public. Products use them outside
  sign-in.
- `SignInPolicy::default()` is the strict one: `Always`, `WhileOpen` and
  `email_as_second_factor` at `Never`. A policy needs a second factor if it says
  `Always`, or `ForAreas` with `WhileOpen`.
- `Refusal` is non-exhaustive and carries a code, so nothing sorts errors by
  message text.
- `AccountCode` hides the code when printed for debugging. A reset code sent by
  support carries its attempt ID. A public flow never returns `NotSent`; see
  [failed sends](#refusal-codes).

**Codes and notices.** A code stays in memory: an `AccountMailer` never stores, queues or
logs it, and a crash loses it. A notice is saved with the change it reports, and sent once
that has committed. (Decided 2026-12-24. Before that, a crash could lose one.) So:

- If the notice cannot be saved, the change does not happen. If the change is rolled back
  or tried again, only the notice of the one that committed is sent.
- `AccountCode` and `AccountNotice` are different types. Nothing that saves a notice can be
  given a code.
- Every flow saves its notice last, just before the commit. The mailer's locks then come
  after every row that a flow locks, as in [contract 061](061-message-delivery-and-consent.md#locks),
  and are held briefly.
- A notice keeps the address it was made for. An address change tells the old one.
- `NoticeContent` is not `non_exhaustive`, so an app that matches without a catch-all stops
  compiling when a kind is added, and does not drop it. Adding a kind is a change consumers
  see. The kinds are address verified, method added, method removed, recovery code used,
  password changed, address changed, address taken and second factor reset.

`underlay-delivery` has a mailer, `CodeMailer`, behind its `accounts` feature. It sends
[codes](061-message-delivery-and-consent.md#code-messages) from memory and queues
[notices](061-message-delivery-and-consent.md#account-notices) as service mail. An app
without that crate gives its own: `save_notice` adds a row to a table of its own, and its
own job sends it.

#### Web

The feature `accounts-http` adds Axum handlers with fixed request and reply
types. The product mounts the ones it wants at its own paths, or writes its own
handler around the same method. A product with live clients keeps its paths, field
names and error codes (see [Refusal codes](#refusal-codes)), so its web apps work
before and after each step.

What a browser gets:

- **Signed in:** `access_token`, `session_id`, expiry, `user` (`id`, `email`,
  `email_verified`), `roles`, `auth_outcome` (`signup` or `signin`),
  `second_factor` (`enrolled`, `proved_at`, `until`), what a first proof removed and
  kept, plus any fields the product adds. A raise and a refresh reply in the same
  shape, without `auth_outcome`. The refresh token goes only in an `HttpOnly`,
  `Secure` cookie.
- **Body mode:** a client that is not a browser asks for the refresh token in the
  body with `X-Auth-Token-Mode: body`. The request is refused with
  `auth.bad_request`, before any proof or token is used, if it carries the refresh
  cookie, `Origin` or `Sec-Fetch-Site`. Script in a page cannot leave those out, so it
  can never read a refresh token. A cookie session never changes to body mode.
- **Email entry or reset started:** `attempt_id`. Finish sends it back.
- **Second factor needed:** `login_state_id` and the choices. In email entry it is
  the refusal `auth.2fa_required`, and the page sends finish again with both codes.
- **Refused:** the usual error envelope with a stable code and, for limits, the
  wait in the `Retry-After` header.
- **Methods list:** kinds, labels and dates. Never secrets, hashes or credential
  IDs.

On a shared device the cookies have no `Max-Age`, so they go when the browser
closes. On others the refresh cookie lasts as long as its token. The product says which
requests come from a shared device.

How the handlers work:

- **One call each.** A handler reads a request, calls one method and writes the reply. A
  rule belongs in the method. The [upgrade guide](../../guides/190-upgrade-compatibility.md#unreleased-shared-web-handlers)
  lists each handler and its method.
- **Every reply is `no-store`,** refusals too.
- **CSRF.** Refresh and sign-out act on a cookie, so `x-csrf-token` must repeat the CSRF
  cookie. Without it they are `auth.csrf.invalid`, 403. Every other handler acts on an access
  token, or on a proof in a JSON body.
- **Refresh token.** Without body mode it is read only from the cookie. A refused refresh keeps
  the cookie, because another tab may have just renewed it. A sign-out clears the cookies
  even if the token is refused, but not if storage fails.
- **Google.** When cookies are secure the callback cookie is a `__Host-` cookie: its
  name is `__Host-{prefix}google_sign_in`, with `Secure`, `Path=/` and no `Domain`, so
  another subdomain cannot plant it. Only the API host sets and reads it. When cookies
  are not secure it keeps the plain `{prefix}google_sign_in` name on the refresh
  cookie's path. On a shared device it has no `Max-Age`. A page that sends its value
  in the body is ignored. In body mode the value goes in the body both ways.
- **Unreadable bodies** are `auth.validation_failed`, with nothing quoted, because the text
  could be a secret.
- **The product's part:** paths, CORS, the trusted proxy, which devices are shared, its own
  fields in the signed-in reply, and renames. Support functions and `contact_confirm` have no
  handlers: the product decides who may call the first, and finishes the second in its own
  transaction.
- **OpenAPI.** With the `openapi` feature the types have schemas. The product describes the
  routes, because it owns the paths.

In TypeScript, `client/accounts` has a typed call for each handler, and `runtime/accounts`
has the state of each flow for Svelte, with no page in it. Pages and wording stay in the
product. `LoginPage` and `ForgotPasswordFlow` are optional shells over the same state. The
[upgrade guide](../../guides/190-upgrade-compatibility.md#unreleased-shared-browser-code)
shows their use.

- **Tokens.** `client/session` is their only owner. The client takes the access token out of
  every reply before the page sees it, and drops a refresh token if one is sent.
- **One session.** A raise, a new second factor and a refresh renew the same session and
  take turns across tabs.
- **Refusals** have the shared code, also where a route renames it, and the seconds to wait.
- **A flow** has a step, busy, the last refusal and a resend timer. It does one thing at a
  time, so a double press sends one request. Leaving it aborts the request, forgets what was
  typed and returns to the first step. So does destroying the component that made it, which
  also clears a code and sign-up answers that `SignIn` held for a second factor, and keeps only
  the emailed-code note below. A late reply changes nothing else: no step, refusal, timer or
  new note, though it still removes the note its run started with as below.
- **Aborting** stops the page from waiting, not the server. A sign-in that had already
  succeeded there leaves its cookie, so a reload may find the person signed in. Requests that
  renew a session are never aborted, because the browser has to get the new cookie.
- **Google.** Before it leaves, a tab keeps whether it is signing in or linking, with a hash
  of Google's `state`, in `sessionStorage`. On return it finishes only what matches, once,
  and takes the code out of the address bar. The server's cookie is still the real check.
- **Emailed-code note.** When a flow that waits for an emailed code reaches that step, it
  saves one `sessionStorage` note under a key of its own: `SignIn` and `PasswordReset` at
  `code`, `VerifyEmail` and `Raise` at `code`, an `ActionProof` at `prove_code` and
  `ChangeEmail` at its own `code`. `SignIn` and `PasswordReset` save the method (`by`), the
  address if known and the `attempt_id`. The flows inside a session save the session ID
  instead. An `ActionProof` also saves its `purpose` and `target`, and `ChangeEmail` at `code`
  the new address and `challenge_id`, under the same key as `ActionProof`. Every note has when
  the code was sent. It never holds a code, password, token, proof ID, authenticator secret,
  recovery code or the product's sign-up answers. `proved` is never saved: the person proves
  again after a reload. A page discards or reloads, or the component that
  made the flow is destroyed, without calling `leave()`, so the note stays (the component
  teardown resets only the in-memory flow). `leave()`, the `done` step, the `linked` step, a
  refusal that ends the attempt, and `PasswordReset` moving to `password` after verification
  consumes the code or an `ActionProof` reaching `proved` remove it. A reply that arrives
  after the component was destroyed still removes the note its run started with when its
  step would have removed it or its refusal ends the attempt; it removes only that note, so
  a newer note saved in the tab for a new code or another action survives. An emailed code
  that asks for a second factor keeps its note, also when a torn-down reply reaches
  `second_factor`: after a reload `resume()` puts the fresh flow back at `code`, and typing
  the same code again works because the server does not use it up when the second factor is
  missing. A request aborted with an unknown result keeps its note.
- **Resuming.** Each of these flows has `resume()`. A fresh flow calls it on mount: it sends
  no request, restores the code step from a well-formed note, and restores what is left of
  the resend wait from the saved time. A resent code replaces the note and restarts the
  wait; `ChangeEmail` at `code` never waited and restores none. A Google-sent code
  (`by: "google"`) resumes too. A malformed or unknown note, or one older than any code can
  live, is dropped without an error; refreshing a flow that is already under way does
  nothing. Constructors never read storage and stay safe on the server. Storage that throws
  only loses the resume. A reset whose code was verified keeps no note, because the proof for
  its `password` step lives only in memory; a reload there starts again rather than resuming
  a spent code.
- **Resuming in a session.** A note of `VerifyEmail`, `Raise`, `ActionProof` or `ChangeEmail`
  is tied to the session that asked for the code, and `resume()` takes it only when
  `session.getSessionId()` is that ID. Another ID drops the note, so a second person who
  signs in in the same tab never gets the first person's step. With no session restored
  yet, `resume()` does nothing and keeps the note: the page calls it again once
  `session.initialize()` or a sign-in has given the session. A refresh and a raise renew the
  same session and keep its ID, so a note survives both; a refresh that finds the session
  replaced has another ID, and the note is dropped when it is next read. A reply that removes
  a note does so whether or not `getSessionId()` still matches the ID the run started with,
  so a late success or refusal ending the attempt clears it after the session was replaced
  or ended. An `ActionProof` resumes only for the same `purpose` and `target`. A note for
  another action or another passkey is left for the flow that owns it, and only that flow's
  `leave()` or end removes it. Where two actions send a code in one tab, the later code
  replaces the earlier note.
- **An app's own proof.** A `product.*` proof is `proved` with a `proof_id` that works once,
  within 5 minutes. Underlay cannot see how the app's own call that takes it ends, so the flow
  stays at `proved`. Once an app starts that call with the `proof_id`, it treats the proof as
  spent and calls `leave()` whether the call succeeds or fails. `leave()` returns the flow to
  its first step and clears `refusal`. Underlay's own flow methods handle a refused proof they
  send: `auth.sensitive_action.proof_invalid` returns the flow to its first step, and
  `auth.recent_sign_in_required` to `prove`. An app does not call `leave()` after one of those
  methods is refused.
- **Who owns code life.** The server owns how long a code lives: Rust
  `CodeSettings::code_life` defaults to 10 minutes and permits 15 minutes at most (see
  [Settings](#settings)). The browser does not know a product's setting, so it drops a
  note only once it is at least 15 minutes old; the server still refuses any code whose
  configured lifetime has ended.
- **Nothing else is stored.** Apart from the Google trip and emailed-code notes, no code,
  password, proof or token is put in storage, a URL or the console.
- **Sign-out** ends the session in the page even if the server cannot be reached. It then
  rejects, because the cookie is still there and a reload would sign the person in again.

### Four Unlike Apps

These invented apps test the seam. They are not planned products.

| | Lantern Courses: online courses | Fernmark Awards: certification | Tidewell Rota: workplace | Northfold Clubs: membership body |
| --- | --- | --- | --- | --- |
| People | Learners, staff | Learners, assessors, centre staff | Workers, managers, on shared tablets | Members, some of them also officers |
| Creation | Anyone who confirms their age | Learners by centre list; assessors by invitation | Only invited addresses | Only people already on the register |
| `may_create` | Age confirmed | Address is on a centre's list | Live invitation for the proved address | Always refuses; the product creates accounts |
| Ordinary policy | Email entry, Google, limit 2 | Email entry, limit 3 | Email entry, no Google | Email entry, `ForAreas`, `AnyTime` |
| Higher-trust policy | Staff: `Always` | Assessor and staff: `Always`, email never | Manager: `Always` | Officer: `ForAreas`, `WhileOpen`, email never |
| Several roles | One per account, learner if none | Learner and assessor at once: strictest rule wins | One per employer | Officer of one or more clubs; club kept by the product |
| Employer or centre | None | Membership, product table | Membership, product table | Club on each role, product table |
| Product steps | Profile, welcome event | Link to candidate record | Accept invitation | Tell whoever granted a role about enrolment |
| Sites | One | One | One | `northfold.example` and `admin.northfold.example`, one RP ID |
| Devices | Personal | Personal, plus exam-room machines as shared | Shared: ends after 10 hours or 30 idle minutes | Personal |

What this shaped:

- **Invitations are product data.** An invitation link opens a page. It never
  signs anyone in; the emailed code does. A forwarded link is useless without
  the mailbox.
- **Creation is refused after the code**, so an uninvited stranger cannot learn
  who was invited.
- **Roles are a list and policy is asked per role**, so no role name appears in
  Underlay's SQL, and a forgotten role cannot fall through to ordinary rules.
- **Shared devices** need end times on the session, not only in settings.
- **One person, two hats.** An officer reads ordinary pages like any member, so the
  second factor belongs to the area and the session, not to sign-in.
- **Many people behind one office IP:** per-IP limits are settings, and account
  limits do not depend on IP.
- **Not covered:** workers with no email address, and signing in with an
  employer's own identity service. The second would be a new credential type and
  proof.

A decision to use a hosted identity provider for these apps would change this
design. Stop and revisit if that happens.

### Settings

| Setting | Default | Limits |
| --- | --- | --- |
| Session limit per policy | 2 | 1 or more, or none |
| Session latest end | 30 days | Shared devices: 24 hours at most |
| Idle time | None | At least twice the access-token life |
| Wrong passwords before lockout, and length | 5, 15 minutes | 3–10, 5–60 minutes |
| New password: length, strength, breached-password check | 8 characters, good, off | 8 to 64 at least; fair at least |
| Password tries per hour: at one address, and from one IP at it | 30; 10 | The second at least 1, and lower than the first |
| Failures, and accounts, from one IP in 10 minutes that raise an [alert](#flow-lockout) | 20; 5 | At least 1 |
| Code life, guesses, sends per address or account per hour, for each purpose | 10 minutes, 5, 5 | 15 minutes, 5 and 10 at most |
| Public sends per address and IP per hour | 3 | Lower than the limit per address |
| The same two counts for `contact_confirm` | 5 and 3, [counted apart](#limits-on-contact_confirm) | As above |
| Public sends, and public guesses with password tries, per IP per hour | 60; 120 | At least 1. Raise them where many people share one IP. Passkey sign-ins started have a count of their own, with the limit on guesses, so that autofill on a sign-in page does not use up password tries |
| Per account per hour: authenticator and recovery guesses; password guesses in a session | 10; 10 | 5 to 30 each |
| Action proof life; fresh sign-in | 5 minutes; 15 minutes | 15 minutes at most each |
| How long a raise lasts | 12 hours | 15 minutes to 24 hours |
| Set-up window | 7 days | 1 hour to 14 days |
| Passkeys the picker can find | Preferred | Preferred or required |
| Allowed methods, per policy | Password and passkey | At least one way in |
| Suspension reasons a reset may lift | None | Product text |

Bad settings stop start-up. Other rate limits are settings too, and an adopting
product carries over the values it has.

### Proof

An adopting product's flow tests move with the flow and must pass against
Underlay's version with the same assertions. A test may change its set-up, not
what it expects, unless a rule here is stricter. Tests of the product's own routes,
admin work and clean-up stay with it and pass at every step.

New tests, in Underlay, on real Postgres:

- every row of the proofs table, for every policy value and enrolled method
- combining policies, field by field; an unknown role alone and beside a known one; no
  role; a combination with no way in is reported
- each change that raises the security version, against each kind of code, challenge
  and action proof made before it: all refused. The change's own proof is accepted, and
  sessions end or stay as the table says
- a password being checked, a second step waiting and a passkey being checked while the
  password changes, the account is suspended or the passkey is removed: no session
- `entry`, `google_confirm` and `contact_confirm` codes sent before each such change, with
  one already being checked: closed, also when the account was created after the code was sent
- a correct `contact_confirm` code: no account, session or raise, nothing verified, and
  refused by every sign-in flow; an `entry` or `google_confirm` code does not pass for it
- `contact_confirm` sends up to every limit, from one IP and from many: an `entry` code
  to the same address, from the same IP, is still sent; and the other way round
- a reset proof finished after an address change: refused, and nothing is verified
- a row for a known account with no version, as an older build writes it: refused
- pairs of flows on one account in both orders, two accounts swapping addresses, a
  product step against an admin transaction, and clean-up against all of them: no
  deadlock reaches the person
- counts stay after the flow rolls back
- each product step failing: nothing is left behind and the code still works
- role change and suspension racing a sign-in, a refresh and a raise
- raising by each method: opens areas in that session only; the old refresh token
  stops working after the replay window; refresh and replay neither extend nor end
  it; it lapses to basic without ending the session
- removing a factor while another session refreshes, in both orders: that session ends
  up basic
- a basic session under `ForAreas` cannot add, remove or change anything once a
  second factor is on the account, including with a proof from an emailed code
- a raise cannot be used as an action proof, nor an action proof as a raise
- roles where one needs a second factor in its areas: ordinary sign-in is unchanged
- the set-up window, under `Always` and `ForAreas`: refused before it opens and after
  the time limit; two at once give one factor; it closes on success; only
  `open_factor_setup` reopens it; the notice and the product event are sent
- opening it for existing accounts: only those that need a factor and have none;
  repeating it changes nothing; after it, everyone active can either sign in or set up
- the last second factor cannot be removed when the policy needs one
- two sites with one RP ID: a passkey from one works on the other; each ceremony,
  started on one and finished on the other, is refused and used up, in both
  directions, and also when only the signed origin differs
- address change: each row of its proof table, and confirm from another session; a
  taken and a free address give the same replies and timing at start, and at confirm
  for every wrong code. An address taken after its code was sent is refused with
  `auth.email_change.address_unavailable` only once the correct code is entered
- a session raised by an emailed code, once a factor is enrolled elsewhere: basic under
  `WhenNoneEnrolled`
- adding a passkey asks for a discoverable one as preferred by default and as required
  when set; passkeys added before still sign in
- a passkey answer with a decoy, an unknown ID, a bad signature and a wrong origin:
  same refusal and similar timing
- migration from the plural names, with a nullable display name and no role column; it
  stops on a passkey or Google link with no ID, and keeps a finished authenticator on
- each product hook gets the fields listed in the seam; a failing alert hook does
  not change the reply
- first proof of an address, by each of email entry, reset and Google: an older
  password, Google link and session are gone, and so is a passkey under
  `WhenEnrolled`. None of them signs in again
- the same with an authenticator, and with only a passkey under `Always` and
  `ForAreas`: email entry and joining by Google are refused, a linked Google ID signs
  in where the policy allows Google, and in all three nothing is verified, joined or removed; a reset leaves the
  factor on; nothing opens the set-up window
- the thief's whole path on such an account: reset, password, code, then set-up. No
  session and no new factor
- email entry with an authenticator code as well: signs in, verifies, removes nothing.
  `verify_email` in a session that has not proved the second factor is refused
- Google joining an account whose address is already verified removes nothing. A
  Google address that differs from the account's verifies nothing
- Google with a Gmail address, a verified address with and without `hd`, and an
  unverified one: only the first two join, create or verify without a code
- Google joining an account with a second factor is refused; every join sends a notice
- a Google callback opened in another browser is refused, for sign-in and for linking
- an action proof from another session, account, target or purpose, or with no session,
  is refused
- adding each method without a fresh sign-in is refused
- latest end and idle time on refresh, including the replay window
- session limit with an ended, idle and past-its-end session present: none counts,
  and no live session is pushed out
- a stranger starting and guessing from another browser and IP: the person's code
  still works, for email entry, reset and the code after Google. The live-code limit
  holds under parallel starts
- same code finished twice: one session, one refusal. Email code and Google
  racing for a new address: one account, each proof used once
- every support function: rolls back with the product's transaction, refuses a
  missing or deleted account, and does nothing harmful when repeated
- support two-factor reset ends sessions and leaves the set-up window closed; a
  support reset code obeys the send limit and works from its message
- lockout: the locking attempt and later wrong ones look the same; a correct
  password gets 429 and the seconds left; reset, unlock and success each clear
  the count; passkey, email entry and reset work while locked
- recovery codes: one use, also when two arrive at once; count towards the limits;
  codes given out before the step still work
- one hourly cap across sign-in, email entry, raising and `prove`
- email fallback: refused when the policy says no, including `WhenNoneEnrolled` once a
  second factor is enrolled, for each `second_factor` value and with only a passkey;
  the old challenge stops working
- first set-up: gives no session until a method is added, and is refused once one
  is enrolled
- turning on an authenticator, or removing a method, that would leave no way in: refused
- body mode is refused with the refresh cookie, including an empty cookie, `Origin` or `Sec-Fetch-Site`
- a request with no IP is limited, logged and raises an alert
- a staff invitation from creation to first session, and staff refused by email
  entry, Google and address change
- each refusal's shared code and status, and a rename table that changes code and
  status, including two reasons on one route
- a failed send: public flows look the same as a good one; signed-in and
  after-password flows say so; the send counts and the code still works
- known and unknown addresses: same status, body shape and headers
- limits refuse when their storage fails
- no code, password, token or secret in logs or debug output
- the four apps above as test products, with their policies and creation rules
- schema check: missing column, missing index, plural names, a leftover uniqueness rule
  on the address
- the database refuses a session whose `is_active` and `status` disagree
- `last_active_at` is set at a start, moves at most once an hour, and stays after sign-out
  and clean-up
- a browser test of each flow with a virtual passkey device (`effigy test:browser`): the
  real handlers, a scripted Google, two tabs, and no secret left in storage, the URL,
  readable cookies or the console

### Security Review

A reviewer who did not write the code does both reviews. Findings are fixed or
accepted by Tom. A serious finding stops the next step.

**Review A, before step 1 is merged.** Stored shapes, the proofs table, the seam,
when a proof stops counting and the lock order, read from step 1's change and this contract. Step 1 is not merged,
and no consumer pins it, until its serious findings are closed. The same reviewer
then checks the one session function in step 2's change before that is merged.
It must read:

1. [Rules every flow follows](#rules-every-flow-follows) and
   [which proofs start a session](#which-proofs-start-a-session).
2. [Raising a live session](#flow-raising-a-live-session) and
   [first enrolment](#flow-first-enrolment-from-an-emailed-code), with the risks
   each one accepts.
3. [Adding, removing and changing methods](#flow-adding-removing-and-changing-methods),
   above all the second-factor rule and the address-change proof.
4. The [unproved-address rule](#unproved-addresses).
5. The several-sites rule in [passkeys](#flow-passkeys).
6. [Stored shapes](#stored-shapes) and [the seam](#the-seam).
7. Step 1's migration, types and schema check, including the move from the plural
   names.

**Review B, after step 10 and before step 11 and full launch.** It needs the
shared handlers and web code from step 10 in place. It runs against each adopting
product's local stack with replayed data, and also against a hosted environment if
one exists by then. In scope:

- every flow and attack table above, tried against that running stack
- races: codes, proofs, limits, sessions, account creation
- telling accounts apart by reply, timing, mail or limits
- cookies, CSRF, CORS, passkey origins, Google redirect and state
- what a product step can break, and what a wrong policy can open
- secrets in storage, logs, errors, queue rows and backups; key rotation
- support functions and who can call them
- each product's own steps, admin routes and area guards
- web clients: token handling, storage, shared devices
- dependencies that check passwords, signatures or tokens

Out of scope: the hosting platform, mail provider and Google themselves.

### Build Steps

All steps finish before the first adopting product's full launch. (Tom,
2026-12-22: moving after launch was offered and refused, because it raises the
risk.)

Every step is one Underlay change that could be released on its own, and is
additive until step 11, apart from the rename in step 1. For now consumers pin the
merged commit, under the
[temporary commit pin](023-release-and-compatibility-rollout.md#temporary-commit-pin),
and step 11 ships in the release that ends it.

**Order.** Underlay may build one step ahead of adoption. Each product adopts the
steps in order. A step for a method its policy turns off needs nothing from it. A
product with no live users goes first where there is one.

**The gate for each step** is the adopting product's local stack with replayed
data: its own auth tests pass, and a person signs in by each method. If a hosted environment exists by then, use it as well.

**No previous build to live beside.** No planned adopter has live users, so from step 6
on nothing is built or proved to run beside the build before it, or to go back to it. No
second code path or switch is kept in the product. (Tom, 2026-12-23.)

**Compare before and after each step:** sign-ins and refusals by method, server
errors on auth routes, sessions ended by reason, codes sent against codes used.

**Before step 1 is merged,** [Review A](#security-review) closes.

| Step | Underlay adds | The product |
| --- | --- | --- |
| 1. Shapes (built) | Migration, types, schema check, singular names, `security_changed` | Runs the [counts](#stored-shapes) first. Migrates. Moves its clean-up schedules. Confirms every environment has an encryption key |
| 2. Sessions (built) | Session function, limit, combined policy, refresh, sign out, stored raises and the area check, session clean-up | Supplies a policy for each role and runs `check_policies`. Every sign-in path calls the function. Role changes end sessions. Area guards use the check. Calls `security_changed` in its own code |
| 3. Codes (built) | One code store, `contact_confirm`, reset request and code check, action proofs, mailer, code clean-up | Web apps learn attempt IDs first. Moves every code except email entry, including its own `product.*` purposes |
| 4. Email entry (built) | Email entry, with an authenticator code where needed; creation steps; `address_proved`, `verify_email`, address helpers | Moves its creation work into product steps. Its own reset and Google code call `address_proved`. Closes any other self-service registration |
| 5. Password sign-in (built) | Password, lockout, alerts, second step, email fallback, set-up window | Opens the window for [people already there](#flow-first-enrolment-from-an-emailed-code), and at each invitation, grant and support reset |
| 6. Authenticator (built) | Set-up, recovery codes, turning off, secret encryption, raise and `prove` by code | Set-up and turning off. Encrypts stored secrets at start-up |
| 7. Passkeys (built) | Add, with the discoverable-passkey setting, sign in, prove, raise, rename, remove, decoys, several sites | All passkey routes |
| 8. Account security (built) | Set, change and reset password; change address; support functions | Web apps learn to ask for a proof first, then the server moves |
| 9. Google (built) | Link, create, sign in, status, disconnect | Google routes |
| 10. Web (built) | Handlers, typed calls, flow state | Its web apps use them. Pages stay |
| 11. Clean up | Retires replaced traits, the old email-code service and the [old browser code](#old-browser-code). Breaking, so the closing release is a minor one | Drops the replaced code and limit tables, with their clean-up jobs and privacy entries |

At each step the product deletes its own copy of what moved. The file-by-file list
is in its own repository.

Notes:

- **Step 1, clean-up jobs.** Underlay's auth clean-up jobs name their tables, so step 1
  adds jobs for the new names beside the old ones, which go in step 11. The new job
  for inactive accounts asks the product which accounts it may suspend instead of
  reading a role column, and calls `security_changed`. A product changes its
  schedules in the same release as the rename.
- **Step 2, copied raises.** Step 1 copies a session's second factor once. The previous
  build does not clear that copy when a factor is removed, so a product with such columns
  adopts step 2 no sooner than one raise lifetime after step 1.
- **Step 2** calls the session function from code Underlay does not own yet, so
  that code states which proofs it checked, for sign-in and for raises, and the
  security version it read when it began. That trust ends when a product adopts step 9,
  and step 11 removes those calls.
- **Step 2, product tables.** `security_changed` closes rows only in the shared tables.
  A product closes its own codes and proofs in the same place it calls it: until step 4
  for email entry, and until step 3 for the rest.
- **Steps 3 and 4:** codes sent by one build are unknown to the other. Around a
  release or a way back, a person may need a new code. Hourly counts restart
  once.
- **Step 3, older proofs.** An action proof from the older email-code service has no
  version, so `claim_proof` refuses it. Move earning and spending a purpose together.
- **Step 3:** a product's own address-change confirm reads `auth.email_code` until it
  adopts step 8.
- **Steps 3 and 4, attempt IDs.** Reset codes need them from step 3 and email entry from
  step 4. The web apps first learn to keep an attempt ID if the
  reply has one and send it back. Then the server moves. A page opened before that
  starts again. Reset codes in support and invitation emails carry theirs in the link.
- **Step 4** adds the unproved-address rule and applies it to email entry. Reset
  moves in step 8 and Google in step 9. Until it adopts each, the product's own code
  calls [`address_proved`](#unproved-addresses).
- **Step 5** is the first to enforce the set-up window. From then until it adopts step 7, a
  product's own passkey code calls the same check, through `add_factor_in_session` or
  `add_factor_at_sign_in`.
- **Step 4, one release.** Email entry moves together with the product's reset and Google
  code, so every first proof follows the same rule from then on.
- **Step 4, adding methods.** Until steps 7 to 9, the product's own code that adds a method
  calls `may_add_method` first in the transaction that stores it. From step 5, a
  passkey goes through `add_factor_in_session` instead. Either locks the
  account, then refuses a session that is no longer live and an address that is not
  verified. Checking the session only before the lock lets a request that was waiting
  add a method just after the owner's first proof.
- **Step 4, other registration routes.** Everything that calls one, including tests
  and scripts, moves first in a change of its own. A product may have closed the
  route before this step; either order works.
- **Step 6** encrypts authenticator secrets only. State helpers that passkeys and Google
  share stay in the product until it adopts step 9.
- **Step 7** keeps passkeys in the shape the `webauthn` module already stores, so those added
  before still sign in. A product that stored another shape converts it in the same release.
- **Step 8** needs web apps able to ask for a proof, by its own purpose, before the
  server moves. The same goes for adding and removing methods in steps 6, 7 and 9.
- **Step 9** reads the hosted domain, and gives the browser its cookie at start. Google
  links made before it keep working.
- **Step 10.** A browser app that keeps its refresh token in the page moves to the
  cookie when it adopts the shared handlers.
- **Step 11** starts once step 10 has passed its gate and Review B has no open
  serious finding. The dropped tables hold only expired codes and counts.

#### Old browser code

Step 11 removed these from `patterns/auth-workflows`:

- the callback props of `LoginPage` and `ForgotPasswordFlow`, with `callback-flows.ts` and
  the types `LoginResult` and `ResetCallbacks`. `flow` is required
- `SessionListItem`, `PassKeyStartPayload` and `AuthFieldErrors` in `types.ts`, which
  nothing uses

The components inside the two shells stay as long as the shells do.

Steps 3 and 5 carry the most risk: they touch every sign-in with a code or
password. Ship each alone.

### Effects on Consumers

- **Adopting a flow.** Foreign keys to `auth.users` keep working: its name, key and
  product columns do not change. Product queries that read `auth.session` and
  `auth.users` directly keep working too.
- **On the plural names.** Step 1 renames the tables and every query that uses
  them. `AuthStateStore` keeps its `auth.auth_state` default, and the old clean-up
  jobs keep their names, until step 11. A product that has renamed passes
  `auth.state` itself and schedules the new jobs.
- **Using only the parts.** Nothing changes before step 11. The provider,
  extractors, JWT, session service, credential modules and `RateLimitBackend` stay
  public.
- **Using the page shells.** `LoginPage`, `ForgotPasswordFlow` and
  `PasswordRequirements` keep working. The first two require the shared `flow` prop.

The list of consumers is in
[contract 023](023-release-and-compatibility-rollout.md).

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
- app-specific repository implementations and schema details, until
  [Account Flows](#account-flows) replaces them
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
- does a product re-implement a flow, or read a table, that Underlay should own

`passkey_finish` and `google_finish` have no rate count of their own. Start is limited per IP, each challenge works once, and a request without a live challenge costs one lookup and checks no signature. The app router or proxy handles junk floods.

`contact_confirm` names no account: whoever holds the attempt ID and code can finish it. It is for optional mail. An app using it for an account-owned action must bind the attempt ID to the account and session that started it, verify that binding at finish, and consume it in the same transaction.

An ended session’s ID is kept privately and compared on the next refresh. `renew` throws `session_changed` if its own refresh ends or replaces the session. The resend timer starts only for a call that asked for a code.
