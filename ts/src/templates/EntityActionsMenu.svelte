<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { AlertDialog, IconButton, Menu } from "@inflatable-cookie/poodle-svelte";
  import type { ControlSize, MenuItem } from "@inflatable-cookie/poodle-svelte";
  import { copyToClipboard, useToasts } from "../runtime/feedback";
  import type { ToastStore } from "../runtime/feedback";
  import type { TemplateSurface } from "./template.types";
  import { createRetainedDialog } from "./dialog-state.svelte";

  type CopyItem = {
    label: string;
    text: string;
    successMessage: string;
    failureMessage?: string;
  };

  type MenuAction = {
    label?: string;
    onSelect?: (() => void | Promise<void>) | undefined;
    disabled?: boolean;
    destructive?: boolean;
    separator?: boolean;
  };

  type DeleteConfig = {
    entityLabel?: string | null;
    title: string;
    description: string;
    confirmLabel: string;
    execute: () => void | Promise<void>;
  };

  interface Props {
    toastStore?: ToastStore;
    copies?: CopyItem[];
    /** Custom trigger snippet; receives Poodle's `{ expanded, hasPopup }` trigger state. */
    trigger?: TemplateSurface;
    /** Fallback trigger content; receives the same `{ expanded, hasPopup }` state. */
    children?: TemplateSurface;
    content?: TemplateSurface;
    align?: "start" | "center" | "end";
    showTrigger?: boolean;
    triggerAriaLabel?: string;
    triggerTooltip?: string;
    onEdit?: (() => void | Promise<void>) | undefined;
    editLabel?: string;
    editDisabled?: boolean;
    customActions?: MenuAction[];
    deleteConfig?: DeleteConfig | undefined;
    onDeleteSuccess?: (() => void | Promise<void>) | undefined;
  }

  let {
    toastStore,
    copies = [],
    trigger,
    children,
    content,
    align = "end",
    showTrigger = true,
    triggerAriaLabel = "Entity actions",
    triggerTooltip = "Actions",
    onEdit,
    editLabel = "Edit",
    editDisabled = false,
    customActions = [],
    deleteConfig,
    onDeleteSuccess,
  }: Props = $props();

  const customTrigger = $derived(trigger);
  const fallbackToastStore = useToasts();
  const resolvedToastStore = $derived(toastStore ?? fallbackToastStore);

  const deleteDialog = createRetainedDialog<DeleteConfig>();
  let deleteBusy = $state(false);
  let isNarrowViewport = $state(false);
  let destroyed = false;
  const responsiveTriggerSize = $derived<ControlSize>(isNarrowViewport ? "sm" : "md");

  const menuEntries = $derived.by(() => {
    const entries: Array<
      | ({ key: string } & MenuAction)
      | ({ key: string } & CopyItem)
      | { key: string; separator: true }
    > = [];

    if (onEdit) {
      entries.push({
        key: "edit",
        label: editLabel,
        disabled: editDisabled,
        onSelect: () => void onEdit(),
      });
    }

    customActions.forEach((action, index) => {
      entries.push({
        key: `custom-${index}`,
        ...action,
      });
    });

    if (deleteConfig) {
      if (entries.length > 0) {
        entries.push({ key: "separator-delete", separator: true });
      }

      const config = deleteConfig;
      entries.push({
        key: "delete",
        label: config.confirmLabel,
        destructive: true,
        disabled: deleteBusy,
        onSelect: () => {
          deleteDialog.request(config);
        },
      });
    }

    const copyEntries = copies
      .filter((copy) => Boolean(copy.text))
      .map((copy, index) => ({
        key: `copy-${index}`,
        ...copy,
      }));

    if (entries.length > 0 && copyEntries.length > 0) {
      entries.push({ key: "separator-copy", separator: true });
    }

    entries.push(...copyEntries);

    return entries;
  });

  const menuItems = $derived<MenuItem[]>(
    menuEntries.map((entry) =>
      "separator" in entry && entry.separator
        ? { value: entry.key, label: "", kind: "separator" }
        : {
            value: entry.key,
            label: entry.label ?? "Action",
            disabled: "disabled" in entry ? entry.disabled : undefined,
            tone: "destructive" in entry && entry.destructive ? "danger" : undefined,
          }
    )
  );

  const placement = $derived(
    align === "start" ? "bottom-start" : align === "center" ? "bottom" : "bottom-end"
  );

  async function handleAction(value: string): Promise<void> {
    const entry = menuEntries.find((item) => item.key === value);
    if (!entry || ("separator" in entry && entry.separator)) return;

    if ("text" in entry) {
      await copyToClipboard(
        resolvedToastStore,
        entry.text,
        entry.successMessage,
        entry.failureMessage
      );
      return;
    }

    await entry.onSelect?.();
  }

  function handleMenuAction(value: string): void {
    void handleAction(value);
  }

  async function handleDeleteConfirm(): Promise<void> {
    const config = deleteDialog.payload;
    if (!config || deleteBusy) return;

    deleteBusy = true;
    const toast = resolvedToastStore;
    const successHandler = onDeleteSuccess;
    try {
      await config.execute();
      await successHandler?.();
    } catch (error) {
      if (!destroyed) {
        const message = error instanceof Error ? error.message : "Delete failed";
        toast.push({ variant: "error", message });
      }
      // Rethrow so AlertDialog keeps the dialog open for retry (its confirm
      // handler only closes on success).
      throw error;
    } finally {
      if (!destroyed) {
        deleteBusy = false;
      }
    }
  }

  onDestroy(() => {
    destroyed = true;
  });

  onMount(() => {
    const mediaQuery = window.matchMedia("(max-width: 45rem)");
    const sync = () => {
      isNarrowViewport = mediaQuery.matches;
    };

    sync();
    mediaQuery.addEventListener("change", sync);

    return () => {
      mediaQuery.removeEventListener("change", sync);
    };
  });
</script>

{#if content}
  {@render content({
    items: menuItems,
    ariaLabel: triggerAriaLabel,
    onAction: handleMenuAction
  })}
{:else if showTrigger}
  <Menu
    items={menuItems}
    ariaLabel="Entity actions"
    triggerAriaLabel={triggerAriaLabel}
    {placement}
    onAction={handleMenuAction}
    triggerIsInteractive
  >
    {#snippet trigger({ expanded, hasPopup })}
      {#if customTrigger}
        {@render customTrigger({ expanded, hasPopup })}
      {:else if children}
        {@render children({ expanded, hasPopup })}
      {:else}
        <IconButton
          type="button"
          icon="ellipsis"
          variant="secondary"
          size={responsiveTriggerSize}
          ariaLabel={triggerAriaLabel}
          tooltip={triggerTooltip}
          {expanded}
          {hasPopup}
        />
      {/if}
    {/snippet}
  </Menu>
{/if}

{#if deleteDialog.mounted}
  <AlertDialog
    open={deleteDialog.open}
    title={deleteDialog.payload?.title ?? "Delete?"}
    description={deleteDialog.payload?.description ?? ""}
    itemLabel={deleteDialog.payload?.entityLabel ? "Item" : null}
    itemValue={deleteDialog.payload?.entityLabel ?? null}
    confirmLabel={deleteBusy ? "Working..." : (deleteDialog.payload?.confirmLabel ?? "Delete")}
    onConfirm={handleDeleteConfirm}
    onOpenChange={deleteDialog.handleOpenChange}
  />
{/if}
