# 130 - Testing

This document covers testing strategies for all layers of your Underlay application, from unit tests to end-to-end integration tests.

## Testing Philosophy

**Test pyramid approach:**
- **Many** unit tests (fast, focused, cheap to maintain)
- **Some** integration tests (test interactions between components)
- **Few** E2E tests (slow, brittle, expensive to maintain)

**Key principles:**
1. **Test behavior, not implementation** - Focus on what the code does, not how
2. **Fast feedback** - Tests should run quickly to enable rapid iteration
3. **Isolated tests** - Each test should be independent and repeatable
4. **Clear failures** - When a test fails, it should be obvious why

---

## Rust Backend Testing

### Unit Tests

Place unit tests in the same file as the code being tested:

```rust
// apps/api/crates/core/src/user.rs

#[derive(Debug, Clone)]
pub struct User {
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
}

impl User {
    pub fn is_valid_email(email: &str) -> bool {
        email.contains('@') && email.len() >= 3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_email_returns_true() {
        assert!(User::is_valid_email("user@example.com"));
    }

    #[test]
    fn invalid_email_returns_false() {
        assert!(!User::is_valid_email("invalid"));
        assert!(!User::is_valid_email("@"));
        assert!(!User::is_valid_email("a@"));
    }
}
```

### Integration Tests with Database

Create a `tests/` directory in your crate for integration tests:

```
apps/api/crates/db/
├── src/
│   ├── lib.rs
│   └── learning.rs
├── tests/
│   ├── learning_soft_delete.rs
│   └── auth_repository.rs
└── Cargo.toml
```

**Test database setup pattern:**

```rust
// apps/api/crates/db/tests/learning_soft_delete.rs

use myapp_db::{create_pool, run_migrations, DbPool};
use sqlx::Row;
use uuid::Uuid;

/// Get test database URL from environment
fn test_database_url() -> Option<String> {
    std::env::var("MYAPP_DATABASE_URL").ok()
}

/// Set up test database with migrations
async fn setup_db() -> DbPool {
    let Some(db_url) = test_database_url() else {
        unreachable!("setup_db called without MYAPP_DATABASE_URL")
    };

    let pool = create_pool(&db_url)
        .await
        .expect("failed to create test DB pool");

    run_migrations(&pool)
        .await
        .expect("failed to run migrations for test DB");

    pool
}

/// Seed test data for a learning graph
async fn seed_learning_graph(pool: &DbPool) -> (Uuid, Uuid, Uuid) {
    let module_id = Uuid::now_v7();
    let section_id = Uuid::now_v7();
    let area_id = Uuid::now_v7();

    // Use unique slugs to avoid conflicts between test runs
    let unique = Uuid::now_v7().to_string();
    let module_slug = format!("test-module-{}", unique);

    sqlx::query(
        r#"
        INSERT INTO learning.module (id, pathway_id, slug, code, title)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(module_id)
    .bind(pathway_id)
    .bind(module_slug)
    .bind("TST")
    .bind("Test Module")
    .execute(pool)
    .await
    .expect("failed to insert module");

    // ... more inserts ...

    (module_id, section_id, area_id)
}

#[tokio::test]
async fn soft_delete_module_cascades() {
    // Skip if no test database is configured
    if test_database_url().is_none() {
        return;
    }

    let pool = setup_db().await;
    let (module_id, section_id, area_id) = seed_learning_graph(&pool).await;

    // Verify setup
    let modules = list_modules(&pool, pathway_id)
        .await
        .expect("list_modules failed");
    assert_eq!(modules.len(), 1);

    // Perform soft delete
    let delete_batch_id = Uuid::now_v7();
    soft_delete_module_cascade(&pool, module_id, delete_batch_id)
        .await
        .expect("soft_delete_module_cascade failed");

    // Verify cascade
    let modules_after = list_modules(&pool, pathway_id)
        .await
        .expect("list_modules failed");
    assert_eq!(modules_after.len(), 0, "module should be hidden after soft delete");
}
```

**Test database configuration:**

```bash
# Provide this through the workspace test config or local secret surface.
MYAPP_DATABASE_URL=postgres://user:pass@localhost/myapp_test
```

**Run tests with test database:**

