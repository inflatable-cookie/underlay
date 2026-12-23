# Selection History & Server-Curated Suggestions

This guide covers Underlay's infrastructure for intelligent suggestions in relation selectors. The pattern tracks user selections client-side and sends them as hints to the server, which returns a prioritized list of suggestions.

UI note:
- selector and picker-shell composition now belongs in Poodle plus app-local
  code
- use this guide for the retained suggestion/history runtime only
- use Poodle’s picker/detail/dialog guides for the visible selector posture

## Overview

When users work with relation selectors (e.g., selecting a Level for a Module), showing intelligent suggestions improves UX significantly. Rather than always showing items alphabetically or by creation date, we can prioritize items the user has recently selected.

### The Pattern

```
┌─────────────────────────────────────────────────────────────────────────┐
│                           CLIENT SIDE                                   │
│                                                                         │
│  ┌─────────────────┐    ┌──────────────────┐    ┌──────────────────┐   │
│  │ User selects    │───▶│ SelectionHistory │───▶│ localStorage     │   │
│  │ "Level A"       │    │ .track(id)       │    │ stores ID        │   │
│  └─────────────────┘    └──────────────────┘    └──────────────────┘   │
│                                                                         │
│  ┌─────────────────┐    ┌──────────────────┐    ┌──────────────────┐   │
│  │ User opens      │───▶│ SelectionHistory │───▶│ API request with │   │
│  │ selector again  │    │ .getRecentIds()  │    │ ?recentHints=... │   │
│  └─────────────────┘    └──────────────────┘    └──────────────────┘   │
│                                                                         │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│                           SERVER SIDE                                   │
│                                                                         │
│  ┌─────────────────┐    ┌──────────────────┐    ┌──────────────────┐   │
│  │ Parse query     │───▶│ SuggestionQuery  │───▶│ SQL ORDER BY     │   │
│  │ params          │    │ builder          │    │ hint priority    │   │
│  └─────────────────┘    └──────────────────┘    └──────────────────┘   │
│                                                                         │
└─────────────────────────────────────────────────────────────────────────┘
```

### Components

| Layer | Component | Package | Purpose |
|-------|-----------|---------|---------|
| Client Storage | `createSelectionHistory()` | `@inflatable-cookie/underlay/runtime/data` | Track selections in localStorage |
| UI Integration | `selectionHistory` prop | App-local selector shell | Auto-track and provide hints |
| Request Building | `appendSuggestionParams()` | `@inflatable-cookie/underlay/client/suggestions` | Build API URLs with hints |
| Server Parsing | `SuggestionParams` | `underlay_core::query::suggestions` (Rust) | Parse query parameters |
| Query Building | `SuggestionQuery` | `underlay_core::query::suggestions` (Rust) | Build prioritized SQL |

## Client-Side: Selection History

### Creating a History Tracker

Create a history tracker for each entity type you want to track:

```typescript
// src/lib/stores/selection-history.ts
import { createSelectionHistory } from "@inflatable-cookie/underlay/runtime/data";

// Track recently selected levels
export const levelSelectionHistory = createSelectionHistory("learning.levels", {
  maxItems: 20,        // Keep last 20 selections (default)
  storageType: "local" // Persist across sessions (default)
});

// Track recently selected pathways
export const pathwaySelectionHistory = createSelectionHistory("learning.pathways", {
  maxItems: 10,
  storageType: "local"
});

// Session-only tracking (cleared when tab closes)
export const tempHistory = createSelectionHistory("temp.items", {
  storageType: "session"
});
```

### Storage Key Format

History is stored in localStorage/sessionStorage with keys like:
```
underlay:selection-history:learning.levels
underlay:selection-history:learning.pathways
```

### API Reference

```typescript
interface SelectionHistory {
  // Track a selection (moves to front if already exists)
  track(id: string): void;

  // Track multiple selections at once
  trackMultiple(ids: string[]): void;

  // Get recent IDs (most recent first)
  getRecentIds(limit?: number): string[];

  // Check if an ID is in history
  hasRecent(id: string): boolean;

  // Remove an ID (e.g., if item was deleted)
  remove(id: string): void;

  // Clear all history for this tracker
  clear(): void;

  // Get the storage key (for debugging)
  getStorageKey(): string;
}
```

### Manual Usage

While RelationSelector handles tracking automatically, you can use the history directly:

