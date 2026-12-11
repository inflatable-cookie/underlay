# 068 – Security

> **Reference Implementation**: This guide documents security patterns implemented in production applications built with Underlay.

This document covers implementing defence-in-depth security using Underlay's security utilities. Topics include:

- **Rate limiting** to prevent brute-force attacks
- **Account lockout** after failed login attempts
- **Password policy** enforcement with strength analysis
- **Content Security Policy (CSP)** headers with nonce support
- **Additional security headers** (X-Frame-Options, etc.)
- **Input validation** on auth endpoints
- **Secure cookie configuration**

## Prerequisites

Before following this guide, complete:
- [060-authentication](./060-authentication.md) - Authentication setup
- [065-session-management](./065-session-management.md) - Session management
- [100-frontend-web](./100-frontend-web.md) - SvelteKit frontend basics

## Security Philosophy

The security measures in this guide follow the **defence-in-depth** principle: multiple overlapping layers of protection so that if one fails, others remain. Key tenets:

1. **MFA Everywhere** - Multi-factor authentication for sensitive operations
2. **Zero Trust** - Verify every request, don't trust network boundaries
3. **Least Privilege** - Grant minimum permissions required
4. **Rate Limiting** - Slow down automated attacks
5. **Secure Defaults** - Safe configuration out of the box

---

## Rate Limiting

### Overview

Rate limiting prevents brute-force attacks by restricting how many requests a client can make in a time window. Enable `ratelimit` on `underlay-auth` to use `underlay_auth::ratelimit`.

### Rust: Rate Limiter Setup

```rust
use underlay_auth::ratelimit::{InMemoryBackend, RateLimitConfig};
use std::sync::Arc;

// Create rate limiter with in-memory backend (for single-instance deployments)
let rate_limiter = Arc::new(InMemoryBackend::single_instance());
let login_config = RateLimitConfig::per_hour(10);
```

### Integration with Auth Service

Wire rate limiting into your auth service:

```rust
use underlay_auth::ratelimit::RateLimitBackend;

impl YourAuthService {
    pub async fn login_with_password_and_ip(
        &self,
        email: &str,
        password: &str,
        client_ip: &str,
    ) -> Result<SessionTokens, AuthError> {
        // Rate limit by email + IP combination
        let rate_key = format!("login:{}:{}", email.to_lowercase(), client_ip);
        
        let result = self.rate_limiter
            .check_and_increment(&rate_key, &self.login_config)
            .await
            .map_err(|err| AuthError::Internal(err.to_string()))?;
        if result.is_denied() {
            return Err(AuthError::RateLimited {
                retry_after_seconds: result.retry_after_secs(),
            });
        }
        
        // Proceed with authentication...
    }
}
```

### Recommended Limits

| Endpoint | Limit | Window | Key |
|----------|-------|--------|-----|
| Login | 10 attempts | 1 hour | email + IP |
| Registration | 5 attempts | 1 hour | IP only |
| Password change | 5 attempts | 1 hour | user_id |
| Password reset request | 3 attempts | 1 hour | email + IP |

### Extracting Client IP

Forwarding headers (`X-Forwarded-For`, `X-Real-IP`, `CF-Connecting-IP`) are
client-controlled unless a trusted proxy strips or overwrites them. Never take
the leftmost `X-Forwarded-For` entry: an attacker who rotates it gets a fresh
rate-limit counter per request and keeps every per-IP alert counter at 1.

Declare the deployment topology with `TrustedProxyConfig` and install it as a
request extension; `RequestContext` resolves the IP through it:

```rust
use axum::Extension;
use underlay_http::TrustedProxyConfig;

// Pick ONE, matching the real topology:

// No proxy in front (or headers not trustworthy): socket peer address only.
// Requires serving with `into_make_service_with_connect_info::<SocketAddr>()`.
let config = TrustedProxyConfig::None;

// Origin reachable only via Cloudflare:
let config = TrustedProxyConfig::CloudflareHeader;

// Single fronting nginx that sets X-Real-IP after stripping client values:
let config = TrustedProxyConfig::RealIpHeader;

// N trusted proxies appending to X-Forwarded-For; client IP is the N-th
// entry from the right — spoofed entries further left are ignored:
let config = TrustedProxyConfig::ForwardedFor { trusted_hops: 1 };

let app = router.layer(Extension(config));
```

