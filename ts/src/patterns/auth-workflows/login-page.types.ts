import type { SignIn } from "../../runtime/accounts/sign-in";

export type LoginMethod = "password" | "passkey" | "google";

export interface LoginPageProps {
	/** The shared sign-in flow. */
	flow: SignIn<any, any>;
	/** Enabled login methods (default: ['password']) */
	methods?: LoginMethod[];
	/** Show optional email field in passkey tab to narrow credential selection */
	showPasskeyEmailField?: boolean;
	/** Called when login is complete (alternative to redirect) */
	onComplete?: () => void;
	/** URL for forgot password link */
	forgotPasswordHref?: string;
	/** URL for registration link */
	registerHref?: string;
	/** Show 2FA setup prompt after email verification login */
	showSetupPrompt?: boolean;
	/** URL for 2FA setup page */
	setupHref?: string;
	/** Called when user skips 2FA setup */
	onSkipSetup?: () => void;
	/** Hint text for passkey tab */
	passkeyHint?: string;
	/** Hint text for Google tab */
	googleHint?: string;
	/** Additional CSS class */
	class?: string;
}
