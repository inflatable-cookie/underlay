<script lang="ts">
  import { createUnsavedChangesGuard } from "../../src/patterns/unsaved-changes.svelte";

  let form = $state<HTMLFormElement>();
  const guard = createUnsavedChangesGuard({ form: () => form });
</script>

<form bind:this={form}>
  <label>Name <input name="name" /></label>
</form>

{#if guard.open}
  <button type="button" onclick={() => void guard.discard()}>Discard changes</button>
{/if}
