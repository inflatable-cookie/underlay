<script lang="ts">
  import { AlertDialog, BulkActionBar, Dialog } from "@inflatable-cookie/poodle-svelte";
  import type { BulkAction } from "@inflatable-cookie/poodle-svelte";
  import type { BatchAction } from "../patterns/batch-actions.svelte";
  import { createRetainedDialog } from "./dialog-state.svelte";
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
  const confirmDialog = createRetainedDialog<{
    action: BatchAction<string>;
    description: string;
  }>();
  let confirming = false;

  $effect.pre(() => {
    if (pendingAction && (!confirmDialog.open || confirmDialog.payload?.action !== pendingAction)) {
      confirmDialog.request({ action: pendingAction, description: confirmDescription });
    } else if (!pendingAction && !confirming && confirmDialog.open) {
      confirmDialog.reset();
    }
  });

  async function handleConfirm(): Promise<void> {
    confirming = true;
    await onConfirmPendingAction();
  }

  function handleConfirmOpenChange(open: boolean): void {
    if (open) return;
    confirming = false;
    confirmDialog.handleOpenChange(false);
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

<!-- Batch action confirmation dialog stays mounted through close so focus returns. -->
{#if confirmDialog.mounted}
  <AlertDialog
    open={confirmDialog.open}
    title={confirmDialog.payload?.action.confirm?.title ?? "Confirm"}
    description={confirmDialog.payload?.description ?? ""}
    confirmLabel={confirmDialog.payload?.action.confirm?.confirmLabel ?? "Confirm"}
    cancelLabel={confirmDialog.payload?.action.confirm?.cancelLabel ?? "Cancel"}
    tone={confirmDialog.payload?.action.variant === "danger" ? "danger" : "warning"}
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
