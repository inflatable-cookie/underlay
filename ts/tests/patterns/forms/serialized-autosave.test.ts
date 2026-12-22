import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
	createSerializedAutosave,
	type SerializedAutosaveOptions,
} from "../../../src/patterns/forms/serialized-autosave";

const DELAY = 20;

/** Stand-ins for an app's own error rules. */
function refusal(status: number, code = "refused") {
	return Object.assign(new Error(`${status} ${code}`), { status, code });
}
const lost = () => new TypeError("Failed to fetch");
const invalid = refusal(422, "invalid");
const conflict = refusal(409, "conflict");

const isRefusal = (error: unknown) => {
	const status = (error as { status?: number }).status ?? 0;
	return status >= 400 && status < 500 && status !== 408;
};
const provesNotCommitted = (error: unknown) => (error as { code?: string }).code === "invalid";
const rules: SerializedAutosaveOptions = {
	skipInitialSnapshot: false,
	provesNotCommitted,
	isUncertainFailure: (error, isRetry) =>
		isRetry ? !provesNotCommitted(error) : !isRefusal(error),
	haltsOn: (error) => (error as { code?: string }).code === "conflict",
};

function deferred() {
	let resolve!: () => void;
	let reject!: (error: unknown) => void;
	const promise = new Promise<void>((res, rej) => {
		resolve = res;
		reject = rej;
	});
	return { promise, resolve, reject };
}

/**
 * Autosave whose nth save follows the nth outcome: an error rejects, a promise
 * is awaited, and anything past the end of the list succeeds.
 */
function scripted<T = string>(outcomes: unknown[], options: SerializedAutosaveOptions = rules) {
	const attempts: T[] = [];
	const onError = vi.fn();
	let active = 0;
	const autosave = createSerializedAutosave<T>(
		async (value) => {
			expect(active, "saves must not overlap").toBe(0);
			active += 1;
			try {
				const outcome = outcomes[attempts.push(value) - 1];
				if (outcome instanceof Error) throw outcome;
				await outcome;
			} finally {
				active -= 1;
			}
		},
		DELAY,
		{ onError, ...options },
	);
	return { attempts, autosave, onError };
}

const run = (ms: number) => vi.advanceTimersByTimeAsync(ms);

beforeEach(() => {
	vi.useFakeTimers();
});

afterEach(() => {
	vi.useRealTimers();
});

describe("delay and order", () => {
	it("ignores the mount snapshot by default and saves only the latest value", async () => {
		const { attempts, autosave } = scripted<number>([], {});
		autosave.queue(1);
		expect(autosave.hasPending()).toBe(false);
		autosave.queue(2);
		await run(DELAY - 1);
		autosave.queue(3);
		await run(DELAY - 1);
		expect(attempts).toEqual([]);
		await run(1);
		expect(attempts).toEqual([3]);
		expect(autosave.hasPending()).toBe(false);
	});

	it("flushes at once, without waiting for the delay", async () => {
		const { attempts, autosave } = scripted([]);
		autosave.queue("a");
		await autosave.flush();
		expect(attempts).toEqual(["a"]);
		expect(vi.getTimerCount()).toBe(0);
	});

	it("saves an edit made during a save after it, one at a time", async () => {
		const first = deferred();
		const { attempts, autosave } = scripted([first.promise]);
		autosave.queue("a");
		await run(DELAY);
		autosave.queue("b");
		autosave.queue("c");
		await run(DELAY * 5);
		expect(attempts).toEqual(["a"]);
		first.resolve();
		await run(0);
		expect(attempts).toEqual(["a", "c"]);
		expect(autosave.hasPending()).toBe(false);
	});

	it("covers the save in flight and the newer value when flushed during a save", async () => {
		const first = deferred();
		const { attempts, autosave } = scripted([first.promise]);
		autosave.queue("a");
		await run(DELAY);
		autosave.queue("b");
		let flushed = false;
		const flush = autosave.flush().then(() => {
			flushed = true;
		});
		await run(DELAY);
		expect(flushed).toBe(false);
		first.resolve();
		await flush;
		expect(attempts).toEqual(["a", "b"]);
	});

	it("tries again for a flush that was waiting on a save that failed", async () => {
		const first = deferred();
		const { attempts, autosave } = scripted([first.promise]);
		autosave.queue("a");
		await run(DELAY);
		const flush = autosave.flush();
		first.reject(lost());
		await flush;
		expect(attempts).toEqual(["a", "a"]);
		expect(autosave.hasPending()).toBe(false);
	});

	it.each([null, undefined, 0, ""])("treats %j as a real value", async (value) => {
		const { attempts, autosave } = scripted<unknown>([lost(), conflict]);
		autosave.queue(value);
		expect(autosave.hasPending()).toBe(true);
		await run(DELAY);
		expect(autosave.hasPending()).toBe(true);
		await run(DELAY * 2);
		expect(attempts).toEqual([value, value]);
		expect(autosave.held()).toEqual({ value });
		await autosave.resume(value);
		expect(attempts).toEqual([value, value, value]);
		expect(autosave.hasPending()).toBe(false);
	});
});

