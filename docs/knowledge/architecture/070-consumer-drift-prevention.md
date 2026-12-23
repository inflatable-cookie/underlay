# 070 - Consumer Drift Prevention

Status: active
Owner: repo maintainers
Related: `docs/guides/192-config-model.md` (the canonical config model),
`product-guardrails.md` (what may move into Underlay)

## Why the consumers drifted

The 2026-07 security sweep found the same bugs in up to five consumers.
The drift was structural, not careless:

### 1. Security behavior lived in consumer-owned glue, cloned from the reference app

Every consumer was bootstrapped by copying `acme-*` and evolving
independently. The reference app's own bugs were cloned with it:

| Bug | Origin | Cloned to |
|---|---|---|
| `update_user` missing role-hierarchy check | acme | one other app |
| `validateQrSvg` regex blacklist | acme | one other app |
| DB diagnostics in 5xx wire messages | acme `db_errors.rs` | two other apps |
| App-owned `EncryptionService` | acme | one other app (byte-different copies) |
| `ENVIRONMENT` unset → local/dev | template convention | two other apps |
| Refresh session logic | acme | three other apps |

### 2. Underlay shipped primitives, not secured paths

Underlay offered `SqlIdentifier`, `sanitizeSvgHtml`, AES-GCM crates — and
each app had to assemble safety itself. Assembly is where the bugs
happened. `SecretCipher`, `RoleHierarchy`, `internal_db_error`,
`is_local_database_url` did not exist; the correct composition existed
nowhere, so every app invented its own.

### 3. The secure default was opt-in, the insecure default was free

- `ENVIRONMENT` unset resolved to local/dev (permissive) instead of prod.
- Swagger/OpenAPI mounted unconditionally in the stock router builder.
- Blob adapters fell back to `NoopAdapter` (silent data loss) instead of
  failing closed.
- Media preview iframes shipped without `sandbox` in the shared template.

### 4. Templates taught the wrong shape

`templates/scripts/setup.sh` wrote JWT private keys into `.env` while its
own docs said "use the vault". There was no `_headers` template, no seed
pattern, no `ENCRYPTION_KEY` provisioning story.

### 5. Nothing failed when a consumer deviated

No conformance check existed. A consumer could ship zero CSP, leak
SQLSTATE, or skip auth on admin endpoints and every test suite stayed
green. Drift was invisible until the sweep.

### 6. The newest consumer was the healthiest

The app bootstrapped last got almost everything right from birth — proof that the fix is
to make the *starting point* correct, not to audit harder after the fact.

## Centralization mechanisms

Per `product-guardrails.md`: only move behavior into Underlay when there
is a **stable, app-agnostic, reusable boundary**. Where there isn't one,
the mechanism is the reference app and templates, not a new crate API.

### A. Underlay-owned (stable boundaries) — done

- `SecretCipher` (secrets at rest, one crypto impl)
- `RoleHierarchy` (admin privilege rules, one policy impl)
- `internal_db_error` (5xx hygiene, one wire-shape impl)
- `is_local_database_url` (seed/destructive gates)
- Fail-closed `Environment::parse`, typed `AccountSuspended`/`AccountDeleted`
- Sandboxed media iframes, `sanitizeSvgHtml`, static-host `_headers` template
- `BlobAdapterUploadExt` (upload policy at the adapter boundary)

### B. Underlay-owned (proposed, in priority order)

**B1. Session service.** ~~The largest remaining reimplementation
class~~ — **done.** `underlay_auth::session` owns the canonical rotation
state machine (RFC 6819 reuse detection + family revocation, CAS
rotation, absolute timeout, account status re-check, fresh roles per
rotation, fingerprint advisory/strict). Consumers adopted it via
thin `session_repo` adapters (`SessionRepository` + `AccountProvider`
over their schema). Each deleted 350–500 lines of local state machine.

**B2. Admin user-management route kit.** `RoleHierarchy` is shared, but
every consumer still re-implements the guarded mutation handlers
(create/update/role/suspend/unsuspend) and the extractor wiring. An
`underlay-admin` route kit: app supplies its role ladder + repository;
the kit supplies hierarchy-enforced handlers, ETag/freshness plumbing,
and the `cannot_manage_self` semantics. Consumers collapse to
configuration.

