<script lang="ts">
  /**
   * Multi-step forgot password flow.
   *
   * Handles the complete password reset flow:
   * 1. Email entry - request reset code
   * 2. Code verification - verify the emailed code
   * 3. Password reset - set new password
   * 4. Success - confirmation with login link
   *
   * @example
   * ```svelte
   * <ForgotPasswordFlow
   *   onRequestCode={(email) => api.requestPasswordReset({ email })}
   *   onVerifyCode={(email, code) => api.verifyPasswordReset({ email, code })}
   *   onResetPassword={(token, password) => api.completePasswordReset({ resetToken: token, newPassword: password })}
   *   fetchRequirements={() => api.passwordRequirements()}
   *   loginHref="/login"
   * />
   * ```
   */

  import { onDestroy } from "svelte";
  import { Button, Callout, Field, FormActions, TextInput } from "@inflatable-cookie/poodle-svelte";
  import type { PasswordRequirementsPolicy } from "@inflatable-cookie/poodle-svelte";
  import { resolveRedirectTo } from "../../client/route-protection";

  import { default as PasswordResetStep } from "./PasswordResetStep.svelte";
  import { default as SuccessStep } from "./SuccessStep.svelte";
  import { default as TwoFactorStep } from "./TwoFactorStep.svelte";

  interface Props {
    /** Called to request a password reset code */
    onRequestCode: (email: string) => Promise<void>;
    /** Called to verify the reset code, returns reset token */
    onVerifyCode: (email: string, code: string) => Promise<{ resetToken: string }>;
    /** Called to complete the password reset */
    onResetPassword: (resetToken: string, newPassword: string) => Promise<void>;
    /** Function to fetch password requirements */
    fetchRequirements: () => Promise<PasswordRequirementsPolicy>;
    /** URL to navigate to after success (login page) */
    loginHref?: string;
    /** Hint text for email step */
    emailHint?: string;
    /** Success message after password reset */
    successMessage?: string;
    /** Additional CSS class */
    class?: string;
  }

  let {
    onRequestCode,
    onVerifyCode,
    onResetPassword,
    fetchRequirements,
    loginHref = "/login",
    emailHint = "Enter your email address and we'll send you a code to reset your password.",
    successMessage = "Your password has been changed. You can now log in with your new password.",
    class: className = "",
  }: Props = $props();

  type Step = "email" | "verify" | "reset" | "success";

  let step = $state<Step>("email");
  let email = $state("");
  let code = $state("");
  let resetToken = $state("");
  let error = $state<string | null>(null);
  let loading = $state(false);
  const uid = $props.id();
  const emailFieldId = `${uid}-email`;
  const safeLoginHref = $derived(resolveRedirectTo(loginHref, "/login"));

  let disposed = false;

  onDestroy(() => {
    disposed = true;
  });

  /**
   * Decide whether a request failure is a real outage the user must be told
   * about, rather than an expected response that must stay indistinguishable
   * from a successful send (account enumeration).
   *
   * `UnderlayHttpError` reports network failures as `status: 0`; anything
   * without a numeric status is an unexpected failure and is treated as an
   * outage rather than as a successful send.
   */
  function isTransportFailure(e: unknown): boolean {
    const status = (e as { status?: unknown } | null)?.status;
    if (typeof status !== "number") return true;
    return status === 0 || status === 429 || status >= 500;
  }

  // Step 1: Request password reset code
  async function handleRequestCode(event: SubmitEvent) {
    event.preventDefault();
    if (loading) return;
    error = null;
    loading = true;

    try {
      const requestedEmail = email.trim();
      if (!requestedEmail) {
        error = "Email is required";
        return;
      }

      await onRequestCode(requestedEmail);
      if (disposed) return;
      step = "verify";
    } catch (e) {
      if (disposed) return;
      if (isTransportFailure(e)) {
        // Real outage: say so instead of pretending the code was sent.
        // The message is fixed text so it cannot leak whether the address exists.
        error = "We couldn't send a reset code right now. Check your connection and try again.";
        return;
      }
      // Expected 4xx (including 404 for unknown accounts): advance to the
      // verify step so the flow never reveals whether the email exists.
      step = "verify";
    } finally {
      if (!disposed) loading = false;
    }
  }

  // Step 2: Verify the code
  async function handleVerifyCode(inputCode: string) {
    if (loading) return;
    error = null;
    loading = true;

    try {
      const result = await onVerifyCode(email.trim(), inputCode);
      if (disposed) return;
      resetToken = result.resetToken;
      step = "reset";
    } catch (e) {
      if (disposed) return;
      error = e instanceof Error ? e.message : "Invalid or expired code";
    } finally {
      if (!disposed) loading = false;
    }
  }

  // Step 3: Set new password
  async function handleResetPassword(newPassword: string) {
    if (loading) return;
    error = null;
    loading = true;

    try {
      await onResetPassword(resetToken, newPassword);
      if (disposed) return;
      step = "success";
    } catch (e) {
      if (disposed) return;
      error = e instanceof Error ? e.message : "Failed to reset password";
    } finally {
      if (!disposed) loading = false;
    }
  }

  // Request a new code
  async function handleResendCode() {
    if (loading) return;
    error = null;
    loading = true;

    try {
      await onRequestCode(email.trim());
      if (disposed) return;
      code = "";
    } catch (e) {
      // Silently handle - don't reveal if email exists
    } finally {
      if (!disposed) loading = false;
    }
  }

  // Go back to email step
  function handleBackToEmail() {
    error = null;
    step = "email";
    code = "";
  }
