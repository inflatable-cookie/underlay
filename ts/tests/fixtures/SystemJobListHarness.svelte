<script lang="ts">
  import { setContext } from "svelte";
  import { createToastStore, UNDERLAY_TOASTS_CONTEXT_KEY } from "../../src/patterns/toasts";
  import SystemJobListPage from "../../src/templates/SystemJobListPage.svelte";
  import type { QueryParams } from "../../src/client/query";
  import type {
    SystemJobAction,
    SystemJobListLoader
  } from "../../src/templates/template.types";

  interface Props {
    query?: QueryParams;
    onQueryChange?: (query: QueryParams) => void;
    dataLoader: SystemJobListLoader;
    retryAction?: SystemJobAction;
    cancelAction?: SystemJobAction;
    navigate?: (href: string) => unknown;
  }

  let {
    query = {},
    onQueryChange = () => {},
    dataLoader,
    retryAction,
    cancelAction,
    navigate
  }: Props = $props();

  setContext(UNDERLAY_TOASTS_CONTEXT_KEY, createToastStore());
</script>

<SystemJobListPage {query} {onQueryChange} {dataLoader} {retryAction} {cancelAction} {navigate} />
