/**
 * One sessionStorage note for each emailed-code flow. It holds only what `resume()`
 * needs: who it is for, what the code was sent for and when it was sent. Never a code,
 * password, proof, token or secret.
 */

export const SIGN_IN_NOTE = "underlay.sign-in.code";
export const PASSWORD_RESET_NOTE = "underlay.password-reset.code";
export const VERIFY_EMAIL_NOTE = "underlay.verify-email.code";
export const RAISE_NOTE = "underlay.raise.code";
/** `ActionProof` and `ChangeEmail`: one key, with the purpose and target inside. */
export const ACTION_PROOF_NOTE = "underlay.action-proof.code";

/** The longest a server lets an emailed code live: CodeSettings::code_life, 15 minutes. */
export const CODE_LIFE_MS = 15 * 60 * 1000;

export interface CodeNote {
	/** `SignIn` and `PasswordReset`: how the code was sent. */
	by?: "email" | "google";
	email?: string;
	attempt_id?: string;
	/** `ChangeEmail` at `code`. */
	challenge_id?: string;
	/** In-session flows: the session the code was asked for in. */
	session_id?: string;
	/** `ActionProof`: what it proves, and for which passkey. */
	purpose?: string;
	target?: string;
	sent_at: number;
}

export type CodeNoteFields = Omit<CodeNote, "sent_at" | "session_id">;

/** What a note under each key may hold. Anything else is dropped. */
const SHAPES: Record<string, { required: string[]; optional: string[] }> = {
	[SIGN_IN_NOTE]: { required: ["by", "attempt_id"], optional: ["email"] },
	[PASSWORD_RESET_NOTE]: { required: ["by", "attempt_id"], optional: ["email"] },
	[VERIFY_EMAIL_NOTE]: { required: ["session_id"], optional: [] },
	[RAISE_NOTE]: { required: ["session_id"], optional: [] },
	[ACTION_PROOF_NOTE]: {
		required: ["session_id", "purpose"],
		optional: ["target", "email", "challenge_id"],
	},
};
const TEXT = ["email", "attempt_id", "challenge_id", "session_id", "purpose", "target"];

/** Bumped on every write or removal, so a late reply can tell its note from a newer one. */
const revisions = new Map<string, number>();

function bump(key: string): void {
	revisions.set(key, (revisions.get(key) ?? 0) + 1);
}

function storage(): Storage | null {
	try {
		return typeof sessionStorage === "undefined" ? null : sessionStorage;
	} catch {
		return null;
	}
}

export function saveCodeNote(key: string, note: CodeNote): void {
	try {
		const store = storage();
		if (!store) return;
		store.setItem(key, JSON.stringify(note));
		bump(key);
	} catch {
		// Storage that throws only loses the resume.
	}
}

export function dropCodeNote(key: string): void {
	try {
		const store = storage();
		if (!store) return;
		store.removeItem(key);
		bump(key);
	} catch {
		// Storage that throws only loses the resume.
	}
}

/** Read a note, dropping one that is malformed, unknown or older than any code can live. */
export function readCodeNote(key: string, now = Date.now()): CodeNote | null {
	let text: string | null;
	try {
		text = storage()?.getItem(key) ?? null;
	} catch {
		return null;
	}
	if (text === null) return null;

	const drop = () => {
		dropCodeNote(key);
		return null;
	};
	const shape = SHAPES[key];
	if (shape === undefined) return drop();
	let found: unknown;
	try {
		found = JSON.parse(text);
	} catch {
		return drop();
	}
	if (typeof found !== "object" || found === null || Array.isArray(found)) return drop();

	const note = found as Record<string, unknown>;
	const allowed = [...shape.required, ...shape.optional, "sent_at"];
	if (
		Object.keys(note).some((name) => !allowed.includes(name)) ||
		shape.required.some((name) => note[name] === undefined) ||
		TEXT.some(
			(name) => note[name] !== undefined && (typeof note[name] !== "string" || note[name] === ""),
		) ||
		(note.by !== undefined && note.by !== "email" && note.by !== "google") ||
		typeof note.sent_at !== "number" ||
		!Number.isFinite(note.sent_at)
	) {
		return drop();
	}
	const age = now - note.sent_at;
	if (!Number.isFinite(age) || age < 0 || age >= CODE_LIFE_MS) return drop();
	return note as unknown as CodeNote;
}

/** The note a run started with, kept so a late reply removes only that one. */
export interface HeldNote {
	readonly raw: string;
	readonly revision: number;
}

/**
 * What a flow does with its note. A flow made for a session ties the note to that
 * session's ID, and a note that belongs to another session is dropped.
 */
export class CodeKeeper {
	readonly #key: string;
	readonly #session: (() => string | null) | undefined;
	readonly #mine: ((note: CodeNote) => boolean) | undefined;

	/**
	 * `session` gives the ID of the session now, or null before it is restored. `mine` says
	 * whether a note is this flow's, where flows share a key.
	 */
	constructor(key: string, session?: () => string | null, mine?: (note: CodeNote) => boolean) {
		this.#key = key;
		this.#session = session;
		this.#mine = mine;
	}

	/** Keep a note of a code sent now. Without a session ID a session flow keeps none. */
	save(fields: CodeNoteFields): void {
		const session_id = this.#session?.() ?? undefined;
		if (this.#session && session_id === undefined) return;
		saveCodeNote(this.#key, {
			...fields,
			...(session_id === undefined ? {} : { session_id }),
			sent_at: Date.now(),
		});
	}

	/** Remove the note, unless it is another flow's. */
	drop(): void {
		if (this.#mine) {
			const note = readCodeNote(this.#key);
			if (note && !this.#mine(note)) return;
		}
		dropCodeNote(this.#key);
	}

	/** The note this flow has now, or null if it has none of its own. */
	hold(): HeldNote | null {
		const raw = this.#stored();
		if (raw === null) return null;
		const note = readCodeNote(this.#key);
		if (note === null) return null;
		if (this.#session) {
			const id = this.#session();
			if (id !== null && note.session_id !== id) return null;
		}
		if (this.#mine && !this.#mine(note)) return null;
		return { raw, revision: revisions.get(this.#key) ?? 0 };
	}

	/** Remove the held note only if no other write replaced it, whatever the session is now. */
	dropHeld(held: HeldNote | null | undefined): void {
		if (held === null || held === undefined) return;
		if ((revisions.get(this.#key) ?? 0) !== held.revision) return;
		if (this.#stored() !== held.raw) return;
		dropCodeNote(this.#key);
	}

	#stored(): string | null {
		try {
			return storage()?.getItem(this.#key) ?? null;
		} catch {
			return null;
		}
	}

	/**
	 * The note to resume from. None while the session is not restored yet, and the note
	 * stays for a later call. One for another session is dropped; one for another action
	 * is left for the flow that owns it.
	 */
	recall(): CodeNote | null {
		const note = readCodeNote(this.#key);
		if (note === null) return null;
		if (this.#session) {
			const id = this.#session();
			if (id === null) return null;
			if (note.session_id !== id) {
				dropCodeNote(this.#key);
				return null;
			}
		}
		return !this.#mine || this.#mine(note) ? note : null;
	}
}
