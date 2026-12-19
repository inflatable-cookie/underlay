<script lang="ts">
  import { AlertDialog, BulkActionBar, Dialog } from "@inflatable-cookie/poodle-svelte";
  import type { BulkAction } from "@inflatable-cookie/poodle-svelte";
  import type { BatchAction } from "../patterns/batch-actions.svelte";
  import type { BatchActionConfig } from "./template.types";

  interface Props {
    showBar: boolean;
    selectionCount: number;
    totalCount: number;
    selectedIds: string[];
    bulkActions: BulkAction[];
    executing: boolean;
    pendingAction: BatchAction<string> | null;
    confirmDescription: string;
    pendingDialogAction: BatchActionConfig | null;
    onClearSelection: () => void;
    onSelectAll: () => void;
    onAction: (actionId: string) => void;
    onConfirmPendingAction: () => Promise<void>;
    onCancelPendingAction: () => void;
    onDialogSubmit: (values: Record<string, unknown>) => Promise<void>;
    onDialogCancel: () => void;
  }

  let {
    showBar,
    selectionCount,
    totalCount,
    selectedIds,
    bulkActions,
    executing,
    pendingAction,
    confirmDescription,
    pendingDialogAction,
    onClearSelection,
    onSelectAll,
    onAction,
    onConfirmPendingAction,
    onCancelPendingAction,
    onDialogSubmit,
    onDialogCancel
  }: Props = $props();

  // The batch controller clears `pendingAction` while `onConfirm` is still
  // running. Hold the action until the dialog reports that it has closed.
  let dialogAction = $state<typeof pendingAction>(null);
  let dialogDescription = $state("");
  let confirming = false;

  $effect.pre(() => {
    if (pendingAction) {
      dialogAction = pendingAction;
      dialogDescription = confirmDescription;
    } else if (!confirming) {
      dialogAction = null;
    }
  });

  async function handleConfirm(): Promise<void> {
    confirming = true;
    await onConfirmPendingAction();
  }

  function handleConfirmOpenChange(open: boolean): void {
    if (open) return;
    confirming = false;
    dialogAction = null;
    if (pendingAction) onCancelPendingAction();
  }
</script>

<!-- Batch action bar -->
{#if showBar}
  <BulkActionBar
    {selectionCount}
    {totalCount}
    actions={bulkActions}
    loading={executing}
    showSelectAll
    allSelected={selectionCount > 0 && selectionCount === totalCount}
    onClear={onClearSelection}
    onSelectAll={onSelectAll}
    onAction={onAction}
  />
{/if}

<!-- Batch action confirmation dialog -->
{#if dialogAction}
  <AlertDialog
    open={true}
    title={dialogAction.confirm?.title ?? "Confirm"}
    description={dialogDescription}
    confirmLabel={dialogAction.confirm?.confirmLabel ?? "Confirm"}
    cancelLabel={dialogAction.confirm?.cancelLabel ?? "Cancel"}
    tone={dialogAction.variant === "danger" ? "danger" : "warning"}
    onConfirm={handleConfirm}
    onOpenChange={handleConfirmOpenChange}
  />
{/if}

<!-- Batch action custom dialog -->
{#if pendingDialogAction?.dialog}
  <Dialog
    open={true}
    title={pendingDialogAction.dialog.title}
    onRequestClose={onDialogCancel}
  >
    {@render pendingDialogAction.dialog.content({
      ids: selectedIds,
      onSubmit: onDialogSubmit,
      onCancel: onDialogCancel
    })}
  </Dialog>
{/if}
