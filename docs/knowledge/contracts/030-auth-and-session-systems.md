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

Source of the behaviour: Acowtancy at commit
`2b3eeaf5cdaed3dba80afe10885c332f9190bc1a`, crates `auth` and `db-auth` and the
shared auth routes. What works there is kept. Where a rule
here is stricter than the source, the rule here wins. The differences are tracked
with the build tasks, not in this public file.

### Words used here

| Word | Meaning |
| --- | --- |
| Proof | Something the person just showed: password, email code, authenticator code, recovery code, passkey or Google |
| Challenge | Short-lived server record waiting for a proof |
| Action proof | One-use permission for one sensitive action, earned with a proof |
| Fresh sign-in | A session whose last full sign-in was at most 15 minutes ago |
| Policy | The product's sign-in rules for one account, worked out from its roles |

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
   2026-10-08, for Acowtancy; now the shared rule.)
8. **Unknown means strict.** An unknown status cannot sign in. An unknown role
   gets the strictest policy.
9. **Limits live inside the flow.** A product cannot forget to add them to a
   route. Products may add their own on top.

### Which proofs start a session

The policy must allow the method. Then:

| Proof | Enough when |
| --- | --- |
| Passkey | Always. Underlay requires user verification, so it is device plus PIN or biometric |
| Email code | No authenticator is enrolled, and the policy does not always require a second factor |
| Google | Same as email code |
| Password | Same, and the request did not ask for a second factor |
| Password plus authenticator or recovery code | Always |
| Password plus email code | The policy accepts email as this account's second factor |

An action proof never starts a session.

### Flow: email entry, with or without an account

States: `none` → `code sent` → `signed in` (new or existing account), or
`expired`, `used up`, `replaced`.

1. Start: fold the address, count the send, replace any live code, send.
2. Finish: count the guess, check the code, then in one transaction claim it,
   find or create the account, mark the address verified and start the session.
3. New account: the product's gate runs before any row is written. A refusal
   leaves the code usable, so the person can answer and retry.
4. Two finishes racing to create one account: one creates, the other signs in.

Refusals: `auth.email_entry.invalid` for a wrong, expired or used code, a
disallowed role, and a suspended or deleted account;
`auth.email_entry.two_factor_required`; `auth.rate_limited`; the product's own
creation refusals.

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
- When email entry or a reset verifies an existing account's address for the
  first time, older passwords, passkeys, Google links and sessions are removed in
  that transaction, and the reply says so.
- A code used after a correct password verifies the address and removes nothing,
  because the same person has shown both.
- An authenticator is never removed this way. Email entry is refused as usual,
  and a reset leaves it on. Support sorts out the rest.

Verified means proved by a code or by Google for the address now on the account.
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

Refusals: `auth.email_totp.no_active_code`, `.code_expired`, `.invalid_code`,
`.too_many_attempts`, `.rate_limited`. They are visible only to someone already
signed in or past the password step. Public flows fold them into one refusal.

| Attack | Stopped by |
| --- | --- |
| Using a code for another purpose or account | Purpose and subject are part of the lookup |
| Locking someone out by asking for codes | A capped request sends nothing and leaves the live code working |
| Database error used to get free guesses, or to burn someone's guesses | The guess counts; on a storage failure the sign-in challenge's attempt is given back |
| Reading codes from storage or the mail queue | Only a hash is stored. The mail outbox holds no message body |

### Flow: passwords

- **Sign in.** Always run one hash check, even for unknown addresses. A wrong
  password is `auth.wrong_credentials` whatever the account's state.
- **First password.** Needs a verified address and a fresh sign-in or action
  proof. `auth.password.exists` if there is one already.
- **Change.** Needs the current password, or a `password_change` action proof.
- **Reset.** Request → code → action proof → new password. Completion locks the
  account, claims the proof, stores the password, clears lockout and ends every
  session, in one transaction. It never starts a session. A suspended account is
  refused unless its reason is on the product's list of ones a reset may lift.

Policy: trim outer spaces, minimum length and strength from settings, refuse
common passwords, optional breached-password check. Rules are checked before any
write.

| Attack | Stopped by |
| --- | --- |
| Password stuffing | Limits per address plus IP, lockout, IP alerts |
| Reset as an account finder | Same reply for every address |
| Old sessions after a change | Every change ends all sessions in the same transaction |
| Two changes at once | Update applies only to the password that was checked |

### Flow: passkeys

