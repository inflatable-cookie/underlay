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

  import { onMount } from "svelte";
  import { Button, Callout, Field, FormActions, TextInput } from "@inflatable-cookie/poodle-svelte";
  import type { PasswordRequirementsPolicy } from "@inflatable-cookie/poodle-svelte";
  import { resolveRedirectTo } from "../../client/route-protection";
  import type { PasswordReset } from "../../runtime/accounts/in-session";
  import { CallbackPasswordReset, type ResetCallbacks } from "./callback-flows";

  import { default as PasswordResetStep } from "./PasswordResetStep.svelte";
  import { default as SuccessStep } from "./SuccessStep.svelte";
  import { default as TwoFactorStep } from "./TwoFactorStep.svelte";

  interface Props extends ResetCallbacks {
    /** The shared reset flow. With it the page needs none of the three callbacks. */
    flow?: PasswordReset;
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
    flow,
    onRequestCode,
    onVerifyCode,
    onResetPassword,
    fetchRequirements,
    loginHref = "/login",
    emailHint = "Enter your email address and we'll send you a code to reset your password.",
    successMessage = "Your password has been changed. You can now log in with your new password.",
    class: className = "",
  }: Props = $props();

  const callbacks = new CallbackPasswordReset(() => ({
    onRequestCode,
    onVerifyCode,
    onResetPassword,
  }));
  const reset = $derived(flow ?? callbacks);

  onMount(() => {
    flow?.resume();
  });
  const at = $derived(reset.state);

  let email = $state("");
  let code = $state("");
  let missing = $state<string | null>(null);
  const loading = $derived(reset.busy);
  const error = $derived(
    missing ?? (reset.refusal ? reset.refusal.message || "Something went wrong. Try again." : null),
  );
  const uid = $props.id();
  const emailFieldId = `${uid}-email`;
  const safeLoginHref = $derived(resolveRedirectTo(loginHref, "/login"));

  function handleRequestCode(event: SubmitEvent) {
    event.preventDefault();
    if (loading) return;
    const requestedEmail = email.trim();
    missing = requestedEmail ? null : "Email is required";
    if (requestedEmail) void reset.sendCode(requestedEmail);
  }

  async function handleResendCode() {
    if (loading) return;
    await reset.resendCode();
    if (!reset.refusal) code = "";
  }

  function handleBackToEmail() {
    reset.leave();
    code = "";
  }
</script>

<div class={`underlay-forgot-password-flow ${className}`.trim()}>
  {#if at.step === "start"}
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

  {:else if at.step === "code"}
    <TwoFactorStep
      hasTotpSetup={false}
      email={at.email}
      bind:code
      {loading}
      {error}
      onVerify={(typed) => reset.finishCode(typed)}
      onResendEmailCode={at.email && reset.resendIn === 0 ? handleResendCode : undefined}
      onBack={handleBackToEmail}
      backLabel="Change email"
    />

  {:else if at.step === "password"}
    <PasswordResetStep
      {loading}
      {error}
      {fetchRequirements}
      onSubmit={(password) => reset.setPassword(password)}
    />

  {:else if at.step === "done"}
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
