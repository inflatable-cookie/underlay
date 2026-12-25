import type {
	AuthenticatorSetupReply,
	FirstProofReply,
	MethodsReply,
	Purpose,
	SessionReply,
	SignedIn,
} from "../../client/account-types";
import type { AccountsClient } from "../../client/accounts";
import { Flow, sent, type FlowOptions } from "./flow.svelte";
import {
	ACTION_PROOF_NOTE,
	CodeKeeper,
	PASSWORD_RESET_NOTE,
	RAISE_NOTE,
	VERIFY_EMAIL_NOTE,
	type CodeNote,
	type CodeNoteFields,
} from "./code-note";
import { goToGoogle, type GoTo } from "./google";
import { makePasskey, usePasskey } from "./passkey";

export type PasswordResetStep =
	| { step: "start" }
	| { step: "code"; email?: string; attempt_id: string }
	| { step: "password"; proof_id: string }
	/** Nobody is signed in. `first_proof` says what the reset removed from the account. */
	| { step: "done"; first_proof?: FirstProofReply };

/** Set a new password with an emailed code. */
export class PasswordReset extends Flow<PasswordResetStep> {
	readonly #accounts: AccountsClient;

	/** `attempt_id` is from the link in a message that support or an invitation sent. */
	constructor(accounts: AccountsClient, options?: FlowOptions & { attempt_id?: string }) {
		const attempt_id = options?.attempt_id;
		super(attempt_id ? { step: "code", attempt_id } : { step: "start" }, options);
		this.#accounts = accounts;
		this.notes = new CodeKeeper(PASSWORD_RESET_NOTE);
	}

	/**
	 * Put a fresh flow back at its `code` step when this tab saved a live emailed-code
	 * note. It sends no request; a stale or malformed note is dropped.
	 */
	resume(): void {
		// A flow made from a link already has its code.
		if (this.state.step !== "start") return;
		const note = this.recall();
		if (!note) return;
		if (note.by !== "email") {
			this.notes?.drop();
			return;
		}
		const { email, attempt_id } = note;
		this.restore(
			{ step: "code", ...(email !== undefined ? { email } : {}), attempt_id: attempt_id! },
			note.sent_at,
		);
	}

