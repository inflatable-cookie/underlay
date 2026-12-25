import { onDestroy } from "svelte";
import { UnderlayHttpError } from "../../client/errors";
import type { PasskeyError } from "../../utils/webauthn";
import type { CodeKeeper, CodeNote, CodeNoteFields, HeldNote } from "./code-note";

/** Why a step did not go through. Words for it are the page's. */
export interface Refusal {
	/**
	 * The shared code, such as `auth.2fa_invalid`, or the app's own. `passkey.` and a
	 * `PasskeyErrorCode` if the browser gave no passkey, `passkey.cancelled` above all.
	 */
	code: string;
	/** The server's plain words, for a page that has none for this code. */
	message: string;
	/** 0 if the server was not reached. */
	status: number;
	/** Seconds to wait, for a limit. */
	retryAfter: number | null;
}

export function toRefusal(error: unknown): Refusal {
	// The passkey hooks wrap what the server said.
	const cause = (error as Partial<PasskeyError> | null)?.cause;
	const said = cause instanceof UnderlayHttpError ? cause : error;
	const found = said as { code?: string; message?: string; status?: number } | null;
	const fromServer = said instanceof UnderlayHttpError;
	const code = found?.code ?? "unknown";
	return {
		code: !fromServer && cause !== undefined ? `passkey.${code}` : code,
		message: found?.message ?? "",
		status: found?.status ?? 0,
		retryAfter: (fromServer && said.retryAfter) || null,
	};
}

export interface FlowOptions {
	/** Seconds before a code can be sent again. Defaults to 30. */
	resendAfter?: number;
}

/**
 * What every flow is: a step, whether it is busy, the last refusal and a resend timer.
 *
 * A flow changes its step in one way, by [run]. While that is busy another call does
 * nothing, so a double press sends one request. `leave` drops the attempt: its request is
 * aborted, and what still arrives changes nothing.
 *
 * Created in a component's script its request and in-memory state are dropped with the
 * component, but a saved emailed-code note stays for `resume()`. Call `leave` to abandon
 * the attempt and clear its note. Created anywhere else, call `leave` yourself.
 */
export class Flow<Step extends { step: string }> {
	readonly #first: Step;
	readonly #resendAfter: number;
	#state = $state.raw() as Step;
	#busy = $state(false);
	#refusal = $state.raw<Refusal | null>(null);
	#resendIn = $state(0);
	#attempt = new AbortController();
	#timer: ReturnType<typeof setInterval> | undefined;
	/** A flow that emails a code sets this in its constructor, to keep a note for `resume()`. */
	protected notes: CodeKeeper | undefined;

