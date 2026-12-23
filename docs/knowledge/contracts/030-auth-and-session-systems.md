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
  them ([Account Flows](#account-flows), decided but not built)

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

If these diverge, the shared code wins, except in [Account Flows](#account-flows),
which describes code not yet written. The schema docs are evidence, not current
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

- storage and encryption of TOTP secrets are app-owned until
  [Account Flows](#account-flows) step 6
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

## Account Flows

Status: decided 2026-12-22, not built. [Build steps](#build-steps) gives the
order. Until a step lands, the seams above describe the code. When it lands,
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
| Fresh sign-in | A session whose last full sign-in was at most 15 minutes ago |
| Policy | The product's sign-in rules for one account, worked out from its roles |
| Area | A part of the product, such as its admin pages, that needs a second factor. Only the product knows which |
| Basic, raised | A live session without, or with, a second factor proved recently enough to open areas |
| Second factor | An authenticator or one of its recovery codes. Under `ForAreas`, a passkey too |

### Rules every flow follows

1. **One way to start a session.** Every sign-in ends in one function. It locks
   the account row, checks status, reads roles, asks the product for the policy,
   checks that the proofs satisfy it, writes the session and applies the session
   limit. All of this is one transaction. Tokens leave only after commit.
2. **One use.** A code, challenge or action proof is claimed by a conditional
   update in the same transaction as the thing it allows. If that fails, the
   claim rolls back.
3. **Count before checking.** A send or a guess is counted before the email or
   the hash check, so parallel requests cannot pass a limit. If a limit cannot be
   read, the request is refused, as today.
4. **Same answer for strangers.** Before a proof succeeds, known and unknown
   addresses get the same reply shape and similar timing. Locked, suspended and
   deleted are shown only after a correct password.
5. **Lock order.** Account row first, then credentials, then sessions.
6. **No secrets at rest or in logs.** Codes, recovery codes and passwords are
   stored as Argon2 hashes and tokens as fingerprints. Authenticator secrets and
   provider tokens are encrypted. Start-up fails without an
   encryption key.
7. **Codes, not links.** Mail scanners follow links and use them up. (Tom,
   2026-10-08.)
8. **Unknown means strict.** An unknown status cannot sign in. An unknown role
   gets the strictest policy.
9. **Limits live inside the flow.** A product cannot forget to add them to a
   route. Products may add their own on top.

### Refusal codes

One condition has one shared code:

1. If `AuthError` already has a code for it, that is the code. So every limit,
   whatever it counts, is `auth.rate_limited`.
2. If not, a code an adopting product already sends becomes the shared one.
3. If neither has one, the code is new. These are `auth.recent_sign_in_required`,
   `auth.email_not_verified`, `auth.challenge_invalid`,
   `auth.email_change.not_allowed` and `auth.mfa_enrolment_closed`.

`auth.2fa_*` codes are about signing in. `auth.mfa_*` codes are about a session
that is already live.

Three refusals hide the exact reason on purpose, and count as conditions of their
own:

| Refusal | Covers |
| --- | --- |
| `auth.email_entry.invalid` | Every email entry finish that fails, except a limit, a storage failure, a needed second factor or a product refusal |
| `auth.password_reset.invalid_code` | Every reset code that fails, and an account that may not reset |
| `auth.2fa_invalid` | A wrong authenticator, recovery or emailed code at the second step of sign-in |

Existing shared codes do not change. A product with live clients may already send
a different code or status for a shared condition, and can keep it. Each refusal
carries a reason that is logged but never sent. The product supplies a small
per-route rename table, which matches on code and reason and changes only the
code and status in the reply. Until step 10 the product's own handlers do this;
from step 10 the shared ones do. `client/accounts` accepts a renamed code as the
same refusal. New products have no renames.

Two kinds of reply are not flow refusals. Checks on the request itself are
`auth.validation_failed`, `validation.*`, `auth.csrf.invalid` and
`resource.precondition_*`. A product's own creation refusals, such as age, come
from `may_create`, which can see the proof used.

Shared HTTP status:

| Status | For |
| --- | --- |
| 429, with `Retry-After` | `auth.rate_limited`, including lockout |
| 401 | Session and token refusals, `auth.missing_refresh_token`, `auth.unauthorized` (unknown account status) |
| 403 | `auth.forbidden`, `auth.recent_sign_in_required`, `auth.email_not_verified`, `auth.email_change.not_allowed`, `auth.mfa_required`, `auth.mfa_enrolment_required`, `auth.mfa_enrolment_closed` |
| 404 | `auth.session_not_found` |
| 409 | `auth.password.exists`, `auth.sign_in_method.last_method`, `auth.last_mfa_factor`, `auth.email_change.address_unavailable` |
| 500 | `auth.internal`, `auth.email_send_failed` |
| 400 | Everything else |

A renamed 429 keeps its `Retry-After`.

**Failed sends.** The send still counts, and the code stays live in case the
message arrives. What the person sees depends on who may be asking:

- Email entry start, reset request and sign-in resend are public. They give their
  usual success reply, and the failure is only logged.
- After a correct password, or inside a session, the reply is
  `auth.email_send_failed`.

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
| Password | Same, and the request did not ask for a second factor |
| Password plus authenticator or recovery code | Always |
| Password plus email code | The policy accepts email as this account's second factor |

Under `ForAreas`, the first, fifth and sixth rows start a raised session and the
rest a basic one. An action proof never starts or raises a session.

People who sign in by emailed code and may also turn on an authenticator need
`ForAreas`. Under `WhenEnrolled` the code alone would stop signing them in.

### Flow: email entry, with or without an account

States: `none` → `code sent` → `signed in` (new or existing account), or
`expired`, `used up`, `replaced`.

1. Start: fold the address, count the send, replace any live code, send.
2. Finish: count the guess, check the code, then in one transaction claim it,
   find or create the account, mark the address verified and start the session.
3. New account: the product's gate runs before any row is written. A refusal
   leaves the code usable, so the person can answer and retry.
4. Two finishes with the same code: one wins. The other gets
   `auth.email_entry.invalid` and no session.
5. Two different proofs racing to create one account, such as an email code and
   Google: each is used once. One creates the account. The other finds it and
   signs in under the usual proof rules, or is refused by them.

Refusals: `auth.email_entry.invalid` for a wrong, expired or used code, a
disallowed role, and a suspended or deleted account;
`auth.2fa_required`; `auth.rate_limited`; the product's own creation refusals.

| Attack | Stopped by |
| --- | --- |
| Finding out who has an account | Same start reply; one refusal code at finish. The two-factor and creation refusals need a correct code |
| Guessing codes | 5 guesses per code, 5 sends per address per hour, 10-minute life, per-IP limit |
| Flooding an inbox | Send count is taken before sending, whether or not delivery works |
| Using a code twice | One conditional claim |
| Registering someone else's address first, then waiting for them to join | See below |

**Unproved addresses.** An address nobody has proved gives no lasting access:

- An account is created only after a code or Google proves the address. A
  password is added afterwards. There is no other self-service registration.
- No method can be added until the address is verified.
- **First proof of an existing account's address.** Email entry, a reset or a
  Google sign-in can be that proof. The same transaction removes everything added
  before it: passwords, passkeys, Google links and sessions. The reply says so. A
  Google sign-in then adds, or keeps, only the link it just proved.
- One function does this, and every flow that can verify an address calls it. A
  new sign-in method cannot skip it.
- A code used after a correct password verifies the address and removes nothing,
  because the same person has shown both.
- An authenticator is never removed this way. While one is on, email entry and
  Google are refused with `auth.2fa_required` as an address's first proof, also
  under `ForAreas`, so nothing is verified, joined or removed. A reset leaves the
  authenticator on. Support sorts out the rest.

Verified means proved by a code, or by Google for that same address, for the
address now on the account. A Google sign-in whose address differs from the
account's proves nothing about the account's address.
Before adopting this, a product counts older accounts with a password or passkey
and no verified address. Those people may have to set them up again once.

### Flow: one-time codes

One store and one service for every emailed code. Purposes: `entry`, `login`,
`password_reset`, `password_change`, `sensitive_action`, `email_change`, plus
product purposes named `product.*`.

States: `live` → `used`, `expired`, `used up` or `replaced`. One live code per
purpose and subject. The subject is the address for `entry` and the account for
everything else. A code records the address it went to and works only while that
address is still the right one.

| Refusal | When |
| --- | --- |
| `auth.email_totp.invalid_code` | Wrong code |
| `auth.email_totp.no_active_code`, `.code_expired` | None sent, already used or replaced; too old |
| `auth.email_totp.too_many_attempts` | 5 wrong guesses used up this code. Asking for a new one is the way on, so it is not a limit |
| `auth.rate_limited` | Over the hourly send limit |
| `auth.email_send_failed` | See [failed sends](#refusal-codes) |

The first three rows are shown only inside a session. Sign-in, email entry and
reset [hide the reason](#refusal-codes).

| Attack | Stopped by |
| --- | --- |
| Using a code for another purpose or account | Purpose and subject are part of the lookup |
| Locking someone out by asking for codes | A capped request sends nothing and leaves the live code working |
| Database error used to get free guesses, or to burn someone's guesses | The guess counts; on a storage failure the sign-in challenge's attempt is given back |
| Reading codes from storage or the mail queue | Only a hash is stored. The mail outbox holds no message body |

### Flow: passwords

States of the password: `none` → `set` → `changed` or `removed`. States of a
reset: `requested` → `code proved` (action proof given) → `done`, or `expired`.

- **Sign in.** Always run one hash check, even for unknown addresses. A wrong
  password is refused the same way whatever the account's state.
- **First password.** Needs a verified address and a fresh sign-in or action
  proof.
- **Change.** Needs the current password, or a `password_change` action proof.
  Under `ForAreas`, an account with a second factor also needs a raised session.
- **Reset.** Request → code → action proof → new password. Completion locks the
  account, claims the proof, stores the password, clears lockout and ends every
  session, in one transaction. It never starts a session. A suspended account is
  refused unless its reason is on the product's list of ones a reset may lift.

Policy: trim outer spaces, minimum length and strength from settings, refuse
common passwords, optional breached-password check. Rules are checked before any
write.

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
| `auth.sensitive_action.proof_invalid` | Missing, old, used or wrong proof |

A reset request always gets the same success reply. A reset code that fails gets
`auth.password_reset.invalid_code`, whatever the reason.

| Attack | Stopped by |
| --- | --- |
| Password stuffing | Limits per address plus IP, lockout, IP alerts |
| Reset as an account finder | Same reply for every address |
| Old sessions after a change | Every change ends all sessions in the same transaction |
| Two changes at once | Update applies only to the password that was checked |

### Flow: passkeys

States of a passkey: `none` → `challenge sent` → `added` → `removed`. States of a
challenge: `open` → `claimed` or `expired`. A failed check uses it up.

- **Add.** Start needs a verified address and a fresh sign-in or action proof.
  The challenge lives 15 minutes and is tied to the account and session.
- **Sign in.** Start with an address, or without one for the browser's own
  picker. Finish claims the challenge, checks the signature and starts the
  session.
- **Confirm an action.** Same check, but it gives an action proof.
- **Raise a session.** Same check, tied to the
  [live session](#flow-raising-a-live-session).

**Several sites, one RP ID.** Sites such as `example.org` and `admin.example.org`
can share the RP ID `example.org`, so one passkey works on both. Each ceremony
still belongs to one site:

- The challenge stores the origin that started it. Start from an origin not on the
  list is `auth.forbidden`.
- Finish compares that origin with the request's `Origin` header and with the
  origin the browser signed. Being on the allowed list is not enough.
- A mismatch is `auth.challenge_invalid` and uses the challenge up. Start again on
  the site in use.
- Changing the RP ID makes every existing passkey useless.

| Refusal | When |
| --- | --- |
| `auth.challenge_invalid` | Challenge is missing, old, used, or belongs to another account, session or site |
| `auth.forbidden` | Start from a site not on the list |
| `auth.passkey_registration_failed` | The new passkey does not check out, or is already registered |
| `auth.passkey_authentication_failed` | Bad signature, site or user verification. Also a disallowed policy at sign-in |
| `auth.passkey_credential_not_found` | The passkey is not on file |
| `auth.passkey_counter_regression` | The counter went backwards |
| `auth.2fa_not_set_up` | Confirming an action with no passkey on the account |
| `auth.account_suspended`, `auth.account_deleted` | Only after a valid signature |
| `auth.email_not_verified`, `auth.recent_sign_in_required`, `auth.mfa_required`, `auth.mfa_enrolment_closed` | [Adding](#flow-adding-removing-and-changing-methods) without what it needs |
| `auth.rate_limited` | A limit |

| Attack | Stopped by |
| --- | --- |
| Fake site | Browser and server check the site origin; origins are an explicit list |
| One of our own sites passing on a ceremony from another | The signed origin must be the one that started it |
| Copied key | Signature counter going backwards is refused |
| Same key on two accounts | Credential ID is unique across the product |
| Stolen session adds a lasting way in | Adding needs a fresh sign-in or action proof |
| Finding out who has passkeys | An address without passkeys gets stable decoy credential IDs made with a server key. Decoys are not perfect: ID lengths differ between makers. The picker without an address stays available |

### Flow: two-factor

States of the authenticator: `off` → `setting up` → `on` → `off`. States of a
sign-in: `password proved` → `waiting for code` → `signed in`, or `expired`,
`used up`, `replaced` by an email challenge.

- **Set up an authenticator.** Fresh sign-in or action proof → secret shown once,
  15-minute challenge → one correct code turns it on and returns 10 recovery
  codes once.
- **At sign-in.** Correct password → challenge (5 minutes, 10 for email) → code
  → session. The challenge is tied to a hash of IP and user agent, allows 5
  attempts, and is claimed once.
- **Email fallback.** Swaps the challenge for an email one if the policy allows.
- **First set-up.** For an account that must have a second factor, may not use
  email for it, and has no authenticator or passkey yet: password plus email code
  opens a set-up challenge, not a session. Adding a method finishes the sign-in.
  `ForAreas` uses [its own first enrolment](#flow-first-enrolment-from-an-emailed-code).
- **Turn off.** Needs an action proof.

| Refusal | When |
| --- | --- |
| `auth.2fa_required` | A one-request sign-in without the second factor, or one that cannot carry it |
| `auth.2fa_invalid` | Wrong, old or replayed code, including an emailed one, or a wrong or used recovery code |
| `auth.challenge_invalid` | Challenge is missing, old, used or from another browser; set-up when already on |
| `auth.rate_limited` | 5 attempts used, or an hourly cap on guesses or sends |
| `auth.email_send_failed` | The sign-in code could not be sent |
| `auth.2fa_not_set_up` | Asking to confirm with an authenticator that is off |
| `auth.forbidden` | Email fallback the policy does not allow |
| `auth.email_not_verified`, `auth.recent_sign_in_required`, `auth.mfa_required`, `auth.mfa_enrolment_closed` | Setting up without what it needs |
| `auth.sensitive_action.proof_invalid` | Turning off without a good proof |
| `auth.last_mfa_factor` | Turning off the last second factor when the policy needs one |

A recovery code uses the same field and the same refusal as an authenticator
code, so the reply does not say which kind was tried.

| Attack | Stopped by |
| --- | --- |
| Guessing six digits | 5 per challenge and an hourly cap per account, so new challenges don't help |
| Replaying a code | Last used time step only moves forward |
| Using a recovery code twice | Hash removed by conditional update |
| Skipping the step with a request flag | A flag can only ask for more, never less |
| Using first set-up to get round the rule | Offered only while nothing is enrolled. A support reset brings it back, so support checks identity first |
| Taking over the mailbox | `email_as_second_factor` is `Never` by default, so a code alone cannot replace the authenticator |

**Emailed code in place of an authenticator.** It is a policy setting with `Never`
as the default. A product may allow it for ordinary accounts, which helps someone
who lost their authenticator and makes the mailbox the only thing that matters.
For an account with staff access it stops once an authenticator is enrolled: the
policy says `Never` or `WithoutAuthenticator`, not `Always`. Someone who loses
theirs uses a recovery code or a support reset. (Tom, 2026-12-22.)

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
- **Refresh** copies `auth_methods` unchanged. It never extends or ends a raise,
  and neither does a replay.
- **Enrolling** a second factor also raises the session it was enrolled in.
- **Losing a factor.** Removing a second factor makes the account's other sessions
  basic. A support reset ends them.
- **One session only.** Other sessions stay as they were. Sites that share a
  session share its raise.
- **The check.** The product's guard on each area calls `require_second_factor`.
  It reads the stored session on every request, never a token claim.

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
| `auth.mfa_enrolment_closed` | Area: none is enrolled, and [first enrolment](#flow-first-enrolment-from-an-emailed-code) is closed |
| `auth.2fa_not_set_up` | Raising with a method that is not enrolled |
| `auth.2fa_invalid` | Wrong, old or used code |
| `auth.challenge_invalid`, `auth.passkey_*` | As for [passkeys](#flow-passkeys) |
| `auth.forbidden` | An emailed code the policy does not accept here |
| `auth.rate_limited` | The hourly cap on guesses, shared with sign-in |
| Session refusals, `auth.account_suspended`, `auth.account_deleted` | The session or account is no longer good |

| Attack | Stopped by |
| --- | --- |
| Stolen mailbox used to open an area | An emailed code alone only starts a basic session |
| Copied tokens used after the owner raises the session | The raise rotates the refresh token, so an old copy ends the session at its next use outside the replay window. A copied access token shares the raise until it expires, 15 minutes by default: the cost already accepted for [session-scoped access tokens](#jwt-and-session-contract) |
| Guessing codes from a basic session | One hourly cap per account, for sign-in and raising together |
| Finishing someone else's challenge | Tied to account, session and site |
| Raising while being suspended or losing a role | Account lock, and the session must still be live |
| Raised session left open | The raise lapses; shared devices also have idle and end times |
| An area without a guard | Underlay cannot see routes. The product tests every route in each area with a basic session |

### Flow: first enrolment from an emailed code

Under `ForAreas` a person may have no password, so an emailed code is all they can
show when they enrol their first second factor. If their role opens areas, that
is only allowed for a limited time.

States: `closed` → `open` → `enrolled`, or `closed` again when time runs out.

1. The product grants the role and calls `open_factor_setup` in the same
   transaction. It emails the person. With no second factor on the account, it
   opens enrolment for 7 days. Otherwise enrolment stays closed, and it returns
   what is there with dates, which the product shows to whoever is granting the
   role.
2. The person signs in with an emailed code. Within the 15 minutes of a fresh
   sign-in, they enrol an authenticator or passkey.
3. In one transaction, with the account locked: check that enrolment is open and
   nothing is enrolled, store the factor, close enrolment and raise the session.
4. The person is told by email. The product hears through `changed` and must tell
   whoever granted the role, because a mailbox thief can delete the email.
5. If time ran out, support checks identity and calls `open_factor_setup` again.
   Nothing else reopens it: not a role change, and not a two-factor reset.

An account whose policy says `factor_setup: AnyTime`, for people with no areas,
can enrol whenever a fresh sign-in allows.

| Refusal | When |
| --- | --- |
| `auth.mfa_enrolment_closed` | Enrolment was never opened, or time ran out |
| `auth.mfa_required` | Something is enrolled already, so that must be proved |
| `auth.recent_sign_in_required`, `auth.email_not_verified` | As for adding any method |

| Attack | Stopped by |
| --- | --- |
| Mailbox stolen after the person enrolled | A second factor is needed for every later change |
| Mailbox of someone who never enrolled | Enrolment closes after 7 days |
| Thief and owner enrolling at once | Account lock; one wins and the other is refused |
| Factor planted before the role was granted | Existing factors are shown to whoever grants the role |
| Removing the factor to start again | The last one cannot be removed, and removal never reopens enrolment |

**What risk remains.** Someone who holds the mailbox while enrolment is open, and
acts first, gets the role's areas until somebody acts on the notice. So does
someone whose earlier planted factor is not questioned at the grant. A product
that cannot accept this checks the enrolled factor with the person before it
grants the role.

### Flow: Google

States: `started` (15-minute challenge) → `returned` → `signed in` or `linked`,
or `refused`, `expired`.

Finish claims the challenge, swaps the code with Google and reads the profile.
A known Google ID signs in to its account. An unknown one joins the account with
the same Google-verified address, or creates one through the product's gate.

If that address was not yet verified on the account, this is its first proof, and
the [unproved-address rule](#flow-email-entry-with-or-without-an-account) applies
before the link is checked or added. It all happens in the sign-in transaction,
so a refusal joins, verifies and removes nothing.

Refusals: `auth.challenge_invalid`, `auth.oauth_error`,
`auth.oauth_access_denied`, `auth.oauth_already_connected`, `auth.2fa_required`
(authenticator enrolled, or the policy needs more), `auth.account_suspended`,
`auth.account_deleted`, `auth.rate_limited`, `auth.bad_request` (Google is not set
up), and the product's creation refusals.

| Attack | Stopped by |
| --- | --- |
| Feeding someone another person's Google reply | One-use state value and PKCE, checked before anything else |
| Joining an account through an unverified Google address | Only an address Google marks verified can join or create |
| Setting up an account on someone's address, then waiting for them to use Google | First proof of the address removes the older password, passkeys, links and sessions |
| One Google account on two accounts | Google ID is unique across the product |
| Swapping the linked Google account | On a verified address, an existing link must match the Google ID |

### Flow: recovery

States: `locked out` → `proved another way` or `identity checked by support` →
`method replaced` → normal sign-in. Recovery itself never gives a session.

| Lost | Way back |
| --- | --- |
| Password | Reset by code |
| Authenticator | Recovery code, email fallback if allowed, or support reset |
| Passkey | Any other method |
| Mailbox | Sign in another way and [change the address](#flow-adding-removing-and-changing-methods), or support |
| Everything | Support, after the product's own identity check |

Support functions: unlock, reset two-factor (optionally passkeys), reopen first
enrolment, change the address, send a reset code, end sessions. They run inside
the product's admin transaction with the account locked. The product checks who
may do it and writes the reason and audit row in that transaction. Each returns
what it changed. A two-factor reset ends every session. There is no function that
signs support staff in as someone else.

A support address change leaves the new address unverified, ends every session and
sends the old address a notice. The person's first proof of it clears older
methods, under the
[unproved-address rule](#flow-email-entry-with-or-without-an-account). If an
authenticator is on, or areas need a new first enrolment, support resets or
reopens that too.

Self-service refusals are those of the flow used: passwords, two-factor or codes.
Support functions refuse with:

| Refusal | When |
| --- | --- |
| `auth.user_not_found` | No such account |
| `auth.account_suspended`, `auth.account_deleted` | Reset code for an account that may not reset |
| `auth.rate_limited` | Reset code over the account's hourly send limit |
| `auth.email_change.same_address`, `.address_unavailable` | New address is the current one, or cannot be used |

Unlock, two-factor reset and ending sessions succeed when there is nothing to do.
The product's admin route decides what its staff see, and keeps its own codes for
"not allowed to do this".

| Attack | Stopped by |
| --- | --- |
| Talking support into a reset | Identity check is the product's job. The reset gives no session, ends existing ones and emails the person |
| Support staff resetting a higher role | The product checks rank before calling, under the same lock |
| Rogue support staff taking an account | They never see a code, password or token. Reason and audit row commit with the change or nothing does |
| Reset by code after stealing a mailbox | Reset gives no session, and an authenticator stays on. A policy that accepts email in its place gives that protection up |
| Guessing or reusing a recovery code | Same limits as authenticator codes; one use |
| Flooding someone with reset codes | Per-address and per-account send limits |

### Flow: adding, removing and changing methods

States of an action proof: `earned` → `used` or `expired`. States of an address
change: `proof claimed, code sent to new address` → `changed`, or `expired`, `used up`.

- **With a second factor on the account,** a fresh sign-in or action proof counts
  only if it was made with a passkey, that second factor, or an emailed code where
  the policy accepts email in its place. Asking for a proof by a method that does
  not count is `auth.forbidden`. A basic session under `ForAreas` is refused with
  `auth.mfa_required`. This covers every change below and a first password.
- **Add:** verified address, plus a fresh sign-in or action proof. The other
  sessions stay. The person is told by email. A first second factor may also need
  [enrolment to be open](#flow-first-enrolment-from-an-emailed-code).
- **Remove:** always an action proof, claimed in the same transaction as the
  removal, with the account locked. A refused removal leaves the proof usable.
  The person is told by email.
- **Last way in:** cannot be removed. An email code counts as a way in only if
  the policy allows email entry. Turning off an authenticator is exempt, because
  it is not a way in by itself.
- **Last second factor:** cannot be removed if the policy needs one that email
  cannot replace. Add another first.
- **Change address:** a fresh sign-in, an `email_change` action proof from a method
  already on the account, a code to the new address, and `If-Match` on the account.
  The old address gets a notice. (Tom, 2026-12-22.)

**The address-change proof.** The request claims the proof before any code is
sent, and opens a 10-minute challenge holding the session, the new address and the
code. Only that session can confirm.

If two rows fit, the lower one applies.

| The person has | Proof |
| --- | --- |
| Only emailed codes or Google | A code to the old address, then one to the new |
| A password or passkey | Either, or a code to the old address |
| A second factor | A passkey, authenticator or recovery code. A code to the old address only where the policy accepts email in its place |
| No access to the old mailbox | Another method from the row that fits |
| No working method | None. Support checks identity and changes the address |

Action proofs live 5 minutes, work once, and are tied to account, purpose and
the session that earned them. A password reset proof has no session.

| Refusal | When |
| --- | --- |
| `auth.recent_sign_in_required` | Sign-in is not fresh and no proof was sent |
| `auth.sensitive_action.proof_invalid` | A proof was sent, or is required, and is missing, old, used, or for another account, purpose or session |
| `auth.email_not_verified` | Adding a method before the address is verified |
| `auth.mfa_required`, `auth.mfa_enrolment_closed` | A second factor must be proved first; first enrolment is not open |
| `auth.sign_in_method.last_method` | Removing the last way in |
| `auth.last_mfa_factor` | Removing the last second factor the policy needs |
| `auth.oauth_not_connected` | No Google link to remove |
| `auth.email_change.not_allowed` | The policy says no |
| `auth.email_change.same_address`, `.address_unavailable` | New address is the current one, or cannot be used |
| The [one-time code](#flow-one-time-codes) refusals | Address change: code is wrong, missing, old or used up, over the send limit, or not sent |

Removing a passkey or authenticator that is not there succeeds, changes nothing
and leaves the proof usable. Someone else's passkey gets the same reply.

A missing `If-Match` gets the product's usual 428 reply, and a stale one 412.

| Attack | Stopped by |
| --- | --- |
| Stolen session adds, removes or changes a method | Fresh sign-in or a proof the session alone cannot give; notice by email |
| Reusing a proof, or one from another session | One conditional claim tied to account, purpose and session |
| Two removals at once leaving no way in | Account lock; the check runs under it |
| Removing another person's passkey | Looked up by account and passkey together |
| Moving the account to a stranger's address | A proof from a method already on the account, a code to the new address, and a notice to the old one |
| Mailbox thief changing methods on an account with a second factor | An emailed code does not count there unless the policy says so |
| Finding accounts through address change | One "cannot be used" refusal, which never says why; hourly send limit |
| Two people claiming one address | Unique address index; the loser is refused and nothing changes |
| Changing the address with a code sent to an older choice | The code works only for the address it was sent to |

### Flow: session limits and ending sessions

States: `live` → `expired` or `ended` (with a reason). Neither comes back.

- A session is **live** only if all of these hold: it is active, its refresh
  token has not expired, its latest end has not passed, and it is inside its idle
  time. One shared SQL condition says this. The limit, refresh, session list and
  counts all use it.
- Latest end is `absolute_expires_at`, or `created_at` plus the setting when
  null. Idle time runs from `last_used_at`; null means no idle limit.
- The policy gives a limit per account. Over it, the oldest live session is
  signed out with reason `session_cap_exceeded`. The new one never is. A session
  that is no longer live takes no place and never pushes out a live one.
- Refresh rotates one row and is never a new session. Rotation and replay rules
  are in [JWT and session contract](#jwt-and-session-contract).
- Shared devices set their own latest end and idle time. `last_used_at` moves
  only at refresh, so idle time is accurate to one access-token life (15 minutes
  by default). An idle setting must be at least twice that life, or a session in
  use would look idle.
- An access token never outlives the session's latest end.
- Changing roles ends the account's sessions. The product calls `roles_changed`
  in the same transaction. A role may be limited to one part of the product, such
  as one club. Underlay sees only role names: the product adds the limits to its
  replies and enforces them. Changing a limit is a role change too.
- Suspending or deleting an account ends its sessions in the same transaction.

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
| `auth.rate_limited` (429) | Correct password while locked. `Retry-After` header and `retry_after_seconds` give the seconds left |

There is no separate "locked" code. Rust keeps `AccountLocked`, which already
maps to `auth.rate_limited`.

Every attempt is recorded. Many failures or many accounts from one IP raise an
alert, with a cooldown. So does a correct password on a suspended account.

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
- An account with several roles gets the strictest answer to each rule, with one
  exception: a role that needs a second factor only in its areas adds nothing to
  the sign-in rule. `Always` wins if any role says it, then `ForAreas`, then
  `WhenEnrolled`. Ordinary pages stay open and the area guard does the rest.
- Inviting staff is: product creates the account with no credentials, then sends
  a reset code. First use verifies the address.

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
| A new role nobody wrote a policy for | Unknown role gets the strictest policy |
| Taking over an invitation | It is a reset code: one use, 10 minutes, to the invited mailbox. The second factor still applies |
| Taking over a staff mailbox | Once an authenticator is enrolled, an emailed code is not a second factor. See [two-factor](#flow-two-factor) |

### Stored Shapes

These are the hardest to change after launch, so they are fixed first.

**Names.** `auth.users` stays, and the rest are singular: `auth.credential`,
`auth.totp_credential`, `auth.session`, `auth.state`, `auth.email_code`,
`auth.verification_session`, `auth.login_attempt` and `auth.security_alert_event`,
plus `auth.rate_limit_counters`. The canonical migration uses plural names today
and renames. There are no table-name settings, so the SQL can be fixed and tested
once.

**Growing safely:**

- New columns are nullable or have a default, so the previous build keeps
  working.
- Lists that will grow, such as purposes and session proofs, are checked in Rust,
  not by a database `CHECK`.
- Product facts go in product tables keyed by account ID. A product column on
  `auth.users` is allowed if it has a default. Underlay never reads or writes it.
- Underlay ships numbered migrations. Products copy them into their own
  migration folder. At start-up a schema check lists anything missing and stops.

**Moving from the plural names.** Step 1 does all of this in one migration:

- Rename `credentials`, `sessions`, `auth_state`, `verification_sessions`,
  `login_attempts` and `security_alert_events` where they exist. Create what is
  missing.
- Add any missing `auth.users` columns from the table below.
- Replace a unique index on `lower(email)` with the one below. First count
  addresses that would clash, or that hold capitals outside `A`–`Z`.
- Copy a product's own second-factor columns on the session into `auth_methods`.
  Drop them once nothing reads them.
- `email_verified_at` starts empty, so the next emailed sign-in counts as a
  [first proof](#flow-email-entry-with-or-without-an-account) and clears older
  passwords and passkeys. Fill it only from evidence that a code was used at that
  address.

A rename is the one change here that the previous build cannot run on. A product
with no live users goes back by resetting its data. One with live users agrees
another way back before it starts.

#### Accounts: `auth.users`

| Column | Notes |
| --- | --- |
| `id`, `email`, `status`, `created_at`, `updated_at` | As today. Address unique on `lower(email COLLATE "C")`; trimmed, and only `A`–`Z` folded |
| `suspension_reason` | As today. Product text |
| `email_verified_at`, `provider_verified_email` | As today |
| `failed_login_count`, `lockout_until` | As today |
| `factor_setup_until` | New, null. [First enrolment](#flow-first-enrolment-from-an-emailed-code) is open until then |

That is the whole Underlay-owned set. `role` and `display_name` are not in it.

**Role.** Underlay's first migration gave `auth.users` a `role` column with a
default and a list of role names from one product. Step 1 drops that default, that
list and the `NOT NULL`. After it, no role name is left in the canonical schema or
in any query a flow runs. Underlay does not drop the column, because that could
lose a product's data, and the schema check does not ask for it.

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

Unchanged, plus one unique index on the Google user ID. At most one password,
authenticator and Google link per account, and any number of passkeys.
`secret_encrypted` holds a password hash or a value in the `enc:v1:` format.

Grows by: a new `type` value and, if needed, a side table like
`totp_credential`. The `enc:` version allows a new key or cipher without a new
column. The password hash carries its own settings, so it can be strengthened at
the next sign-in.

#### Challenges

| Table | Holds | Change |
| --- | --- | --- |
| `auth.email_code` | Every emailed code: `id`, `user_id` (null for `entry`), `email`, `purpose`, `code_hash`, `attempts`, `max_attempts`, `expires_at`, `used_at`, `created_at` | New. Replaces any older email-code tables |
| `auth.state` | Sign-in, passkey, authenticator set-up, Google and address-change steps in progress | None |
| `auth.verification_session` | Action proofs | Adds `session_id`, null for a reset proof, which has no session. Allows method `password`. Allows `verified_email` for any emailed code. Step 1 drops every `CHECK` that lists purposes or ties `verified_email` to one purpose |
| `auth.rate_limit_counters` | All send and guess limits | Also replaces older hourly tables. Addresses in keys are keyed hashes |

`auth.email_code` has two unique indexes on live rows: purpose plus folded
address where `user_id` is null, and purpose plus account where it is not.

Grows by: a new purpose needs no migration. A text-message code would add a
`channel` column with default `email`. All rows here expire within 15 minutes,
so a later redesign loses only codes in flight.

#### Sessions: `auth.session`

Existing columns stay. `is_active` stays for existing readers, with a `CHECK`
that it agrees with `status`. New columns:

| Column | Type | Use |
| --- | --- | --- |
| `auth_methods` | `JSONB`, default `[]` | Proofs used, as `{method, at}`: at sign-in, then each raise. Empty means an older session, which is basic |
| `authenticated_at` | `TIMESTAMPTZ`, null | Last full sign-in or raise. Null falls back to `created_at` |
| `absolute_expires_at` | `TIMESTAMPTZ`, null | Latest end. Null falls back to the setting |
| `idle_timeout_secs` | `INTEGER`, null | Null means no idle limit. Counted from `last_used_at` |
| `device_kind` | `TEXT`, default `personal` | `personal` or `shared` |

Grows by: further nullable columns. Employer or centre choice inside a session is
product state keyed by session ID.

#### Records

`auth.login_attempt` and `auth.security_alert_event` stay as they are. A product's
own evidence, link and claim tables stay its own, even inside the `auth` schema.
It writes them from its product steps.

How long rows are kept is a product setting. Underlay supplies the batched
clean-up and removes expired challenges on its own. A product with a privacy
register adds `auth.email_code` to it in step 1 and removes the replaced tables in
step 11.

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
may not.

```rust
/// What the product supplies. `conn` is the flow's open transaction.
#[async_trait]
pub trait AccountProduct: Send + Sync + 'static {
    /// The product's sign-up answers: age, terms, invitation code.
    type SignUp: DeserializeOwned + Send + Sync;

    /// Current roles. Called with the account row locked.
    async fn roles(&self, conn: &mut PgConnection, account: Uuid)
        -> AuthResult<Vec<String>>;

    /// Rules for those roles. Pure, so it can be tested as a table.
    fn policy(&self, roles: &[String]) -> SignInPolicy;

    /// The address is already proved. Refuse with the product's own code.
    async fn may_create(&self, conn: &mut PgConnection, who: &ProvedIdentity,
        answers: Option<&Self::SignUp>) -> Result<(), ProductRefusal>;

    /// Fill product columns, profile and events. An error undoes the account.
    async fn created(&self, conn: &mut PgConnection, account: Uuid,
        who: &ProvedIdentity, answers: Option<&Self::SignUp>) -> AuthResult<()>;

    /// Every new session. For evidence and funnel rows. Default: nothing.
    async fn signed_in(&self, conn: &mut PgConnection, event: &SignedInEvent)
        -> AuthResult<()> { Ok(()) }

    /// Method added or removed, password or address changed, session raised, or
    /// sessions ended by their owner. For audit rows. Default: nothing.
    async fn changed(&self, conn: &mut PgConnection, event: &AccountEvent)
        -> AuthResult<()> { Ok(()) }

    /// A security alert was stored. For audit rows. Default: nothing.
    async fn security_alert(&self, conn: &mut PgConnection, alert: &SecurityAlert)
        -> AuthResult<()> { Ok(()) }
}

/// Who is asking. Every event a request causes carries it.
pub struct Caller {
    pub request_id: String,
    pub ip: Option<IpAddr>,          // already resolved
    pub user_agent: Option<String>,
    pub origin: Option<String>,      // needed for passkeys
    pub device: DeviceKind,          // Personal | Shared
}

pub struct ProvedIdentity {
    pub email: String,
    pub method: Method,
    pub display_name: Option<String>, // from Google; a suggestion, not proved
}

/// `SignedIn` carries the last three as well.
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

/// Renders and sends one message. Called after commit.
#[async_trait]
pub trait AccountMailer: Send + Sync + 'static {
    async fn send(&self, message: AccountMessage) -> Result<(), MailError>;
}

pub struct SignInPolicy {
    pub password: bool,
    pub passkey: bool,
    pub email_entry: bool,
    pub google: bool,
    pub second_factor: SecondFactor,        // WhenEnrolled | Always | ForAreas
    pub factor_setup: FactorSetup,          // WhileOpen (has areas) | AnyTime
    pub email_as_second_factor: EmailFactor, // Never | WithoutAuthenticator | Always
    pub change_own_email: bool,
    pub session_limit: Option<NonZeroU32>,
}

pub enum SignIn {
    Done(SignedIn),                  // account, session, tokens, raised or basic
    NeedsSecondFactor(PendingLogin), // challenge ID and the choices
}

pub enum FlowError {
    Refused(Refusal),         // fixed list: code, reason, HTTP status, retry time
    Product(ProductRefusal),  // the product's code, status and message
    NotSent,                  // the message could not be sent
    Unavailable(AuthError),   // storage or provider failure
}
```

`Accounts<P>` is built once from pool, keys, settings, product and mailer.
Each method takes a `Caller`:

- `email_entry_start`, `email_entry_finish`
- `password_sign_in`, `second_factor`, `second_factor_by_email`
- `passkey_start`, `passkey_finish`, `google_start`, `google_finish`
- `raise_start`, `raise_finish`, and `require_second_factor` for guards
- `refresh`, `sign_out`, `sign_out_everywhere`, `sessions`, `end_session`
- `request_code`, `prove` (gives an action proof)
- `set_password`, `reset_start`, `reset_verify`, `reset_finish`
- `add_*` and `remove_*` for passkey, authenticator and Google; `change_email_*`
- `google_status`: linked or not, address and date; never tokens
- `in_tx` forms for the product's admin work: `create_account`, `suspend`,
  `roles_changed`, `open_factor_setup`, `change_email`, `unlock`,
  `reset_two_factor`, `end_sessions`

The `in_tx` forms return what they changed, so the product can audit it: whether
the account was locked, which factors were removed or found, how many passkeys, and
the IDs of the sessions ended.

Two helpers are exported for a product's own queries: the address folding, and the
check that an address is free.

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
- `AccountMessage` hides the code when printed for debugging. A public flow never
  returns `NotSent`; see [failed sends](#refusal-codes).

`AccountMailer` sends through `send_code` once
[contract 061](061-message-delivery-and-consent.md#queue) has landed.

#### Web

The feature `accounts-http` adds Axum handlers with fixed request and reply
types. The product mounts the ones it wants at its own paths, or writes its own
handler around the same method. A product with live clients keeps its paths, field
names and error codes (see [Refusal codes](#refusal-codes)), so its web apps work
before and after each step.

What a browser gets:

- **Signed in:** `access_token`, `session_id`, expiry, `user` (`id`, `email`,
  `email_verified`), `roles`, `auth_outcome` (`signup` or `signin`),
  `second_factor` (`enrolled`, `proved_at`, `until`), plus any fields the product
  adds. A raise and a refresh reply in the same shape, without `auth_outcome`. The
  refresh token goes only in an `HttpOnly`, `Secure` cookie. It appears in the
  body only when a non-browser client asks with `X-Auth-Token-Mode: body`.
- **Second factor needed:** `login_state_id` and the choices.
- **Refused:** the usual error envelope with a stable code and, for limits, the
  wait.
- **Methods list:** kinds, labels and dates. Never secrets, hashes or credential
  IDs.

On a shared device the cookie has no `Max-Age`, so it goes when the browser
closes.

In TypeScript, `client/accounts` adds typed calls for each handler and
`runtime/accounts` adds page-free state for each flow: step, busy, refusal and
resend timer. `client/session` stays the only owner of tokens. Pages stay in the
product. `LoginPage` and `ForgotPasswordFlow` stay as optional shells over the
same state.

### Four Unlike Apps

These invented apps test the seam. They are not planned products.

| | Lantern Courses: online courses | Fernmark Awards: certification | Tidewell Rota: workplace | Northfold Clubs: membership body |
| --- | --- | --- | --- | --- |
| People | Learners, staff | Learners, assessors, centre staff | Workers, managers, on shared tablets | Members, some of them also officers |
| Creation | Anyone who confirms their age | Learners by centre list; assessors by invitation | Only invited addresses | Only people already on the register |
| `may_create` | Age confirmed | Address is on a centre's list | Live invitation for the proved address | Always refuses; the product creates accounts |
| Ordinary policy | Email entry, Google, limit 2 | Email entry, limit 3 | Email entry, no Google | Email entry, `ForAreas`, `AnyTime` |
| Higher-trust policy | Staff: `Always` | Assessor and staff: `Always`, email never | Manager: `Always` | Officer: `ForAreas`, `WhileOpen`, email never |
| Several roles | One per account | Learner and assessor at once: strictest rule wins | One per employer | Officer of one or more clubs; club kept by the product |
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
- **Roles are a list and policy is a function**, so no role name appears in
  Underlay's SQL.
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
| Code life, guesses, sends per hour | 10 minutes, 5, 5 | 15 minutes, 5 and 10 at most |
| Action proof life; fresh sign-in | 5 minutes; 15 minutes | 15 minutes at most each |
| How long a raise lasts | 12 hours | 15 minutes to 24 hours |
| First enrolment stays open | 7 days | 1 hour to 14 days |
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
- each product step failing: nothing is left behind and the code still works
- role change and suspension racing a sign-in, a refresh and a raise
- raising by each method: opens areas in that session only; the old refresh token
  stops working after the replay window; refresh and replay neither extend nor end
  it; it lapses to basic without ending the session
- a basic session under `ForAreas` cannot add, remove or change anything once a
  second factor is on the account, including with a proof from an emailed code
- a raise cannot be used as an action proof, nor an action proof as a raise
- roles where one needs a second factor in its areas: ordinary sign-in is unchanged
- first enrolment: refused before the grant and after the time limit; two at once
  give one factor; it closes on success; only `open_factor_setup` reopens it; the
  notice and the product event are sent
- the last second factor cannot be removed when the policy needs one
- two sites with one RP ID: a passkey from one works on the other; each ceremony,
  started on one and finished on the other, is refused and used up, in both
  directions, and also when only the signed origin differs
- address change: each row of its proof table, and confirm from another session
- migration from the plural names, with a nullable display name and no role column
- each product hook gets the fields listed in the seam; a failing alert hook does
  not change the reply
- first proof of an address, by each of email entry, reset and Google: an older
  password, passkey, Google link and session are all gone, and none of them signs
  in again
- the same with an authenticator enrolled: email entry and Google are refused and
  nothing is verified, joined or removed; a reset leaves the authenticator on
- Google joining an account whose address is already verified removes nothing. A
  Google address that differs from the account's verifies nothing
- an action proof from another session, account or purpose is refused
- adding each method without a fresh sign-in is refused
- latest end and idle time on refresh, including the replay window
- session limit with an ended, idle and past-its-end session present: none counts,
  and no live session is pushed out
- same code finished twice: one session, one refusal. Email code and Google
  racing for a new address: one account, each proof used once
- every support function: rolls back with the product's transaction, refuses a
  missing or deleted account, and does nothing harmful when repeated
- support two-factor reset ends sessions and brings back first set-up; a support
  reset code obeys the send limit
- lockout: the locking attempt and later wrong ones look the same; a correct
  password gets 429 and the seconds left; reset, unlock and success each clear
  the count; passkey, email entry and reset work while locked
- recovery codes: one use, also when two arrive at once; count towards the limits
- email fallback: refused when the policy says no, including `WithoutAuthenticator`
  once one is enrolled; the old challenge stops working
- first set-up: gives no session until a method is added, and is refused once one
  is enrolled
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
- schema check: missing column, missing index, plural names
- each product's previous build against the new schema, for each migration except a
  rename
- a browser test of each flow with a virtual passkey device

### Security Review

A reviewer who did not write the code does both reviews. Findings are fixed or
accepted by Tom. A serious finding stops the next step.

**Review A, before step 1 is merged.** Stored shapes, the proofs table, the seam
and lock order, read from step 1's change and this contract. Step 1 is not merged,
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
4. The [unproved-address rule](#flow-email-entry-with-or-without-an-account).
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
data: its own auth tests pass, a person signs in by each method, and the way back
is tried. If a hosted environment exists by then, use it as well.

**The way back** is the same each time: redeploy the product's previous build. It
works because a step only adds to the schema or loosens it, keeps paths, replies,
tokens and cookies the same, and drops no table until step 11. Sessions survive in
both directions. No second code path or switch is kept in the product. The rename
in step 1 is [the exception](#stored-shapes).

**Compare before and after each step:** sign-ins and refusals by method, server
errors on auth routes, sessions ended by reason, codes sent against codes used.

**Before step 1 is merged,** [Review A](#security-review) closes.

| Step | Underlay adds | The product |
| --- | --- | --- |
| 1. Shapes | Migration, types, schema check, singular names | Counts first: `is_active` against `status`, repeated Google IDs, clashing addresses. Migrates. Confirms every environment has an encryption key |
| 2. Sessions | Session function, limit, policy, refresh, sign out, stored raises and the area check, session clean-up | Every sign-in path calls it. Role changes end sessions. Area guards use the check |
| 3. Codes | One code store, action proofs, mailer, code clean-up | Moves every code except email entry, including its own `product.*` purposes |
| 4. Email entry | Email entry, creation steps, unproved-address rule, address helpers | Moves its creation work into product steps. Closes any other self-service registration |
| 5. Password sign-in | Password, lockout, alerts, second step, email fallback | Supplies its policies |
| 6. Authenticator | Set-up, recovery codes, secret encryption, raise by code, first enrolment | Set-up and turning off. Calls `open_factor_setup` when it grants a role with areas |
| 7. Passkeys | Add, sign in, prove, raise, rename, remove, decoys, several sites | All passkey routes |
| 8. Account security | Set, change and reset password; change address; support functions | Web apps learn to ask for a proof first, then the server moves |
| 9. Google | Link, create, sign in, status, disconnect | Google routes |
| 10. Web | Handlers, typed calls, flow state | Its web apps use them. Pages stay |
| 11. Clean up | Retires replaced traits and the old email-code service. Breaking, so the closing release is a minor one | Drops the replaced code and limit tables, with their clean-up jobs and privacy entries |

At each step the product deletes its own copy of what moved. The file-by-file list
is in its own repository.

Notes:

- **Step 2** calls the session function from code Underlay does not own yet, so
  that code states which proofs it checked, for sign-in and for raises. That trust
  ends at step 9.
- **Steps 3 and 4:** codes sent by one build are unknown to the other. Around a
  release or a way back, a person may need a new code. Hourly counts restart
  once.
- **Step 3:** a product's own address-change confirm reads `auth.email_code` until
  step 8 replaces it.
- **Step 4** adds the unproved-address rule and applies it to email entry. Reset
  joins it in step 8 and Google in step 9.
- **Step 4, other registration routes.** Everything that calls one, including tests
  and scripts, moves first in a change of its own. A product may have closed the
  route before this step; either order works.
- **Step 6, way back:** the previous build needs the encryption key, which step 1
  confirms. State helpers that passkeys and Google share stay in the product until
  step 9.
- **Step 6** opens first enrolment for authenticators. Until step 7, a product's
  own passkey code calls the same check.
- **Step 8** needs web apps able to ask for a proof before the server moves.
- **Step 11** starts once step 10 has passed its gate and Review B has no open
  serious finding. The dropped tables hold only expired codes and counts, so the
  way back is to create them empty.

Steps 3 and 5 carry the most risk: they touch every sign-in with a code or
password. Ship each alone.

### Effects on Consumers

- **Adopting a flow.** Foreign keys to `auth.users` keep working: its name, key and
  product columns do not change. Product queries that read `auth.session` and
  `auth.users` directly keep working too.
- **On the plural names.** Step 1 renames the tables and every query that uses
  them. `AuthStateStore` keeps its `auth.auth_state` default until step 11, so a
  product that has renamed passes `auth.state` itself.
- **Using only the parts.** Nothing changes before step 11. The provider,
  extractors, JWT, session service, credential modules and `RateLimitBackend` stay
  public.
- **Using the page shells.** `LoginPage`, `ForgotPasswordFlow` and
  `PasswordRequirements` keep working.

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
