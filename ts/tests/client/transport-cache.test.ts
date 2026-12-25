import { describe, expect, it, vi } from "vitest";
import { createResponseCache } from "../../src/client/cache";
import { UnderlayHttpError } from "../../src/client/errors";
import { createSessionCoordinator } from "../../src/client/session";
import { createApiTransport } from "../../src/client/transport";

const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { "content-type": "application/json", ...headers },
	});
const notModified = (headers: Record<string, string> = {}) =>
	new Response(null, { status: 304, headers });
const get = { method: "GET", path: "/items", auth: "required" } as const;

describe("API transport response cache", () => {
	it("does not cache by default, even when a cache instance is supplied", async () => {
		const fetch = vi.fn(async () => json(200, { n: fetch.mock.calls.length }));
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 1000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});

		expect(await transport.execute(get)).toEqual({ n: 1 });
		expect(await transport.execute(get)).toEqual({ n: 2 });
		expect(await transport.execute(get, undefined, { cache: true })).toEqual({ n: 3 });
		expect(await transport.execute(get, undefined, { cache: true })).toEqual({ n: 3 });
		expect(await transport.execute(get, undefined, { cache: false })).toEqual({ n: 4 });
		expect(fetch).toHaveBeenCalledTimes(4);
	});

	it("caches operations opted in by descriptor and TTL expires", async () => {
		let clock = 0;
		const fetch = vi.fn(async () => json(200, { n: fetch.mock.calls.length }));
		const cache = createResponseCache({ now: () => clock });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});
		const cachedGet = { ...get, cache: { ttlMs: 100, tags: ["items"] } };

		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(fetch).toHaveBeenCalledTimes(1);

		clock = 100;
		expect(await transport.execute(cachedGet)).toEqual({ n: 2 });
		expect(fetch).toHaveBeenCalledTimes(2);
	});

	it("revalidates with If-None-Match and reuses the body on 304", async () => {
		let clock = 0;
		let calls = 0;
		const fetch = vi.fn(async () => {
			calls += 1;
			if (calls === 1) return json(200, { v: 1 }, { etag: '"v1"' });
			if (calls === 2) return notModified({ etag: '"v1"' });
			return json(200, { v: 2 }, { etag: '"v2"' });
		});
		const cache = createResponseCache({ now: () => clock, defaultTtlMs: 100 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});
		const cachedGet = { ...get, cache: true };

		expect(await transport.execute(cachedGet)).toEqual({ v: 1 });
		expect(await transport.execute(cachedGet)).toEqual({ v: 1 });
		expect(fetch).toHaveBeenCalledTimes(1);

		clock = 150;
		expect(await transport.execute(cachedGet)).toEqual({ v: 1 });
		expect(fetch).toHaveBeenCalledTimes(2);
		expect(new Headers(fetch.mock.calls[1][1]?.headers).get("if-none-match")).toBe('"v1"');

		clock = 300;
		expect(await transport.execute(cachedGet)).toEqual({ v: 2 });
		expect(fetch).toHaveBeenCalledTimes(3);
		expect(new Headers(fetch.mock.calls[2][1]?.headers).get("if-none-match")).toBe('"v1"');
	});

	it("coalesces concurrent GETs into one request", async () => {
		const pending = Promise.withResolvers<Response>();
		const fetch = vi.fn(() => pending.promise);
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 1000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});
		const cachedGet = { ...get, cache: true };

		const first = transport.execute(cachedGet);
		const second = transport.execute(cachedGet);
		expect(fetch).toHaveBeenCalledTimes(1);

		pending.resolve(json(200, { ok: true }));
		expect(await Promise.all([first, second])).toEqual([{ ok: true }, { ok: true }]);
		expect(fetch).toHaveBeenCalledTimes(1);
	});

	it("never stores or serves responses with Cache-Control: no-store", async () => {
		const fetch = vi.fn(async () =>
			json(200, { n: fetch.mock.calls.length }, { "cache-control": "private, no-store" }),
		);
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 1000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});
		const cachedGet = { ...get, cache: true };

		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(await transport.execute(cachedGet)).toEqual({ n: 2 });
		expect(fetch).toHaveBeenCalledTimes(2);
	});

	it("honors a request Cache-Control: no-store by bypassing the cache", async () => {
		const fetch = vi.fn(async () => json(200, { n: fetch.mock.calls.length }));
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 1000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});
		const cachedGet = { ...get, cache: true };

		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(
			await transport.execute(cachedGet, undefined, {
				headers: { "Cache-Control": "no-store" },
			}),
		).toEqual({ n: 2 });
		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(fetch).toHaveBeenCalledTimes(2);
	});

	it("invalidates tags after a successful mutation, not a failed one", async () => {
		let gets = 0;
		const fetch = vi.fn(async (_url: string, init?: RequestInit) => {
			if (init?.method === "GET") {
				gets += 1;
				return json(200, { version: gets });
			}
			if (init?.method === "DELETE") {
				return json(500, { error: { code: "boom", message: "failed" } });
			}
			return json(201, { ok: true });
		});
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 10000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});
		const list = { ...get, cache: { tags: ["items"] } };
		const create = {
			method: "POST",
			path: "/items",
			auth: "required",
			invalidatesTags: ["items"],
		} as const;
		const remove = {
			method: "DELETE",
			path: "/items/1",
			auth: "required",
			invalidatesTags: ["items"],
		} as const;

		expect(await transport.execute(list)).toEqual({ version: 1 });
		expect(await transport.execute(list)).toEqual({ version: 1 });
		expect(gets).toBe(1);

		await expect(transport.execute(remove)).rejects.toBeInstanceOf(UnderlayHttpError);
		expect(await transport.execute(list)).toEqual({ version: 1 });
		expect(gets).toBe(1);

		expect(await transport.execute(create, { name: "new" })).toEqual({
			ok: true,
		});
		expect(await transport.execute(list)).toEqual({ version: 2 });
		expect(gets).toBe(2);

		expect(await transport.execute(list)).toEqual({ version: 2 });
		expect(
			await transport.execute(
				create,
				{ name: "tagged" },
				{
					invalidatesTags: ["items"],
				},
			),
		).toEqual({ ok: true });
		expect(await transport.execute(list)).toEqual({ version: 3 });
		expect(gets).toBe(3);
	});

	it("scopes cached keys to the session and clears on logout or replacement", async () => {
		const session = createSessionCoordinator();
		session.setSession({ accessToken: "a", sessionId: "s1" });
		let calls = 0;
		const fetch = vi.fn(async () => json(200, { n: (calls += 1) }));
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 10000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			cache,
			session,
		});
		const cachedGet = { ...get, path: "/me", cache: true };

		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });

		session.setSession({ accessToken: "b", sessionId: "s2" });
		expect(await transport.execute(cachedGet)).toEqual({ n: 2 });
		expect(await transport.execute(cachedGet)).toEqual({ n: 2 });

		await session.logout();
		expect(await transport.execute(cachedGet)).toEqual({ n: 3 });
	});

	it("bypasses the authenticated cache for explicit null or empty bearer overrides", async () => {
		const session = createSessionCoordinator();
		session.setSession({ accessToken: "secret-tok", sessionId: "s1" });
		let calls = 0;
		const fetch = vi.fn(async () => json(200, { n: (calls += 1) }));
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 10000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			cache,
			session,
		});
		const cachedGet = { ...get, path: "/me", auth: "optional", cache: true } as const;

		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(await transport.execute(cachedGet, undefined, { accessToken: null })).toEqual({ n: 2 });
		expect(await transport.execute(cachedGet, undefined, { accessToken: "" })).toEqual({ n: 3 });
		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(fetch).toHaveBeenCalledTimes(3);
		expect(new Headers(fetch.mock.calls[0][1]?.headers).get("authorization")).toBe(
			"Bearer secret-tok",
		);
		expect(new Headers(fetch.mock.calls[1][1]?.headers).has("authorization")).toBe(false);
		expect(new Headers(fetch.mock.calls[2][1]?.headers).has("authorization")).toBe(false);
	});

	it("partitions cache entries by resolved credentials mode", async () => {
		const session = createSessionCoordinator();
		session.setSession({ accessToken: "tok" });
		let calls = 0;
		const fetch = vi.fn(async () => json(200, { n: (calls += 1) }));
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 10000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			cache,
			session,
		});
		const cachedGet = { ...get, path: "/me", cache: true };

		expect(await transport.execute(cachedGet, undefined, { credentials: "omit" })).toEqual({
			n: 1,
		});
		expect(await transport.execute(cachedGet, undefined, { credentials: "include" })).toEqual({
			n: 2,
		});
		expect(await transport.execute(cachedGet, undefined, { credentials: "omit" })).toEqual({
			n: 1,
		});
		expect(await transport.execute(cachedGet, undefined, { credentials: "include" })).toEqual({
			n: 2,
		});
		expect(fetch).toHaveBeenCalledTimes(2);
		expect(fetch.mock.calls[0][1].credentials).toBe("omit");
		expect(fetch.mock.calls[1][1].credentials).toBe("include");
		for (const [, init] of fetch.mock.calls) {
			expect(new Headers(init.headers).get("authorization")).toBe("Bearer tok");
		}
	});

	it("keeps cancellation isolated by bypassing shared cache flights", async () => {
		const pending: Array<{
			resolve: (response: Response) => void;
			reject: (error: unknown) => void;
		}> = [];
		const fetch = vi.fn(
			(_url: string, init?: RequestInit) =>
				new Promise<Response>((resolve, reject) => {
					const signal = init?.signal;
					if (signal?.aborted) {
						reject(signal.reason ?? new Error("aborted"));
						return;
					}
					signal?.addEventListener("abort", () => reject(signal.reason ?? new Error("aborted")), {
						once: true,
					});
					pending.push({ resolve, reject });
				}),
		);
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 10000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});
		const cachedGet = { ...get, cache: true };
		const abort = new AbortController();

		const first = transport.execute(cachedGet, undefined, {
			signal: abort.signal,
		});
		const second = transport.execute(cachedGet);
		await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));

		abort.abort();
		await expect(first).rejects.toBeInstanceOf(UnderlayHttpError);
		pending[1]?.resolve(json(200, { ok: true }));
		expect(await second).toEqual({ ok: true });
	});

	it("bypasses the cache for explicit per-call bearer tokens", async () => {
		let calls = 0;
		const fetch = vi.fn(async () => json(200, { n: (calls += 1) }));
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 10000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			cache,
		});
		const cachedGet = { ...get, cache: true };

		expect(
			await transport.execute(cachedGet, undefined, {
				accessToken: "one",
			}),
		).toEqual({ n: 1 });
		expect(
			await transport.execute(cachedGet, undefined, {
				accessToken: "two",
			}),
		).toEqual({ n: 2 });
		expect(fetch).toHaveBeenCalledTimes(2);
	});
	it("keeps cookie-isolated authenticated calls scoped by session generation", async () => {
		const session = createSessionCoordinator();
		session.setSession({ accessToken: "a", sessionId: "s1" });
		let calls = 0;
		const fetch = vi.fn(async () => json(200, { n: (calls += 1) }));
		const cache = createResponseCache({ now: () => 0, defaultTtlMs: 10000 });
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			cache,
			session,
			credentials: "omit",
		});
		const cachedGet = { ...get, path: "/me", cache: true };

		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(await transport.execute(cachedGet)).toEqual({ n: 1 });
		expect(fetch).toHaveBeenCalledTimes(1);

		session.setSession({ accessToken: "b", sessionId: "s2" });
		expect(await transport.execute(cachedGet)).toEqual({ n: 2 });
		expect(await transport.execute(cachedGet)).toEqual({ n: 2 });
		expect(fetch).toHaveBeenCalledTimes(2);
		expect(fetch.mock.calls[0][1].credentials).toBe("omit");
		expect(fetch.mock.calls[1][1].credentials).toBe("omit");
		expect(new Headers(fetch.mock.calls[0][1].headers).get("authorization")).toBe("Bearer a");
		expect(new Headers(fetch.mock.calls[1][1].headers).get("authorization")).toBe("Bearer b");
	});
});