describe("retries", () => {
	it("keeps a failed value and saves it once the connection is back", async () => {
		const { attempts, autosave, onError } = scripted([lost(), lost()]);
		autosave.queue("a");
		await run(DELAY);
		expect(autosave.hasPending()).toBe(true);
		await run(DELAY * 2 + DELAY * 4);
		expect(attempts).toEqual(["a", "a", "a"]);
		expect(onError).toHaveBeenCalledTimes(2);
		expect(autosave.hasPending()).toBe(false);
		expect(vi.getTimerCount()).toBe(0);
	});

	it("grows the delay to a cap, and a new edit resets it", async () => {
		const { attempts, autosave } = scripted<number>(Array(9).fill(new Error("busy")), {
			skipInitialSnapshot: false,
			maxRetryMs: 80,
		});
		autosave.queue(7);
		let sent = 0;
		for (const wait of [20, 40, 80, 80]) {
			await run(wait - 1);
			expect(attempts).toHaveLength(sent);
			await run(1);
			expect(attempts).toHaveLength(++sent);
		}
		autosave.queue(9);
		await run(DELAY);
		expect(attempts).toEqual([7, 7, 7, 7, 9]);
		await run(39);
		expect(attempts).toHaveLength(5);
		await run(1);
		expect(attempts).toHaveLength(6);
		autosave.stop();
	});

	it("resets the delay after a success", async () => {
		const { attempts, autosave } = scripted([lost(), lost(), undefined, lost()]);
		autosave.queue("a");
		await run(DELAY * 7);
		expect(attempts).toHaveLength(3);
		autosave.queue("b");
		await run(DELAY);
		expect(attempts).toHaveLength(4);
		await run(DELAY * 2);
		expect(attempts).toEqual(["a", "a", "a", "b", "b"]);
	});

	it("backs off once after a slow save fails, however many edits came meanwhile", async () => {
		const slow = deferred();
		const { attempts, autosave } = scripted([slow.promise]);
		autosave.queue("a");
		await run(DELAY);
		for (const edit of ["b", "c", "d"]) {
			autosave.queue(edit);
			await run(DELAY * 2);
		}
		slow.reject(lost());
		await run(DELAY * 2 - 1);
		expect(attempts).toEqual(["a"]);
		await run(1);
		expect(attempts).toEqual(["a", "a", "d"]);
	});

	it("still backs off when there is no delay", async () => {
		const attempts: string[] = [];
		const autosave = createSerializedAutosave<string>(
			async (value) => {
				attempts.push(value);
				throw lost();
			},
			0,
			rules,
		);
		autosave.queue("a");
		await run(100);
		expect(attempts.length).toBeLessThan(8);
		autosave.stop();
	});

	it("still retries when onError throws", async () => {
		const { attempts, autosave } = scripted([lost()], {
			...rules,
			onError: () => {
				throw new Error("toast failed");
			},
		});
		autosave.queue("a");
		await run(DELAY * 3);
		expect(attempts).toEqual(["a", "a"]);
	});

	it.each(["haltsOn", "provesNotCommitted", "isUncertainFailure"] as const)(
		"keeps the value when the %s rule throws",
		async (rule) => {
			const { attempts, autosave } = scripted([lost()], {
				...rules,
				[rule]: () => {
					throw new Error("bad rule");
				},
			});
			autosave.queue("a");
			await run(DELAY);
			expect(autosave.hasPending()).toBe(true);
			await run(DELAY * 2);
			expect(attempts).toEqual(["a", "a"]);
			expect(autosave.hasPending()).toBe(false);
		},
	);
});

