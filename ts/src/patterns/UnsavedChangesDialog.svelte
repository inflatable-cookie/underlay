<script lang="ts">
  import { AlertDialog } from "@inflatable-cookie/poodle-svelte";
  import type { UnsavedChangesDialogCopy, UnsavedChangesGuard } from "./unsaved-changes.svelte";

  type Props = UnsavedChangesDialogCopy & { guard: UnsavedChangesGuard };

  let {
    guard,
    title = "Discard changes?",
    description = "Your unsaved changes will be lost.",
    confirmLabel = "Discard changes",
    cancelLabel = "Stay"
  }: Props = $props();
</script>

<AlertDialog
  open={guard.open}
  {title}
  {description}
  {confirmLabel}
  {cancelLabel}
  onConfirm={() => {
    // The destination can unmount this dialog before navigation completes.
    void guard.discard();
  }}
  onCancel={guard.stay}
/>
