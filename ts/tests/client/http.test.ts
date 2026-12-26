import { describe, expect, it, vi } from "vitest";
import { createHttpClient } from "../../src/client/http";

it.each([
	["https://example.test", "/v1/consent?x=1", "/v1/consent?x=1"],
	["https://example.test/api", "/v1/consent?x=1", "/api/v1/consent?x=1"],
	["https://example.test/api/", "v1/consent?x=1", "/api/v1/consent?x=1"],
	["https://example.test/api", "https://example.test/api/v1/consent", "/api/v1/consent"],
])("resolves %s with path %s to %s", async (baseUrl, path, expected) => {
	const fetch = vi.fn(async () => new Response(null, { status: 204 }));
	const client = createHttpClient({ baseUrl, fetch });
	await client.get(path);
	expect(fetch).toHaveBeenCalledExactlyOnceWith(
		"https://example.test" + expected,
		expect.objectContaining({ method: "GET" }),
	);
});

it("rejects a request that traverses outside its mount", async () => {
	const fetch = vi.fn();
	const client = createHttpClient({ baseUrl: "https://example.test/v1/api/", fetch });
	await expect(client.get("/stuff/%2e%2e/../../other")).rejects.toThrow(/mount/);
	expect(fetch).not.toHaveBeenCalled();
});

describe("timeoutForMethod", () => {
	// A fetch that never settles on its own and rejects when its signal aborts.
	function hangingFetch(onSignal?: (signal: AbortSignal | null | undefined) => void) {
		return vi.fn(
			(_url: string, init?: RequestInit) =>
				new Promise<Response>((_resolve, reject) => {
					const signal = init?.signal;
					onSignal?.(signal);
					signal?.addEventListener(
						"abort",
						() => reject(signal.reason ?? new DOMException("Aborted", "AbortError")),
						{ once: true },
					);
				}),
		);
	}

	// A fetch that resolves after a delay unless its abort signal fires first.
	function delayedFetch(
		delayMs: number,
		onSignal?: (signal: AbortSignal | null | undefined) => void,
	) {
		return vi.fn(
			(_url: string, init?: RequestInit) =>
				new Promise<Response>((resolve, reject) => {
					const signal = init?.signal;
					onSignal?.(signal);
					const timer = setTimeout(
						() =>
							resolve(
								new Response(JSON.stringify({ ok: true }), {
									status: 200,
									headers: { "content-type": "application/json" },
								}),
							),
						delayMs,
					);
					signal?.addEventListener(
						"abort",
						() => {
							clearTimeout(timer);
							reject(signal.reason ?? new DOMException("Aborted", "AbortError"));
						},
						{ once: true },
					);
				}),
		);
	}

	const timeoutError = {
		status: 0,
		envelope: { error: { code: "timeout" } },
	};

	it("applies timeoutMs to GET and PUT by default", async () => {
		vi.useFakeTimers();
		try {
			const client = createHttpClient({
				baseUrl: "https://example.test",
				fetch: hangingFetch(),
				timeoutMs: 50,
			});

			const getRejection = expect(client.get("/thing")).rejects.toMatchObject(timeoutError);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(50);
			await getRejection;

			const putRejection = expect(client.put("/thing", {})).rejects.toMatchObject(timeoutError);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(50);
			await putRejection;
		} finally {
			vi.useRealTimers();
		}
	});

	it("uses the numeric per-method timeout and disables it for null methods", async () => {
		vi.useFakeTimers();
		try {
			const timeoutForMethod = (method: string) =>
				method === "GET" || method === "DELETE" ? 50 : null;
			const client = createHttpClient({
				baseUrl: "https://example.test",
				fetch: hangingFetch(),
				timeoutMs: 5000,
				timeoutForMethod,
			});

			const getRejection = expect(client.get("/thing")).rejects.toMatchObject(timeoutError);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(50);
			await getRejection;

			// timeoutMs is 50 here: if null fell back to timeoutMs, the PUT would
			// time out at 50 ms instead of settling at 100 ms.
			let putSignal: AbortSignal | null | undefined;
			const slowClient = createHttpClient({
				baseUrl: "https://example.test",
				fetch: delayedFetch(100, (signal) => {
					putSignal = signal;
				}),
				timeoutMs: 50,
				timeoutForMethod,
			});
			const pending = slowClient.put("/thing", {});
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(100);
			await expect(pending).resolves.toEqual({ ok: true });
			expect(putSignal?.aborted).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it("still honours a caller AbortSignal when the method timeout is disabled", async () => {
		vi.useFakeTimers();
		try {
			const caller = new AbortController();
			let fetchSignal: AbortSignal | null | undefined;
			const client = createHttpClient({
				baseUrl: "https://example.test",
				fetch: hangingFetch((signal) => {
					fetchSignal = signal;
				}),
				timeoutMs: 5000,
				timeoutForMethod: () => null,
			});
			const pending = client.requestWithMeta(
				{ method: "PUT", path: "/thing", body: {} },
				{ signal: caller.signal },
			);
			const rejection = expect(pending).rejects.toMatchObject({
				status: 0,
				envelope: { error: { code: "aborted" } },
			});
			await vi.advanceTimersByTimeAsync(0);
			caller.abort();
			await rejection;
			expect(fetchSignal?.aborted).toBe(true);
			expect(vi.getTimerCount()).toBe(0);
		} finally {
			vi.useRealTimers();
		}
	});

	it("falls back to timeoutMs when timeoutForMethod returns undefined", async () => {
		vi.useFakeTimers();
		try {
			const client = createHttpClient({
				baseUrl: "https://example.test",
				fetch: hangingFetch(),
				timeoutMs: 50,
				timeoutForMethod: () => undefined,
			});
			const rejection = expect(client.get("/thing")).rejects.toMatchObject(timeoutError);
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(50);
			await rejection;
		} finally {
			vi.useRealTimers();
		}
	});

	it.each([0, -1, Number.NaN, Number.POSITIVE_INFINITY])(
		"rejects an invalid timeoutForMethod result %s",
		async (value) => {
			const fetch = hangingFetch();
			const client = createHttpClient({
				baseUrl: "https://example.test",
				fetch,
				timeoutMs: 50,
				timeoutForMethod: () => value,
			});
			await expect(client.get("/thing")).rejects.toThrow(RangeError);
			expect(fetch).not.toHaveBeenCalled();
		},
	);

	it.each([0, -1, Number.NaN, Number.POSITIVE_INFINITY])(
		"rejects an invalid timeoutMs %s at creation",
		(value) => {
			expect(() =>
				createHttpClient({
					baseUrl: "https://example.test",
					fetch: hangingFetch(),
					timeoutMs: value,
				}),
			).toThrow(RangeError);
		},
	);
});
