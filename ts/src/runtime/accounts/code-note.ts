/**
 * One sessionStorage note for each emailed-code flow. It holds only what `resume()`
 * needs: the method, the address if known, the attempt ID and when the code was sent.
 */

export const SIGN_IN_NOTE = "underlay.sign-in.code";
export const PASSWORD_RESET_NOTE = "underlay.password-reset.code";

/** The longest a server lets an emailed code live: CodeSettings::code_life, 15 minutes. */
export const CODE_LIFE_MS = 15 * 60 * 1000;

export type CodeNoteBy = "email" | "google";

export interface CodeNote {
	by: CodeNoteBy;
	email?: string;
	attempt_id: string;
	sent_at: number;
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
		storage()?.setItem(key, JSON.stringify(note));
	} catch {
		// Storage that throws only loses the resume.
	}
}

export function dropCodeNote(key: string): void {
	try {
		storage()?.removeItem(key);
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
	let found: unknown;
	try {
		found = JSON.parse(text);
	} catch {
		return drop();
	}
	if (typeof found !== "object" || found === null || Array.isArray(found)) return drop();

	const note = found as Record<string, unknown>;
	const keys = Object.keys(note);
	if (
		keys.some((name) => !["by", "email", "attempt_id", "sent_at"].includes(name)) ||
		(note.by !== "email" && note.by !== "google") ||
		typeof note.attempt_id !== "string" ||
		note.attempt_id === "" ||
		typeof note.sent_at !== "number" ||
		!Number.isFinite(note.sent_at) ||
		(note.email !== undefined && (typeof note.email !== "string" || note.email === ""))
	) {
		return drop();
	}
	const age = now - note.sent_at;
	if (!Number.isFinite(age) || age < 0 || age >= CODE_LIFE_MS) return drop();
	return {
		by: note.by,
		...(typeof note.email === "string" ? { email: note.email } : {}),
		attempt_id: note.attempt_id,
		sent_at: note.sent_at,
	};
}
