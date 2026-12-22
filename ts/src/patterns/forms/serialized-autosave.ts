const DEFAULT_DELAY_MS = 400;
const DEFAULT_MAX_RETRY_MS = 30_000;

/** A value wrapped so that `null` and `undefined` stay usable as real values. */
interface Slot<T> {
	value: T;
}

export interface SerializedAutosaveOptions {
	/** Called once for each `flush` that fails, including background ones. */
	onError?: (error: unknown) => void;
	/** The longest wait between retries. Defaults to 30 seconds. */
	maxRetryMs?: number;
	/**
	 * By default the first queued value is taken as the mount snapshot and
	 * ignored. Pass `false` when every queued value is a real edit.
	 */
	skipInitialSnapshot?: boolean;
	/**
	 * True when a failed save may still have committed, for example because its
	 * response was lost. The same value is then sent again, and must settle,
	 * before anything newer. Without this rule a newer value replaces a failed one.
	 *
	 * `isRetry` is true when an earlier attempt at this value is still unsettled.
	 * A refusal of a retry says nothing about that earlier attempt, unless the
	 * refusal itself proves nothing was committed.
	 */
	isUncertainFailure?: (error: unknown, isRetry: boolean) => boolean;
	/**
	 * True when a refusal proves this value was never committed, even by an
	 * earlier attempt, and would only be refused again. The value is never
	 * resent. Without this rule no refusal counts as proof.
	 */
	provesNotCommitted?: (error: unknown) => boolean;
	/** True for a conflict: all saving stops until `resume` or `drop`. */
	haltsOn?: (error: unknown) => boolean;
}

export interface SerializedAutosave<T> {
	/** Saves `value` after the delay, replacing one still waiting. Ignored after `stop`. */
	queue: (value: T) => void;
	/** Saves everything outstanding now. Rejects if any of it could not be saved. */
	flush: () => Promise<void>;
	/** Ends timers and retries for good. A later `flush` still makes one attempt. */
	stop: () => void;
	/** True while any local work is unsaved, being saved, refused or held. */
	hasPending: () => boolean;
	/** The failure that halted saving, or null while saving runs. */
	halted: () => unknown;
	/** The newest local value held by a halt, or null while saving runs. */
	held: () => { value: T } | null;
	/** Clears a halt and sends `value` now. After `stop` this is a single attempt. */
	resume: (value: T) => Promise<void>;
	/** Clears a halt and discards the held value. Does nothing when not halted. */
	drop: () => void;
}

/**
 * Debounced, serial autosave that never sends two saves at once and never
 * discards a value without the caller's say.
 *
 * Retries send the same value, so a value should carry its own request key.
 * `save` must settle: one that hangs blocks everything behind it.
 *
 * Behaviour is owned by contract 100, "Serialized autosave".
 */
export function createSerializedAutosave<T>(
	save: (value: T) => Promise<void>,
	delayMs = DEFAULT_DELAY_MS,
	options: SerializedAutosaveOptions = {},
): SerializedAutosave<T> {
	const maxRetryMs = options.maxRetryMs ?? DEFAULT_MAX_RETRY_MS;
	/** The newest value waiting to be sent. */
	let latest: Slot<T> | null = null;
	/** A sent value whose outcome is unknown. It goes before `latest`. */
	let unsettled: Slot<T> | null = null;
	/** The refusal of a value that must not be resent. */
	let invalid: { error: unknown } | null = null;
	let halt: { error: unknown; held: Slot<T> } | null = null;
	let timer: ReturnType<typeof setTimeout> | null = null;
	let chain: Promise<void> = Promise.resolve();
	let primed = options.skipInitialSnapshot === false;
	let saving = false;
	let closed = false;
	let failures = 0;

	function clearTimer() {
		if (timer !== null) {
			clearTimeout(timer);
			timer = null;
		}
	}

	function retryDelay(): number {
		// At least 1ms, so that a zero delay still backs off.
		return Math.min(Math.max(delayMs, 1) * 2 ** failures, maxRetryMs);
	}

	function schedule(waitMs: number) {
		// Clear first: a timer left from an earlier edit must not outlive a halt.
		clearTimer();
		if (closed || halt || (!latest && !unsettled)) return;
		timer = setTimeout(() => {
			timer = null;
			// The running save picks up newer work when it succeeds and schedules a
			// retry when it fails. Another flush behind it would skip that backoff.
			if (saving) return;
			void flush().catch(() => undefined);
		}, waitMs);
	}

	/** Files a failed value. Returns true when a newer value should go straight out. */
	function settleFailure(sent: Slot<T>, error: unknown, isRetry: boolean): boolean {
		// Keep the value before asking the caller's rules, so one that throws cannot lose it.
		unsettled = sent;
		if (options.haltsOn?.(error)) {
			halt = { error, held: latest ?? sent };
			latest = null;
			unsettled = null;
			return false;
		}
		if (options.provesNotCommitted?.(error)) {
			unsettled = null;
			if (latest) return true;
			invalid = { error };
			return false;
		}
		if (!options.isUncertainFailure?.(error, isRetry)) {
			unsettled = null;
			latest ??= sent;
		}
		return false;
	}

	async function run() {
		if (halt) throw halt.error;
		for (let next = unsettled ?? latest; next; next = unsettled ?? latest) {
			const isRetry = unsettled !== null;
			if (isRetry) unsettled = null;
			else latest = null;
			invalid = null;
			saving = true;
			try {
				await save(next.value);
				failures = 0;
			} catch (error) {
				if (!settleFailure(next, error, isRetry)) throw error;
			} finally {
				saving = false;
			}
		}
		if (invalid) throw invalid.error;
	}

	async function flush() {
		clearTimer();
		const pending = chain.then(run);
		chain = pending.catch(() => undefined);
		try {
			await pending;
		} catch (error) {
			failures += 1;
			// Schedule first, so an `onError` that throws cannot cancel the retry.
			schedule(retryDelay());
			options.onError?.(error);
			throw error;
		}
	}

	function queue(value: T) {
		if (closed) return;
		if (!primed) {
			primed = true;
			return;
		}
		if (halt) {
			halt.held = { value };
			return;
		}
		latest = { value };
		failures = 0;
		schedule(delayMs);
	}

	function stop() {
		closed = true;
		clearTimer();
	}

	function resume(value: T): Promise<void> {
		halt = null;
		failures = 0;
		latest = { value };
		return flush();
	}

	function drop() {
		if (!halt) return;
		halt = null;
		failures = 0;
	}

	return {
		queue,
		flush,
		stop,
		hasPending: () => saving || Boolean(latest ?? unsettled ?? invalid ?? halt),
		halted: () => halt?.error ?? null,
		held: () => (halt ? { value: halt.held.value } : null),
		resume,
		drop,
	};
}