```bash
cd apps/api
cargo test -- --test-threads=1
```

**Note:** Use `--test-threads=1` to avoid concurrent database access issues in integration tests.

### Test Helpers and Assertions

Create reusable test helpers:

```rust
// apps/api/crates/db/tests/helpers.rs

use sqlx::Row;
use uuid::Uuid;

pub async fn assert_row_marked_deleted(
    pool: &DbPool,
    table: &str,
    id: Uuid,
    delete_batch_id: Uuid,
) {
    let sql = format!(
        "SELECT deleted_at, delete_batch_id FROM {} WHERE id = $1",
        table
    );
    let row = sqlx::query(&sql)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|_| panic!("failed to fetch row from {}", table));

    let deleted_at: Option<chrono::DateTime<chrono::Utc>> = row.get("deleted_at");
    let batch: Option<Uuid> = row.get("delete_batch_id");

    assert!(
        deleted_at.is_some(),
        "expected {} row to have deleted_at set",
        table
    );
    assert_eq!(
        batch,
        Some(delete_batch_id),
        "expected {} row delete_batch_id to match",
        table
    );
}

pub async fn assert_row_restored(pool: &DbPool, table: &str, id: Uuid) {
    let sql = format!(
        "SELECT deleted_at, delete_batch_id FROM {} WHERE id = $1",
        table
    );
    let row = sqlx::query(&sql)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|_| panic!("failed to fetch row from {}", table));

    let deleted_at: Option<chrono::DateTime<chrono::Utc>> = row.get("deleted_at");
    let batch: Option<Uuid> = row.get("delete_batch_id");

    assert!(
        deleted_at.is_none(),
        "expected {} row deleted_at cleared",
        table
    );
    assert!(batch.is_none(), "expected {} row batch cleared", table);
}
```

Use in tests:

```rust
#[tokio::test]
async fn test_soft_delete_and_restore() {
    let pool = setup_db().await;
    let id = seed_module(&pool).await;
    let batch_id = Uuid::now_v7();

    soft_delete(&pool, id, batch_id).await;
    assert_row_marked_deleted(&pool, "learning.module", id, batch_id).await;

    restore(&pool, batch_id).await;
    assert_row_restored(&pool, "learning.module", id).await;
}
```

---

## TypeScript/JavaScript Testing

### Vitest Configuration

Install dependencies:

```bash
# Declare Vitest in the owning workspace package manifest, then install once
# from the repository root.
effigy workspace:js:prepare
```

Create `vitest.config.ts`:

```typescript
// packages/client/vitest.config.ts
import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    globals: true,
    environment: "node",
    coverage: {
      provider: "v8",
      reporter: ["text", "html"],
      exclude: ["node_modules/", "dist/", "**/*.test.ts"],
    },
  },
});
```

### Underlay Component Test Hygiene (Svelte/Vitest)

Underlay pins jsdom to 31.0.1 because Nightfire rendering fails with jsdom
31.1.0 or later on Bun below 1.5.0.

Underlay component tests use a shared lifecycle setup to prevent jsdom teardown races and keep tests consistent.

**Required rules:**

1. Component tests must rely on shared setup (`vitest.component.config.ts` `setupFiles`) for cleanup.
2. Do not call `cleanup()` directly inside `*.component.test.ts` files.
3. Do not import `cleanup` from `@testing-library/svelte` in `*.component.test.ts`.
4. If a test uses `vi.useFakeTimers()`, it must restore with `vi.useRealTimers()` in the same file.
5. Do not use `window.alert`, `window.confirm`, or `window.prompt` in tests.

**Shared setup location:**

- `ts/tests/setup/vitest-component.setup.ts`

**Guardrail check:**

```bash
effigy check:component-test-hygiene
```

This check is part of the repository's `effigy validate` surface and should
remain green before merge.

### Unit Tests for API Commands

Test API client commands using `@inflatable-cookie/underlay/testing` mock HTTP clients:

