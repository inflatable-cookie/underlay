# System Section Bootstrap

Status: active

Use this when starting a new Underlay-based app and you want the standard
admin `/system` surface without rebuilding it route by route.

This is the shared core:

- `/system`
- `/system/errors`
- `/system/errors/[id]`
- `/system/jobs`
- `/system/jobs/[id]`
- `/system/scheduled-tasks`
- `/system/scheduled-tasks/[id]`
- `/system/audit`

Optional shared add-on:

- `/system/media/trash`

## Rule

Use thin app-local route adapters over the shared templates.

Do not fork the shared pages just to change:

- copy
- back-link targets
- accent colors
- icon choices
- a small amount of extra index content

Keep these app-local:

- command/client wiring
- route `load` functions
- app-specific labels and links
- app-specific extra system tools

## Minimal Route Set

### 1. System index

Use `SystemIndexPage`.

Bring:

- the card list
- app-specific copy
- icon snippets
- any `beforeCards` helper content

Use `extraCards` style app-local additions by simply adding more cards to the
consumer route. Shared core cards should stay present across apps.

### 2. Error log list

Use `ErrorLogListPage`.

Bring:

- the app client command used to list errors
- navigation to error detail
- any app-local page copy

### 3. Error log detail

Use `ErrorLogDetailPage`.

Bring:

- the route param lookup
- the loader that fetches one error record
- app-local back-link and any small copy differences

### 4. Job list

Use `SystemJobListPage`.

Bring:

- the list command
- retry/cancel handlers if your app exposes them
- app-local copy and navigation

### 5. Job detail

Use `SystemJobDetailPage`.

Bring:

- the job detail loader
- any app-local actions
- app-local back-link

### 6. Scheduled task list

Use `SystemScheduledTasksListPage`.

Bring:

- the list command
- any run-now or toggle handlers your app exposes
- app-local copy and navigation

### 7. Scheduled task detail

Use `SystemScheduledTaskDetailPage`. Set `jobHref` to route job links and triggered jobs to a custom path; `navigateToJob` takes precedence for row clicks. Set `jobRunsPageSize` to opt into paging and accept `{ page, limit }` as the loader’s fourth argument. Without it, loaders retain their existing three-argument call. Totals and additional results are displayed when supplied.

Bring:

- the detail loader
- any task actions
- app-local back-link

### 8. Audit log

Use `SystemAuditLogListPage`.

Bring:

- the audit list command
- any app-local filter defaults
- app-local copy

### 9. Media trash when relevant

Use `SystemMediaTrashListPage` only if the app exposes media soft-delete
recovery in `/system`.

Trashed media cards do not link by default, because the media detail API
returns 404 for trashed items. Pass `getMediaHref` only when the app's detail
page can load trashed media, or `onMediaClick` for an in-page action.

Bring:

- the trashed-media list command
- restore and purge handlers
- app-local empty-state copy if needed

## Recommended Shape

Keep each route small:

1. `+page.ts` or `+page.server.ts` loads route context and IDs
2. `+page.svelte` mounts the shared page template
3. app-local commands stay in the consumer app client layer

If the same route setup repeats inside one app, add a tiny app-local wrapper in
`src/lib/system/` or equivalent. Do not move app-specific behavior back into
Underlay unless multiple apps need the same seam.

## Index Card Baseline

Most apps should ship these cards on `/system`:

- Error log
- Job queue
- Scheduled tasks
- Audit log

Optional shared/system-adjacent cards:

- Media trash

App-local extras can sit beside them. Do not remove the shared core cards
without a real product reason.

## What Not To Rebuild

Do not hand-roll local versions of:

- the system index header and card grid
- error log browse/detail framing
- job browse/detail framing
- scheduled task browse/detail framing
- audit log browse framing

If you need a real new shared seam, add it in Underlay and update the contract
instead of cloning one app's route.

## Build Order

Recommended order for a new app:

1. `/system`
2. `/system/errors`
3. `/system/errors/[id]`
4. `/system/jobs`
5. `/system/jobs/[id]`
6. `/system/scheduled-tasks`
7. `/system/scheduled-tasks/[id]`
8. `/system/audit`
9. `/system/media/trash` if needed

## Route Skeletons

### Thin detail route

`src/routes/(app)/system/errors/[id]/+page.svelte`

```svelte
<script lang="ts">
  import { page } from "$app/stores";
  import { adminCommands } from "@api-client";
  import { ErrorLogDetailPage } from "@inflatable-cookie/underlay/templates";

  const errorLogId = $derived.by(() => $page.params.id ?? "");

  async function dataLoader(id: string, fetch: typeof globalThis.fetch, token: string) {
    return await adminCommands.getErrorLog(id, fetch, token);
  }
</script>

<ErrorLogDetailPage id={errorLogId} {dataLoader} />
```

This is the preferred detail posture: the route owns the param and client
command, the shared template owns the page.

### Thin list route plus app-local wrapper

`src/routes/(app)/system/jobs/+page.svelte`

