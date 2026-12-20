<script lang="ts">
  import type { Snippet } from "svelte";
  import {
    createUnsavedChangesGuard,
    type UnsavedChangesGuard,
    type UnsavedChangesOptions
  } from "../../src/patterns/unsaved-changes.svelte";
  import UnsavedChangesDialog from "../../src/patterns/UnsavedChangesDialog.svelte";

  let {
    label,
    hasForm = false,
    dirty = false,
    busy,
    onBlocked,
    onDiscard,
    onGuard,
    children
  }: {
    label?: string;
    hasForm?: boolean;
    dirty?: boolean | number;
    busy?: () => boolean;
    onBlocked?: () => void;
    onDiscard?: () => void;
    onGuard?: (guard: UnsavedChangesGuard) => void;
    children?: Snippet;
  } = $props();

  let form = $state<HTMLFormElement>();
  const options: UnsavedChangesOptions = {
    dirty: () => dirty,
    busy: () => busy?.() ?? false,
    onBlocked: () => onBlocked?.(),
    onDiscard: () => onDiscard?.()
  };
  // svelte-ignore state_referenced_locally
  if (hasForm) options.form = () => form;
  const guard = createUnsavedChangesGuard(options);
  // svelte-ignore state_referenced_locally
  onGuard?.(guard);
</script>

<UnsavedChangesDialog {guard} />

{#if hasForm}
  <form bind:this={form}>
    <label>{label} <input name="value" /></label>
  </form>
{/if}

{@render children?.()}