The default (`TrustedProxyConfig::None`) trusts no headers, so a fresh app
never has a spoofable IP path; deployments behind a proxy must declare it to
get real client IPs. Rate limiting also carries an email-only login limit
(`PasswordConfig::with_rate_limit_email_max_attempts`) and per-account/global
alert signals (`evaluate_account_alerts`, `evaluate_global_alerts`) so IP
rotation cannot reset every counter even if the boundary is misdeclared.

---

## Account Lockout

### Overview

Account lockout temporarily blocks login attempts after too many failures, preventing credential stuffing attacks. This complements rate limiting with user-specific protection.

### Database Schema

Create a migration for tracking failed logins:

```sql
-- Migration: Add login attempt tracking
-- Note: Always fully-qualify objects (e.g., auth.users, auth.login_attempts)

-- Add lockout columns to users table
ALTER TABLE auth.users
  ADD COLUMN IF NOT EXISTS failed_login_count INTEGER NOT NULL DEFAULT 0,
  ADD COLUMN IF NOT EXISTS lockout_until TIMESTAMPTZ;

-- Create login attempts table for auditing
CREATE TABLE IF NOT EXISTS auth.login_attempts (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id UUID REFERENCES auth.users(id) ON DELETE CASCADE,
  email TEXT NOT NULL,
  ip_address TEXT NOT NULL,
  user_agent TEXT,
  success BOOLEAN NOT NULL,
  failure_reason TEXT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Index for querying recent attempts
CREATE INDEX IF NOT EXISTS idx_login_attempts_user_created
  ON auth.login_attempts(user_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_login_attempts_ip_created
  ON auth.login_attempts(ip_address, created_at DESC);
```

### Rust Implementation

```rust
use chrono::{DateTime, Duration, Utc};

/// Configuration for account lockout behavior.
#[derive(Clone, Debug)]
pub struct LockoutConfig {
    /// Maximum failed attempts before lockout (default: 5)
    pub max_failed_attempts: i32,
    /// Lockout duration in seconds (default: 900 = 15 minutes)
    pub lockout_duration_seconds: i64,
}

impl Default for LockoutConfig {
    fn default() -> Self {
        Self {
            max_failed_attempts: 5,
            lockout_duration_seconds: 900,
        }
    }
}

impl YourAuthService {
    /// Check if account is currently locked out.
    async fn check_lockout(&self, user_id: Uuid) -> Result<(), AuthError> {
        let user = self.get_user(user_id).await?;
        
        if let Some(lockout_until) = user.lockout_until {
            if lockout_until > Utc::now() {
                let remaining = (lockout_until - Utc::now()).num_seconds();
                return Err(AuthError::AccountLocked {
                    retry_after_seconds: remaining as u64,
                });
            }
            // Lockout expired, reset counter
            self.reset_failed_logins(user_id).await?;
        }
        
        Ok(())
    }
    
    /// Record a failed login attempt.
    async fn record_failed_login(
        &self,
        user_id: Uuid,
        email: &str,
        ip: &str,
        reason: &str,
    ) -> Result<(), DbError> {
        // Increment counter
        let new_count = sqlx::query_scalar!(
            r#"
            UPDATE auth.users
            SET failed_login_count = failed_login_count + 1
            WHERE id = $1
            RETURNING failed_login_count
            "#,
            user_id
        )
        .fetch_one(&self.pool)
        .await?;
        
        // Check if we should lock the account
        if new_count >= self.lockout_config.max_failed_attempts {
            let lockout_until = Utc::now() 
                + Duration::seconds(self.lockout_config.lockout_duration_seconds);
            
            sqlx::query!(
                "UPDATE auth.users SET lockout_until = $1 WHERE id = $2",
                lockout_until,
                user_id
            )
            .execute(&self.pool)
            .await?;
        }
        
        // Log the attempt for auditing
        sqlx::query!(
            r#"
            INSERT INTO auth.login_attempts 
                (user_id, email, ip_address, success, failure_reason)
            VALUES ($1, $2, $3, false, $4)
            "#,
            user_id,
            email,
            ip,
            reason
        )
        .execute(&self.pool)
        .await?;
        
        Ok(())
    }
    
    /// Reset failed login counter after successful login.
    async fn reset_failed_logins(&self, user_id: Uuid) -> Result<(), DbError> {
        sqlx::query!(
            r#"
            UPDATE auth.users 
            SET failed_login_count = 0, lockout_until = NULL 
            WHERE id = $1
            "#,
            user_id
        )
        .execute(&self.pool)
        .await?;
        
        Ok(())
    }
}
```