- **Add.** Start needs a verified address and a fresh sign-in or action proof.
  The challenge lives 15 minutes and is tied to the account and session.
- **Sign in.** Start with an address, or without one for the browser's own
  picker. Finish claims the challenge, checks the signature and starts the
  session.
- **Confirm an action.** Same check, but it gives an action proof.

Refusals: `auth.passkey_authentication_failed`, `auth.passkey_counter_regression`,
`auth.passkey_registration_failed`, `auth.passkey.not_found`.

| Attack | Stopped by |
| --- | --- |
| Fake site | Browser and server check the site origin; origins are an explicit list |
| Copied key | Signature counter going backwards is refused |
| Same key on two accounts | Credential ID is unique across the product |
| Stolen session adds a lasting way in | Adding needs a fresh sign-in or action proof |
| Finding out who has passkeys | An address without passkeys gets stable decoy credential IDs made with a server key. Decoys are not perfect: ID lengths differ between makers. The picker without an address stays available |

### Flow: two-factor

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
  Acowtancy does not need this, because its staff may use email.
- **Turn off.** Needs an action proof.

Refusals: `auth.2fa_required`, `auth.2fa_invalid`, `auth.backup_code_invalid`,
`auth.rate_limited`.

| Attack | Stopped by |
| --- | --- |
| Guessing six digits | 5 per challenge and an hourly cap per account, so new challenges don't help |
| Replaying a code | Last used time step only moves forward |
| Using a recovery code twice | Hash removed by conditional update |
| Skipping the step with a request flag | A flag can only ask for more, never less |
| Using first set-up to get round the rule | Offered only while nothing is enrolled. A support reset brings it back, so support checks identity first |
| Taking over the mailbox | Turning email fallback off for accounts with an authenticator. See [Q-003](../questions.md#q-003--should-an-emailed-code-stand-in-for-an-authenticator) |

### Flow: recovery

| Lost | Way back |
| --- | --- |
| Password | Reset by code |
| Authenticator | Recovery code, email fallback if allowed, or support reset |
| Passkey | Any other method |
| Mailbox | Sign in another way and change the address, or support |
| Everything | Support, after the product's own identity check |

Support functions: unlock, reset two-factor (optionally passkeys), send a reset
code, end sessions. They run inside the product's admin transaction with the
account locked. The product checks who may do it and writes the reason and audit
row in that transaction. A two-factor reset ends every session. There is no
function that signs support staff in as someone else.

### Flow: adding, removing and changing methods

- **Add:** verified address, plus a fresh sign-in or action proof. The other
  sessions stay. The person is told by email.
- **Remove:** always an action proof, claimed in the same transaction as the
  removal, with the account locked. A refused removal leaves the proof usable.
- **Last way in:** removing it is `auth.sign_in_method.last_method`. An email
  code counts as a way in only if the policy allows email entry. Turning off an
  authenticator is exempt, because it is not a way in by itself.
- **Change address:** fresh sign-in, code to the new address, `If-Match` on the
  account. Refused if the policy says so. The old address gets a notice.
  [Q-004](../questions.md#q-004--should-changing-an-email-address-need-more-than-a-fresh-sign-in)
  asks whether it needs more.

Action proofs live 5 minutes, work once, and are tied to account, purpose and
the session that earned them. A password reset proof has no session.
A missing or wrong proof is `auth.sensitive_action.proof_invalid`.

### Flow: session limits and ending sessions

- The policy gives a limit per account. Over it, the oldest live session is
  signed out with reason `session_cap_exceeded`. The new one never is.
- A session is live if it is active and its refresh token has not expired.
- Refresh rotates one row and is never a new session. Rotation and replay rules
  are in [JWT and session contract](#jwt-and-session-contract).
- A session can carry its own latest end time and idle time, for
  shared devices. Refresh checks both. Idle is measured at refresh, so it is
  accurate to one access-token life (15 minutes by default).
- Changing roles ends the account's sessions. The product calls `roles_changed`
  in the same transaction.
- Suspending or deleting an account ends its sessions in the same transaction.

| Attack | Stopped by |
| --- | --- |
| Many sign-ins at once to pass the limit | Account row lock |
| Promotion during sign-in | Roles and policy are read under the lock |
| Keeping a stolen refresh token alive | Reuse ends the session; fixed latest end time |
| Ending another person's session | Looked up by account and session together; same reply as not found |

### Flow: lockout

Five wrong passwords lock password sign-in for 15 minutes. Both are settings.
Lockout never blocks passkeys, email entry or reset, so a stranger cannot shut
someone out completely. A correct password while locked gets the wait time; a
wrong one gets the usual refusal. Reset and support unlock clear it.

Every attempt is recorded. Many failures or many accounts from one IP raise an
alert, with a cooldown. So does a correct password on a suspended account.

### Flow: staff sign-in

"Staff" is not an Underlay idea. The product returns a policy that says a second
factor is always required and email entry, Google and self-service address change
are off. Acowtancy's rules, including email as the staff second factor, are one
such policy.

- Policy comes from stored roles, never from the request.
- An account with several roles gets the strictest answer to each rule.
- A staff account using a disallowed way in gets the public refusal and its code
  is not used up.
- Inviting staff is: product creates the account with no credentials, then sends
  a reset code. First use verifies the address.

### Stored Shapes

These are the hardest to change after launch, so they are fixed first.

**Names and columns follow Acowtancy**, which has the live data: `auth.users`,
`auth.credential`, `auth.session`, `auth.state` and so on. The canonical
migration and the reference app use plural names today; they rename. There are no
table-name settings, so the SQL can be fixed and tested once.

**Growing safely:**

- New columns are nullable or have a default, so the previous build keeps
  working.
- Lists that will grow, such as purposes and session proofs, are text checked in
  Rust, not a database `CHECK`.
- Product facts go in product tables keyed by account ID. A product column on
  `auth.users` is allowed if it has a default. Underlay never reads or writes it.
- Underlay ships numbered migrations. Products copy them into their own
  migration folder. At start-up a schema check lists anything missing and stops.

#### Accounts: `auth.users`

| Column | Notes |
| --- | --- |
| `id`, `email`, `status`, `created_at`, `updated_at` | As today. Address unique on `lower(email COLLATE "C")`; trimmed, and only `A`–`Z` folded |
| `suspension_reason` | As today. Product text |
| `email_verified_at`, `provider_verified_email` | As today |
| `failed_login_count`, `lockout_until` | As today |
| `role`, `display_name` | Product columns. `display_name` gains a default of `''`; the product's creation step fills it in the same transaction |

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
| `auth.email_code` | Every emailed code: `id`, `user_id` (null for `entry`), `email`, `purpose`, `code_hash`, `attempts`, `max_attempts`, `expires_at`, `used_at`, `created_at` | New. Replaces `email_entry_challenge` and `email_totp_code` |
| `auth.state` | Sign-in, passkey, authenticator set-up and Google steps in progress | None |
| `auth.verification_session` | Action proofs | Adds `session_id`; allows method `password`; `verified_email` allowed for any emailed code; `purpose` list moves to Rust |
| `auth.rate_limit_counters` | All send and guess limits | Also replaces the two hourly tables. Addresses in keys are keyed hashes |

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
| `auth_methods` | `TEXT[]`, default `{}` | Proofs used. Empty means an older session |
| `authenticated_at` | `TIMESTAMPTZ`, null | Last full sign-in. Null falls back to `created_at` |
| `absolute_expires_at` | `TIMESTAMPTZ`, null | Latest end. Null falls back to the setting |
| `idle_timeout_secs` | `INTEGER`, null | Null means no idle limit |
| `device_kind` | `TEXT`, default `personal` | `personal` or `shared` |

Grows by: further nullable columns. Employer or centre choice inside a session is
product state keyed by session ID.

#### Records

`auth.login_attempt` and `auth.security_alert_event` stay as they are.
`auth.email_entry_outcome`, `auth.email_entry_session_evidence`,
`auth.legacy_user_link` and `auth.legacy_claim_email_rate_limit` become
Acowtancy's own tables, written from its sign-in step.

How long rows are kept is a product setting. Underlay supplies the batched
clean-up and removes expired challenges on its own.

### The Seam

| Underlay | Product |
| --- | --- |
| Flows, refusals, limits, tables, clean-up | Which methods and limits apply to which role |
| Tokens, cookies, request and reply types | Route paths, which routes exist, CORS |
| What a message is for, and its code | Wording, templates, sender |
| Asking "may this account be created?" | Age, terms, invitations, allowed domains |
| Telling the product an account or session started | Profiles, claiming old accounts, seats, funnel counts |
| Support functions | Who may use them, reasons, audit rows |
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

    /// Method added or removed, password or address changed. For audit rows.
    async fn changed(&self, conn: &mut PgConnection, event: &AccountChange)
        -> AuthResult<()> { Ok(()) }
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
    pub second_factor: SecondFactor,        // WhenEnrolled | Always
    pub email_as_second_factor: EmailFactor, // Never | WithoutAuthenticator | Always
    pub change_own_email: bool,
    pub session_limit: Option<NonZeroU32>,
}

pub enum SignIn {
    Done(SignedIn),                  // account, session, tokens, new or existing
    NeedsSecondFactor(PendingLogin), // challenge ID and the choices
}

pub enum FlowError {
    Refused(Refusal),         // fixed list: code, HTTP status, retry time
    Product(ProductRefusal),  // the product's code, status and message
    Unavailable(AuthError),   // storage or provider failure
}
```

`Accounts<P>` is built once from pool, keys, settings, product and mailer.
Each method takes a `Caller` (resolved client IP, user agent, `personal` or
`shared` device):

- `email_entry_start`, `email_entry_finish`
- `password_sign_in`, `second_factor`, `second_factor_by_email`
- `passkey_start`, `passkey_finish`, `google_start`, `google_finish`
- `refresh`, `sign_out`, `sign_out_everywhere`, `sessions`, `end_session`
- `request_code`, `prove` (gives an action proof)
- `set_password`, `reset_start`, `reset_verify`, `reset_finish`
- `add_*` and `remove_*` for passkey, authenticator and Google; `change_email_*`
- `in_tx` forms for the product's admin work: `create_account`, `suspend`,
  `roles_changed`, `unlock`, `reset_two_factor`, `end_sessions`

Rules:

- Product steps get the open connection for their own writes. They must not
  commit, call out over the network, or lock another account.
- Slow or outside work, such as claiming an old account, runs after commit and
  must be safe to repeat.
- `SignInPolicy::default()` is the strict one. `email_as_second_factor` defaults
  to `Never`.
- `Refusal` is non-exhaustive and carries a code, so nothing sorts errors by
  message text.
- `AccountMessage` hides the code when printed for debugging. A failed send is
  logged and does not change a public reply.

#### Web

The feature `accounts-http` adds Axum handlers with fixed request and reply
types. The product mounts the ones it wants at its own paths, or writes its own
handler around the same method. Acowtancy keeps its `/v1/auth/*` paths, field
names and error codes, so its web apps work before and after each step.

What a browser gets:

- **Signed in:** `access_token`, `session_id`, expiry, `user` (`id`, `email`,
  `email_verified`), `roles`, `auth_outcome` (`signup` or `signin`), plus any
  fields the product adds. The refresh token goes only in an `HttpOnly`,
  `Secure` cookie. It appears in the body only when a non-browser client asks
  with `X-Auth-Token-Mode: body`.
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

### Three Unlike Apps

The two invented apps test the seam. They are not planned products.

| | Acowtancy | Fernmark Awards: certification | Tidewell Rota: workplace |
| --- | --- | --- | --- |
| People | Learners, testers, staff | Learners, assessors, centre staff | Workers, managers, on shared tablets |
| Creation | Anyone 18 or over | Learners by centre list; assessors by invitation | Only invited addresses |
| `may_create` | Age confirmed | Address is on a centre's list | Live invitation for the proved address |
| Learner or worker policy | Email entry, Google, limit 2 | Email entry, limit 3 | Email entry, no Google |
| Higher-trust policy | Staff: second factor always, email allowed | Assessor and staff: second factor always, email never | Manager: second factor always |
| Several roles | One per account | Learner and assessor at once: strictest rule wins | One per employer |
| Employer or centre | Seats, product table | Membership, product table | Membership, product table |
| Product steps | Profile, welcome event, old-account claim, seats | Link to candidate record | Accept invitation |
| Devices | Personal | Personal, plus exam-room machines as shared | Shared: ends after 10 hours or 30 idle minutes |

What this shaped:

- **Invitations are product data.** An invitation link opens a page. It never
  signs anyone in; the emailed code does. A forwarded link is useless without
  the mailbox.
- **Creation is refused after the code**, so an uninvited stranger cannot learn
  who was invited.
- **Roles are a list and policy is a function**, so no role name appears in
  Underlay's SQL.
- **Shared devices** need end times on the session, not only in settings.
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
| Wrong passwords before lockout, and length | 5, 15 minutes | 3–10, 5–60 minutes |
| Code life, guesses, sends per hour | 10 minutes, 5, 5 | 15 minutes, 5 and 10 at most |
| Action proof life; fresh sign-in | 5 minutes; 15 minutes | 15 minutes at most each |
| Allowed methods, per policy | Password and passkey | At least one way in |
| Suspension reasons a reset may lift | None | Product text |

Bad settings stop start-up. Rate limits keep Acowtancy's present values.

### Proof

Existing Acowtancy tests move with the flow and must pass against Underlay's
version with the same assertions. A test may change its set-up, not what it
expects, unless a rule here is stricter.

| Tests in Acowtancy's `auth` crate | Cases | Move in step |
| --- | --- | --- |
| `session_cap_tests` | 9 | 2 |
| `local_hardening_tests` | 3 | 2, 5 |
| `email_totp_claim_tests`, `email_code_claims` | 9 + 7 | 3, 5 |
| `email_entry_tests` | 18 | 4 |
| `email_identity_tests`, `registration_prevalidation_tests` | 7 + 6 | 4 |
| `staff_mfa_tests` | 3 | 5 |
| `totp_login_claims` | 3 | 5 |
| `password_canonicalization_tests` | 12 | 5, 6, 8 |
| `oauth_and_passkey_hardening_tests` | 8 | 7, 9 |
| `sign_in_removal_tests` | 8 | 6–9 |
| `unregistered_persistence_tests` | 2 | 3. The adapter case goes with the adapters |

These stay in Acowtancy and must pass at every step, because they show its
product still works. Set-up may follow a moved table; expectations may not
change:

- HTTP: `auth_email_entry_http`, `auth_email_code_claim_http`,
  `auth_email_identity_http`, `auth_password_canonicalization_http`,
  `auth_registration_prevalidation_http`, `auth_staff_mfa_http`
- `legacy_claim`, `auth_maintenance`, and the Cream and Dairy auth tests

The registration tests are the exception: in step 4 they are pointed at email
entry followed by a first password.

New tests, in Underlay, on real Postgres:

- every row of the proofs table, for every policy value and enrolled method
- each product step failing: nothing is left behind and the code still works
- role change and suspension racing a sign-in and a refresh
- first verification of an address removes older credentials and sessions; with
  an authenticator enrolled, email entry is refused and a reset leaves it on
- an action proof from another session, account or purpose is refused
- adding each method without a fresh sign-in is refused
- latest end and idle time on refresh, including the replay window
- known and unknown addresses: same status, body shape and headers
- limits refuse when their storage fails
- no code, password, token or secret in logs or debug output
- the three policies above as test products, with their creation rules
- schema check: missing column, missing index, plural names
- previous Acowtancy build against the new schema, for each migration
- a browser test of each flow with a virtual passkey device

### Security Review

A reviewer who did not write the code does both reviews. Findings are fixed or
accepted by Tom. A serious finding stops the next step.

**Review A, before step 2 is released.** Stored shapes, the proofs table, the
one session function, the seam and lock order.

**Review B, after step 9, before full launch.** In scope:

- every flow and attack table above, tried against a running UAT
- races: codes, proofs, limits, sessions, account creation
- telling accounts apart by reply, timing, mail or limits
- cookies, CSRF, CORS, passkey origins, Google redirect and state
- what a product step can break, and what a wrong policy can open
- secrets in storage, logs, errors, queue rows and backups; key rotation
- support functions and who can call them
- Acowtancy's own steps: age, old-account claim, seats, admin routes
- web clients: token handling, storage, shared devices
- dependencies that check passwords, signatures or tokens

Out of scope: the hosting platform, mail provider and Google themselves.

### Build Steps

All steps finish before Acowtancy's full launch. (Tom, 2026-12-22: moving after
launch was offered and refused, because it raises the risk.)

Every step is one Underlay release, then the reference app, then Acowtancy on
UAT, then Acowtancy's beta. Each release is additive until step 11. The next step
starts when the last one has run on beta with normal sign-in numbers.

**The way back** is the same each time: redeploy the previous Acowtancy build.
It works because a step only adds to the schema, keeps paths, replies, tokens and
cookies the same, and drops nothing until step 11. Sessions survive in both
directions. No second code path or switch is kept in the product.

**Watch after each step:** sign-ins and refusals by method, server errors on auth
routes, sessions ended by reason, codes sent against codes used.

Files are in Acowtancy's `auth` crate unless named. Line counts are at the cited
commit and include unit tests inside the file.

| Step | Underlay adds | Acowtancy adopts | Acowtancy deletes |
| --- | --- | --- | --- |
| 1. Shapes | Migration, types, schema check. Canonical tables take the singular names | Additive migration after counting: `is_active` against `status`, repeated Google IDs. Confirms every environment has an encryption key | `email_totp_repository.rs`, `email_totp_sender.rs` (396). Only a test uses them |
| 2. Sessions | Session function, limit, policy, refresh, sign out, session clean-up | All six sign-in paths call it. Role changes end sessions | `session_cap.rs`, `session_repo.rs`, `local/sessions.rs` (576) |
| 3. Codes | One code store, action proofs, mailer, code clean-up | Every code except email entry. Old-account claim uses `product.legacy_claim` | `email_totp.rs` (767), the second code service; `db-auth` codes, limits and proofs (568) |
| 4. Email entry | Email entry, creation steps, unproved-address rule | Email entry; age, profile, welcome event, evidence and funnel rows in its product steps. `POST /v1/auth/register` closes | `email_entry.rs`, `email_identity.rs`, `registration.rs` (887; the event moves to its product step), `db-auth` email entry (82) |
| 5. Password sign-in | Password, lockout, alerts, second step, email fallback | Learner and staff policies | `login_flow.rs`, `local/email_totp.rs`, `protection.rs` (1,197) |
| 6. Authenticator | Set-up, recovery codes, secret encryption | Set-up and turning off | `totp.rs`, `storage_helpers.rs` (458), `db-auth` counters (59) |
| 7. Passkeys | Add, sign in, prove, rename, remove, decoys | All passkey routes | `passkeys.rs` (483) |
| 8. Account security | Set, change and reset password; change address; support functions | Cream and Dairy handle the new refusal first, then the server moves | `password.rs`, `user_credentials.rs`, `sign_in_removal.rs`, `admin_recovery.rs`, `password_canonical.rs` (1,276), `db-auth` address change and session age (140) |
| 9. Google | Link, create, sign in, disconnect | Google routes | `oauth_google.rs`, `sql_repo.rs` (749), rest of the `auth` crate's service shell |
| 10. Web | Handlers, typed calls, flow state | Cream and Dairy use them; pages stay | Bodies of the shared auth routes (up to 3,478, less claim, seat and cookie-retirement code), `cattle-grid` auth commands (696), flow state in both stores |
| 11. Clean up | Retires replaced traits and the old email-code service. Breaking, so a minor release | Drops the four replaced code and limit tables | Those tables, and what is left of auth clean-up in `db-auth` |

Notes:

- **Step 2** calls the session function from code Underlay does not own yet, so
  that code states which proofs it checked. That trust ends at step 9.
- **Steps 3 and 4:** codes sent by one build are unknown to the other. Around a
  release or a way back, a person may need a new code. Hourly counts restart
  once.
- **Step 4** applies the unproved-address rule to email entry. The reset half
  comes with step 8.
- **Step 6, way back:** the previous build needs the encryption key, which step 1
  confirms.
- **Step 8** needs both web apps able to ask for a proof before the server moves.
- **Step 11** starts after step 10 has settled and Review B has no open serious
  finding. The dropped tables hold only expired codes and counts, so the way back
  is to create them empty.
- Every step also passes Acowtancy's own auth HTTP and web tests, and a person
  signs in by each method on UAT.

Steps 3 and 5 carry the most risk: they touch every sign-in with a code or
password. Release each alone.

### Effects on Current Consumers

- **Reference app** (`underlay-reference` at
  `bc4c06ddf2f229c8a0721686bed293997c01f370`). It has its own copies of these
  flows: about 6,000 lines in its `auth` crate and 1,560 in its auth routes. It
  adopts each release first and deletes the matching copy. Step 1 renames its
  plural auth tables and the queries that use them; it has no live users, so its
  way back is a reset. `AuthStateStore` keeps its `auth.auth_state` default until
  step 11, so the reference app names `auth.state` itself. It has no email entry;
  step 4 adds it, and its register page changes to code first, then password.
  Its `LoginPage`, `ForgotPasswordFlow` and `PasswordRequirements` pages keep
  working.
- **Acowtancy.** Beyond the steps: about 60 foreign keys point at `auth.users`,
  whose name, key and product columns do not change. User admin, clean-up and
  comms queries read `auth.session` and `auth.users` directly and keep working.
- **Consumers using only the parts.** Nothing changes before step 11. The
  provider, extractors, JWT, session service and credential modules stay public.
- **No other current consumers.** The list is in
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
