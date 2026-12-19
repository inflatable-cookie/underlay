<script lang="ts" generics="T extends object = Record<string, unknown>">
  import { onMount } from "svelte";
  import type { BreadcrumbItem } from "../patterns/types";
  import {
    PageHeader,
    Breadcrumbs,
    IconButton
  } from "@inflatable-cookie/poodle-svelte";
  import type { ControlSize } from "@inflatable-cookie/poodle-svelte";
  import { useTemplateBackInfo } from "./template-back-info.svelte";
  import { default as EntityList } from "./EntityList.svelte";
  import { default as EntityReorderControls } from "./EntityReorderControls.svelte";
  import type { SortField } from "../client/query";
  import type {
    TableColumn,
    TableRow,
    TableRowAction,
    LogEntry,
    LogActionType,
    LogActor
  } from "@inflatable-cookie/poodle-svelte";
  import type {
    BatchActionConfig,
    EntityListCapabilitiesLoader,
    EntityListDataLoader,
    EntityListSharedProps,
    FilterConfig,
    ListVariantDefinition,
    LogActionFormatter,
    LogActionTypeResolver,
    LogActorHrefResolver,
    LogEntryMapper,
    LogResourceHrefResolver,
    LogResourceTypeFormatter,
    PagedListResult,
    ReorderActionState,
    ReorderConfig,
    TableRowActionFactory,
    TemplateSurface
  } from "./template.types";

  interface Props {
    /** Page title */
    title: string;

    /** Hide the title while keeping header actions/chrome. */
    hideTitle?: boolean;

    /** Optional section label above the title */
    section?: string;

    /** Optional subtitle below the title */
    subtitle?: string;

    /** Optional eyebrow above the section/title */
    eyebrow?: string;

    /** Optional breadcrumb trail above the header title */
    breadcrumbs?: BreadcrumbItem[];

    /** Mark the last breadcrumb as the current page */
    breadcrumbsMarkLastCurrent?: boolean;

    /** Heading level for nested composition */
    headerLevel?: 1 | 2 | 3 | 4 | 5 | 6;
    
    /** Back link URL */
    backHref?: string;
    
    /** Back link label */
    backLabel?: string;

    /** Explicit contextual-back state override when the caller resolved back info already. */
    backIsContextual?: boolean;

    /** Resolve contextual back navigation from shared Underlay navigation state. */
    resolveBackContext?: boolean;
    
    /** Data loading function. Must return paged results for the current query state. */
    dataLoader: EntityListDataLoader<T>;

    /** Optional external reload signal for non-query data refreshes. */
    reloadKey?: string | number;
    
    /** Unique identifier field (default: "id") */
    idField?: string;
    
    /** Presentation mode */
    presentation: "cards" | "table" | "log";
    
    /** For cards: render snippet for each item (receives item + selection context) */
    renderItem?: TemplateSurface;

    /** For reorder mode: render snippet for each item in reorder posture */
    renderReorderItem?: TemplateSurface;
    
    /** For table: column definitions */
    columns?: TableColumn[];
    
    /** For table: row actions */
    rowActions?: TableRowActionFactory<T>;

    /** For table: whether to show the actions column */
    showRowActions?: boolean;

    /** For table: custom cell rendering */
    renderCell?: TemplateSurface;

    /** For table: expanded row rendering */
    renderExpandedRow?: TemplateSurface;

    /** For table: externally controlled expanded rows */
    expandedRowIds?: string[];

    /** For table: optional row link resolver rendering a real link per row */
    rowHref?: EntityListSharedProps<T>["rowHref"];

    /** For table: accessible label for the row link */
    rowLinkLabel?: EntityListSharedProps<T>["rowLinkLabel"];

    /** For table: optional client-side navigator for ordinary row-link clicks */
    rowNavigate?: EntityListSharedProps<T>["rowNavigate"];

    /** For table: row action selection handler */
    onRowActionSelect?: (row: TableRow<T>, action: TableRowAction) => void;

    /** For log presentation: map loaded items into Poodle log entries. */
    toLogEntries?: LogEntryMapper<T>;

    /** For log presentation: custom action icon snippet. */
    actionIcon?: TemplateSurface;

    /** For log presentation: custom entry details snippet. */
    entryDetails?: TemplateSurface;

    /** For log presentation: derive action type semantics. */
    getActionType?: LogActionTypeResolver;

    /** For log presentation: format action labels. */
    formatAction?: LogActionFormatter;

    /** For log presentation: format resource labels. */
    formatResourceType?: LogResourceTypeFormatter;

    /** For log presentation: derive actor hrefs. */
    getActorHref?: LogActorHrefResolver;

    /** For log presentation: derive resource hrefs. */
    getResourceHref?: LogResourceHrefResolver;
    
    /** Declarative filter configuration */
    filters?: FilterConfig[];

    /** Named baseline query variants rendered above filters. */
    queryVariants?: ListVariantDefinition[];

    /** Fallback variant used when query state does not name one explicitly. */
    defaultVariantId?: string;

    /** Optional loader for API-published list variants and filter definitions. */
    capabilitiesLoader?: EntityListCapabilitiesLoader;

    /** Effective default sort shown when the query has no explicit sort override. */
    defaultSort?: SortField[];
    
    /** Batch action configuration */
    batchActions?: BatchActionConfig[];
    
    /** Reorder configuration */
    reorder?: ReorderConfig<T>;

    /** Optional custom reorder surface for non-flat reorder workflows */
    customReorderContent?: TemplateSurface;
    
    /** Empty-state content, used for both filtered and unfiltered results. */
    emptyTitle?: string;
    emptyMessage?: string;
    emptyActions?: TemplateSurface;

    /** Add button handler */
    onAdd?: () => void;
    
    /** Add button label */
    addLabel?: string;
    
    /** Optional callback when data changes */
    onDataChange?: () => void;

    /** Optional callback when selected item IDs change */
    onSelectedIdsChange?: (ids: string[]) => void;
    
    /** Additional actions in the header before built-in list controls. */
    headerLeadingActions?: TemplateSurface;

    /** Additional actions in the header after built-in list controls. */
    headerActions?: TemplateSurface;

    /** Optional content rendered between the header and list body. */
    beforeList?: TemplateSurface;

    /** Query state (filters, sort, page, limit) */
    query?: EntityListSharedProps<T>["query"];

    /** Called when query changes (parent manages URL sync) */
    onQueryChange?: EntityListSharedProps<T>["onQueryChange"];

    /** Whether the list filter toolbar should start collapsed. */
    filterToolbarCollapsed?: boolean;

    /** Custom reorder error handler for conflict recovery */
    onReorderError?: EntityListSharedProps<T>["onReorderError"];
  }

  // --- Props ---

  let {
    title,
    hideTitle = false,
    section,
    subtitle,
    eyebrow,
    breadcrumbs: pageBreadcrumbs = [],
    breadcrumbsMarkLastCurrent = true,
    headerLevel = 2,
    backHref,
    backLabel,
    backIsContextual = false,
    resolveBackContext = true,
    dataLoader,
    reloadKey,
    idField = "id",
    presentation,
    renderItem,
    renderReorderItem,
    columns,
    rowActions,
    showRowActions = true,
    renderCell,
    renderExpandedRow,
    expandedRowIds,
    rowHref,
    rowLinkLabel,
    rowNavigate,
    onRowActionSelect,
    toLogEntries,
    actionIcon,
    entryDetails,
    getActionType,
    formatAction,
    formatResourceType,
    getActorHref,
    getResourceHref,
    filters = [],
    queryVariants = [],
    defaultVariantId,
    capabilitiesLoader,
    defaultSort,
    batchActions = [],
    reorder,
    customReorderContent,
    emptyTitle,
    emptyMessage,
    emptyActions,
    onAdd,
    addLabel = "Add",
    onDataChange,
    onSelectedIdsChange,
    headerLeadingActions,
    headerActions,
    beforeList,
    query,
    onQueryChange,
    filterToolbarCollapsed = false,
    onReorderError
  }: Props = $props();

  const getResolvedBackInfo = useTemplateBackInfo(() => ({
    href: backHref,
    label: backLabel,
    contextual: backIsContextual,
    resolveContext: resolveBackContext
  }));
  const resolvedBackInfo = $derived(getResolvedBackInfo());

  // --- State ---

  let selectionMode = $state(false);
  let reorderMode = $state(false);
  let selectedIds = $state<string[]>([]);
  let visibleItemCount = $state(0);
  let reorderAvailable = $state(false);
  let reorderActionState = $state<ReorderActionState | null>(null);
  let isNarrowViewport = $state(false);
  const headerActionSizeRole = $derived(headerLevel >= 3 ? "chrome" : "control");
  const headerActionSize = $derived<ControlSize | undefined>(
    !isNarrowViewport
      ? undefined
      : headerActionSizeRole === "chrome"
        ? "xs"
        : "sm"
  );

  // Mode flags are managed internally by EntityList
  // We track them here only for header button state

  function toggleSelectionMode() {
    if (reorderMode) reorderMode = false;
    selectionMode = !selectionMode;
  }

  function toggleReorderMode() {
    if (selectionMode) selectionMode = false;
    if (reorderActionState) {
      if (reorderMode) {
        reorderActionState.cancel();
      } else {
        void reorderActionState.enter();
      }
      return;
    }
    reorderMode = !reorderMode;
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      if (selectionMode) {
        selectionMode = false;
      } else if (reorderMode) {
        reorderMode = false;
      }
    }
  }

  function handleVisibleCountChange(count: number) {
    visibleItemCount = count;
  }

  function handleSelectionModeChange(enabled: boolean) {
    selectionMode = enabled;
  }

  function handleReorderModeChange(enabled: boolean) {
    reorderMode = enabled;
  }

  function handleSelectedIdsChange(ids: string[]) {
    selectedIds = ids;
    onSelectedIdsChange?.(ids);
  }

  function handleReorderAvailabilityChange(enabled: boolean) {
    reorderAvailable = enabled;
    if (!enabled && reorderMode) {
      reorderMode = false;
    }
  }

  function handleReorderActionStateChange(state: ReorderActionState) {
    reorderActionState = state;
  }

  async function enterReorderMode() {
    if (selectionMode) selectionMode = false;
    if (reorderActionState) {
      await reorderActionState.enter();
    } else {
      toggleReorderMode();
    }
  }

  onMount(() => {
    const mediaQuery = window.matchMedia("(max-width: 45rem)");
    const sync = () => {
      isNarrowViewport = mediaQuery.matches;
    };

    sync();
    mediaQuery.addEventListener("change", sync);

    return () => {
      mediaQuery.removeEventListener("change", sync);
    };
  });
