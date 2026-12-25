# 062 - Auth UI Components

This page is now a bridge note, not the primary implementation guide.

Generic auth UI implementation guidance now lives in Poodle:
- `Auth UI And Workflow Recipes` in the Poodle guide set

Keep using this Underlay page only for the retained boundary:
- `LoginPage`
- `ForgotPasswordFlow`
- `PasswordRequirements`

## Overview

The current auth boundary has two layers:

1. **Poodle auth UI atoms** - generic inputs and checklist rendering
2. **Retained Underlay auth workflows/helpers** - shared orchestration that is
   still not just generic design-system UI

Inspect the retained auth patterns under `ts/src/patterns` or the ACME
reference apps in `underlay-reference`.

### Workflow Shells

Create shared `SignIn` and `PasswordReset` flows from the accounts client and pass them
to the retained shells. See the [upgrade guide](190-upgrade-compatibility.md#unreleased-shared-browser-code)
for client setup and flow ownership.

```svelte
<LoginPage flow={signIn} methods={['password']} onComplete={handleComplete} />
<ForgotPasswordFlow flow={passwordReset} {fetchRequirements} loginHref="/login" />
```

## Component Reference

### Auth Page Framing

`AuthLayout` is retired. Compose auth pages directly with a small app-local
route shell over Poodle `Card`. The retained Underlay auth workflow surface now
starts in `@inflatable-cookie/underlay/patterns` (`LoginPage`,
`ForgotPasswordFlow`, `PasswordRequirements`). Use Poodle `CodeInput`
directly for one-time-code entry and Poodle `PasswordRequirements` directly
when the caller already owns password-policy loading.

### LoginPage

Full-featured login page supporting multiple authentication methods. Compose it
inside a local auth-page shell built over Poodle `Card`.

Pass a `SignIn` flow from the shared account handlers.

```svelte
<LoginPage flow={signIn} methods={['password', 'passkey', 'google']} onComplete={handleComplete} />
```

`LoginPage` and `ForgotPasswordFlow` call `resume()` on a passed shared flow when they mount,
so an emailed code survives a page reload. If you draw your own steps with `SignIn` or
`PasswordReset`, call `resume()` in `onMount` yourself. The flows inside a session resume
too: see when to call them in the
[upgrade guide](190-upgrade-compatibility.md#unreleased-shared-browser-code).

It draws the first step and the second factor. Draw the other steps of `signIn.state`
yourself, such as `factor_setup`. See the
[upgrade guide](190-upgrade-compatibility.md#unreleased-shared-browser-code).

```svelte
<LoginPage
  flow={signIn}
  methods={['password', 'passkey', 'google']}
  onComplete={handleComplete}
  forgotPasswordHref="/forgot-password"
  registerHref="/register"
  showSetupPrompt={true}
  setupHref="/account/security?setup=totp"
  onSkipSetup={handleSkipSetup}
  passkeyHint="Sign in with your device or security key."
  googleHint="Sign in with your Google account."
/>
```

**Props:**
| Prop | Type | Default | Description |
|------|------|---------|-------------|
| `flow` | `SignIn` | - | Required shared flow |
| `methods` | `('password' \| 'passkey' \| 'google')[]` | `['password']` | Enabled login methods |
| `onComplete` | `() => void` | - | Called when login completes |
| `forgotPasswordHref` | `string` | - | Link to password reset |
| `registerHref` | `string` | - | Link to registration |
| `showSetupPrompt` | `boolean` | `false` | Show 2FA setup prompt after email verification |
| `setupHref` | `string` | - | Link to 2FA setup page |
| `onSkipSetup` | `() => void` | - | Called when user skips 2FA setup |
| `passkeyHint` | `string` | Default text | Hint for passkey tab |
| `googleHint` | `string` | Default text | Hint for Google tab |

### ForgotPasswordFlow

Multi-step password reset flow: email → verify → reset → success. Compose it
inside a local auth-page shell built over Poodle `Card`. With the shared account handlers,
pass a `PasswordReset` flow.

```svelte
<ForgotPasswordFlow
  flow={passwordReset}
  fetchRequirements={fetchRequirements}
  loginHref="/login"
  emailHint="Enter your email to receive a reset code."
  successMessage="Your password has been changed."
/>
```

**Props:**
| Prop | Type | Default | Description |
|------|------|---------|-------------|
| `flow` | `PasswordReset` | - | Required shared flow |
| `fetchRequirements` | `() => Promise<PasswordRequirements>` | required | Get password rules |
| `loginHref` | `string` | `"/login"` | Link to login page |
| `emailHint` | `string` | Default text | Hint for email step |
| `successMessage` | `string` | Default text | Success message |

## Styling

Auth components read colours from Poodle through
`var(--underlay-color-NAME, <Poodle colour>)`. Poodle supplies the
defaults, so an app normally maps nothing and overrides a colour only for a
deliberate difference. The colour names are `text`, `text-muted`, `accent`,
`focus`, `danger`, `danger-bg`, `danger-border`, `danger-solid`, `on-danger`,
`success-bg`, `warning-bg`, `warning-border`, `border`, `surface-muted`,
`field-bg`, `field-bg-hover`, `hover-bg` and `accent-tint-bg`.

Override these in your app's global styles only for a deliberate difference:

```css
:root {
  /* Optional: override only a deliberate difference from Poodle */
  --underlay-color-text: var(--poodle-color-text-primary);
  --underlay-color-text-muted: var(--poodle-color-text-secondary);
  --underlay-color-accent: var(--poodle-color-accent-text);
  --underlay-color-danger: var(--poodle-color-status-danger);
  --underlay-color-border: var(--poodle-color-border-subtle);

  /* Spacing */
  --underlay-space-1: 0.25rem;
  --underlay-space-3: 0.75rem;
  --underlay-space-4: 1rem;
  --underlay-density-gap: 0.75rem;

  /* Typography */
  --underlay-font-size-sm: 0.875rem;
  --underlay-font-size-lg: 1.1rem;
  --underlay-font-size-xl: 1.5rem;
}
```
