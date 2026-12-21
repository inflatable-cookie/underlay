<script lang="ts">
  import { untrack } from "svelte";
  import { defaultNavigate } from "./navigation";
  import { getAuthConfig } from "../runtime/auth";
  import { useToasts } from "../runtime/feedback";
  import { default as AdminPill } from "./AdminPill.svelte";
  import { default as EntityActionsMenu } from "./EntityActionsMenu.svelte";
  import { default as EntityDetailPage } from "./EntityDetailPage.svelte";
  import type {
    DetailMetaItemConfig,
    DetailTabConfig,
    SystemJobListItem,
    SystemScheduledTaskAction,
    SystemScheduledTaskDetailItem,
    SystemScheduledTaskDetailLoader,
    SystemScheduledTaskJobRunsLoader
  } from "./template.types";
  import {
    Button,
    Card,
    Code,
    DataTable,
    DetailItem,
    DetailSection,
    TimeAgo,
    Pagination,
    formatDisplayDateTime,
    type TableColumn,
    type TableRow
  } from "@inflatable-cookie/poodle-svelte";

  interface Props {
    id: string;
    title?: string;
    section?: string;
    backHref?: string;
    backLabel?: string;
    dataLoader: SystemScheduledTaskDetailLoader;
    jobRunsLoader?: SystemScheduledTaskJobRunsLoader;
    jobRunsPageSize?: number;
    jobHref?: (jobId: string) => string;
    triggerAction?: SystemScheduledTaskAction<SystemScheduledTaskDetailItem>;
    toggleAction?: SystemScheduledTaskAction<SystemScheduledTaskDetailItem>;
    formatTitle?: (task: SystemScheduledTaskDetailItem) => string;
    navigateToJob?: (job: SystemJobListItem) => unknown;
    navigate?: (href: string) => unknown;
  }

  let {
    id,
    title = "Scheduled Task",
    section = "Scheduled Task",
    backHref = "/system/scheduled-tasks",
    backLabel = "Back to tasks",
    dataLoader,
    jobRunsLoader = undefined,
    jobRunsPageSize = undefined,
    jobHref = (jobId) => `/system/jobs/${encodeURIComponent(jobId)}`,
    triggerAction = undefined,
    toggleAction = undefined,
    formatTitle = defaultTitle,
    navigateToJob = undefined,
    navigate = defaultNavigate
  }: Props = $props();

  const toastStore = useToasts();
  const authConfig = getAuthConfig();

  // Derived so that an unchanged id from a replaced props object is a no-op.
  const currentId = $derived(id);
  let loaded = $state<{ id: string; task: SystemScheduledTaskDetailItem } | null>(null);
  const task = $derived(loaded?.id === currentId ? loaded.task : null);
  let loadSequence = 0;
  let jobsSequence = 0;
  let activeTab = $state("details");
  let reloadKey = $state(0);
  let jobs = $state<SystemJobListItem[]>([]);
  let jobsLoading = $state(false);
  let jobsLoaded = $state(false);
  let jobsError = $state<string | null>(null);
  /** The page the rows on screen belong to. */
  let jobsPage = $state(1);
  /** The page last asked for, which Retry asks for again. */
  let requestedPage = 1;
  let jobsTotal = $state<number | undefined>(undefined);
  let jobsHasMore = $state(false);
  let knownPages = $state(1);
  const jobsTotalPages = $derived(jobsTotal !== undefined && jobRunsPageSize ? Math.max(1, Math.ceil(jobsTotal / jobRunsPageSize)) : Math.max(jobsPage, knownPages));

  async function loadTask(fetch: typeof globalThis.fetch, token: string | null) {
    if (!token) throw new Error("Not authenticated");
    const requestedId = currentId;
    const sequence = ++loadSequence;
    const result = await dataLoader(requestedId, fetch, token);
    if (sequence === loadSequence) {
      loaded = { id: requestedId, task: result };
    }
    return result;
  }

  async function loadJobRuns(force = false, page = jobsPage): Promise<void> {
    if (!task || !jobRunsLoader || (!force && (jobsLoaded || jobsLoading))) return;

    const token = authConfig?.getToken?.() ?? null;
    if (!token) return;

    const sequence = ++jobsSequence;
    requestedPage = page;
    jobsLoading = true;
    jobsError = null;
    try {
      const result = jobRunsPageSize
        ? await jobRunsLoader(task, fetch, token, { page, limit: jobRunsPageSize })
        : await jobRunsLoader(task, fetch, token);
      if (sequence !== jobsSequence) return;
      const total = Array.isArray(result) ? undefined : (result.total ?? undefined);
      const lastPage = total !== undefined && jobRunsPageSize ? Math.max(1, Math.ceil(total / jobRunsPageSize)) : page;
      const emptyUnknownPage = total === undefined && page > 1 && (Array.isArray(result) ? result : result.data).length === 0;
      if (page > lastPage || emptyUnknownPage) {
        void loadJobRuns(true, emptyUnknownPage ? page - 1 : lastPage);
        return;
      }
      jobsPage = page;
      jobs = Array.isArray(result) ? result : result.data;
      jobsTotal = total;
      jobsHasMore = Array.isArray(result) ? false : (result.hasMore ?? false);
      knownPages = jobsPage + (jobsHasMore ? 1 : 0);
      jobsLoaded = true;
    } catch (error) {
      if (sequence !== jobsSequence) return;
      jobsError = error instanceof Error ? error.message : "Failed to load job runs";
    } finally {
      if (sequence === jobsSequence) jobsLoading = false;
    }
  }

  // Job runs belong to one task, so drop them and any request in flight.
  $effect.pre(() => {
    void currentId;
    untrack(() => {
      jobsSequence += 1;
      jobs = [];
      jobsPage = 1;
      jobsTotal = undefined;
      jobsHasMore = false;
      knownPages = 1;
      jobsLoaded = false;
      jobsLoading = false;
      jobsError = null;
      activeTab = "details";
    });
  });

  // Opening the tab loads the runs. Reloading the task must not: it replaces the
  // task object, and a refresh has already asked for the runs.
  const hasTask = $derived(task !== null);
  $effect(() => {
    if (activeTab === "job-runs" && hasTask) {
      untrack(() => void loadJobRuns());
    }
  });

  /** Reload the runs if they are showing; otherwise leave it to the tab. */
  function reloadJobRuns(): void {
    if (activeTab === "job-runs") {
      void loadJobRuns(true);
      return;
    }
    jobsSequence += 1;
    jobsLoading = false;
    jobsLoaded = false;
  }

  function formatName(value: string): string {
    return value.replace(/_/g, " ").replace(/\b\w/g, (char) => char.toUpperCase());
  }

  function defaultTitle(nextTask: SystemScheduledTaskDetailItem): string {
    return formatName(nextTask.name);
  }

  function openJob(job: SystemJobListItem): void {
    if (navigateToJob) {
      navigateToJob(job);
      return;
    }

    navigate(jobHref(job.id));
  }

  function rowJob(row: TableRow): SystemJobListItem | null {
    return (row.data as SystemJobListItem | undefined) ?? null;
  }

  function openRowJob(row: TableRow): void {
    const job = rowJob(row);
    if (job) {
      openJob(job);
    }
  }

  function describeSchedule(schedule: string): string {
    if (schedule === "0 */15 * * * *") return "Every 15 minutes";
    if (schedule === "0 0 * * * *") return "Every hour at :00";
    if (schedule === "0 */5 * * * *") return "Every 5 minutes";
    if (schedule.match(/^0 \d+ \* \* \* \*$/)) return `Every hour at :${schedule.split(" ")[1]}`;
    if (schedule.match(/^0 0 \d+ \* \* \*$/)) return `Daily at ${schedule.split(" ")[2]}:00`;
    if (schedule.includes("* * 0")) return "Weekly on Sunday";
    return `Cron: ${schedule}`;
  }

  function getJobStatusTone(status: string): "neutral" | "success" | "warning" | "danger" | "info" {
    if (status === "succeeded" || status === "completed") return "success";
    if (status === "failed" || status === "cancelled") return "danger";
    if (status === "running" || status === "claimed") return "info";
    if (status === "pending" || status === "scheduled") return "warning";
    return "neutral";
  }

  function getStatusLabel(status: string): string {
    return status.replaceAll("_", " ").toLowerCase();
  }

  async function runTaskAction(
    action: SystemScheduledTaskAction<SystemScheduledTaskDetailItem>,
    successMessage: string,
    failureMessage: string,
    navigateToCreatedJob = false
  ): Promise<void> {
    const token = authConfig?.getToken?.() ?? null;
    if (!token || !task) {
      toastStore.push({ variant: "error", message: "Not authenticated" });
      return;
    }

    try {
      const result = await action(task, fetch, token);
      toastStore.push({ variant: "success", message: successMessage });
      reloadJobRuns();
      reloadKey += 1;

      if (navigateToCreatedJob && result && "jobId" in result && result.jobId) {
        navigate(jobHref(result.jobId));
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : failureMessage;
      toastStore.push({ variant: "error", message });
    }
  }

  function refresh(): void {
    reloadJobRuns();
    reloadKey += 1;
  }

  const actionItems = $derived.by(() => {
    const currentTask = task;
    if (!currentTask) return [];

    return [
      ...(triggerAction
        ? [{
            label: "Trigger now",
            onSelect: () => runTaskAction(triggerAction, "Job created", "Failed to trigger task", true)
          }]
        : []),
      ...(toggleAction
        ? [{
            label: currentTask.enabled ? "Disable task" : "Enable task",
            onSelect: () => runTaskAction(
              toggleAction,
              currentTask.enabled ? "Task disabled" : "Task enabled",
              "Failed to toggle task"
            )
          }]
        : []),
      {
        label: "Refresh",
        onSelect: refresh
      }
    ];
  });

  const meta = $derived<DetailMetaItemConfig[]>(
    task
      ? [
          { label: "ID", value: idMeta },
          { label: "Status", value: enabledMeta, separator: false }
        ]
      : []
  );

  const tabs = $derived<DetailTabConfig<SystemScheduledTaskDetailItem>[]>(
    [
      { id: "details", label: "Details", content: detailsTab },
      ...(jobRunsLoader ? [{ id: "job-runs", label: "Job runs", content: jobRunsTab }] : [])
    ]
  );

  const jobColumns: TableColumn[] = [
    { id: "status", label: "Status", width: "minmax(100px, 1fr)" },
    { id: "attempts", label: "Attempts", width: "minmax(80px, 1fr)", align: "center" },
    { id: "createdAt", label: "Created", width: "minmax(120px, 1fr)" },
    { id: "finishedAt", label: "Finished", width: "minmax(120px, 1fr)" }
  ];

  const jobRows = $derived<TableRow<SystemJobListItem>[]>(
    jobs.map((job) => ({
      id: job.id,
      cells: {
        status: getStatusLabel(job.status),
        attempts: `${job.attempts}/${job.maxAttempts}`,
        createdAt: job.createdAt,
        finishedAt: job.finishedAt ?? "—"
      },
      data: job
    }))
  );

</script>

<!-- A new id remounts the page, which discards any response still in flight. -->
{#key currentId}
  <EntityDetailPage
    title={task ? formatTitle(task) : title}
    {section}
    {backHref}
    {backLabel}
    dataLoader={loadTask}
    {reloadKey}
    meta={meta}
    tabs={tabs}
    tabsSize="sm"
    keepMountedTabs
    onTabChange={(tabId) => {
      activeTab = tabId;
    }}
    {headerActions}
  />
{/key}

{#snippet idMeta()}
  {#if task}
    <Code inline inlineVariant="plain" typography="inline" source={task.id} showCopyButton size="md" />
  {/if}
{/snippet}

{#snippet enabledMeta()}
  {#if task}
    <AdminPill kind={task.enabled ? "success" : "neutral"} label={task.enabled ? "enabled" : "disabled"} typography="inherit" />
  {/if}
{/snippet}

{#snippet headerActions()}
  {#if task}
    <EntityActionsMenu
      toastStore={toastStore}
      triggerAriaLabel="Task actions"
      customActions={actionItems}
      copies={[{ label: "Copy task ID", text: task.id, successMessage: "Copied task ID" }]}
    />
  {/if}
{/snippet}

{#snippet detailsTab(loaded: SystemScheduledTaskDetailItem)}
  <div class="underlay-system-scheduled-task-detail-page">
    <div class="underlay-system-scheduled-task-detail-page__grid">
      <Card>
        <div class="underlay-system-scheduled-task-detail-page__section">
          <DetailSection columns={2} separated={false} ariaLabel="Configuration">
            <DetailItem presentation="surface" label="Name" value={formatName(loaded.name)} />
            <DetailItem presentation="surface" label="Job type" value={formatName(loaded.jobType)} />
            <DetailItem presentation="surface" label="Schedule">
              {#snippet valueContent()}
                <Code inline inlineVariant="plain" typography="inline" size="md" source={loaded.schedule} />
              {/snippet}
            </DetailItem>
            {#if loaded.priority !== undefined && loaded.priority !== null}
              <DetailItem presentation="surface" label="Priority" value={String(loaded.priority)} />
            {/if}
            {#if loaded.maxAttempts !== undefined && loaded.maxAttempts !== null}
              <DetailItem presentation="surface" label="Max attempts" value={String(loaded.maxAttempts)} />
            {/if}
            {#if loaded.timeoutSeconds !== undefined}
              <DetailItem presentation="surface" label="Timeout" value={loaded.timeoutSeconds ? `${loaded.timeoutSeconds}s` : "None"} />
            {/if}
            {#if loaded.allowOverlap !== undefined}
              <DetailItem presentation="surface" label="Allow overlap" value={loaded.allowOverlap ? "Yes" : "No"} />
            {/if}
          </DetailSection>
        </div>
      </Card>

      <Card>
        <div class="underlay-system-scheduled-task-detail-page__section">
          <DetailSection columns={2} separated={false} ariaLabel="Execution history">
            <DetailItem presentation="surface" label="Last scheduled" value={formatDisplayDateTime(loaded.lastScheduledAt) || "Never"} />
            <DetailItem presentation="surface" label="Last completed" value={formatDisplayDateTime(loaded.lastCompletedAt) || "Never"} />
            {#if loaded.createdAt}
              <DetailItem presentation="surface" label="Created">
                <TimeAgo datetime={loaded.createdAt} />
              </DetailItem>
            {/if}
            {#if loaded.updatedAt}
              <DetailItem presentation="surface" label="Last updated">
                <TimeAgo datetime={loaded.updatedAt} />
              </DetailItem>
            {/if}
          </DetailSection>
        </div>
      </Card>
    </div>

    <Card>
      <div class="underlay-system-scheduled-task-detail-page__section">
        <h3>Schedule</h3>
        <p>{describeSchedule(loaded.schedule)}</p>
      </div>
    </Card>

    <Card>
      <div class="underlay-system-scheduled-task-detail-page__section">
        <h3>Payload</h3>
        <pre>{JSON.stringify(loaded.payload ?? null, null, 2)}</pre>
      </div>
    </Card>
  </div>
{/snippet}

{#snippet jobRunsTab(_loaded: SystemScheduledTaskDetailItem)}
  {#if jobsError}
    <Card>
      <div class="underlay-system-scheduled-task-detail-page__section underlay-system-scheduled-task-detail-page__section--error">
        <p>{jobsError}</p>
        <Button variant="secondary" size="sm" onClick={() => void loadJobRuns(true, requestedPage)}>Retry</Button>
      </div>
    </Card>
  {/if}
    <div class="underlay-system-scheduled-task-detail-page__jobs" aria-busy={jobsLoading}>
      {#if !jobsError || jobs.length > 0}
      <DataTable
        rows={jobRows}
        columns={jobColumns}
        loading={jobsLoading && jobs.length === 0}
        emptyMessage="No job runs found for this task"
        showLimitSelector={false}
        showRowActions={false}
        onRowClick={({ row }) => openRowJob(row)}
      >
        {#snippet cell(column, row)}
          {@const job = rowJob(row)}
          {#if column.id === "status" && job}
            <AdminPill kind={getJobStatusTone(job.status)} label={getStatusLabel(job.status)} typography="label" />
          {:else if column.id === "createdAt" && job}
            <TimeAgo datetime={job.createdAt} tooltipFormat="datetime" short />
          {:else if column.id === "finishedAt" && job}
            {#if job.finishedAt}
              <TimeAgo datetime={job.finishedAt} tooltipFormat="datetime" short />
            {:else}
              —
            {/if}
          {:else}
            {row.cells[column.id] ?? "—"}
          {/if}
        {/snippet}
      </DataTable>
      {/if}
      {#if jobsTotal !== undefined}
        <p>{!jobRunsPageSize && jobsTotal > jobs.length ? `Showing ${jobs.length} of ${jobsTotal}` : `${jobsTotal} job ${jobsTotal === 1 ? "run" : "runs"}`}</p>
      {:else if !jobRunsPageSize && jobsHasMore}
        <p>More job runs are available.</p>
      {/if}
      {#if jobRunsPageSize && jobsTotalPages > 1}
        <div class="underlay-system-scheduled-task-detail-page__pagination">
        <Pagination currentPage={jobsPage} totalPages={jobsTotalPages} showInfo={false} size="sm" compact variant="simple" ariaLabel="Job runs pagination" onPageChange={(page) => void loadJobRuns(true, page)} />
        </div>
      {/if}
    </div>
{/snippet}

<style>
  .underlay-system-scheduled-task-detail-page {
    display: flex;
    flex-direction: column;
    gap: 1rem;
  }

  .underlay-system-scheduled-task-detail-page__grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
    gap: 1rem;
  }

  .underlay-system-scheduled-task-detail-page__section {
    padding: 0.5rem;
  }

  .underlay-system-scheduled-task-detail-page__section h3 {
    margin: 0 0 0.75rem;
    color: var(--poodle-color-text-secondary);
    font-size: 0.75rem;
    font-weight: 600;
  }

  .underlay-system-scheduled-task-detail-page__section p {
    margin: 0;
  }

  .underlay-system-scheduled-task-detail-page__section--error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 1rem;
    color: var(--poodle-color-status-danger);
  }

  .underlay-system-scheduled-task-detail-page__pagination {
    display: flex;
    justify-content: flex-end;
    padding-top: 1rem;
  }

  .underlay-system-scheduled-task-detail-page__jobs {
    border-radius: 0.5rem;
  }

  .underlay-system-scheduled-task-detail-page pre {
    margin: 0;
    padding: 0.75rem;
    overflow-x: auto;
    border-radius: 0.35rem;
    background: var(--poodle-color-background-surface);
    font-size: 0.8rem;
    white-space: pre-wrap;
    word-break: break-word;
  }
</style>