### Login Flow with Lockout

```rust
pub async fn login_with_password_and_ip(
    &self,
    email: &str,
    password: &str,
    client_ip: &str,
) -> Result<SessionTokens, AuthError> {
    // 1. Rate limiting check
    self.check_rate_limit(email, client_ip).await?;
    
    // 2. Find user
    let user = match self.find_user_by_email(email).await? {
        Some(u) => u,
        None => return Err(AuthError::InvalidCredentials),
    };
    
    // 3. Check lockout status
    self.check_lockout(user.id).await?;
    
    // 4. Verify password
    if !self.verify_password(&user, password)? {
        self.record_failed_login(user.id, email, client_ip, "invalid_password").await?;
        return Err(AuthError::InvalidCredentials);
    }
    
    // 5. Success - reset counters and issue session
    self.reset_failed_logins(user.id).await?;
    self.log_successful_login(user.id, email, client_ip).await?;
    self.issue_session(user.id).await
}
```

---

## Password Policy

### Overview

Strong password policies prevent weak credentials from being the entry point for attackers. Underlay provides `PasswordStrengthAnalyzer` in the `underlay_auth::password` module.

### Rust Implementation

```rust
use underlay_auth::password::PasswordStrengthAnalyzer;

impl YourAuthService {
    /// Validate password meets security requirements.
    fn validate_password(&self, password: &str) -> Result<(), AuthError> {
        let analyzer = PasswordStrengthAnalyzer::new()
            .with_min_length(12);  // NIST recommends 8+, we use 12
        
        match analyzer.validate(password) {
            Ok(_) => Ok(()),
            Err(e) => Err(AuthError::WeakPassword(e.to_string())),
        }
    }
    
    /// Set password for a user (registration or reset).
    pub async fn set_password(
        &self,
        user_id: Uuid,
        password: &str,
    ) -> Result<(), AuthError> {
        // Validate password strength FIRST
        self.validate_password(password)?;
        
        // Hash and store
        let hash = self.hash_password(password)?;
        self.store_password_hash(user_id, &hash).await
    }
    
    /// Change password (requires current password).
    pub async fn change_password(
        &self,
        user_id: Uuid,
        current_password: &str,
        new_password: &str,
    ) -> Result<(), AuthError> {
        // Verify current password
        let user = self.get_user(user_id).await?;
        if !self.verify_password(&user, current_password)? {
            return Err(AuthError::InvalidCredentials);
        }
        
        // Validate new password strength
        self.validate_password(new_password)?;
        
        // Hash and store
        let hash = self.hash_password(new_password)?;
        self.store_password_hash(user_id, &hash).await
    }
}
```

### Password Strength Analyzer Features

The `PasswordStrengthAnalyzer` checks:

1. **Minimum length** - Configurable, default 8 characters
2. **Common passwords** - Blocks 60+ most common passwords (password, 123456, qwerty, etc.)
3. **Entropy analysis** - Uses zxcvbn algorithm to detect patterns
4. **Dictionary words** - Flags passwords based on dictionary words

### Frontend Password Feedback

Consider adding real-time password strength feedback in the UI:

```svelte
<script lang="ts">
  let password = $state("");
  
  const strength = $derived(() => {
    if (password.length === 0) return null;
    if (password.length < 8) return { level: "weak", message: "Too short" };
    if (password.length < 12) return { level: "fair", message: "Could be longer" };
    if (!/[A-Z]/.test(password) || !/[0-9]/.test(password)) {
      return { level: "fair", message: "Add variety" };
    }
    return { level: "strong", message: "Good password" };
  });
</script>

<input type="password" bind:value={password} minlength="12" />
{#if strength}
  <span class="strength-{strength.level}">{strength.message}</span>
{/if}
```

---

## Content Security Policy (CSP)

Use SvelteKit's CSP configuration so the framework generates the policy and
authorizes its own scripts with matching nonces or hashes. Use `mode: "nonce"`
for dynamically served pages or `mode: "auto"` for a mix of dynamic and
prerendered pages. With `auto`, SvelteKit uses hashes for prerendered pages.

### Configure SvelteKit

In SvelteKit 2, set `kit.csp` in `svelte.config.js`. Merge this example into the
existing config and keep the sources your app needs, including its API origin.

```js
// svelte.config.js (Kit 2)
export default {
  kit: {
    csp: {
      mode: "auto",
      directives: {
        "default-src": ["self"],
        "script-src": ["self"],
        "style-src": ["self", "unsafe-inline"],
        "connect-src": ["self", "https://api.example.com"],
        "object-src": ["none"],
        "base-uri": ["self"],
        "frame-ancestors": ["none"]
      }
    }
  }
};
```