```typescript
// packages/client/tests/learning-commands.test.ts

import { describe, expect, it } from "vitest";
import type { LearningModule } from "../src/types/learning-types";
import type { ListResponse, SingleResponse } from "../src/types/common-types";
import { createLearningCommands } from "../src/commands/learning-commands";
import { createMockHttpClient } from "@inflatable-cookie/underlay/testing";

describe("learning commands", () => {
  it("getModules calls the correct path and returns the data", async () => {
    const http = createMockHttpClient();
    const expected: ListResponse<LearningModule> = {
      data: [
        {
          moduleId: "mod-1",
          slug: "f3-financial-accounting",
          code: "F3",
          title: "Financial Accounting",
          description: "Core financial accounting module.",
        },
      ],
    };
    http.nextResponse = expected;

    const learning = createLearningCommands(http as any);

    const result = await learning.getModules();

    expect(http.calls).toEqual([{ method: "GET", path: "/v1/learning/modules" }]);
    expect(result).toEqual(expected);
  });

  it("getModule calls the correct path with encoded moduleId", async () => {
    const http = createMockHttpClient();
    const expected: SingleResponse<LearningModule> = {
      data: {
        moduleId: "mod/with special",
        slug: "ma-management-accounting",
        code: "MA",
        title: "Management Accounting",
        description: null,
      },
    };
    http.nextResponse = expected;

    const learning = createLearningCommands(http as any);

    const moduleId = "mod/with special";
    const result = await learning.getModule(moduleId);

    expect(http.calls).toEqual([
      {
        method: "GET",
        path: `/v1/learning/modules/${encodeURIComponent(moduleId)}`,
      },
    ]);
    expect(result).toEqual(expected);
  });
});
```

**Key patterns:**
- Use fake/mock implementations for external dependencies
- Test that the correct HTTP paths are called
- Test that parameters are properly encoded
- Test that responses are correctly typed

### Integration Tests Against Real API

For integration tests, use a real HTTP client against a test server:

```typescript
// packages/client/tests/integration-learning.test.ts

import { describe, expect, it, beforeAll, afterAll } from "vitest";
import { createClient } from "../src/client";

let apiUrl: string;

beforeAll(async () => {
  // Start test server or use existing one
  apiUrl = process.env.API_URL || "http://localhost:3001";
});

afterAll(async () => {
  // Cleanup if needed
});

describe("learning integration", () => {
  it("can fetch modules from real API", async () => {
    const client = createClient(apiUrl);
    const response = await client.learning.getModules();

    expect(response.data).toBeDefined();
    expect(Array.isArray(response.data)).toBe(true);
  });
});
```

**Run integration tests separately:**

```json
{
  "scripts": {
    "test": "vitest run",
    "test:unit": "vitest run --exclude tests/integration-*.test.ts",
    "test:integration": "vitest run tests/integration-*.test.ts"
  }
}
```

---

## Frontend Testing (SvelteKit)

### Component Testing

Test Svelte components using `@testing-library/svelte`:

```bash
# Add these dev dependencies to the owning workspace package manifest, then
# install once from the repository root.
effigy workspace:js:prepare
```

```typescript
// apps/front/tests/TextInput.test.ts

import { describe, it, expect } from "vitest";
import { render, fireEvent } from "@testing-library/svelte";
import { TextInput } from "@inflatable-cookie/poodle-svelte";

describe("TextInput", () => {
  it("renders with placeholder text", () => {
    const { getByPlaceholderText } = render(TextInput, {
      props: { placeholder: "Search projects" },
    });
    expect(getByPlaceholderText("Search projects")).toBeInTheDocument();
  });

  it("updates value when typed into", async () => {
    const { getByRole } = render(TextInput, {
      props: {
        value: "",
        placeholder: "Search projects",
      },
    });

    const input = getByRole("textbox");
    await fireEvent.input(input, { target: { value: "alpha" } });
    expect(input).toHaveValue("alpha");
  });

  it("is disabled when disabled prop is true", () => {
    const { getByRole } = render(TextInput, {
      props: { value: "", disabled: true },
    });
    expect(getByRole("textbox")).toBeDisabled();
  });
});
```

### Load Function Testing

Test SvelteKit load functions:

```typescript
// apps/front/tests/load-functions.test.ts

import { describe, it, expect } from "vitest";
import { load } from "../src/routes/modules/+page.server";

describe("modules load function", () => {
  it("fetches modules from API", async () => {
    const mockFetch = async (url: string) => {
      if (url.includes("/v1/learning/modules")) {
        return new Response(
          JSON.stringify({
            data: [{ moduleId: "1", title: "Test Module" }],
          }),
          { status: 200 }
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    };

    const result = await load({
      fetch: mockFetch,
      locals: { authToken: "test-token" },
    } as any);

    expect(result.modules).toEqual([
      { moduleId: "1", title: "Test Module" },
    ]);
  });
});
```

---

## End-to-End Testing (Playwright)

### Setup

Install Playwright:

```bash
cd apps/front
bun create playwright
```

### E2E Test Example

```typescript
// apps/front/tests/e2e/login.spec.ts

import { test, expect } from "@playwright/test";

test.describe("Login flow", () => {
  test("user can log in with valid credentials", async ({ page }) => {
    await page.goto("/login");

    await page.fill('input[name="email"]', "test@example.com");
    await page.fill('input[name="password"]', "password123");
    await page.click('button[type="submit"]');

    await expect(page).toHaveURL("/dashboard");
    await expect(page.locator("h1")).toContainText("Dashboard");
  });

  test("shows error for invalid credentials", async ({ page }) => {
    await page.goto("/login");

    await page.fill('input[name="email"]', "wrong@example.com");
    await page.fill('input[name="password"]', "wrongpassword");
    await page.click('button[type="submit"]');

    await expect(page.locator(".error")).toContainText(
      "Invalid email or password"
    );
  });
});
```

**Run E2E tests:**

```bash
bun playwright test
bun playwright test --ui  # Interactive mode
bun playwright test --debug  # Debug mode
```

---

## Test Organization

### Directory Structure

```
apps/front/
├── src/
│   ├── routes/
│   │   ├── +page.svelte
│   │   └── +page.server.ts
│   └── lib/
│       └── components/
│           └── TextInput.svelte
├── tests/
│   ├── unit/
│   │   ├── TextInput.test.ts
│   │   └── utils.test.ts
│   ├── integration/
│   │   └── api-client.test.ts
│   └── e2e/
│       ├── login.spec.ts
│       └── dashboard.spec.ts
└── vitest.config.ts
```

### Naming Conventions

- **Unit tests**: `<filename>.test.ts` or `<ComponentName>.test.ts`
- **Integration tests**: `integration-<feature>.test.ts`
- **E2E tests**: `<feature>.spec.ts`

---

## CI Integration

### GitHub Actions Example

```yaml
# .github/workflows/test.yml
name: Tests

on:
  push:
    branches: [main]
  pull_request:

jobs:
  rust-tests:
    runs-on: ubuntu-latest
    services:
      postgres:
        image: postgres:15
        env:
          POSTGRES_USER: test
          POSTGRES_PASSWORD: test
          POSTGRES_DB: myapp_test
        ports:
          - 5432:5432
        options: >-
          --health-cmd pg_isready
          --health-interval 10s
          --health-timeout 5s
          --health-retries 5

    steps:
      - uses: actions/checkout@v4
      - uses: actions-rs/toolchain@v1
        with:
          toolchain: stable
      - name: Run Rust tests
        run: |
          cd apps/api
          cargo test
        env:
          MYAPP_DATABASE_URL: postgres://test:test@localhost/myapp_test

  typescript-tests:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: oven-sh/setup-bun@v2
        with:
          bun-version: 1.3.14
      - uses: inflatable-cookie/setup-effigy@987fd556617ea2c3e0ab5cef6b47b250817f50c8 # v1.0.0
        with:
          version: "0.11.0"
      - name: Install workspace dependencies
        run: effigy workspace:js:prepare
      - name: Run repository validation
        run: effigy validate
        env:
          API_URL: http://localhost:3000

  e2e-tests:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: oven-sh/setup-bun@v2
        with:
          bun-version: 1.3.14
      - uses: inflatable-cookie/setup-effigy@987fd556617ea2c3e0ab5cef6b47b250817f50c8 # v1.0.0
        with:
          version: "0.11.0"
      - name: Install workspace dependencies
        run: effigy workspace:js:prepare
      - name: Install Playwright browsers
        run: bun playwright install --with-deps
      - name: Run E2E tests
        run: bun playwright test apps/front/tests/e2e
```

