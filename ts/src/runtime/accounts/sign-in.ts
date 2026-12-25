import type {
	AuthenticatorSetupReply,
	EmailEntryFinish,
	Method,
	SignedIn,
	SignInReply,
} from "../../client/account-types";
import type { AccountsClient } from "../../client/accounts";
import { UnderlayHttpError } from "../../client/errors";
import { Flow, sent, type FlowOptions } from "./flow.svelte";
import { CodeKeeper, SIGN_IN_NOTE, type CodeNoteFields } from "./code-note";
import { goToGoogle, takeAnswer, tripOf, type GoTo } from "./google";
import { makePasskey, usePasskey } from "./passkey";

export type SignInStep<Fields = object> =
	| { step: "start" }
	/** A code was sent. `google` if it is to prove the address Google gave. */
	| { step: "code"; by: "email"; email: string; attempt_id: string }
	| { step: "code"; by: "google"; attempt_id: string }
	/**
	 * `email_totp` alone in `choices` means that a code was sent. Beside `totp`, offer
	 * `secondFactorByEmail`. No `login_state_id` after an emailed code.
	 */
	| { step: "second_factor"; choices: Method[]; login_state_id?: string }
	/** Nobody is signed in until they add a passkey or finish the authenticator. */
	| { step: "factor_setup"; setup_state_id: string; authenticator?: AuthenticatorSetupReply }
	/** Show `recovery_codes` once, before the page moves on. */
	| { step: "done"; session: SignedIn<Fields>; recovery_codes?: string[] }
	/** Back from Google, which was linked to the person's account. */
	| { step: "linked" };

/**
 * Every way to sign in. One flow, so that two of them cannot run at once.
 *
 * A code that was refused can be typed again. The app's own refusal of a new account
 * leaves the emailed code usable: call `finishCode` again, with the person's answers.
 */
export class SignIn<Fields = object, Answers = unknown> extends Flow<SignInStep<Fields>> {
	readonly #accounts: AccountsClient<Fields, Answers>;
	/** An emailed code that needs a second factor beside it. */
	#entry: EmailEntryFinish<Answers> | undefined;

	constructor(accounts: AccountsClient<Fields, Answers>, options?: FlowOptions) {
		super({ step: "start" }, options);
		this.#accounts = accounts;
		this.notes = new CodeKeeper(SIGN_IN_NOTE);
	}

	/** What was typed is not kept when the attempt is dropped, nor when its component is. */
	protected override discarded(): void {
		this.#entry = undefined;
	}

	/**
	 * Put a fresh flow back at its `code` step when this tab saved a live emailed-code
	 * note. It sends no request; a stale or malformed note is dropped.
	 */
	resume(): void {
		const note = this.recall();
		if (!note) return;
		const attempt_id = note.attempt_id!;
		if (note.by === "google") {
			this.restore({ step: "code", by: "google", attempt_id }, note.sent_at);
		} else if (note.email === undefined) {
			this.notes?.drop();
		} else {
			this.restore({ step: "code", by: "email", email: note.email, attempt_id }, note.sent_at);
		}
	}

