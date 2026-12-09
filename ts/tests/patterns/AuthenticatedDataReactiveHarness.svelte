<script lang="ts">
  import { untrack } from "svelte";
  import { useAuthenticatedData } from "../../src/patterns/authenticated-data.svelte";

  interface Props {
    fetcher: (fetchFn: typeof fetch, token: string) => Promise<string>;
  }

  let { fetcher }: Props = $props();

  const initialFetcher = untrack(() => fetcher);
  const pageData = useAuthenticatedData<string>(initialFetcher, {
    defaultValue: "loading"
  });
</script>

<div data-testid="result">{pageData.data}</div>