---

## Test Coverage

### Rust Coverage with cargo-tarpaulin

```bash
cargo install cargo-tarpaulin

cd apps/api
cargo tarpaulin --out Html --output-dir coverage
```

### TypeScript Coverage with Vitest

```bash
bun vitest run packages/client --coverage
```

**View coverage reports:**
- Rust: Open `coverage/index.html`
- TypeScript: Open `coverage/index.html`

---

## Performance Testing

### Basic Load Testing with k6

```javascript
// tests/load/modules.js
import http from "k6/http";
import { check, sleep } from "k6";

export const options = {
  vus: 10, // 10 virtual users
  duration: "30s",
};

export default function () {
  const res = http.get("http://localhost:3000/v1/learning/modules", {
    headers: { Authorization: "Bearer test-token" },
  });

  check(res, {
    "status is 200": (r) => r.status === 200,
    "response time < 200ms": (r) => r.timings.duration < 200,
  });

  sleep(1);
}
```

**Run load test:**

```bash
k6 run tests/load/modules.js
```

---

## Best Practices

### Do's
- ✅ **Test behavior**, not implementation details
- ✅ **Use descriptive test names** that explain what is being tested
- ✅ **Keep tests focused** - one assertion per logical behavior
- ✅ **Use test fixtures** for reusable test data
- ✅ **Mock external dependencies** in unit tests
- ✅ **Run tests in CI/CD** on every commit
- ✅ **Test error cases** as well as happy paths

### Don'ts
- ❌ **Don't test framework code** - trust that SvelteKit/Axum work
- ❌ **Don't make tests depend on each other** - each test should be independent
- ❌ **Don't skip test cleanup** - always clean up test data
- ❌ **Don't test implementation details** - test public APIs
- ❌ **Don't commit flaky tests** - fix or remove them

---

## See Also

**Related Guides:**
- **[050-database.md](./050-database.md)** - Database setup for testing
- **[070-api-handlers.md](./070-api-handlers.md)** - Testing API endpoints
- **[100-frontend-web.md](./100-frontend-web.md)** - Frontend testing patterns
- **[150-ci-cd.md](./150-ci-cd.md)** - CI/CD integration

**Key Topics:**
- Test database setup with migrations
- Fake HTTP clients for API command testing
- Playwright for E2E testing
- Coverage reporting with tarpaulin and vitest

---

## Underlay Testing Utilities (`underlay-testing`)

The `underlay-testing` crate provides reusable test utilities to reduce boilerplate in Underlay applications.

### Installation

Add the crate to your `Cargo.toml` as a dev dependency:

```toml
[dev-dependencies]
underlay-testing = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", tag = "v0.9.5", features = ["full"] }
```

#### Features

| Feature | Description |
|---------|-------------|
| `db` | Database testing with testcontainers (requires Docker) |
| `server` | HTTP/API testing with in-memory Axum server |
| `full` | All features enabled |

### Quick Start

```rust
use underlay_testing::{TestDb, TestServer, Fixtures};

#[tokio::test]
async fn test_create_user() {
    // Set up isolated database
    let db = TestDb::new().await;
    db.run_migrations("./migrations").await.unwrap();

    // Create test server with your app
    let app = create_app(db.pool().clone());
    let server = TestServer::new(app);

    // Make a request
    let response = server
        .post("/api/users")
        .json(&json!({
            "email": Fixtures::email("user"),
            "username": Fixtures::username("test")
        }))
        .send()
        .await;

    response.assert_created();

    // Required when UNDERLAY_TEST_DATABASE_URL is set.
    db.cleanup().await.unwrap();
}
```

### TestDb - Database Testing

`TestDb` provides isolated PostgreSQL schemas for each test. By default it
starts a Docker container. When `UNDERLAY_TEST_DATABASE_URL` is set, it
connects to that database instead. Each generated schema name is validated
through Underlay's typed SQL identifier boundary before it is used in schema
creation, search-path setup, or cleanup.

`Drop` does not drop the test schema. Async teardown has to be explicit.

- Container mode (default): dropping `TestDb` stops the container, which
  destroys the database. Call `cleanup()` only if you need to reset the
  schema mid-test.