**B3. Environment + seed guard helpers.** ~~`resolve_environment()` (one
fail-closed read with app-specific legacy var fallback) and
`seed_guard(env, db_url)` (env set AND local host) so no consumer parses
env vars or writes its own host check again. Also kill the per-app
`underlay_env()` CORS mapper: `cors_layer_from_env(config)`.~~ — **done
(2026-08-03, env/CORS half).** `Environment::resolve` (fail closed,
`ENVIRONMENT` primary, legacy var deprecated fallback) and
`admin_cors_layer` (or `CorsConfig::admin_from_section` with the 0.13
config loader) are the single owners; per-app `underlay_env()` /
`build_cors_layer` clones are deleted in all six consumers and blocked by
the `cors-canonical` conformance check. The shared
`admin_cors_layer_with_headers` constructor appends app-specific request
headers under the same origin, method, and credential policy. See the
[admin CORS guide](../../guides/192-config-model.md#cors-admin-apis).
The dev identifier is `effigy`
(injected by the bundle env schema); committed `config/effigy.toml` holds
shared dev-stack config with the overlay named from the same resolution.
The `seed_guard` half already landed as `is_local_database_url` (item 1).

**B4. Shared blob adapter factory.** `create_blob_adapter(env, config)`
with the canonical shape: dev → MinIO, prod → S3 or explicit
`ALLOW_NOOP=1`, else boot failure — for the API *and* worker binaries
(four apps drifted on the worker side alone).

**B5. Conformance kit.** ~~The meta-fix~~ — **done (v1).**
The canonical checker is `ts/bin/underlay-consumer-security.sh`; the legacy
`scripts/check-consumer-conformance.sh` remains a wrapper for existing
checkout callers. The package exposes `underlay-consumer-security` so a
consumer pinned to a release can run the same checker without a sibling
checkout. It verifies env fail-closed behavior, DB-error hygiene, per-mount
OpenAPI development gates, seed gates (env AND local DB host), `{@html}`
sanitization, no SVG regex blacklists, CSP configuration for each discovered web app, no tracked
secrets, TOTP via `SecretCipher`, sessions via `underlay_auth::session`, role
hierarchy guards, bounded list/search reads, sequential row-enrichment loops,
and refresh via the crate. Bounded reads and deliberate sequential loops carry
rule-scoped, reasoned allowances; see
[security conformance](../../guides/030-underlay-integration.md#security-conformance)
for the marker form and its unused-marker failure.
Consumers may keep direct shell callers of the checker. Underlay Reference
currently runs workspace-shape and env-authority checks only; those checks do
not provide security coverage. Its released-package security selector belongs
to a separate rollout after a release contains the new bin.

### C. Reference app as executable spec

Underlay Reference is the bootstrap source; its bugs cloned. Rules going forward:

1. **Fixes land in Underlay or Underlay Reference first**, then roll out — never in
   a downstream consumer alone (that creates a new canonical variant).
2. New app bootstrap follows contract `024` and the Underlay Reference
   `apps/*` / `packages/*` fixture; it does not fork another consumer.
3. Underlay Reference keeps the *migration* pattern when one is needed (e.g. legacy
   TOTP reader → `SecretCipher`) so followers copy a good pattern, not a
   bad one.

### D. Templates

- `_headers` template: done (`templates/static-host/`).
- Add: seed-guard snippet (env + DB host), `ENCRYPTION_KEY` vault
  provisioning, `setup.sh` already validates DB identifiers and warns on
  un-ignored `.env` — keep these as the only documented path.

## Anti-drift invariants (what "can't drift again" means)

1. **No security decision without an owner.** If a rule lives in one
   Underlay crate or one reference-app module, there is exactly one
   place to get it wrong. Session rotation is now single-owner
   (`underlay_auth::session`). Remaining multi-owners: admin mutations
   (→ B2), env parsing (→ B3).
2. **Secure by default, insecure by explicit opt-in.** Every permissive
   path must require a named, greppable flag (`ALLOW_NOOP_BLOB`,
   `CSP_REPORT_ONLY`, `with_plain_migration(true)`).
3. **Conformance over trust.** B5 runs in every consumer's CI; deviation
   is a red build, not a future sweep.
4. **The reference app is the proof.** If a pattern can't be kept
   exemplary in acme, it isn't ready to be a pattern.

## Canonical security shapes

The shape each concern should take in every app. Underlay owns the primitive
where one is named; the reference app is the executable proof.

### Environment resolution

Read the env var once in infra config. Unset resolves to `prod` (fail closed);
unknown values resolve to `Prod` via `underlay_core::Environment::parse`. One
source feeds CORS, seeds, cookies, blob and docs gating. Staging is the single
pre-production tier (`uat` is its alias); `is_deployed()` selects all tiers
outside Local, Effigy and Test, while `is_production()` selects Prod only.
`ENVIRONMENT` is the single identifier; app-specific vars are deprecated
fallbacks via `underlay_core::Environment::resolve`. CORS is built only via
`underlay_http::admin_cors_layer` (conformance check `cors-canonical`).

### Dev seeds

Seeds run only when env is Local or Test (or Dev for apps whose local dev
resolves as `dev`) **and** the database URL host is local (loopback or
`*.test`), via `underlay_db::is_local_database_url`. Known-credential seeds are
acceptable for local dev only and are never reachable on a deployed instance.

### TOTP secrets at rest

`underlay_auth::SecretCipher` (`enc:v1:`), key from `ENCRYPTION_KEY` (vault in
dev, secret manager in prod), required outside Local/Dev/Test, fail-closed
decrypt. Legacy plaintext or other-format rows are read-only and re-encrypted
on next write.

### Admin role hierarchy

`underlay_auth::RoleHierarchy` (standard ladder or app-specific `new`) guards
every user mutation, including create: no self-management, no managing peers
or superiors, super role only assignable by the super role.

### DB error responses

One helper: a static operation string to the client, SQLSTATE diagnostics to
log-only context (`underlay_http::internal_db_error` or a thin local
delegate). Handlers never return `e.to_string()` from a database error.

### Sessions and refresh

`underlay_auth::session`: refresh rotation with CAS, reuse detection and family
revocation; account status re-checked on every refresh (suspended or deleted
accounts cannot keep sessions); roles re-issued from the DB on rotation;
absolute session cap. An app that checks status per request instead documents
the variant.

### Login-path status enforcement

Every credential path (password, TOTP, email code, passkey, OAuth) rejects
suspended and deleted accounts with a generic 403, and unknown status values
fail closed. `underlay-auth-password` exposes dedicated
`AccountSuspended`/`AccountDeleted` variants.

### Rate limiting

DB-backed (or at least cleaned) limiter; the Postgres backend
(`underlay-ratelimit` postgres feature) is the standard for deployed
instances. IP resolution uses trusted-proxy-aware config, with per-endpoint
buckets on all auth endpoints, and the limiter fails closed on backend error.
A shared "unknown" fallback bucket is a denial-of-service vector; fall back to
`ConnectInfo`.

### Blob and media

Dev adapter in local/dev only; prod fails closed at boot in the API **and**
jobs workers (explicit `ALLOW_NOOP` opt-in only). Uploads go through
`initiate_upload_validated` (`BlobAdapterUploadExt`): MIME allowlist, size cap,
magic-byte verification, hash verified at finalise.

### OpenAPI / Swagger exposure

Mounted only in development environments (`build_router_with_options`).

### Security headers and CSP

Emit headers at the layer that serves the bytes. SPAs (adapter-static): a
static-host config (`_headers`/nginx) committed to the repo, starting from
`templates/static-host/` (CSP allowing the API origin, nosniff,
frame-ancestors, Referrer-Policy). Server-rendered apps (adapter-node): hooks,
enforced rather than report-only.

### Frontend XSS hygiene

`{@html}` only behind `sanitizeHtml` or `sanitizeSvgHtml`; no regex
blacklists; iframes `sandbox=""`; redirect targets through
`resolveRedirectTo`. Known residuals: `navigateOnCancel` accepts caller hrefs
(safe for current callers) and `sanitizeEmbedHtml` strips the iframe `sandbox`
attribute (allowlist gap).

### Secrets management

No tracked secrets, ever. `config/local.toml` is untracked; `.env*` is ignored
with `!.env.example`; keys come from the Effigy vault in dev and env injection
in prod; `ENCRYPTION_KEY` and JWT keys are required at boot outside local/dev.

### Email 2FA

Hashed codes, attempt caps, send-rate caps, expiry, and fail closed when
delivery errors.

### Webhooks and callbacks

Signature verification is mandatory before any state change, with a timestamp
tolerance and a constant-time compare. A stub verifier that accepts everything
is a defect.
