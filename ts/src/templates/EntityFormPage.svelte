<script lang="ts">
  import type { Snippet } from "svelte";
  import type { HTMLFormAttributes } from "svelte/elements";
  import { onDestroy, untrack } from "svelte";
  import { setFormFieldErrors } from "./form-field-errors";
  import { useTemplateBackInfo } from "./template-back-info.svelte";
  import { resolveRedirectTo } from "../client/route-protection";
  import {
    Card,
    Callout,
    PageHeader,
    PageLoading
  } from "@inflatable-cookie/poodle-svelte";
  import type {
    SpaFormResult,
    SpaSubmitHandler,
    SpaNavigateFn
  } from "../patterns/spa-form-types";
  import { defaultNavigate } from "../client/navigation";
  import {
    createUnsavedChangesGuard,
    type UnsavedChangesDialogCopy
  } from "../patterns/unsaved-changes.svelte";
  import UnsavedChangesDialog from "../patterns/UnsavedChangesDialog.svelte";

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  type SnippetLike = Snippet | ((...args: any[]) => any);

  interface Props {
    warnOnUnsavedChanges?: boolean;
    /** Unsaved state for edits outside the form DOM. Use a revision to track concurrent edits. */
    dirty?: boolean | number;
    /** A save that can't be taken back is running, so leaving is blocked. */
    busy?: boolean;
    /** A navigation was blocked by `busy`. */
    onBlocked?: () => void;
    /** The user chose to discard. Stop work here, such as an upload. */
    onDiscard?: () => void;
    /** Wording for the discard dialog. */
    unsavedChangesDialog?: UnsavedChangesDialogCopy;
    title?: string;
    section?: string;
    subtitle?: string;
    backHref?: string | null;
    backLabel?: string;
    backIsContextual?: boolean;
    resolveBackContext?: boolean;
    bannerMessage?: string;
    bannerTone?: "warning" | "info" | "danger";
    loading?: boolean;
    loadingMessage?: string;
    error?: string | null;
    fieldErrors?: Record<string, string> | null;
    success?: boolean | null;
    successMessage?: string;
    prepare?: ((formData: FormData) => void) | null;
    method?: "post" | "get";
    formClass?: string;
    autocomplete?: HTMLFormAttributes["autocomplete"];
    headerMeta?: SnippetLike;
    headerActions?: SnippetLike;
    secondaryContent?: SnippetLike;
    contentLayout?: "single" | "split";
    onSubmit?: SpaSubmitHandler;
    onResult?: (result: SpaFormResult) => void;
    navigate?: SpaNavigateFn;
    children: SnippetLike;
  }

  let {
    title,
    section,
    subtitle,
    backHref = null,
    backLabel = "Back",
    backIsContextual = false,
    resolveBackContext = true,
    bannerMessage,
    bannerTone = "warning",
    loading = false,
    loadingMessage = "Loading...",
    error: initialError = null,
    fieldErrors: initialFieldErrors = null,
    success: initialSuccess = null,
    successMessage = "Saved successfully.",
    prepare = null,
    method = "post",
    formClass = "underlay-form-grid",
    autocomplete = "off",
    headerMeta,
    headerActions,
    secondaryContent,
    contentLayout = "single",
    onSubmit,
    onResult,
    navigate,
    warnOnUnsavedChanges = true,
    dirty = false,
    busy = false,
    onBlocked,
    onDiscard,
    unsavedChangesDialog,
    children
  }: Props = $props();

  let submitting = $state(false);
  let success = $state<boolean | null>(untrack(() => initialSuccess));
  let error = $state<string | null>(untrack(() => initialError));
  let fieldErrors = $state<Record<string, string> | null>(untrack(() => initialFieldErrors));

  // Track only the props and assign unconditionally (mirrors SpaFormShell).
  // Reading the local state in a condition would make this effect re-run on
  // submit-handler writes and clobber the feedback back to the initial props.
  $effect(() => {
    success = initialSuccess;
    error = initialError;
    fieldErrors = initialFieldErrors;
  });

  setFormFieldErrors(() => fieldErrors);

  const hasFieldErrors = $derived(Boolean(fieldErrors && Object.keys(fieldErrors).length > 0));
  const visibleError = $derived(hasFieldErrors ? null : error);
  const getResolvedBackInfo = useTemplateBackInfo(() => ({
    href: backHref,
    label: backLabel,
    contextual: backIsContextual,
    resolveContext: resolveBackContext
  }));
  const resolvedBackInfo = $derived(getResolvedBackInfo());

  let form = $state<HTMLFormElement>();
  const guard = createUnsavedChangesGuard({
    form: () => form,
    enabled: () => warnOnUnsavedChanges,
    dirty: () => dirty,
    busy: () => busy,
    onBlocked: () => onBlocked?.(),
    onDiscard: () => onDiscard?.()
  });
  /** For a shared guard's `isClean(except)` when this form is saving. */
  export const unsavedChanges = guard;

  function handleFormData(event: FormDataEvent) {
    if (onSubmit) return;
    prepare?.(event.formData);
  }

  let disposed = false;
  onDestroy(() => {
    disposed = true;
  });

  const spaEnhance = (node: HTMLFormElement) => {
    async function handleSubmit(event: SubmitEvent) {
      const submit = onSubmit;
      if (!submit) {
        return;
      }
      event.preventDefault();

      if (submitting || disposed) {
        return;
      }

      submitting = true;
      error = null;
      fieldErrors = null;
      success = null;

      try {
        const submitted = guard.captureSubmission();
        const formData = new FormData(node);
        prepare?.(formData);

        const result = await submit(formData);
        if (disposed) {
          return;
        }

        if (result.success) guard.markSaved(submitted);
        success = result.success;
        error = result.error ?? null;
        fieldErrors = result.fieldErrors ?? null;
        onResult?.(result);

        if (!disposed && result.success && result.redirectTo) {
          await (navigate ?? defaultNavigate)(resolveRedirectTo(result.redirectTo));
        }
      } catch (e) {
        if (disposed) {
          return;
        }
        error = e instanceof Error ? e.message : "An unexpected error occurred";
        success = false;
      } finally {
        if (!disposed) {
          submitting = false;
        }
      }
    }

    node.addEventListener("submit", handleSubmit);

    return {
      destroy() {
        node.removeEventListener("submit", handleSubmit);
      }
    };
  };