```typescript
import { levelSelectionHistory } from "$lib/stores/selection-history";

// Track a selection
levelSelectionHistory.track("level-123");

// Get hints for an API call
const hints = levelSelectionHistory.getRecentIds(5); // Last 5 selections

// Check if something was recently used
if (levelSelectionHistory.hasRecent("level-456")) {
  // Show as "recent" in UI
}

// Clean up after deletion
levelSelectionHistory.remove("deleted-level-id");
```

## UI Integration: App-Local Selector Shell

### Automatic Tracking

Pass a `selectionHistory` prop through your app-local selector shell for
automatic tracking:

```svelte
<script lang="ts">
  import CategorySelector from "$lib/components/CategorySelector.svelte";
  import type { SuggestionOptions } from "@inflatable-cookie/underlay/runtime/relations";
  import { levelSelectionHistory } from "$lib/stores/selection-history";
  import { api } from "$lib/api";

  let levelId = $state<string | null>(null);

  // Suggestions function receives hints automatically
  async function suggestLevels(options?: SuggestionOptions) {
    return await api.getLevels({
      suggestions: true,
      recentHints: options?.recentHints // Passed automatically by RelationSelector
    });
  }
</script>

<CategorySelector
  label="Select Level"
  bind:value={levelId}
  search={searchLevels}
  suggestions={suggestLevels}
  selectionHistory={levelSelectionHistory}
/>
```

### What Happens Automatically

1. **On selection**: `selectionHistory.track(item.id)` is called
2. **On open**: `selectionHistory.getRecentIds()` is called and passed to `suggestions()`
3. **On create**: New items are tracked when created via the app-local inline-create flow

### SuggestionOptions Type

```typescript
interface SuggestionOptions {
  /** Recent selection IDs as hints for server-side ordering */
  recentHints?: string[];
}
```

## Request Building

### Using appendSuggestionParams

Build API URLs with suggestion parameters:

```typescript
import {
  appendSuggestionParams,
  type SuggestionRequestOptions
} from "@inflatable-cookie/underlay/client/suggestions";

async function getLevelsForPathway(
  pathwayId: string,
  options?: SuggestionRequestOptions
): Promise<Level[]> {
  const path = appendSuggestionParams(
    `/v1/admin/pathways/${pathwayId}/levels`,
    options
  );
  // Result: "/v1/admin/pathways/abc/levels?suggestions=true&recentHints=id1,id2,id3"

  const response = await fetch(path);
  return response.json();
}
```

### SuggestionRequestOptions Type

```typescript
interface SuggestionRequestOptions {
  /** Request server-curated suggestions instead of full list */
  suggestions?: boolean;
  /** Hint IDs (recently selected) to prioritize in results */
  recentHints?: string[];
}
```

### Alternative: buildSuggestionParams

For more control, use `buildSuggestionParams` to get URLSearchParams:

```typescript
import { buildSuggestionParams } from "@inflatable-cookie/underlay/client/suggestions";

const params = buildSuggestionParams({
  suggestions: true,
  recentHints: ["id1", "id2"]
});

// Merge with other params
params.set("filter[status]", "active");

const url = `/api/items?${params.toString()}`;
```

### Parsing Hints (Server-Side TypeScript)

If you need to parse hints on a TypeScript server:

```typescript
import { parseHintsParam } from "@inflatable-cookie/underlay/client/suggestions";

// In a SvelteKit server load function
export async function load({ url }) {
  const hintsParam = url.searchParams.get("recentHints");
  const hintIds = parseHintsParam(hintsParam);
  // ["id1", "id2", "id3"]
}
```

## Server-Side: Rust Implementation

### The Core Suggestions Module

Add to your Cargo.toml:

```toml
[dependencies]
underlay-core = { git = "ssh://git@github.com/inflatable-cookie/underlay.git", tag = "rust-vX.Y.Z", features = ["suggestions"] }
```

### Parsing Query Parameters

Axum can deserialize `SuggestionParams` directly. The parser trims hint IDs,
keeps their first occurrence, and caps the distinct hints at `MAX_RECENT_HINTS`.

```rust
use axum::{extract::Query, Json};
use underlay_core::query::suggestions::SuggestionParams;

async fn suggestion_hints(Query(params): Query<SuggestionParams>) -> Json<Option<Vec<String>>> {
    Json(params.wants_suggestions().then(|| params.recent_hints_owned()))
}
```

### Building Prioritized Queries

Use `SuggestionQuery` to set the hints, result limit, and ordering strategy.
The repository supplies the SQL and applies the same access rules as its list endpoint.