	constructor(first: Step, { resendAfter = 30 }: FlowOptions = {}) {
		this.#first = first;
		this.#state = first;
		this.#resendAfter = resendAfter;
		try {
			// Dropping the component does not abandon a saved code attempt.
			onDestroy(() => this.#discard());
		} catch {
			// Not in a component.
		}
	}

	/** Its `step`, and what the page needs for that step. */
	get state(): Step {
		return this.#state;
	}

	get busy(): boolean {
		return this.#busy;
	}

	get refusal(): Refusal | null {
		return this.#refusal;
	}

	/** Seconds until a code can be sent again. */
	get resendIn(): number {
		return this.#resendIn;
	}

	/** Go back to the first step and forget the rest. */
	leave(): void {
		this.notes?.drop();
		this.#discard();
	}

	/**
	 * Called after a run moved the flow to `next`, before its resend wait starts. It keeps a
	 * note while `next` waits for an emailed code, and removes the one its run started with
	 * at a step that removes it.
	 */
	protected entered(next: Step, held?: HeldNote | null): void {
		const fields = this.noted(next);
		if (fields) this.notes?.save(fields);
		else if (this.discards(next)) {
			if (held === undefined) this.notes?.drop();
			else this.notes?.dropHeld(held);
		}
	}

	/** What a note holds while `next` waits for an emailed code. Null at any other step. */
	protected noted(_next: Step): CodeNoteFields | null {
		return null;
	}

	/** Whether reaching `next` removes the note rather than keeping or replacing it. */
	protected discards(next: Step): boolean {
		return this.noted(next) === null;
	}

	/**
	 * Called when the attempt is dropped, by `leave` or because its component is gone. A flow
	 * that holds what a person typed clears it here.
	 */
	protected discarded(): void {}

	/**
	 * The saved note to resume from: only for a fresh flow, and only one that is its own and
	 * for this session. A flow's `resume()` gives it back its step with `restore`.
	 */
	protected recall(): CodeNote | null {
		if (this.#busy || this.#state.step !== this.#first.step) return null;
		return this.notes?.recall() ?? null;
	}

	/**
	 * Put a fresh flow on `next` from a saved note, waiting out the rest of `resendAfter`
	 * unless the flow never waits after the code.
	 */
	protected restore(next: Step, sentAt: number, waits = true): void {
		this.#state = next;
		this.#busy = false;
		this.#refusal = null;
		const left = (this.#resendAfter * 1000 - (Date.now() - sentAt)) / 1000;
		this.#wait(waits ? Math.max(0, left) : 0);
	}

	/**
	 * Do one thing and go to the step it gives. `sends` says whether that step waits for a
	 * code that was just sent.
	 */
	protected async run(
		work: (signal: AbortSignal) => Promise<Step>,
		sends?: (next: Step) => boolean,
		codeRequested = true,
	): Promise<void> {
		if (this.#busy) return;
		const { signal } = this.#attempt;
		const from = this.#state;
		const held = this.notes?.hold() ?? null;
		this.#busy = true;
		this.#refusal = null;
		try {
			const next = await work(signal);
			if (signal.aborted) {
				if (this.discards(next)) this.notes?.dropHeld(held);
				return;
			}
			this.#state = next;
			this.entered(next, held);
			if (sends?.(next)) this.#wait(this.#resendAfter);
		} catch (error) {
			if (signal.aborted) {
				const refusal = toRefusal(error);
				if (this.after(refusal.code, from) !== undefined) this.notes?.dropHeld(held);
				return;
			}
			const refusal = toRefusal(error);
			const ended = this.after(refusal.code);
			// A refusal that moves the flow on has used the attempt up.
			if (ended !== undefined) this.notes?.dropHeld(held);
			this.#state = ended ?? this.#state;
			this.#refusal = refusal;
			if (sends && codeRequested && refusal.retryAfter) this.#wait(refusal.retryAfter);
		}
		this.#busy = false;
	}

	/** [run], for a code asked for again. It does nothing while `resendIn` is not 0. */
	protected async resending(work: (signal: AbortSignal) => Promise<Step>): Promise<void> {
		if (this.#resendIn === 0) await this.run(work, () => true);
	}

	/** The step a refusal leads to, if not the one it came from. */
	protected after(code: string, _from?: Step): Step | undefined {
		const over = ["auth.challenge_invalid", "auth.sensitive_action.proof_invalid"];
		return over.includes(code) ? this.#first : undefined;
	}

	/** Change the step in the middle of a run, because something was used up. */
	protected move(to: Step, signal: AbortSignal): void {
		if (!signal.aborted) this.#state = to;
	}

	#discard(): void {
		this.#attempt.abort();
		this.#attempt = new AbortController();
		this.#state = this.#first;
		this.#busy = false;
		this.#refusal = null;
		this.#wait(0);
		this.discarded();
	}

	#wait(seconds: number): void {
		clearInterval(this.#timer);
		const until = Date.now() + seconds * 1000;
		const tick = () => {
			this.#resendIn = Math.max(0, Math.ceil((until - Date.now()) / 1000));
			if (this.#resendIn === 0) clearInterval(this.#timer);
		};
		if (seconds > 0) this.#timer = setInterval(tick, 1000);
		tick();
	}
}

/** A code was sent, whatever the step is. */
export const sent = () => true;