</script>

<UnsavedChangesDialog {guard} {...unsavedChangesDialog} />

<div class="underlay-entity-form-page">
  <div class="underlay-entity-form-page__header">
    <PageHeader
      {title}
      {section}
      {subtitle}
      backHref={resolvedBackInfo?.href ?? backHref}
      backLabel={resolvedBackInfo?.label ?? backLabel}
      backIsContextual={resolvedBackInfo?.contextual ?? backIsContextual}
      {bannerMessage}
      {bannerTone}
    >
      {#snippet actions()}
        {#if headerActions}
          {@render headerActions()}
        {/if}
      {/snippet}
    </PageHeader>

    {#if headerMeta}
      <div class="underlay-entity-form-page__meta">
        {@render headerMeta()}
      </div>
    {/if}
  </div>

  {#if loading}
    <PageLoading presentation="inline" message={loadingMessage} />
  {:else}
    {#if submitting}
      <Callout
        tone="pending"
        title="Saving"
        message="Your changes are being submitted."
        announceMode="polite"
      />
    {/if}

    {#if success && successMessage}
      <Callout
        tone="success"
        title="Saved"
        message={successMessage}
        announceMode="polite"
      />
    {/if}

    {#if visibleError}
      <Callout
        tone="danger"
        title="Could not save"
        message={visibleError}
        announceMode="assertive"
      />
    {/if}

    {#if hasFieldErrors}
      <Callout
        tone="danger"
        title="There are problems with some fields"
        announceMode="polite"
      >
        <ul class="underlay-entity-form-page__error-list">
          {#each Object.entries(fieldErrors ?? {}) as [field, message]}
            <li><strong>{field}</strong>: {message}</li>
          {/each}
        </ul>
      </Callout>
    {/if}

    <div class={`underlay-entity-form-page__content underlay-entity-form-page__content--${contentLayout}`}>
      <Card>
        <form
          bind:this={form}
          {method}
          onformdata={handleFormData}
          use:spaEnhance
          class={formClass}
          {autocomplete}
        >
          {@render children()}
        </form>
      </Card>

      {#if secondaryContent}
        <div class="underlay-entity-form-page__secondary">
          {@render secondaryContent()}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .underlay-entity-form-page {
    display: flex;
    flex-direction: column;
    gap: var(--underlay-space-4, 1rem);
  }

  .underlay-entity-form-page__header {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }

  .underlay-entity-form-page__meta {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }

  .underlay-entity-form-page__content {
    display: grid;
    gap: var(--underlay-space-4, 1rem);
  }

  .underlay-entity-form-page__content--split {
    grid-template-columns: repeat(auto-fit, minmax(22rem, 1fr));
    align-items: start;
  }

  .underlay-entity-form-page__secondary {
    display: contents;
  }

  .underlay-entity-form-page__error-list {
    margin: 0;
    padding-left: 1.25rem;
  }
</style>
