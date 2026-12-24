import type { SignedIn } from "../../client/account-types";
import { Flow } from "../../runtime/accounts/flow.svelte";
import type { PasswordResetStep } from "../../runtime/accounts/in-session";
import type { SignInStep } from "../../runtime/accounts/sign-in";
import type { LoginPageProps } from "./login-page.types";

// The shared flows over an app's own callbacks, for apps that have not moved to the shared
// handlers. They go with the callbacks.

type LoginCallbacks = Pick<
	LoginPageProps,
	| "onPasswordLogin"
	| "onTwoFactorVerify"
	| "onRequestEmailCode"
	| "onResendEmailCode"
	| "onPasskeyLogin"
	| "onGoogleLogin"
>;

/** The app keeps its own session. */
const DONE: SignInStep = { step: "done", session: {} as SignedIn };

export class CallbackSignIn extends Flow<SignInStep> {
	readonly #app: () => LoginCallbacks;
	/** Where the app says it sent the code. */
	sentTo: string | undefined;

	constructor(app: () => LoginCallbacks) {
		super({ step: "start" }, { resendAfter: 0 });
		this.#app = app;
	}

	password(email: string, password: string): Promise<void> {
		return this.run(async () => {
			const result = await this.#app().onPasswordLogin?.(email, password);
			if (!result?.requiresTwoFactor) return result?.complete === false ? this.state : DONE;
			this.sentTo = result.email;
			return {
				step: "second_factor",
				login_state_id: result.loginStateId,
				choices: result.isEmailVerification ? ["email_totp"] : ["totp", "email_totp"],
			};
		});
	}

	secondFactor(code: string): Promise<void> {
		return this.run(async () => {
			await this.#app().onTwoFactorVerify?.(this.#loginState(), code);
			return DONE;
		});
	}

	secondFactorByEmail(): Promise<void> {
		return this.run(async () => {
			const at = this.state;
			const id = this.#loginState();
			const { onRequestEmailCode, onResendEmailCode } = this.#app();
			if (at.step === "second_factor" && !at.choices.includes("totp")) {
				// Not told, because it could show whether there is an account.
				await onResendEmailCode?.(id).catch(() => {});
				return at;
			}
			const sent = await onRequestEmailCode?.(id);
			if (!sent) return at;
			this.sentTo = sent.email;
			return {
				step: "second_factor",
				login_state_id: sent.loginStateId,
				choices: ["email_totp"],
			};
		});
	}

	passkey(email?: string): Promise<void> {
		return this.run(async () => {
			await this.#app().onPasskeyLogin?.(email);
			return DONE;
		});
	}

	google(): Promise<void> {
		return this.run(async () => {
			await this.#app().onGoogleLogin?.();
			return DONE;
		});
	}

	#loginState(): string {
		const id = this.state.step === "second_factor" && this.state.login_state_id;
		if (!id) throw new Error("Invalid login state");
		return id;
	}
}

export interface ResetCallbacks {
	/** Called to request a password reset code */
	onRequestCode?: (email: string) => Promise<void>;
	/** Called to verify the reset code, returns reset token */
	onVerifyCode?: (email: string, code: string) => Promise<{ resetToken: string }>;
	/** Called to complete the password reset */
	onResetPassword?: (resetToken: string, newPassword: string) => Promise<void>;
}

/**
 * Whether a failure is an outage the person must hear of. Any other refusal, such as a 404
 * for an unknown account, has to look like a code that was sent.
 */
function isOutage(error: unknown): boolean {
	const status = (error as { status?: unknown } | null)?.status;
	return typeof status !== "number" || status === 0 || status === 429 || status >= 500;
}

export class CallbackPasswordReset extends Flow<PasswordResetStep> {
	readonly #app: () => ResetCallbacks;

	constructor(app: () => ResetCallbacks) {
		super({ step: "start" }, { resendAfter: 0 });
		this.#app = app;
	}

	sendCode(email: string): Promise<void> {
		return this.run(async () => {
			try {
				await this.#app().onRequestCode?.(email);
			} catch (error) {
				if (isOutage(error)) {
					throw new Error(
						"We couldn't send a reset code right now. Check your connection and try again.",
					);
				}
			}
			return { step: "code", email, attempt_id: "" };
		});
	}

	resendCode(): Promise<void> {
		const at = this.state;
		return at.step === "code" ? this.sendCode(at.email ?? "") : Promise.resolve();
	}

	finishCode(code: string): Promise<void> {
		return this.run(async () => {
			const at = this.state;
			if (at.step !== "code") return at;
			const verified = await this.#app().onVerifyCode?.(at.email ?? "", code);
			return { step: "password", proof_id: verified?.resetToken ?? "" };
		});
	}

	setPassword(password: string): Promise<void> {
		return this.run(async () => {
			const at = this.state;
			if (at.step !== "password") return at;
			await this.#app().onResetPassword?.(at.proof_id, password);
			return { step: "done" };
		});
	}
}