</script>

<svelte:window onkeydown={handleKeydown} />

{#snippet listPageBreadcrumbs()}
  <Breadcrumbs
    items={pageBreadcrumbs.map((crumb, index) => ({
      value: crumb.href ?? crumb.label,
      label: crumb.label,
      href: crumb.href,
      current: breadcrumbsMarkLastCurrent && index === pageBreadcrumbs.length - 1
    }))}
    forceLastItemCurrent={breadcrumbsMarkLastCurrent}
    sizeRole="chrome"
  />
{/snippet}

<div class="underlay-entity-list-page">
  <PageHeader
    title={hideTitle ? null : title}
    {section}
    {subtitle}
    {eyebrow}
    level={headerLevel}
    backHref={resolvedBackInfo?.href ?? null}
    backLabel={resolvedBackInfo?.label ?? backLabel}
    backIsContextual={resolvedBackInfo?.contextual ?? false}
    breadcrumbs={pageBreadcrumbs.length > 0 ? listPageBreadcrumbs : undefined}
  >
    {#snippet actions()}
      {#if headerLeadingActions}
        {@render headerLeadingActions({
          selectionMode,
          reorderMode,
          visibleItemCount,
          selectedIds,
          selectedCount: selectedIds.length,
          actionSizeRole: headerActionSizeRole,
          actionSize: headerActionSize
        })}
      {/if}

      {#if (visibleItemCount > 0 || selectionMode) && batchActions.length > 0}
        <IconButton
          type="button"
          variant="secondary"
          size={headerActionSize}
          sizeRole={headerActionSizeRole}
          tone={selectionMode ? "danger" : "default"}
          icon={selectionMode ? "x" : "check-square"}
          ariaLabel={selectionMode ? "Cancel selection" : "Select items"}
          tooltip={selectionMode ? "Cancel Selection" : "Select Items"}
          disabled={reorderMode}
          onClick={toggleSelectionMode}
        />
      {/if}
      
      <EntityReorderControls
        active={reorderMode}
        available={reorderAvailable}
        dirty={reorderActionState?.dirty ?? false}
        saving={reorderActionState?.saving ?? false}
        disabled={selectionMode}
        size={headerActionSize}
        sizeRole={headerActionSizeRole}
        onEnter={enterReorderMode}
        onSave={reorderActionState?.save}
        onCancel={() => {
          if (reorderActionState) {
            reorderActionState.cancel();
          } else {
            toggleReorderMode();
          }
        }}
      />
      
      {#if onAdd}
        <IconButton
          type="button"
          variant="primary"
          size={headerActionSize}
          sizeRole={headerActionSizeRole}
          icon="plus"
          ariaLabel={addLabel}
          tooltip={addLabel}
          disabled={selectionMode || reorderMode}
          onClick={onAdd}
        />
      {/if}
      
      {#if headerActions}
        {@render headerActions({
          selectionMode,
          reorderMode,
          visibleItemCount,
          selectedIds,
          selectedCount: selectedIds.length,
          actionSize: headerActionSize
        })}
      {/if}
    {/snippet}
  </PageHeader>

  {#if beforeList}
    <div class="underlay-entity-list-page__before-list">
      {@render beforeList({
        selectionMode,
        reorderMode,
        visibleItemCount,
        selectedIds,
        selectedCount: selectedIds.length
      })}
    </div>
  {/if}

  <EntityList
    {dataLoader}
    {reloadKey}
    {idField}
    {presentation}
    {renderItem}
    {renderReorderItem}
    {columns}
    {rowActions}
    {showRowActions}
    {renderCell}
    {renderExpandedRow}
    {expandedRowIds}
    {rowHref}
    {rowLinkLabel}
    {rowNavigate}
    {onRowActionSelect}
    {toLogEntries}
    {actionIcon}
    {entryDetails}
    {getActionType}
    {formatAction}
    {formatResourceType}
    {getActorHref}
    {getResourceHref}
    {filters}
    {queryVariants}
    {defaultVariantId}
    {capabilitiesLoader}
    {defaultSort}
    {batchActions}
    {reorder}
    {customReorderContent}
    {emptyTitle}
    {emptyMessage}
    {emptyActions}
    {onAdd}
    {addLabel}
    {onDataChange}
    {query}
    {onQueryChange}
    {filterToolbarCollapsed}
    {onReorderError}
    selectionMode={selectionMode}
    reorderMode={reorderMode}
    onSelectionModeChange={handleSelectionModeChange}
    onReorderModeChange={handleReorderModeChange}
    onSelectedIdsChange={handleSelectedIdsChange}
    onVisibleCountChange={handleVisibleCountChange}
    onReorderAvailabilityChange={handleReorderAvailabilityChange}
    onReorderActionStateChange={handleReorderActionStateChange}
  />
</div>

<style>
  .underlay-entity-list-page {
    display: flex;
    flex-direction: column;
    gap: var(--underlay-space-4, 1rem);
  }

  .underlay-entity-list-page__before-list {
    display: contents;
  }
</style>