```rust
use sqlx::{types::Uuid, PgPool};
use underlay_core::query::suggestions::{SuggestionOrder, SuggestionParams, SuggestionQuery};

pub async fn list_levels_with_suggestions(
    pool: &PgPool,
    pathway_id: Uuid,
    params: &SuggestionParams,
) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    let query = SuggestionQuery::new()
        .with_hints(params.recent_hints())
        .with_limit(15)
        .with_order(SuggestionOrder::HintsThenAlphabetical);
    let hint_ids: Vec<Uuid> = query.hint_ids().iter()
        .filter_map(|hint| Uuid::parse_str(hint).ok())
        .collect();

    sqlx::query_as(r#"
        SELECT l.id, l.title
        FROM learning.level l
        WHERE l.pathway_id = $1 AND l.deleted_at IS NULL
        ORDER BY array_position($2, l.id) NULLS LAST, lower(l.title), l.id
        LIMIT $3
    "#)
    .bind(pathway_id)
    .bind(hint_ids)
    .bind(query.limit() as i64)
    .fetch_all(pool)
    .await
}
```

### PostgreSQL Query Pattern

Use `array_position` to rank eligible rows in hint order, then apply the
repository's usual ordering to fill the remaining slots.

```sql
SELECT l.id, l.title, l.description
FROM learning.level l
WHERE l.pathway_id = $1 AND l.deleted_at IS NULL
ORDER BY
    array_position($2, l.id) NULLS LAST,
    l.weight,
    l.title
LIMIT 15
```

## Complete Example

### 1. Create Selection History Store

```typescript
// acme-admin/src/lib/stores/selection-history.ts
import { createSelectionHistory } from "@inflatable-cookie/underlay/runtime/data";

export const levelSelectionHistory = createSelectionHistory("learning.levels", {
  maxItems: 20,
  storageType: "local"
});
```

### 2. API Client Function

```typescript
// acme-client/src/commands/learning-commands.ts
import {
  appendSuggestionParams,
  type SuggestionRequestOptions
} from "@inflatable-cookie/underlay/client/suggestions";

export async function getLevelsForPathway(
  pathwayId: string,
  fetchFn: typeof fetch,
  accessToken: string,
  options?: SuggestionRequestOptions
): Promise<LearningLevel[]> {
  const http = getHttpClient({ fetchFn, accessToken });
  const path = appendSuggestionParams(
    `/v1/admin/learning/pathways/${encodeURIComponent(pathwayId)}/levels`,
    options
  );
  const response = await http.get<ListResponse<LearningLevel>>(path);
  return response.data;
}
```

### 3. Form Component

```svelte
<!-- acme-admin/src/lib/forms/learning/ModuleForm.svelte -->
<script lang="ts">
  import LevelSelector from "$lib/components/LevelSelector.svelte";
  import type {
    SelectableRelation,
    SuggestionOptions
  } from "@inflatable-cookie/underlay/runtime/relations";
  import { levelSelectionHistory } from "$lib/stores/selection-history";
  import { learningCommands } from "@acme-client";

  interface Props {
    pathwayId: string;
    fetchLevelsForPathway: typeof learningCommands.getLevelsForPathway;
  }

  let { pathwayId, fetchLevelsForPathway }: Props = $props();
  let levelId = $state<string | null>(null);

  function levelToSelectable(level: LearningLevel): SelectableRelation {
    return {
      id: level.levelId,
      label: level.title,
      description: level.description
    };
  }

  async function searchLevels(query: string) {
    const levels = await fetchLevelsForPathway(pathwayId, { /* search params */ });
    const filtered = levels.filter(l =>
      l.title.toLowerCase().includes(query.toLowerCase())
    );
    // This is selector search output, not an API wire envelope.
    return { items: filtered.map(levelToSelectable), total: filtered.length };
  }

  async function suggestLevels(options?: SuggestionOptions) {
    const levels = await fetchLevelsForPathway(pathwayId, {
      suggestions: true,
      recentHints: options?.recentHints
    });
    return levels.map(levelToSelectable);
  }
</script>

<LevelSelector
  label="Select Level"
  bind:value={levelId}
  search={searchLevels}
  suggestions={suggestLevels}
  selectionHistory={levelSelectionHistory}
  placeholder="Select a level..."
/>
```

### 4. Server Endpoint (Rust)

