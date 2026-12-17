<script lang="ts">
  import { EntityList, EntityListPage, MediaListPage } from "../../src/templates";

  interface Props {
    mode?: "standalone" | "embedded" | "page" | "media";
    emptyTitle?: string;
    emptyMessage?: string;
    withActions?: boolean;
    filterToolbarCollapsed?: boolean;
    filtered?: boolean;
  }
  let { mode = "page", emptyTitle, emptyMessage, withActions = false, filterToolbarCollapsed, filtered = false }: Props = $props();
  const dataLoader = async () => ({ data: [], total: 0 });
  const filters = [{ id: "search", type: "search" as const, label: "Search" }];
  const query = $derived(filtered ? { filters: [{ field: "search", operator: "contains", value: "missing" }] } : {});
</script>

{#snippet actions()}<button type="button">Custom action</button>{/snippet}
{#if mode === "media"}
  <MediaListPage {dataLoader} {filterToolbarCollapsed} />
{:else if mode === "page"}
  <EntityListPage title="Widgets" presentation="table" {dataLoader} {filters} {query} {filterToolbarCollapsed} {emptyTitle} {emptyMessage} emptyActions={withActions ? actions : undefined} />
{:else}
  <EntityList title={mode === "standalone" ? "Widgets" : undefined} presentation="table" {dataLoader} {filters} {query} {filterToolbarCollapsed} {emptyTitle} {emptyMessage} emptyActions={withActions ? actions : undefined} onAdd={() => {}} />
{/if}