</script>

<div class={`underlay-forgot-password-flow ${className}`.trim()}>
  {#if step === "email"}
    <form onsubmit={handleRequestCode} class="underlay-forgot-password-flow__form">
      <p class="underlay-forgot-password-flow__hint">{emailHint}</p>

      <Field id={emailFieldId} label="Email" required>
        {#snippet control({ describedBy })}
          <TextInput
            id={emailFieldId}
            name="email"
            type="email"
            value={email}
            describedBy={describedBy}
            disabled={loading}
            onValueChange={(nextValue) => { email = nextValue; }}
          />
        {/snippet}
      </Field>

      {#if error}
        <Callout tone="danger" message={error} announceMode="assertive" />
      {/if}

      <FormActions align="between" showTopBorder>
        <a href={safeLoginHref} class="underlay-forgot-password-flow__link">Back to login</a>
        <Button type="submit" variant="primary" loading={loading}>
          {loading ? "Sending..." : "Send reset code"}
        </Button>
      </FormActions>
    </form>

  {:else if step === "verify"}
    <TwoFactorStep
      hasTotpSetup={false}
      {email}
      bind:code
      {loading}
      {error}
      onVerify={handleVerifyCode}
      onResendEmailCode={handleResendCode}
      onBack={handleBackToEmail}
      backLabel="Change email"
    />

  {:else if step === "reset"}
    <PasswordResetStep
      {loading}
      {error}
      {fetchRequirements}
      onSubmit={handleResetPassword}
    />

  {:else if step === "success"}
    <SuccessStep
      title="Password reset successfully"
      message={successMessage}
      actionLabel="Go to login"
      actionHref={safeLoginHref}
    />
  {/if}
</div>

<style>
  .underlay-forgot-password-flow__form {
    display: flex;
    flex-direction: column;
    gap: var(--underlay-density-gap, 0.75rem);
  }

  .underlay-forgot-password-flow__hint {
    margin: 0;
    font-size: var(--underlay-font-size-sm, 0.875rem);
    line-height: 1.5;
    color: var(--underlay-color-text-muted, var(--poodle-color-text-secondary));
  }

  .underlay-forgot-password-flow__link {
    color: var(--underlay-color-accent, var(--poodle-color-accent-text));
    font-size: var(--underlay-font-size-sm, 0.85rem);
    text-decoration: underline;
  }

  .underlay-forgot-password-flow__link:hover {
    text-decoration-thickness: 2px;
  }
</style>
