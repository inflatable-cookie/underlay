<script lang="ts">
  import type { Snippet } from "svelte";
  import { untrack } from "svelte";
  import { Callout } from "@inflatable-cookie/poodle-svelte";
  import type { BannerVariant } from "./banner";
  import type { SpaFormResult, SpaSubmitHandler, SpaNavigateFn } from "./spa-form-types";
  import { resolveRedirectTo } from "../client/route-protection";
  import { default as FormShell } from "./FormShell.svelte";
  import { defaultNavigate } from "../client/navigation";
  import {
    createUnsavedChangesGuard,
    type UnsavedChangesDialogCopy
  } from "./unsaved-changes.svelte";
  import UnsavedChangesDialog from "./UnsavedChangesDialog.svelte";

  // Use permissive type for snippets to handle linked dependency type mismatches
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
    bannerVariant?: BannerVariant;
    /** Initial success state (from previous submission) */
    success?: boolean | null;
    successMessage?: string | null;
    /** Initial error state */
    error?: string | null;
    /** Initial field errors */
    fieldErrors?: Record<string, string> | null;
    /** Prepare hook called before submission to modify form data */
    prepare?: ((formData: FormData) => void) | null;
    formClass?: string;
    showTitle?: boolean;
    headerMeta?: SnippetLike;
    children?: SnippetLike;
    /** Handler for form submission - required for SPA mode */
    onSubmit: SpaSubmitHandler;
    /** Optional callback when submission completes */
    onResult?: (result: SpaFormResult) => void;
    /** Override the default SvelteKit navigation after a successful save. */
    navigate?: SpaNavigateFn;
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
    bannerVariant = "warning",
    success: initialSuccess = null,
    successMessage = null,
    error: initialError = null,
    fieldErrors: initialFieldErrors = null,
    prepare = null,
    formClass = "underlay-form-grid",
    showTitle = true,
    headerMeta,
    children,
    onSubmit,
    onResult,
    navigate,
    warnOnUnsavedChanges = true,
    dirty = false,
    busy = false,
    onBlocked,
    onDiscard,
    unsavedChangesDialog
  }: Props = $props();

  // Internal state for form status - initialized from props, then managed locally
  // Use untrack to capture initial values without creating reactive dependencies
  let loading = $state(false);
  let success = $state(untrack(() => initialSuccess));
  let error = $state(untrack(() => initialError));
  let fieldErrors = $state(untrack(() => initialFieldErrors));

  // Reset state when initial props change
  $effect(() => {
    success = initialSuccess;
    error = initialError;
    fieldErrors = initialFieldErrors;
  });

  let disposed = false;

  $effect.pre(() => () => {
    disposed = true;
  });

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

  /**
   * SPA-mode enhance function that intercepts form submission
   * and calls the onSubmit handler instead of posting to the server.
   */
  const spaEnhance = (node: HTMLFormElement) => {
    async function handleSubmit(event: SubmitEvent) {
      event.preventDefault();

      if (loading || disposed) {
        return;
      }

      // Reset state
      loading = true;
      error = null;
      fieldErrors = null;
      success = null;

      try {
        // Create form data
        const submitted = guard.captureSubmission();
        const formData = new FormData(node);

        // Call prepare hook if provided
        if (prepare) {
          prepare(formData);
        }

        // Call the submit handler
        const result = await onSubmit(formData);
        if (disposed) {
          return;
        }

        // Update state based on result
        if (result.success) guard.markSaved(submitted);
        success = result.success;
        error = result.error ?? null;
        fieldErrors = result.fieldErrors ?? null;

        // Notify callback if provided
        if (onResult) {
          onResult(result);
        }

        // Handle redirect if specified. Redirect targets can originate from
        // an untrusted redirectTo query param, so resolve to a safe
        // same-origin path before navigating.
        if (!disposed && result.success && result.redirectTo) {
          const nav = navigate ?? defaultNavigate;
          await nav(resolveRedirectTo(result.redirectTo));
        }
      } catch (e) {
        if (disposed) {
          return;
        }
        // Handle unexpected errors
        error = e instanceof Error ? e.message : "An unexpected error occurred";
        success = false;
      } finally {
        if (!disposed) {
          loading = false;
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

<FormShell
  bind:form
  {title}
  {section}
  {subtitle}
  {backHref}
  {backLabel}
  {backIsContextual}
  {resolveBackContext}
  {bannerMessage}
  {bannerVariant}
  method="post"
  {showTitle}
  {success}
  {successMessage}
  {error}
  {fieldErrors}
  {prepare}
  {formClass}
  {headerMeta}
  enhance={spaEnhance}
  autocomplete="off"
>
  {#if loading}
    <Callout
      tone="pending"
      title="Saving"
      message="Your changes are being submitted."
      announceMode="polite"
    />
  {/if}
  {@render children?.()}
</FormShell>