	sendCode(email: string): Promise<void> {
		return this.run((signal) => this.#send({ email }, signal), sent);
	}

	/** Not for a code from a link, whose address the page does not know. */
	resendCode(): Promise<void> {
		const at = this.state;
		if (at.step !== "code" || at.email === undefined) return Promise.resolve();
		const ask = { email: at.email, resend: at.attempt_id };
		return this.resending((signal) => this.#send(ask, signal));
	}

	finishCode(code: string): Promise<void> {
		const at = this.state;
		if (at.step !== "code") return Promise.resolve();
		const ask = { attempt_id: at.attempt_id, code };
		return this.run(async (signal) => {
			const { proof_id } = await this.#accounts.resetVerify(ask, { signal });
			return { step: "password", proof_id };
		});
	}

	/** One that breaks a rule can be changed and sent again. */
	setPassword(password: string): Promise<void> {
		const at = this.state;
		if (at.step !== "password") return Promise.resolve();
		const ask = { proof_id: at.proof_id, password };
		return this.run(async (signal) => ({
			step: "done",
			...(await this.#accounts.resetFinish(ask, { signal })),
		}));
	}

	async #send(
		ask: { email: string; resend?: string },
		signal: AbortSignal,
	): Promise<PasswordResetStep> {
		const { attempt_id } = await this.#accounts.resetStart(ask, { signal });
		return { step: "code", email: ask.email, attempt_id };
	}

	/**
	 * Verification consumes the code and the proof that lets a new password be set is only in
	 * memory, so a note stays only while the step is `code`.
	 */
	protected override noted(next: PasswordResetStep): CodeNoteFields | null {
		if (next.step !== "code") return null;
		const { email, attempt_id } = next;
		return { by: "email", attempt_id, ...(email !== undefined ? { email } : {}) };
	}
}

export type RaiseStep<Fields = object> =
	{ step: "start" } | { step: "code" } | { step: "done"; session: SignedIn<Fields> };

/** Prove a second factor in the session there is, to open what needs one. */
export class Raise<Fields = object> extends Flow<RaiseStep<Fields>> {
	readonly #accounts: AccountsClient<Fields, any>;

	constructor(accounts: AccountsClient<Fields, any>, options?: FlowOptions) {
		super({ step: "start" }, options);
		this.#accounts = accounts;
		this.notes = new CodeKeeper(RAISE_NOTE, () => accounts.session.getSessionId());
	}

	/**
	 * Put a fresh flow back at its `code` step when this tab saved a live emailed-code note
	 * for the session that is signed in. It sends no request. With no session yet restored it
	 * does nothing and keeps the note: call it again once the session is there.
	 */
	resume(): void {
		const note = this.recall();
		if (note) this.restore({ step: "code" }, note.sent_at);
	}

	protected override noted(next: RaiseStep<Fields>): CodeNoteFields | null {
		return next.step === "code" ? {} : null;
	}

	/** A code from the authenticator, or a recovery code. */
	authenticator(code: string): Promise<void> {
		return this.run(async () => this.#done(await this.#accounts.raiseByAuthenticator({ code })));
	}

	passkey(): Promise<void> {
		return this.run(async (signal) => {
			const start = () => this.#accounts.raiseByPasskeyStart(undefined, { signal });
			const answer = await usePasskey(start, signal);
			signal.throwIfAborted();
			return this.#done(await this.#accounts.raiseByPasskeyFinish(answer));
		});
	}

	/** Email a code, or another one. */
	sendCode(): Promise<void> {
		return this.resending(async (signal) => {
			await this.#accounts.raiseByEmailStart(undefined, { signal });
			return { step: "code" };
		});
	}

	finishCode(code: string): Promise<void> {
		if (this.state.step !== "code") return Promise.resolve();
		return this.run(async () => this.#done(await this.#accounts.raiseByEmailFinish({ code })));
	}

	#done(session: SignedIn<Fields>): RaiseStep<Fields> {
		return { step: "done", session };
	}
}

export type VerifyEmailStep = { step: "start" } | { step: "code" } | { step: "done" };

/** Prove the account's address in a session. */
export class VerifyEmail extends Flow<VerifyEmailStep> {
	readonly #accounts: AccountsClient<any, any>;

	constructor(accounts: AccountsClient<any, any>, options?: FlowOptions) {
		super({ step: "start" }, options);
		this.#accounts = accounts;
		this.notes = new CodeKeeper(VERIFY_EMAIL_NOTE, () => accounts.session.getSessionId());
	}

	/** As `Raise.resume`. */
	resume(): void {
		const note = this.recall();
		if (note) this.restore({ step: "code" }, note.sent_at);
	}

	protected override noted(next: VerifyEmailStep): CodeNoteFields | null {
		return next.step === "code" ? {} : null;
	}

	/** Email a code, or another one. */
	sendCode(): Promise<void> {
		return this.resending(async (signal) => {
			await this.#accounts.verifyEmailStart(undefined, { signal });
			return { step: "code" };
		});
	}

	finishCode(code: string): Promise<void> {
		if (this.state.step !== "code") return Promise.resolve();
		return this.run(async (signal) => {
			await this.#accounts.verifyEmailFinish({ code }, { signal });
			return { step: "done" };
		});
	}
}

export type ProofStep =
	/** Do it. If the sign-in is too old for that, the next step is `prove`. */
	| { step: "start" }
	/** Call one of the `prove` methods. */
	| { step: "prove" }
	/** A code was sent, for `proveByCode`. */
	| { step: "prove_code" }
	/** Do it now. It works once, within 5 minutes. */
	| { step: "proved"; proof_id: string };

/**
 * Prove one sensitive action. By itself it is for an action of the app's own, which sends
 * `proof_id` with its request. The shared actions below have it built in.
 */
export class ActionProof<Step extends { step: string } = never> extends Flow<ProofStep | Step> {
	protected readonly accounts: AccountsClient<any, any>;
	readonly #action: { purpose: Purpose; target?: string };

	constructor(
		accounts: AccountsClient<any, any>,
		purpose: Purpose,
		{ target, first = "prove", ...options }: ActionProofOptions = {},
	) {
		super({ step: first }, options);
		this.accounts = accounts;
		this.#action = { purpose, target };
		this.notes = new CodeKeeper(
			ACTION_PROOF_NOTE,
			() => accounts.session.getSessionId(),
			(note) => note.purpose === purpose && note.target === target,
		);
	}

	/**
	 * Put a fresh flow back at `prove_code` when this tab saved a live emailed-code note for
	 * this purpose and target in the session that is signed in. It sends no request, and does
	 * nothing for another action or passkey. With no session yet restored it does nothing and
	 * keeps the note: call it again once the session is there. `proved` is never resumed.
	 */
	resume(): void {
		const note = this.recall();
		if (note) this.revive(note);
	}

	/** Where a note for this action leads. */
	protected revive(note: CodeNote): void {
		this.restore({ step: "prove_code" } as ProofStep, note.sent_at);
	}

	protected override noted(next: ProofStep | Step): CodeNoteFields | null {
		if ((next as ProofStep).step !== "prove_code") return null;
		const { purpose, target } = this.#action;
		return { purpose, ...(target !== undefined ? { target } : {}) };
	}

	/** Email a code to the account's address, or another one. */
	sendProofCode(): Promise<void> {
		return this.resending(async (signal) => {
			await this.accounts.requestCode(this.#action, { signal });
			return { step: "prove_code" };
		});
	}

	proveByCode(code: string): Promise<void> {
		return this.#prove((signal) => this.accounts.proveByCode({ ...this.#action, code }, signal));
	}

	/** A code from the authenticator, or a recovery code. */
	proveByAuthenticator(code: string): Promise<void> {
		return this.#prove((signal) =>
			this.accounts.proveByAuthenticator({ ...this.#action, code }, signal),
		);
	}

	proveByPassword(password: string): Promise<void> {
		return this.#prove((signal) =>
			this.accounts.proveByPassword({ ...this.#action, password }, signal),
		);
	}

	proveByPasskey(): Promise<void> {
		return this.#prove(async (options) => {
			const start = () => this.accounts.proveByPasskeyStart(this.#action, options);
			const answer = await usePasskey(start, options.signal);
			return this.accounts.proveByPasskeyFinish({ ...this.#action, ...answer }, options);
		});
	}

	/** The proof, if there is one. */
	protected get proof(): { proof_id?: string } {
		const at = this.state as ProofStep;
		return at.step === "proved" ? { proof_id: at.proof_id } : {};
	}

	protected override after(code: string): ProofStep | Step | undefined {
		return code === "auth.recent_sign_in_required" ? { step: "prove" } : super.after(code);
	}

	#prove(by: (options: { signal: AbortSignal }) => Promise<{ proof_id: string }>): Promise<void> {
		return this.run(async (signal) => {
			const { proof_id } = await by({ signal });
			return { step: "proved", proof_id };
		});
	}
}

export interface ActionProofOptions extends FlowOptions {
	target?: string;
	/** `start` for an action that a fresh sign-in is enough for. */
	first?: "start" | "prove";
}

type Done<More = object> = { step: "done" } & More;

/** `session` is null if a passkey is no second factor for this account. */
export class AddPasskey extends ActionProof<Done<{ session: SignedIn | null }>> {
	constructor(accounts: AccountsClient<any, any>, options?: FlowOptions) {
		super(accounts, "passkey_add", { ...options, first: "start" });
	}

	add(name?: string): Promise<void> {
		return this.run(async (signal) => {
			const start = async () => {
				const creation = await this.accounts.passkeyAddStart(this.proof, { signal });
				// The proof is spent, whatever the browser says next.
				this.move({ step: "start" }, signal);
				return creation;
			};
			const made = await makePasskey(start, signal, name);
			signal.throwIfAborted();
			const { session } = await this.accounts.passkeyAddFinish(made);
			return { step: "done", session };
		});
	}
}

/** Show `recovery_codes` once. */
export class AddAuthenticator extends ActionProof<
	| { step: "authenticator"; authenticator: AuthenticatorSetupReply }
	| Done<{ recovery_codes: string[]; session: SignedIn | null }>
> {
	constructor(accounts: AccountsClient<any, any>, options?: FlowOptions) {
		super(accounts, "authenticator_add", { ...options, first: "start" });
	}

	start(): Promise<void> {
		return this.run(async (signal) => ({
			step: "authenticator",
			authenticator: await this.accounts.authenticatorStart(this.proof, { signal }),
		}));
	}

	finish(code: string): Promise<void> {
		const at = this.state;
		if (at.step !== "authenticator") return Promise.resolve();
		const ask = { setup_state_id: at.authenticator.setup_state_id, code };
		return this.run(async () => ({
			step: "done",
			...(await this.accounts.authenticatorFinish(ask)),
		}));
	}
}

/** Leaves the page. `SignIn.returnFromGoogle` finishes it, in the step `linked`. */
export class LinkGoogle extends ActionProof {
	constructor(accounts: AccountsClient<any, any>, options?: FlowOptions) {
		super(accounts, "google_add", { ...options, first: "start" });
	}

	start(go?: GoTo): Promise<void> {
		return this.run((signal) => {
			const start = this.accounts.googleAddStart(this.proof, { signal });
			return goToGoogle("link", start, signal, () => this.leave(), go);
		});
	}
}

/** Remove a passkey, whose ID it takes, the authenticator or the Google link. */
export class RemoveMethod extends ActionProof<Done> {
	readonly #remove: (proof_id: string, signal: AbortSignal) => Promise<void>;

	constructor(
		accounts: AccountsClient<any, any>,
		method: { passkey_id: string } | "authenticator" | "google",
		options?: FlowOptions,
	) {
		if (typeof method === "object") {
			const id = method.passkey_id;
			super(accounts, "passkey_remove", { ...options, target: id });
			this.#remove = (proof_id, signal) => accounts.passkeyRemove({ id, proof_id }, { signal });
		} else {
			super(accounts, `${method}_remove`, options);
			this.#remove = (proof_id, signal) => accounts[`${method}Remove`]({ proof_id }, { signal });
		}
	}

	remove(): Promise<void> {
		const { proof_id } = this.proof;
		if (proof_id === undefined) return Promise.resolve();
		return this.run(async (signal) => {
			await this.#remove(proof_id, signal);
			return { step: "done" };
		});
	}
}

/** Give the account its first password. */
export class SetPassword extends ActionProof<Done> {
	constructor(accounts: AccountsClient<any, any>, options?: FlowOptions) {
		super(accounts, "password_set", { ...options, first: "start" });
	}

	set(password: string): Promise<void> {
		return this.run(async (signal) => {
			await this.accounts.passwordSet({ password, ...this.proof }, { signal });
			return { step: "done" };
		});
	}
}

/** When it is `done` nobody is signed in: the person signs in with the new password. */
export class ChangePassword extends ActionProof<Done> {
	constructor(accounts: AccountsClient<any, any>, options?: FlowOptions) {
		super(accounts, "password_change", { ...options, first: "start" });
	}

	/** `current_password` is not needed once the action is proved another way. */
	change(password: string, current_password?: string): Promise<void> {
		return this.run(async (signal) => {
			// The server takes one or the other.
			const { proof_id } = this.proof;
			const by = proof_id === undefined ? { current_password } : { proof_id };
			await this.accounts.passwordChange({ password, ...by }, { signal });
			return { step: "done" };
		});
	}
}

type ChangeEmailStep = { step: "code"; email: string; challenge_id: string } | Done;

/** The code in the step `code` went to the new address. */
export class ChangeEmail extends ActionProof<ChangeEmailStep> {
	constructor(accounts: AccountsClient<any, any>, options?: FlowOptions) {
		super(accounts, "email_change", options);
	}

	/** At `code` the note holds the new address and `challenge_id`; before it, the proof step's. */
	protected override revive(note: CodeNote): void {
		const { email, challenge_id } = note;
		if (email === undefined && challenge_id === undefined) {
			super.revive(note);
		} else if (email === undefined || challenge_id === undefined) {
			this.notes?.drop();
		} else {
			// The code went out when `change` finished, and nothing waits after it.
			this.restore({ step: "code", email, challenge_id }, note.sent_at, false);
		}
	}

	protected override noted(next: ProofStep | ChangeEmailStep): CodeNoteFields | null {
		if (next.step !== "code") return super.noted(next);
		return { purpose: "email_change", email: next.email, challenge_id: next.challenge_id };
	}

	/** `etag` is from the methods list the person was looking at. */
	change(email: string, etag: string): Promise<void> {
		const { proof_id } = this.proof;
		if (proof_id === undefined) return Promise.resolve();
		return this.run(async (signal) => {
			const ask = { email, proof_id, etag };
			const { challenge_id } = await this.accounts.emailChangeStart(ask, { signal });
			return { step: "code", email, challenge_id };
		});
	}

	finish(code: string): Promise<void> {
		const at = this.state;
		if (at.step !== "code") return Promise.resolve();
		const { challenge_id } = at;
		return this.run(async (signal) => {
			await this.accounts.emailChangeFinish({ challenge_id, code }, { signal });
			return { step: "done" };
		});
	}
}

/** The person's address and sign-in methods. Load them again after a change. */
export class Methods extends Flow<
	{ step: "start" } | ({ step: "loaded"; etag: string } & MethodsReply)
> {
	readonly #accounts: AccountsClient<any, any>;

	constructor(accounts: AccountsClient<any, any>) {
		super({ step: "start" });
		this.#accounts = accounts;
	}

	load(): Promise<void> {
		return this.run((signal) => this.#load(signal));
	}

	/** An empty name takes it away. */
	renamePasskey(id: string, name: string): Promise<void> {
		return this.run(async (signal) => {
			await this.#accounts.passkeyRename({ id, name }, { signal });
			return this.#load(signal);
		});
	}

	async #load(signal: AbortSignal) {
		return { step: "loaded" as const, ...(await this.#accounts.methods(undefined, { signal })) };
	}
}

/** The person's live sessions. */
export class Sessions extends Flow<
	{ step: "start" } | { step: "loaded"; sessions: SessionReply[] }
> {
	readonly #accounts: AccountsClient<any, any>;

	constructor(accounts: AccountsClient<any, any>) {
		super({ step: "start" });
		this.#accounts = accounts;
	}

	load(): Promise<void> {
		return this.run((signal) => this.#load(signal));
	}

	/** To end this one, use `signOut` of the client. */
	end(id: string): Promise<void> {
		return this.run(async (signal) => {
			await this.#accounts.endSession({ id }, { signal });
			return this.#load(signal);
		});
	}

	endOthers(): Promise<void> {
		return this.run(async (signal) => {
			await this.#accounts.signOutEverywhere({ keep_this: true }, { signal });
			return this.#load(signal);
		});
	}

	async #load(signal: AbortSignal) {
		return {
			step: "loaded" as const,
			sessions: await this.#accounts.sessions(undefined, { signal }),
		};
	}
}
