<script lang="ts">
  /**
   * Full-featured login page with multiple authentication methods.
   *
   * Supports password, passkey, and Google OAuth login methods with
   * tab-based navigation when multiple methods are enabled. Handles
   * 2FA flows and optional post-login setup prompts.
  */

  import { onMount, untrack } from "svelte";
  import { resolveRedirectTo } from "../../client/route-protection";
  import type { LoginMethod, LoginPageProps } from "./login-page.types";
  import { CallbackSignIn } from "./callback-flows";

  import { default as LoginGoogleTab } from "./LoginGoogleTab.svelte";
  import { default as LoginMethodTabs } from "./LoginMethodTabs.svelte";
  import { default as LoginPasskeyTab } from "./LoginPasskeyTab.svelte";
  import { default as LoginPasswordForm } from "./LoginPasswordForm.svelte";
  import { default as LoginRegisterFooter } from "./LoginRegisterFooter.svelte";
  import { default as LoginSetupPrompt } from "./LoginSetupPrompt.svelte";
  import { default as TwoFactorStep } from "./TwoFactorStep.svelte";

  let {
    flow,
    methods = ["password"],
    onPasswordLogin,
    onTwoFactorVerify,
    onRequestEmailCode,
    onResendEmailCode,
    onPasskeyLogin,
    showPasskeyEmailField = false,
    onGoogleLogin,
    onComplete,
    forgotPasswordHref,
    registerHref,
    showSetupPrompt = false,
    setupHref,
    onSkipSetup,
    passkeyHint = "Passkeys let you sign in using your device, a password manager, or a security key.",
    googleHint = "Sign in with your Google account.",
    class: className = ""
  }: LoginPageProps = $props();

  const callbacks = new CallbackSignIn(() => ({
    onPasswordLogin,
    onTwoFactorVerify,
    onRequestEmailCode,
    onResendEmailCode,
    onPasskeyLogin,
    onGoogleLogin
  }));
  const signIn = $derived(flow ?? callbacks);

  onMount(() => {
    flow?.resume();
  });

  let activeMethod = $state<LoginMethod>(untrack(() => methods[0] ?? "password"));

  $effect(() => {
    if (methods.length > 0 && !methods.includes(activeMethod)) {
      activeMethod = methods[0];
    }
  });

  let email = $state("");
  let password = $state("");
  let passkeyEmail = $state("");
  let code = $state("");
  let missing = $state<string | null>(null);
  let hadTotpConfigured = $state(false);
  let setupPrompt = $state(false);

  const showTabs = $derived(methods.length > 1);
  const loading = $derived(signIn.busy);
  const second = $derived(signIn.state.step === "second_factor" ? signIn.state : null);
  const error = $derived(
    missing ??
      (signIn.refusal ? signIn.refusal.message || (second ? "Verification failed" : "Login failed") : null)
  );
  const google = $derived(flow ? () => flow.google() : onGoogleLogin);
  const requestEmailCode = $derived(flow ? second?.choices.includes("email_totp") : onRequestEmailCode);
  const resendEmailCode = $derived(flow ? flow.resendIn === 0 : onResendEmailCode);

  function completeIfDone() {
    if (signIn.state.step === "done") onComplete?.();
  }

  async function handlePasswordLogin(event: SubmitEvent) {
    event.preventDefault();
    if (loading) return;
    missing = null;
    if (!email.trim() || password.length === 0) {
      missing = "Email and password are required";
      return;
    }
    await signIn.password(email.trim(), password);
    hadTotpConfigured = second?.choices.includes("totp") ?? false;
    completeIfDone();
  }

  async function handleTwoFactorVerify(inputCode: string) {
    const byEmail = !second?.choices.includes("totp");
    if (loading) return;
    await signIn.secondFactor(inputCode);
    if (signIn.state.step === "done" && showSetupPrompt && byEmail) {
      setupPrompt = true;
    } else {
      completeIfDone();
    }
  }

  async function handlePasskeyLogin() {
    if (loading) return;
    missing = null;
    await signIn.passkey(passkeyEmail.trim() || undefined);
    completeIfDone();
  }

  async function handleGoogleLogin() {
    if (loading) return;
    missing = null;
    await signIn.google();
    completeIfDone();
  }

  function handleBackToCredentials() {
    signIn.leave();
    code = "";
  }

  async function handleEmailCode(): Promise<boolean> {
    await signIn.secondFactorByEmail();
    return second !== null && signIn.refusal === null;
  }

  function handleSetupNow() {
    // Same-origin paths only; anything unsafe resolves to "" and is ignored.
    const target = resolveRedirectTo(setupHref, "");
    if (target) {
      window.location.href = target;
    }
  }

  function handleSkipSetup() {
    onSkipSetup?.();
    onComplete?.();
  }
</script>

<div class={`underlay-login-page ${className}`.trim()}>
  {#if second}
    <TwoFactorStep
      hasTotpSetup={second.choices.includes("totp")}
      email={(flow ? undefined : callbacks.sentTo) ?? email}
      bind:code
      {loading}
      {error}
      onVerify={handleTwoFactorVerify}
      onRequestEmailCode={requestEmailCode ? handleEmailCode : undefined}
      onResendEmailCode={resendEmailCode ? handleEmailCode : undefined}
      onBack={handleBackToCredentials}
    />

  {:else if setupPrompt}
    <LoginSetupPrompt
      {hadTotpConfigured}
      onSetupNow={handleSetupNow}
      onSkipSetup={handleSkipSetup}
    />

  {:else}
    {#if showTabs}
      <LoginMethodTabs
        {methods}
        {activeMethod}
        onGoogleLogin={google}
        onSelect={(method) => {
          activeMethod = method;
          missing = null;
          if (!loading) signIn.leave();
        }}
      />
    {/if}

    {#if activeMethod === "password" && methods.includes("password")}
      <LoginPasswordForm
        bind:email
        bind:password
        {loading}
        {error}
        {forgotPasswordHref}
        onSubmit={handlePasswordLogin}
      />
    {:else if activeMethod === "passkey" && methods.includes("passkey")}
      <LoginPasskeyTab
        {showPasskeyEmailField}
        {passkeyHint}
        bind:passkeyEmail
        passkeyLoading={loading}
        passkeyError={error}
        onPasskeyLogin={handlePasskeyLogin}
      />
    {:else if activeMethod === "google" && methods.includes("google")}
      <LoginGoogleTab
        {googleHint}
        {loading}
        {error}
        onGoogleLogin={google}
        onGoogleClick={handleGoogleLogin}
      />
    {/if}

    {#if registerHref}
      <LoginRegisterFooter {registerHref} />
    {/if}
  {/if}
</div>
