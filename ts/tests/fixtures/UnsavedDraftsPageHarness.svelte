<script lang="ts">
  import type { UnsavedChangesGuard } from "../../src/patterns/unsaved-changes.svelte";
  import SpaFormShell from "../../src/patterns/SpaFormShell.svelte";
  import Draft from "./UnsavedDraftHarness.svelte";

  let {
    first = true,
    extraDirty = false,
    nestedBusy = false,
    onBlocked,
    onGuard,
    onDiscard
  }: {
    first?: boolean;
    extraDirty?: boolean;
    nestedBusy?: boolean;
    onBlocked?: () => void;
    onGuard?: (name: string, guard: UnsavedChangesGuard) => void;
    onDiscard?: (name: string) => void;
  } = $props();

  let shell = $state<ReturnType<typeof SpaFormShell>>();

  export function shellGuard() {
    return shell!.unsavedChanges;
  }
</script>

<Draft onGuard={(guard) => onGuard?.("page", guard)}>
  {#if first}
    <Draft
      label="First"
      hasForm
      onGuard={(guard) => onGuard?.("first", guard)}
      onDiscard={() => onDiscard?.("first")}
    />
  {/if}
  <Draft label="Second" hasForm onDiscard={() => onDiscard?.("second")} />
  <Draft onGuard={(guard) => onGuard?.("group", guard)}>
    <Draft label="Nested" hasForm busy={() => nestedBusy} {onBlocked} />
    <Draft label="Other nested" hasForm />
    <Draft dirty={extraDirty} onGuard={(guard) => onGuard?.("formless", guard)} />
  </Draft>
  <SpaFormShell bind:this={shell} onSubmit={async () => ({ success: true })}>
    <label>Shell <input name="shell" /></label>
  </SpaFormShell>
</Draft>