describe("unknown outcomes", () => {
	it("resends a save whose response was lost, with its key, before a newer value", async () => {
		const committed = new Map<string, string>();
		const requests: string[] = [];
		let loseResponse = true;
		const autosave = createSerializedAutosave<{ key: string; answer: string }>(
			async ({ key, answer }) => {
				requests.push(key);
				if (!committed.has(key)) committed.set(key, answer);
				if (loseResponse) {
					loseResponse = false;
					throw lost();
				}
			},
			DELAY,
			rules,
		);
		autosave.queue({ key: "k1", answer: "one" });
		await run(DELAY);
		autosave.queue({ key: "k2", answer: "two" });
		await run(DELAY);
		expect(requests).toEqual(["k1", "k1", "k2"]);
		expect([...committed]).toEqual([
			["k1", "one"],
			["k2", "two"],
		]);
		expect(autosave.hasPending()).toBe(false);
	});

	it("keeps an unsettled value first until it settles", async () => {
		const { attempts, autosave } = scripted([lost(), lost()]);
		autosave.queue("save");
		await expect(autosave.flush()).rejects.toThrow("Failed to fetch");
		autosave.queue("clear");
		await expect(autosave.flush()).rejects.toThrow("Failed to fetch");
		expect(attempts).toEqual(["save", "save"]);
		await autosave.flush();
		expect(attempts).toEqual(["save", "save", "save", "clear"]);
	});

	it("keeps it first when its retry is refused for another reason", async () => {
		const { attempts, autosave } = scripted([lost(), refusal(401)]);
		autosave.queue("save");
		await run(DELAY);
		autosave.queue("clear");
		await run(DELAY * 2 - 1);
		expect(attempts).toEqual(["save", "save"]);
		await run(DELAY * 2);
		expect(attempts).toEqual(["save", "save", "save", "clear"]);
	});

	it("moves on when its retry proves it was never committed", async () => {
		const { attempts, autosave } = scripted([lost(), invalid]);
		autosave.queue("incomplete");
		await run(DELAY);
		autosave.queue("complete");
		await run(DELAY);
		expect(attempts).toEqual(["incomplete", "incomplete", "complete"]);
		expect(autosave.hasPending()).toBe(false);
	});

	it("lets a newer value replace one that was definitively refused", async () => {
		const { attempts, autosave } = scripted([refusal(400)]);
		autosave.queue("a");
		await run(DELAY);
		autosave.queue("b");
		await run(DELAY);
		expect(attempts).toEqual(["a", "b"]);
	});

	it("lets a newer value replace any failed one when no rule is given", async () => {
		const { attempts, autosave } = scripted([lost()], { skipInitialSnapshot: false });
		autosave.queue("a");
		await run(DELAY);
		autosave.queue("b");
		await run(DELAY);
		expect(attempts).toEqual(["a", "b"]);
	});
});

describe("invalid values", () => {
	it("never resends one, and flush keeps failing until it is replaced", async () => {
		const { attempts, autosave, onError } = scripted([invalid]);
		autosave.queue("incomplete");
		await run(300_000);
		expect(attempts).toEqual(["incomplete"]);
		expect(vi.getTimerCount()).toBe(0);
		expect(autosave.hasPending()).toBe(true);

		await expect(autosave.flush()).rejects.toBe(invalid);
		await expect(autosave.flush()).rejects.toBe(invalid);
		expect(attempts).toEqual(["incomplete"]);
		expect(onError).toHaveBeenCalledTimes(3);

		autosave.queue("complete");
		await run(DELAY);
		expect(attempts).toEqual(["incomplete", "complete"]);
		expect(autosave.hasPending()).toBe(false);
		await autosave.flush();
	});

	it("goes straight to a correction made while it was in flight", async () => {
		const held = deferred();
		const { attempts, autosave } = scripted([held.promise]);
		autosave.queue("incomplete");
		const flushed = autosave.flush();
		await run(0);
		autosave.queue("complete");
		held.reject(invalid);
		await flushed;
		expect(attempts).toEqual(["incomplete", "complete"]);
	});

	it("treats no refusal as proof when the rule is not supplied", async () => {
		const { attempts, autosave } = scripted([invalid], {
			...rules,
			provesNotCommitted: undefined,
		});
		autosave.queue("a");
		await run(DELAY * 3);
		expect(attempts).toEqual(["a", "a"]);
	});
});