	/** Email a code to an address, whether or not it has an account. */
	sendCode(email: string): Promise<void> {
		return this.run((signal) => this.#sendCode({ email }, signal), sent);
	}

	resendCode(): Promise<void> {
		const at = this.state;
		if (at.step !== "code" || at.by !== "email") return Promise.resolve();
		const ask = { email: at.email, resend: at.attempt_id };
		return this.resending((signal) => this.#sendCode(ask, signal));
	}

	/** Sign in with the emailed code, or create the account. */
	finishCode(code: string, answers?: Answers): Promise<void> {
		const at = this.state;
		if (at.step !== "code") return Promise.resolve();
		const ask = { attempt_id: at.attempt_id, code, answers };
		return this.run(async (signal) =>
			at.by === "google"
				? this.#done(await this.#accounts.googleConfirm(ask, { signal }))
				: this.#enter(ask, signal),
		);
	}

	/** `second_factor` asks for one even where the rules do not. */
	password(email: string, password: string, second_factor?: boolean): Promise<void> {
		return this.run(
			async (signal) =>
				this.#next(
					await this.#accounts.passwordSignIn({ email, password, second_factor }, { signal }),
				),
			(next) => next.step === "second_factor" && next.choices.join() === "email_totp",
			false,
		);
	}

	/** A code from the authenticator, a recovery code, or the emailed one. */
	secondFactor(code: string): Promise<void> {
		const at = this.state;
		if (at.step !== "second_factor") return Promise.resolve();
		const { login_state_id } = at;
		return this.run(async (signal) =>
			login_state_id === undefined
				? this.#enter({ ...this.#entry!, second_factor_code: code }, signal)
				: this.#next(await this.#accounts.secondFactor({ login_state_id, code }, { signal })),
		);
	}

	/** Email a code for the second step instead, or again. */
	secondFactorByEmail(): Promise<void> {
		const at = this.state;
		if (at.step !== "second_factor" || at.login_state_id === undefined) return Promise.resolve();
		const ask = { login_state_id: at.login_state_id };
		return this.resending(async (signal) => ({
			step: "second_factor",
			...(await this.#accounts.secondFactorByEmail(ask, { signal })),
		}));
	}

	/** Without an address the browser offers every passkey it has for the site. */
	passkey(email?: string): Promise<void> {
		return this.run(async (signal) => {
			const start = () => this.#accounts.passkeyStart({ email }, { signal });
			const answer = await usePasskey(start, signal);
			return this.#done(await this.#accounts.passkeyFinish(answer, { signal }));
		});
	}

	/** Leaves the page. The one Google sends the browser back to calls `returnFromGoogle`. */
	google(go?: GoTo): Promise<void> {
		return this.run((signal) => {
			const start = this.#accounts.googleStart(undefined, { signal });
			return goToGoogle("sign_in", start, signal, () => this.leave(), go);
		});
	}

	/**
	 * Finish what this tab went to Google for, signing in or linking, and take Google's code
	 * out of the address bar. Anything this tab did not start is `auth.challenge_invalid`.
	 */
	returnFromGoogle(answers?: Answers): Promise<void> {
		const answer = this.busy ? null : takeAnswer();
		if (answer === null) return Promise.resolve();
		return this.run(async (signal) => {
			const accounts = this.#accounts;
			const trip = await tripOf(answer.state);
			if (trip === null) {
				const message = "This browser did not start that.";
				const body = { error: { code: "auth.challenge_invalid", message } };
				throw new UnderlayHttpError(0, message, body);
			}
			if (trip === "sign_in") {
				return this.#next(await accounts.googleFinish({ ...answer, answers }, { signal }));
			}
			// The page is new, and has no access token yet.
			if (accounts.session.getAccessToken() === null) await accounts.session.initialize();
			await accounts.googleAddFinish(answer, { signal });
			return { step: "linked" };
		});
	}

	/** Show a new secret. Again, it replaces the one shown. */
	setUpAuthenticator(): Promise<void> {
		const at = this.state;
		if (at.step !== "factor_setup") return Promise.resolve();
		const { setup_state_id } = at;
		return this.run(async (signal) => ({
			...at,
			authenticator: await this.#accounts.firstAuthenticatorStart({ setup_state_id }, { signal }),
		}));
	}

	/** Turn it on with its first code, and finish the sign-in. */
	finishAuthenticator(code: string): Promise<void> {
		const at = this.state;
		if (at.step !== "factor_setup" || !at.authenticator) return Promise.resolve();
		const ask = { setup_state_id: at.authenticator.setup_state_id, code };
		return this.run(async (signal) => {
			const on = await this.#accounts.firstAuthenticatorFinish(ask, { signal });
			return { step: "done", session: on.session!, recovery_codes: on.recovery_codes };
		});
	}

	/** Add a passkey as the second factor, and finish the sign-in. */
	addPasskey(name?: string): Promise<void> {
		const at = this.state;
		if (at.step !== "factor_setup") return Promise.resolve();
		const { setup_state_id } = at;
		return this.run(async (signal) => {
			const start = () => this.#accounts.firstPasskeyStart({ setup_state_id }, { signal });
			const made = await makePasskey(start, signal, name);
			return this.#done((await this.#accounts.firstPasskeyFinish(made, { signal })).session!);
		});
	}

	/** An emailed code that asks for a second factor keeps its note: its code can be typed again. */
	protected override entered(next: SignInStep<Fields>): void {
		if (next.step === "code") super.entered(next);
		else if (next.step === "done" || next.step === "linked") this.notes?.drop();
	}

	protected override noted(next: SignInStep<Fields>): CodeNoteFields | null {
		if (next.step !== "code") return null;
		const { by, attempt_id } = next;
		return { by, attempt_id, ...(next.by === "email" ? { email: next.email } : {}) };
	}

	protected override after(code: string): SignInStep<Fields> | undefined {
		// The emailed code ran out while the second factor was looked for.
		const over = this.state.step === "second_factor" && code === "auth.email_entry.invalid";
		return over ? { step: "start" } : super.after(code);
	}

	async #sendCode(
		ask: { email: string; resend?: string },
		signal: AbortSignal,
	): Promise<SignInStep<Fields>> {
		const { attempt_id } = await this.#accounts.emailEntryStart(ask, { signal });
		return { step: "code", by: "email", email: ask.email, attempt_id };
	}

	async #enter(ask: EmailEntryFinish<Answers>, signal: AbortSignal): Promise<SignInStep<Fields>> {
		try {
			return this.#done(await this.#accounts.emailEntryFinish(ask, { signal }));
		} catch (error) {
			if ((error as { code?: unknown }).code !== "auth.2fa_required" || signal.aborted) throw error;
			this.#entry = ask;
			return { step: "second_factor", choices: ["totp"] };
		}
	}

	#done(session: SignedIn<Fields>): SignInStep<Fields> {
		this.#entry = undefined;
		return { step: "done", session };
	}

	#next(reply: SignInReply<Fields>): SignInStep<Fields> {
		const { status, ...rest } = reply;
		switch (status) {
			case "signed_in":
				return this.#done(rest as unknown as SignedIn<Fields>);
			case "email_code":
				return { step: "code", by: "google", ...(rest as { attempt_id: string }) };
			default:
				return { step: status, ...rest } as SignInStep<Fields>;
		}
	}
}
