# Auth Database Schema

Status: active reference
Owner: repo maintainers

This document describes the live shared auth persistence model.

The canonical source of truth is the auth migration set:

- [rust/crates/underlay-auth/migrations/0001_create_auth_tables.sql](../../../rust/crates/underlay-auth/migrations/0001_create_auth_tables.sql)
- [rust/crates/underlay-auth/migrations/0003_repair_passkey_credential_id_unique.sql](../../../rust/crates/underlay-auth/migrations/0003_repair_passkey_credential_id_unique.sql)
- [rust/crates/underlay-auth/migrations/0004_account_stored_shapes.sql](../../../rust/crates/underlay-auth/migrations/0004_account_stored_shapes.sql)
- [rust/crates/underlay-auth/migrations/0005_password_cost_index.sql](../../../rust/crates/underlay-auth/migrations/0005_password_cost_index.sql)
- [rust/crates/underlay-auth/migrations/0006_create_removed_credential.sql](../../../rust/crates/underlay-auth/migrations/0006_create_removed_credential.sql)
- [rust/crates/underlay-auth/migrations/0007_add_user_last_active_at.sql](../../../rust/crates/underlay-auth/migrations/0007_add_user_last_active_at.sql)
- [rust/crates/underlay-auth/migrations/0008_session_active_matches_status.sql](../../../rust/crates/underlay-auth/migrations/0008_session_active_matches_status.sql)

The shared Rust type surface in
[rust/crates/underlay-auth/src/types.rs](../../../rust/crates/underlay-auth/src/types.rs)
is the matching application model.

If this doc drifts from either of those, the migration and shared types win.

## Boundary

`auth` owns authentication mechanics:

- user account row
- credentials
- sessions
- multi-step auth state
- TOTP replay/backup-code support

It does not own full identity and personalization. That belongs in
`account.user_profile`; see
[055-account-database-schema.md](055-account-database-schema.md).

## Schema Overview

```
auth.users
  ├─ auth.credential
  │    └─ auth.totp_credential
  ├─ auth.session
  ├─ auth.state
  ├─ auth.email_code
  ├─ auth.verification_session
  └─ auth.login_attempt

auth.security_alert_event
auth.rate_limit_counters
```

Columns, defaults, checks and indexes are listed once, in
[Stored Shapes](../contracts/030-auth-and-session-systems.md#stored-shapes).
`underlay_auth::accounts::check_schema` compares a live database with that list and
names each table and column that differs.

Migration `0001` creates plural names (`credentials`, `sessions`, `auth_state`).
Migration `0004` renames them and adds the rest. Until an app applies `0004` it keeps
the plural names, which the older clean-up jobs and the `AuthStateStore` default still
use.

## Table Notes

- **`auth.users`** has no `display_name`. Profile and naming data belongs in
  `account.user_profile`. `role` may be there, but the product owns it.
  `last_active_at` outlives the account's sessions.
- **`auth.credential`** allows one password, authenticator and Google link per
  account, and any number of passkeys. Passkey and Google IDs are unique across
  accounts. `metadata` uses the snake_case `CredentialMetadata` keys.
- **Migration `0003`** renames older camelCase metadata keys where the snake_case key
  is absent, stops if duplicate passkey IDs remain, and rebuilds the unique index. It
  never deletes or merges rows.
- **`auth.session`** is live only if `is_active` is true and `status` is `active`.
  Migration `0008` adds a `CHECK` that the two agree.
  Access checks read roles from this row. The previous refresh version is accepted
  for the replay window (default 10s). `access_token_fingerprint` is still written
  for rollback safety, but access checks do not require the newest one.
- **`auth.state`** holds sign-in, passkey, Google and other steps in progress.

## Shared Types Mapping

The live shared Rust types are similar but not identical to raw schema rows.

Important differences:

- `User.display_name` is optional in the shared type even though the canonical
  auth table no longer stores it directly; apps may project profile data into
  the type
- `Session` in shared types is a cleaner app-facing shape and does not expose
  every low-level rotation column directly
- `CredentialMetadata` is the app-facing contract for the `metadata` JSONB
  column

## Security Model

- store only token fingerprints, never raw session tokens
- refresh rotation state is durable and replay-sensitive
- secrets and provider tokens live in encrypted or hashed form inside
  `secret_encrypted`
- timestamps are UTC `TIMESTAMPTZ`

## Extension Rule

Apps may add app-local tables or columns, but they should not fork the meaning
of the shared core tables silently.

Preferred extension pattern:

- keep `auth` focused on authentication mechanics
- put identity/personalization into `account`
- put product/domain state in app-local schemas
- apps that use their own auth table or index names, such as a singular
  `auth.credential`, must port migration `0003` to their schema instead of
  applying the canonical file to `auth.credentials` unchanged, before they apply `0004`