```svelte
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/stores";
  import {
    buildQueryString,
    parseQueryParams,
    type QueryParams
  } from "@inflatable-cookie/underlay/client/query";
  import { JobsList } from "$lib/lists";

  const currentQuery = $derived(parseQueryParams($page.url.searchParams));

  function updateUrl(nextQuery: QueryParams) {
    const url = new URL($page.url);
    url.search = buildQueryString(nextQuery);
    goto(url.toString(), { replaceState: true, keepFocus: true });
  }
</script>

<JobsList query={currentQuery} onQueryChange={updateUrl} />
```

`src/lib/lists/JobsList.svelte`

```svelte
<script lang="ts">
  import type { QueryParams } from "@inflatable-cookie/underlay/client/query";
  import { SystemJobListPage, toPagedListResult } from "@inflatable-cookie/underlay/templates";
  import type { SystemJobListRequest } from "@inflatable-cookie/underlay/templates";
  import {
    adminCommands,
    type JobStatus,
    type JobSummary
  } from "@api-client";

  interface Props {
    title?: string;
    backHref?: string;
    backLabel?: string;
    query: QueryParams;
    onQueryChange: (query: QueryParams) => void;
  }

  let {
    title = "Job Queue",
    backHref = "/system",
    backLabel = "Back to system",
    query,
    onQueryChange
  }: Props = $props();

  function getStatus(status: SystemJobListRequest["status"]): JobStatus | undefined {
    return typeof status === "string" ? status as JobStatus : undefined;
  }
</script>

<SystemJobListPage
  {title}
  {backHref}
  {backLabel}
  {query}
  {onQueryChange}
  dataLoader={async (fetch, token, request) => {
    const response = await adminCommands.listJobs(fetch, token, {
      status: getStatus(request.status),
      page: request.page,
      limit: request.limit
    });
    return toPagedListResult<JobSummary>(response);
  }}
  statsLoader={async (fetch, token) => await adminCommands.getJobStats(fetch, token)}
  retryAction={async (job, fetch, token) => {
    await adminCommands.retryJob(job.id, fetch, token);
  }}
  cancelAction={async (job, fetch, token) => {
    await adminCommands.cancelJob(job.id, fetch, token);
  }}
/>
```

This is the preferred list posture when the route is a real browse surface:

- route owns URL query state
- app-local wrapper owns command mapping
- shared template owns the page shell and repeated UI
- `SystemJobListPage` owns the status query variants; wrappers should pass
  `request.status` to the API rather than recreating a status filter

### Minimal system index

`src/routes/(app)/system/+page.svelte`

```svelte
<script lang="ts">
  import { SystemIndexPage } from "@inflatable-cookie/underlay/templates";
  import LayoutPanelTop from "lucide-svelte/icons/layout-panel-top";

  const extraCards = [
    {
      href: "/system/poodle-gap-review",
      title: "Poodle gap review",
      description: "Assess ambiguous workflow surfaces before reclassifying them.",
      accent: "var(--admin-color-primary, #8b5cf6)",
      icon: gapReviewIconSnippet as never
    }
  ];
</script>

<SystemIndexPage {extraCards} />

{#snippet gapReviewIconSnippet()}
  <LayoutPanelTop />
{/snippet}
```

This keeps the shared core cards and adds app-local system extras without
forking the base index page.

## User Detail Tabs

Admin user detail pages share two Level-2 tab sections:

- `UserSessionsList` — sessions table with revoke confirmation and copy-ID
  row actions
- `UserActivityList` — activity table with copy-ID row actions and an
  optional server-paginated mode

Both load lazily: pass the tab's active state through `active` and the
section fetches only after first activation. Use `onCountChange` to drive tab
badge counts.

Use thin app-local wrappers over the shared sections.

Bring:

- the app client command used to list the user's sessions or activity
- the revoke-session command if your app exposes it
- app-owned tone mapping (`getStatusTone`, `getActionTone`)

Keep these app-local:

- command/client wiring
- tone mapping decisions
- tab chrome and badge rendering

`src/lib/users/UserSessionsTab.svelte`

```svelte
<script lang="ts">
  import { UserSessionsList } from "@inflatable-cookie/underlay/templates";
  import type { PillTone } from "@inflatable-cookie/poodle-svelte";
  import { adminCommands } from "@api-client";

  interface Props {
    userId: string;
    active?: boolean;
    onCountChange?: (count: number) => void;
  }

  let { userId, active = false, onCountChange }: Props = $props();

  function getStatusTone(status: string): PillTone {
    return status === "active" ? "success" : "neutral";
  }
</script>

<UserSessionsList
  {userId}
  {active}
  {onCountChange}
  {getStatusTone}
  dataLoader={async (id, fetch, token, request) => {
    return await adminCommands.listUserSessions(id, fetch, token, request);
  }}
  revokeAction={async (session, fetch, token) => {
    await adminCommands.revokeUserSession(session.id, fetch, token);
  }}
/>
```

`UserActivityList` mounts the same way. It defaults to a fixed recent slice
(limit 10, no pagination). Pass `paginated` when the app wants real server
pagination at 20 per page:

```svelte
<UserActivityList {userId} {active} paginated dataLoader={...} />
```

## See Also

- [Template System Overview](./000-template-system-overview.md)
- [System Index Page](./system-index-page.md)
- [Template API Reference](./template-api-reference.md)
- [Admin Template System Contract](../../knowledge/contracts/110-admin-template-system.md)