In SvelteKit 3, put the same `csp` object at the top level of the
`sveltekit({ csp, ... })` plugin options in `vite.config.ts`. Kit 2.62+
also supports this plugin form. Use unquoted source keywords in these
options (for example, `"self"`); SvelteKit serializes them for the header.
[Framework CSP configuration](https://svelte.dev/docs/kit/@sveltejs-kit-vite#csp)

Use `%sveltekit.nonce%` only on trusted script or link tags in
`src/app.html` for a dynamically served app. For an app that prerenders,
keep that placeholder out of the shared template. Keep injected HTML away
from nonce substitution, including in `transformPageChunk`.

To stage a policy on dynamic responses, put its directives in `csp.reportOnly`
and include a `report-uri` or `report-to` destination. Check the reports and
move the policy to `csp.directives` when ready to enforce it.

### Update the server hook

Remove `generateNonce`, `createCspResolveOptions`, and `applyCspHeaders` from
`hooks.server.ts` in the same upgrade that configures SvelteKit CSP. Pass
existing resolve options to `resolve` directly. Use
`applySecurityHeaders` for other response headers in the hook.

```typescript
import type { Handle } from "@sveltejs/kit/hooks";
import {
  applySecurityHeaders,
  createSecurityHeadersConfig
} from "@inflatable-cookie/underlay/server";

const securityHeaders = createSecurityHeadersConfig();

export const handle: Handle = async ({ event, resolve }) => {
  const response = await resolve(event, {
    filterSerializedResponseHeaders: (name) => name === "content-type"
  });

  applySecurityHeaders(response, securityHeaders);
  return response;
};
```

Import `Handle` from `@sveltejs/kit` on Kit 2.
`createSecurityHeadersConfig()` defaults to `X-Content-Type-Options: nosniff`,
`X-Frame-Options: DENY`, and `Referrer-Policy: strict-origin-when-cross-origin`.

### Verify the policy

- On a dynamic HTML response served with `nonce` or `auto`, compare the
  `'nonce-…'` source in the enforcing CSP header with the nonce attributes
  on SvelteKit's inline scripts in the raw response. They must match.
  Check that the app starts and hydrates under the enforced policy.
- In a controlled regression check, confirm an injected body script with
  `nonce="%sveltekit.nonce%"` keeps that literal value and stays inert.
- For prerendered pages and static fallbacks, check the built HTML and the
  deployed response. SvelteKit can supply script hashes via a CSP meta tag.
  Check that the host CSP also permits the intended scripts, since both
  policies apply. Keep header-only directives such as `frame-ancestors`
  and the other security headers at the static host.

The [server boundary contract](../knowledge/contracts/020-http-transport-and-server-boundary.md#server-config-and-security-headers)
owns the CSP integration rule.

### Standalone CSP configuration

For a server that owns its HTML and CSP header, `createCspConfig` merges a
`CspConfig` with Underlay's defaults. Each source array adds to the default
list and removes duplicates. Use `false` to omit a directive and use CSP
syntax in source strings, including the quotes in `"'self'"`.

| Options | Directives | Defaults |
| --- | --- | --- |
| `defaultSrc` | `default-src` | `'self'` |
| `scriptSrc`, `fontSrc`, `connectSrc`, `frameSrc`, `mediaSrc` | `script-src`, `font-src`, `connect-src`, `frame-src`, `media-src` | `'self'` |
| `styleSrc` | `style-src` | `'self' 'unsafe-inline'` |
| `imgSrc` | `img-src` | `'self' data: https:` |
| `objectSrc`, `frameAncestors` | `object-src`, `frame-ancestors` | `'none'` |
| `formAction`, `baseUri` | `form-action`, `base-uri` | `'self'` |
| `reportOnly` | Selects the report-only header when `true` | `false` |
| `reportUri` | `report-uri` endpoint | Omitted |

```typescript
import { buildCspHeader, createCspConfig, getCspHeaderName } from "@inflatable-cookie/underlay/server";

const policy = createCspConfig({
  connectSrc: ["https://api.example.com"],
  reportOnly: true,
  reportUri: "/csp-report"
});

response.headers.set(getCspHeaderName(policy), buildCspHeader(policy));
```

`getCspHeaderName` selects the header and `buildCspHeader` serializes its value.
The optional nonce argument to `buildCspHeader` adds a `script-src` nonce
source. Supply it only when your renderer gives the same nonce to trusted
scripts.

---

## Input Validation

### Overview

Validate all inputs server-side to prevent injection attacks and malformed data. Underlay recommends using the `validator` crate for Rust.

### Rust: Auth DTO Validation

```rust
use validator::Validate;

#[derive(Debug, Deserialize, Validate)]
pub struct LoginPayload {
    #[validate(email(message = "Invalid email format"))]
    #[validate(length(max = 254, message = "Email too long"))]
    pub email: String,
    
    #[validate(length(min = 1, max = 128, message = "Invalid password length"))]
    pub password: String,
}

#[derive(Debug, Deserialize, Validate)]
pub struct RegisterPayload {
    #[validate(email(message = "Invalid email format"))]
    #[validate(length(max = 254, message = "Email too long"))]
    pub email: String,
    
    #[validate(length(min = 12, max = 128, message = "Password must be 12-128 characters"))]
    pub password: String,
    
    #[validate(length(min = 1, max = 100, message = "Name must be 1-100 characters"))]
    pub display_name: String,
}

#[derive(Debug, Deserialize, Validate)]
pub struct ChangePasswordPayload {
    #[validate(length(min = 1, max = 128))]
    pub current_password: String,
    
    #[validate(length(min = 12, max = 128))]
    pub new_password: String,
}
```

### Handler Validation

Create a helper for validation error responses:

```rust
use axum::{http::StatusCode, Json};
use validator::Validate;

/// Convert validation errors to API response.
fn validation_error_response(errors: validator::ValidationErrors) -> (StatusCode, Json<ErrorResponse>) {
    let messages: Vec<String> = errors
        .field_errors()
        .iter()
        .flat_map(|(field, errs)| {
            errs.iter().map(move |e| {
                e.message
                    .clone()
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| format!("Invalid {}", field))
            })
        })
        .collect();
    
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorResponse {
            error: "validation_error".to_string(),
            message: messages.join(", "),
        }),
    )
}

/// Login handler with validation.
pub async fn login(
    State(state): State<AppState>,
    Json(payload): Json<LoginPayload>,
) -> Result<Json<SessionTokens>, (StatusCode, Json<ErrorResponse>)> {
    // Validate input FIRST
    if let Err(errors) = payload.validate() {
        return Err(validation_error_response(errors));
    }
    
    // Proceed with login...
}
```

---

## Post-Login Redirect Validation

### Overview

Route protection writes the current path into a `redirectTo` query param so the
user returns where they started after login. That param is attacker-reachable
(anyone can craft a login link), so navigating to it blindly is an open
redirect: `?redirectTo=//evil.com` lands on a credential-harvesting clone.

### Required Pattern

Always resolve the param through `resolveRedirectTo()` before navigating. It
accepts only single-leading-slash same-origin paths and returns the fallback
(default `/`) for protocol-relative targets, backslash variants, schemes,
control characters, and encoded traversal.

```typescript
import { resolveRedirectTo } from "@inflatable-cookie/underlay/client/route-protection";
import { goto } from "$app/navigation";

const target = resolveRedirectTo(url.searchParams.get("redirectTo"), "/dashboard");
await goto(target);
```

`SpaFormShell` already routes its post-login `redirectTo` navigation through
this helper, and `createLoginRedirect()` refuses to write protocol-relative
pathnames into the param at the producer side. Consumer apps that hand-roll a
login page must apply the same helper — never pass a query-param value straight
to `goto()` or `window.location`.

## Secure Cookie Configuration

### Overview

Session cookies must be configured securely to prevent session hijacking.

### Required Cookie Flags

| Flag | Value | Purpose |
|------|-------|---------|
| `HttpOnly` | `true` | Prevent JavaScript access |
| `Secure` | `true` (prod) | HTTPS only transmission |
| `SameSite` | `Lax` or `Strict` | CSRF protection |
| `Path` | `/` | Cookie scope |

### SvelteKit Implementation

```typescript
import { env } from "$env/dynamic/public";

// Determine if we're in production (API uses HTTPS)
const isProduction = env.PUBLIC_API_BASE_URL?.startsWith("https://") ?? false;

// Set session cookie
event.cookies.set("access_token", tokens.accessToken, {
  path: "/",
  httpOnly: true,
  secure: isProduction,
  sameSite: "lax",
  maxAge: 60 * 15  // 15 minutes
});

event.cookies.set("refresh_token", tokens.refreshToken, {
  path: "/",
  httpOnly: true,
  secure: isProduction,
  sameSite: "lax",
  maxAge: 60 * 60 * 24 * 7  // 7 days
});
```

### Cookie Token Store

Underlay provides `createCookieTokenStore` for consistent cookie management:

```typescript
import { createCookieTokenStore } from "@inflatable-cookie/underlay/client/sveltekit";
import { env } from "$env/dynamic/public";

const isSecure = env.PUBLIC_API_BASE_URL?.startsWith("https://") ?? false;

const tokenStore = createCookieTokenStore(event.cookies, {
  accessTokenName: "access_token",
  refreshTokenName: "refresh_token",
  secure: isSecure,
  sameSite: "lax"
});

// Use in hooks
tokenStore.setTokens(tokens.accessToken, tokens.refreshToken);
const accessToken = tokenStore.getAccessToken();
tokenStore.clearTokens();
```

---

## Security Checklist

### Authentication
- [ ] Rate limiting on login endpoint (10/hour per email+IP)
- [ ] Rate limiting on registration endpoint (5/hour per IP)
- [ ] Account lockout after 5 failed attempts
- [ ] Password minimum 12 characters
- [ ] Common password blocking
- [ ] Secure password hashing (Argon2id)

### Session Management
- [ ] HttpOnly cookies for tokens
- [ ] Secure flag in production
- [ ] SameSite cookie attribute
- [ ] Short access token lifetime (15 min)
- [ ] Refresh token rotation

### Headers
- [ ] Enforced CSP with matching script nonces or hashes
- [ ] X-Content-Type-Options: nosniff
- [ ] X-Frame-Options: DENY
- [ ] Referrer-Policy: strict-origin-when-cross-origin

### Input Validation
- [ ] Email format validation
- [ ] Length limits on all string fields
- [ ] Server-side validation (never trust client)

### MFA (if applicable)
- [ ] TOTP support configured
- [ ] Passkey/WebAuthn support
- [ ] MFA required for admin accounts

---

## API Reference

### @inflatable-cookie/underlay/server

```typescript
function createSecurityHeadersConfig(config?: SecurityHeadersConfig): SecurityHeadersConfig;
function applySecurityHeaders(response: Response, securityHeaders: SecurityHeadersConfig): void;
```

See [standalone CSP configuration](#standalone-csp-configuration) for
`createCspConfig`, `buildCspHeader`, and `getCspHeaderName`. The legacy `generateNonce`,
`createCspResolveOptions`, and `applyCspHeaders` exports are deprecated.

### Rate-limit backends in Rust

```rust
use underlay_auth::ratelimit::{RateLimitBackend, RateLimitConfig};

// Backends implement the RateLimitBackend trait:
//   check / increment / reset / check_and_increment
pub trait RateLimitBackend { /* ... */ }

// InMemoryBackend: single-instance / non-production only (process-local
// counters; spread across replicas and wiped on restart).
let dev = underlay_auth::ratelimit::InMemoryBackend::single_instance();

// PostgresBackend (underlay-auth feature "ratelimit-postgres").
// Atomic INSERT ... ON CONFLICT counters shared across every app replica.
// Apply migrations/ratelimit/0001__rate_limit_counters.sql from underlay-auth.
let prod = underlay_auth::ratelimit::PostgresBackend::new(pool);

let config = RateLimitConfig::per_minute(10);
```

**Backend selection.** Any deployment running more than one app instance must
use `PostgresBackend` (or another shared-counter backend implementing
`RateLimitBackend`). `InMemoryBackend` is process-local: attackers spread
attempts across replicas and a restart clears every counter. There is no
`RedisBackend` in-tree today - implement the trait against Redis
(`INCR`+`EXPIRE`) if you prefer that store.

### Password strength in Rust

```rust
// Password strength
pub struct PasswordStrengthAnalyzer;
impl PasswordStrengthAnalyzer {
    pub fn new() -> Self;
    pub fn with_min_length(self, len: usize) -> Self;
    pub fn validate(&self, password: &str) -> Result<PasswordAnalysis, String>;
}
```

---

## Audit Logging

### Overview

Audit logging records administrative actions for security forensics, compliance, and debugging. Underlay provides `underlay_db::audit` (enabled via the `audit` feature on `underlay-db`) for structured audit trails.

### Why Audit Logging?

| Use Case | Benefit |
|----------|---------|
| Security Forensics | "Who deleted this pathway?" |
| Compliance | SOC 2, GDPR audit requirements |
| Debugging | Track down unexpected state changes |
| Accountability | Know who changed what, when |

### Database Schema

Create an audit log table in your migrations:

```sql
CREATE TABLE IF NOT EXISTS infra.audit_log (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    occurred_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    user_id UUID,  -- NULL for system-initiated actions
    action TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id UUID NOT NULL,
    details JSONB NOT NULL DEFAULT '{}',
    correlation_id TEXT,
    ip_address TEXT
);

-- Primary query pattern: recent entries
CREATE INDEX IF NOT EXISTS idx_audit_log_occurred_at
    ON infra.audit_log (occurred_at DESC);

-- Filter by user (who did what?)
CREATE INDEX IF NOT EXISTS idx_audit_log_user_id
    ON infra.audit_log (user_id)
    WHERE user_id IS NOT NULL;

-- Filter by resource (what happened to this resource?)
CREATE INDEX IF NOT EXISTS idx_audit_log_resource
    ON infra.audit_log (resource_type, resource_id);
```

### Rust Usage

```rust
use underlay_db::audit::{append_audit_log_to_table, AuditAction, AuditEntry, AuditTable};

let audit_table = AuditTable::parse("infra.audit_log")?;

// In your admin handler, after a successful operation:
let audit_entry = AuditEntry::new(
    Some(user.user_id),    // User who performed the action
    AuditAction::Create,   // Action type
    "pathway",             // Resource type
    pathway_id,            // Resource ID
)
.with_details(serde_json::json!({
    "name": &payload.name,
    "title": &payload.title,
}));

if let Err(e) = append_audit_log_to_table(&pool, &audit_table, audit_entry).await {
    // Log error but don't fail the request - audit is non-critical
    warn!("failed to write audit log: {}", e);
}
```

### Standard Action Types

The `AuditAction` enum provides common actions:

| Action | Use Case |
|--------|----------|
| `Create` | New resource created |
| `Update` | Resource modified |
| `Delete` | Resource deleted (soft or hard) |
| `Publish` | Resource made live/public |
| `Unpublish` | Resource hidden/unpublished |
| `Archive` | Resource archived |
| `Restore` | Resource restored from archive/deletion |
| `Grant` | Permission granted |
| `Revoke` | Permission revoked |
| `Login` | User login (success) |
| `Logout` | User logout |
| `SecurityChange` | Security setting changed |
| `Custom(String)` | App-specific actions |

### Async Fire-and-Forget

For non-blocking audit logging:

```rust
use underlay_db::audit::{append_audit_log_to_table_async, AuditTable};

let audit_table = AuditTable::parse("infra.audit_log")?;

// Fire-and-forget - doesn't block the request
append_audit_log_to_table_async(pool.clone(), audit_table, audit_entry);
```

### Query Filters

```rust
use underlay_db::audit::{list_audit_logs_from_table, AuditLogFilters, AuditTable};

let audit_table = AuditTable::parse("infra.audit_log")?;

let filters = AuditLogFilters::new()
    .with_action("create")
    .with_resource_type("pathway")
    .with_pagination(50, 0);

let entries = list_audit_logs_from_table(&pool, &audit_table, filters).await?;
```

### What to Log

**High Value** (strongly recommended):
- Resource create/delete operations
- Role and permission changes
- Security setting changes (MFA enable/disable)
- Login failures (for breach detection)

**Medium Value** (recommended):
- Resource updates
- Bulk operations
- Export operations

**Low Value** (optional):
- Read-only operations
- Frequent automated operations

### Security Checklist for Audit Logging

- [ ] Audit log table created with proper indexes
- [ ] Key admin actions logged (create, delete, security changes)
- [ ] Admin endpoint to view audit logs
- [ ] Audit log retention policy (e.g., 90 days for revoked sessions)
- [ ] Non-blocking logging (failures don't break requests)

---

## Frontend HTML Sanitization

Svelte `{@html ...}` bypasses auto-escaping, so all HTML sinks must sanitize before render.

Use focused Underlay helpers from `@inflatable-cookie/underlay/utils/html`:

- `sanitizeHtml(...)` for general rich text/markdown output
- `sanitizeEmbedHtml(...)` for media embed HTML (`iframe`/`audio`/`video`)
- `sanitizeSvgHtml(...)` for trusted SVG payloads such as QR codes

Example:

```ts
import { sanitizeEmbedHtml } from "@inflatable-cookie/underlay/utils/html";

const safeEmbedHtml = $derived(embedHtml ? sanitizeEmbedHtml(embedHtml) : "");
```

```svelte
{#if safeEmbedHtml}
  {@html safeEmbedHtml}
{/if}
```

Policy:

- Never pass API/user-provided HTML directly into `{@html}`.
- Prefer removing `{@html}` entirely when plain text/structured markup can be used.
- For every remaining sink, keep an explicit trust boundary + sanitizer call in the same file.

---

## Further Reading

- [060-authentication](./060-authentication.md) - Authentication providers
- [065-session-management](./065-session-management.md) - Session lifecycle
- [075-validation](./075-validation.md) - Input validation patterns
- [OWASP Authentication Cheat Sheet](https://cheatsheetseries.owasp.org/cheatsheets/Authentication_Cheat_Sheet.html)
- [MDN Content Security Policy](https://developer.mozilla.org/en-US/docs/Web/HTTP/CSP)