- External mode (`UNDERLAY_TEST_DATABASE_URL`): call `db.cleanup().await`
  before the test ends, or the `test_*` schema remains on the shared
  database.

#### Requirements

- Docker or a Docker-compatible runtime (Colima, OrbStack, Docker Desktop),
  unless `UNDERLAY_TEST_DATABASE_URL` points at an already-provisioned
  throwaway Postgres
- Start Docker before running container-backed tests: `colima start` or
  equivalent

#### Basic Usage

```rust
use underlay_testing::TestDb;

#[tokio::test]
async fn test_with_database() {
    let db = TestDb::new().await;
    
    // Each test gets its own schema - complete isolation
    assert!(db.schema_name().starts_with("test_"));
    
    // Use the pool for queries
    sqlx::query("CREATE TABLE users (id INT)")
        .execute(db.pool())
        .await
        .unwrap();

    // Required when UNDERLAY_TEST_DATABASE_URL is set.
    db.cleanup().await.unwrap();
}
```

#### Running Migrations

```rust
// Option 1: From a directory path
db.run_migrations("./migrations").await.unwrap();

// Option 2: Using SQLx's embedded migrator
use sqlx::migrate::Migrator;
static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
db.run_migrator(&MIGRATOR).await.unwrap();
```

#### Loading Fixtures

```rust
// Load SQL directly
db.load_fixture("INSERT INTO users (name) VALUES ('test')").await.unwrap();

// Load from a file
db.load_fixture_file("./fixtures/users.sql").await.unwrap();

// Programmatic seeding with type safety
db.seed(|pool| async move {
    sqlx::query("INSERT INTO users (name) VALUES ($1)")
        .bind("Alice")
        .execute(&pool)
        .await?;
    Ok(())
}).await.unwrap();
```

### TestServer - HTTP Testing

`TestServer` provides in-memory HTTP testing without binding to network ports.

#### Basic Usage

```rust
use underlay_testing::TestServer;
use axum::{Router, routing::get};

async fn hello() -> &'static str {
    "Hello, World!"
}

#[tokio::test]
async fn test_endpoint() {
    let app = Router::new().route("/hello", get(hello));
    let server = TestServer::new(app);

    let response = server.get("/hello").send().await;

    response.assert_ok();
    assert_eq!(response.text(), "Hello, World!");
}
```

#### Request Methods

```rust
server.get("/path")
server.post("/path")
server.put("/path")
server.patch("/path")
server.delete("/path")
```

#### Request Building

```rust
// Add headers
server.get("/path")
    .header("X-Custom", "value")
    .send().await;

// JSON body
server.post("/users")
    .json(&json!({ "name": "Alice" }))
    .send().await;

// Bearer token authentication
server.get("/protected")
    .bearer_token("your-jwt-here")
    .send().await;
```

#### Authentication Helpers

For testing authenticated endpoints without real JWTs:

```rust
// Authenticate as a regular user
server.get("/api/profile")
    .with_user("user-uuid-here")
    .send().await;

// Authenticate as an admin
server.get("/api/admin/settings")
    .with_admin("admin-uuid-here")
    .send().await;

// Custom role
server.get("/api/moderator/queue")
    .with_user("user-uuid")
    .with_role("moderator")
    .send().await;
```

**Note:** These helpers set `X-Test-User-Id` and `X-Test-User-Role` headers. Configure your test middleware to read these headers and populate the auth context.

#### Response Assertions

```rust
let response = server.get("/path").send().await;

// Status assertions
response.assert_ok();           // 200
response.assert_created();      // 201
response.assert_no_content();   // 204
response.assert_bad_request();  // 400
response.assert_unauthorized(); // 401
response.assert_forbidden();    // 403
response.assert_not_found();    // 404
response.assert_status(StatusCode::CONFLICT);

// Body access
let text = response.text();
let bytes = response.bytes();
let data: MyStruct = response.json();

// Headers
if let Some(content_type) = response.header("content-type") {
    assert!(content_type.contains("application/json"));
}
```

### Fixtures - Test Data

#### Basic Fixtures