describe("conflicts", () => {
	it("stops saving and holds the newest edit until resumed with a value", async () => {
		const { attempts, autosave, onError } = scripted([conflict]);
		autosave.queue("a");
		await run(DELAY);
		expect(autosave.halted()).toBe(conflict);
		expect(autosave.held()).toEqual({ value: "a" });

		autosave.queue("b");
		await run(300_000);
		expect(attempts).toEqual(["a"]);
		expect(onError).toHaveBeenCalledTimes(1);
		await expect(autosave.flush()).rejects.toBe(conflict);
		expect(attempts).toEqual(["a"]);
		expect(autosave.held()).toEqual({ value: "b" });
		expect(autosave.hasPending()).toBe(true);

		await autosave.resume("merged");
		expect(attempts).toEqual(["a", "merged"]);
		expect(autosave.halted()).toBeNull();
		expect(autosave.held()).toBeNull();
		expect(autosave.hasPending()).toBe(false);
	});

	it("drops the local work and saves later edits as usual", async () => {
		const { attempts, autosave } = scripted([conflict]);
		autosave.queue("a");
		await run(DELAY);
		autosave.drop();
		expect(autosave.halted()).toBeNull();
		expect(autosave.hasPending()).toBe(false);
		await autosave.flush();
		autosave.queue("b");
		await run(DELAY);
		expect(attempts).toEqual(["a", "b"]);
	});

	it("does not drop queued work when saving is not halted", async () => {
		const { attempts, autosave } = scripted([]);
		autosave.queue("a");
		autosave.drop();
		await run(DELAY);
		expect(attempts).toEqual(["a"]);
	});

	it("holds the newer edit when a retry conflicts", async () => {
		const { attempts, autosave } = scripted([lost(), conflict]);
		autosave.queue("a");
		await run(DELAY);
		autosave.queue("b");
		await run(300_000);
		expect(attempts).toEqual(["a", "a"]);
		expect(autosave.held()).toEqual({ value: "b" });
	});

	it("reports a conflict once when an edit was waiting on its timer", async () => {
		const first = deferred();
		const { autosave, onError } = scripted([first.promise]);
		autosave.queue("a");
		await run(DELAY);
		autosave.queue("b");
		first.reject(conflict);
		await run(300_000);
		expect(onError).toHaveBeenCalledTimes(1);
		expect(autosave.held()).toEqual({ value: "b" });
	});

	it("halts again when the resumed value also conflicts", async () => {
		const { autosave } = scripted([conflict, conflict]);
		autosave.queue("a");
		await run(DELAY);
		await expect(autosave.resume("b")).rejects.toBe(conflict);
		expect(autosave.held()).toEqual({ value: "b" });
	});
});

describe("stop", () => {
	it("ends timers and ignores later edits, but a final flush still saves", async () => {
		const { attempts, autosave } = scripted([]);
		autosave.queue("a");
		autosave.stop();
		autosave.queue("b");
		await run(300_000);
		expect(attempts).toEqual([]);
		expect(autosave.hasPending()).toBe(true);
		await autosave.flush();
		expect(attempts).toEqual(["a"]);
	});

	it("does not retry a final flush that fails, but keeps the value", async () => {
		const { attempts, autosave } = scripted([lost(), lost()]);
		autosave.queue("a");
		await run(DELAY);
		autosave.stop();
		await expect(autosave.flush()).rejects.toThrow("Failed to fetch");
		await run(300_000);
		expect(attempts).toEqual(["a", "a"]);
		await autosave.flush();
		expect(attempts).toEqual(["a", "a", "a"]);
	});

	it("lets a save in flight finish, along with an edit already queued behind it", async () => {
		const first = deferred();
		const { attempts, autosave } = scripted([first.promise]);
		autosave.queue("a");
		await run(DELAY);
		autosave.queue("b");
		autosave.stop();
		first.resolve();
		await run(0);
		expect(attempts).toEqual(["a", "b"]);
		expect(autosave.hasPending()).toBe(false);
	});

	it("does not retry a save that fails after stopping during it", async () => {
		const first = deferred();
		const { attempts, autosave } = scripted([first.promise]);
		autosave.queue("a");
		await run(DELAY);
		autosave.queue("b");
		await run(DELAY);
		autosave.stop();
		first.reject(lost());
		await run(300_000);
		expect(attempts).toEqual(["a"]);
		await autosave.flush();
		expect(attempts).toEqual(["a", "a", "b"]);
	});

	it("still sends the value a conflict is resumed with", async () => {
		const { attempts, autosave } = scripted([conflict, lost()]);
		autosave.queue("a");
		await run(DELAY);
		autosave.stop();
		await expect(autosave.resume("mine")).rejects.toThrow("Failed to fetch");
		await run(300_000);
		expect(attempts).toEqual(["a", "mine"]);
		expect(autosave.hasPending()).toBe(true);
	});
});