```rust
// acme-api/crates/api/src/routes/admin/learning.rs
use axum::{extract::{Path, Query, State}, Json};
use serde::Deserialize;
use underlay_core::query::suggestions::SuggestionParams;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct LevelListQuery {
    #[serde(flatten)]
    pub suggestion: SuggestionParams,
}

pub async fn list_levels_for_pathway(
    State(state): State<AppState>,
    Path(pathway_id): Path<Uuid>,
    Query(query): Query<LevelListQuery>,
    claims: Claims,
) -> Result<Json<ListResponse<LevelDto>>, ApiError> {
    let repo = state.learning_repo();

    let levels = if query.suggestion.wants_suggestions() {
        let hint_ids: Vec<Uuid> = query.suggestion.recent_hints().into_iter()
            .filter_map(|s| Uuid::parse_str(s).ok())
            .collect();

        repo.list_levels_for_pathway_with_suggestions(pathway_id, &hint_ids).await?
    } else {
        repo.list_levels_for_pathway(pathway_id).await?
    };

    Ok(Json(ListResponse::new(levels.into_iter().map(Into::into).collect())))
}
```

### 5. Repository Implementation (Rust)

```rust
// acme-api/crates/db/src/learning.rs
pub async fn list_levels_for_pathway_with_suggestions(
    pool: &DbPool,
    pathway_id: Uuid,
    hint_ids: &[Uuid],
) -> Result<Vec<LevelRow>, sqlx::Error> {
    sqlx::query_as::<_, LevelRow>(r#"
        SELECT
            l.id,
            l.pathway_id,
            l.title,
            l.description,
            l.weight,
            l.created_at,
            l.updated_at
        FROM learning.level l
        WHERE l.pathway_id = $1 AND l.deleted_at IS NULL
        ORDER BY
            CASE WHEN l.id = ANY($2) THEN 0 ELSE 1 END,
            array_position($2, l.id) NULLS LAST,
            l.weight,
            l.title
        LIMIT 15
    "#)
    .bind(pathway_id)
    .bind(hint_ids)
    .fetch_all(pool)
    .await
}
```

## Best Practices

### Storage Keys

Use namespaced, descriptive keys:
- `learning.levels` - Learning domain levels
- `content.topics` - Content domain topics
- `users.assignees` - User selection for assignments

### History Size

- **20 items** (default): Good for frequently used selectors
- **10 items**: For less frequently used relations
- **5 items**: For very specific contexts

### When to Use Session vs Local Storage

| Use Case | Storage Type |
|----------|--------------|
| General entity selection | `local` |
| Workflow-specific context | `session` |
| Sensitive data | `session` |
| Cross-tab consistency needed | `local` |

### Cleaning Up Deleted Items

When an item is deleted, remove it from relevant histories:

```typescript
async function deleteLevel(levelId: string) {
  await api.deleteLevel(levelId);
  levelSelectionHistory.remove(levelId);
}
```

### Server-Side Limits

Always limit suggestion queries to prevent large result sets:
- **15 items**: Good default for dropdown suggestions
- **25 items**: For modal views with more space
- Never return unlimited results in suggestion mode

## Troubleshooting

### Hints Not Appearing in Server Logs

1. **Check client-side**: Add console.log in your suggestions function
   ```typescript
   async function suggestLevels(options?: SuggestionOptions) {
     console.log("Suggestion options:", options);
     // ...
   }
   ```

2. **Check history tracking**: Verify selections are being tracked
   ```typescript
   console.log("History:", levelSelectionHistory.getRecentIds());
   ```

3. **Check URL building**: Inspect the request path without logging query values
   ```typescript
   const path = appendSuggestionParams("/api/levels", options);
   console.log("Request path:", new URL(path, window.location.origin).pathname);
   ```

### Suggestions Not Updating After Selection

Selector shells built over the retained helper layer usually only load
suggestions once per mount. To see updated hints:
- Remount the component (e.g., navigate away and back)
- Use `{#key}` blocks for dependent fields that should remount

```svelte
{#key pathwayId}
  <LevelSelector
    selectionHistory={levelSelectionHistory}
    suggestions={suggestLevels}
    ...
  />
{/key}
```

### TypeScript Type Errors

Ensure you're importing from the correct packages:

```typescript
// For component integration
import { type SuggestionOptions } from "@inflatable-cookie/underlay/runtime/relations";

// For API request building
import { type SuggestionRequestOptions } from "@inflatable-cookie/underlay/client/suggestions";
```

## Related Documentation

- [098 - Shared Admin Patterns](./098-shared-admin-patterns.md) - Current retained relation-selector helper-layer boundary
- [TypeScript Client](./080-typescript-client.md) - HTTP client utilities
- [Rust Backend](./040-rust-backend.md) - Axum handler patterns
- [Database](./050-database.md) - PostgreSQL query patterns
