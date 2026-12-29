<script lang="ts">
  import { EntityInlineListModule } from "../../src/templates";
  import type { QueryParams } from "../../src/client/query";

  type Row = {
    id: string;
    title: string;
  };

  interface Props {
    pageSize?: number;
    query?: QueryParams;
    onQueryChange?: (query: QueryParams) => void;
    onLoad?: (query: { page?: number; limit?: number }) => void;
  }

  let { pageSize = 10, query, onQueryChange, onLoad }: Props = $props();

  const rows: Row[] = Array.from({ length: 12 }, (_, index) => ({
    id: `row-${index + 1}`,
    title: `Row ${index + 1}`
  }));

  async function loadRows(
    _fetch: typeof fetch,
    _token: string,
    loadQuery: { page?: number; limit?: number }
  ) {
    onLoad?.({ page: loadQuery.page, limit: loadQuery.limit });
    const page = Math.max(1, loadQuery.page ?? 1);
    const limit = Math.max(1, loadQuery.limit ?? 5);
    const start = (page - 1) * limit;
    const end = start + limit;

    return {
      data: rows.slice(start, end),
      total: rows.length
    };
  }
</script>

{#snippet rowItem(row: Row)}
  <div class="row-item">
    <span>{row.title}</span>
  </div>
{/snippet}

<EntityInlineListModule
  title="Rows"
  dataLoader={loadRows}
  {pageSize}
  {query}
  {onQueryChange}
  item={rowItem}
  emptyMessage="No rows yet."
/>