```rust
use underlay_testing::Fixtures;

// Unique IDs
let id = Fixtures::id();           // UUID v7
let id_str = Fixtures::id_string();

// User data
let email = Fixtures::email("user");     // user-abc123@test.example.com
let username = Fixtures::username("test"); // test_abc123
let password = Fixtures::password();      // TestPassword123!_abc123
```

#### Auth Fixtures

```rust
use underlay_testing::AuthFixtures;

let access_token = AuthFixtures::access_token();   // test_access_<uuid>
let refresh_token = AuthFixtures::refresh_token(); // test_refresh_<uuid>
let api_key = AuthFixtures::api_key("sk");         // sk_<uuid>
let session_id = AuthFixtures::session_id();       // <uuid>
let csrf = AuthFixtures::csrf_token();             // csrf_<uuid>

// User seeding helper
let (id, email, username, password_hash) = AuthFixtures::user_seed("admin");
```

#### Timestamp Fixtures

```rust
use underlay_testing::TimestampFixtures;

let now = TimestampFixtures::now();
let week_ago = TimestampFixtures::past_days(7);
let tomorrow = TimestampFixtures::future_days(1);
let expired = TimestampFixtures::expired();       // 1 hour ago
let valid = TimestampFixtures::not_expired();     // 1 hour from now
```

### Full Example

```rust
use underlay_testing::{TestDb, TestServer, Fixtures, AuthFixtures, TimestampFixtures};

#[tokio::test]
async fn test_user_workflow() {
    // Database setup
    let db = TestDb::new().await;
    db.run_migrations("./migrations").await.unwrap();

    // Seed an admin user
    let (admin_id, admin_email, _, _) = AuthFixtures::user_seed("admin");
    db.load_fixture(&format!(
        "INSERT INTO users (id, email, role) VALUES ('{}', '{}', 'admin')",
        admin_id, admin_email
    )).await.unwrap();

    // Create server
    let app = create_app(db.pool().clone());
    let server = TestServer::new(app);

    // Test creating a user as admin
    let new_user_email = Fixtures::email("newuser");
    let response = server
        .post("/api/admin/users")
        .with_admin(&admin_id.to_string())
        .json(&json!({
            "email": new_user_email,
            "username": Fixtures::username("new"),
            "expires_at": TimestampFixtures::future_days(30)
        }))
        .send()
        .await;

    response.assert_created();

    // Verify user was created
    let user: serde_json::Value = response.json();
    assert_eq!(user["email"], new_user_email);

    // Required when UNDERLAY_TEST_DATABASE_URL is set.
    db.cleanup().await.unwrap();
}
```

### Migrating from Manual Setup

#### Before (manual setup)

```rust
#[tokio::test]
async fn test_endpoint() {
    let docker = Cli::default();
    let node = docker.run(Postgres::default());
    let url = format!("postgres://postgres:postgres@127.0.0.1:{}/postgres", 
        node.get_host_port_ipv4(5432));
    let pool = PgPool::connect(&url).await.unwrap();
    
    sqlx::query("CREATE SCHEMA test_schema").execute(&pool).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    
    // ... 50+ lines of boilerplate
}
```

#### After (with underlay-testing)

```rust
#[tokio::test]
async fn test_endpoint() {
    let db = TestDb::new().await;
    db.run_migrations("./migrations").await.unwrap();

    // Ready to test!

    // Required when UNDERLAY_TEST_DATABASE_URL is set.
    db.cleanup().await.unwrap();
}
```

### Running Tests

```bash
# Run tests with all features
cargo test --features full

# Run only database tests (requires Docker)
cargo test --features db -- --ignored

# Run HTTP tests (no Docker needed)
cargo test --features server
```

### Best Practices for underlay-testing

1. **One assertion per test** - Keep tests focused
2. **Use descriptive fixture prefixes** - `Fixtures::email("admin")` vs `Fixtures::email("x")`
3. **Call `cleanup()` for external databases** - `Drop` does not drop the
   schema. Required when `UNDERLAY_TEST_DATABASE_URL` is set; container-backed
   tests can skip it because the container dies with `TestDb`
4. **Parallel tests are isolated** - Each test gets its own schema
5. **Use auth helpers consistently** - Configure middleware to read test headers

## Next Steps

- [140-local-development.md](./140-local-development.md)
