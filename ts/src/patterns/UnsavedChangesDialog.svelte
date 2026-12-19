<script lang="ts">
  import { AlertDialog } from "@inflatable-cookie/poodle-svelte";
  import type { createUnsavedChangesGuard } from "./unsaved-changes.svelte";

  let { guard }: { guard: ReturnType<typeof createUnsavedChangesGuard> } = $props();
</script>

<AlertDialog
  open={guard.open}
  title="Discard changes?"
  description="Your unsaved changes will be lost."
  confirmLabel="Discard changes"
  cancelLabel="Stay"
  onConfirm={() => {
    // The destination can unmount this dialog before navigation completes.
    void guard.discard();
  }}
  onCancel={guard.stay}
/>
