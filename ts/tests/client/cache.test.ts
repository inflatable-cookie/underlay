import { describe, expect, it, vi } from "vitest";
import { createResponseCache, type CacheResponse } from "../../src/client/cache";
import { UnderlayHttpError } from "../../src/client/errors";
import { createSessionCoordinator } from "../../src/client/session";

const response = <T>(
	body: T,
	headers: Record<string, string> = {},
	status = 200,
): CacheResponse<T> => ({ status, headers, body });

describe("client/cache", () => {
	it("is disabled per policy and caches within the TTL", async () => {
		let clock = 0;
		const loader = vi.fn(async () => response(`value-${loader.mock.calls.length}`));
		const cache = createResponseCache({ now: () => clock });

		expect(await cache.run("key", loader, { enabled: false })).toBe("value-1");
		expect(await cache.run("key", loader, { enabled: false })).toBe("value-2");
		expect(loader).toHaveBeenCalledTimes(2);

		expect(await cache.run("key", loader, { ttlMs: 100 })).toBe("value-3");
		expect(await cache.run("key", loader, { ttlMs: 100 })).toBe("value-3");
		expect(loader).toHaveBeenCalledTimes(3);

		clock = 100;
		expect(await cache.run("key", loader, { ttlMs: 100 })).toBe("value-4");
		expect(loader).toHaveBeenCalledTimes(4);
	});

	it("serves stale while revalidating in the background", async () => {
		let clock = 0;
		const pending = Promise.withResolvers<CacheResponse<string>>();
		const loader = vi
			.fn()
			.mockResolvedValueOnce(response("one", { etag: '"v1"' }))
			.mockImplementationOnce(() => pending.promise);
		const cache = createResponseCache({ now: () => clock });

		expect(
			await cache.run("key", loader, {
				ttlMs: 100,
				staleWhileRevalidateMs: 500,
			}),
		).toBe("one");

		clock = 150;
		expect(
			await cache.run("key", loader, {
				ttlMs: 100,
				staleWhileRevalidateMs: 500,
			}),
		).toBe("one");
		expect(loader).toHaveBeenCalledTimes(2);
		expect(loader.mock.calls[1][0]).toEqual({ ifNoneMatch: '"v1"' });

		pending.resolve(response("two", { etag: '"v2"' }));
		await vi.waitFor(async () => {
			expect(
				await cache.run("key", loader, {
					ttlMs: 100,
					staleWhileRevalidateMs: 500,
				}),
			).toBe("two");
		});
		expect(loader).toHaveBeenCalledTimes(2);
	});

	it("revalidates a stored ETag and reuses the body on 304", async () => {
		let clock = 0;
		let calls = 0;
		const loader = vi.fn(async () => {
			calls += 1;
			if (calls === 1) return response({ v: 1 }, { etag: '"v1"' });
			return response(null as never, { etag: '"v1"' }, 304);
		});
		const cache = createResponseCache({ now: () => clock });

		expect(await cache.run("key", loader, { ttlMs: 50 })).toEqual({ v: 1 });
		expect(await cache.run("key", loader, { ttlMs: 50 })).toEqual({ v: 1 });
		expect(loader).toHaveBeenCalledTimes(1);

		clock = 100;
		expect(await cache.run("key", loader, { ttlMs: 50 })).toEqual({ v: 1 });
		expect(loader).toHaveBeenCalledTimes(2);
		expect(loader.mock.calls[1][0]).toEqual({ ifNoneMatch: '"v1"' });
	});

	it("never stores or serves a no-store response", async () => {
		const loader = vi
			.fn()
			.mockResolvedValueOnce(response("first", { "Cache-Control": "private, no-store" }))
			.mockResolvedValueOnce(response("second"));
		const cache = createResponseCache({ defaultTtlMs: 1000 });

		expect(await cache.run("key", loader)).toBe("first");
		expect(await cache.run("key", loader)).toBe("second");
		expect(await cache.run("key", loader)).toBe("second");
		expect(loader).toHaveBeenCalledTimes(2);
	});

	it("drops a cached entry when revalidation returns no-store", async () => {
		let clock = 0;
		const loader = vi
			.fn()
			.mockResolvedValueOnce(response("old", { etag: '"v1"' }))
			.mockResolvedValueOnce(response("new", { "cache-control": "no-store" }))
			.mockResolvedValueOnce(response("newest"));
		const cache = createResponseCache({ now: () => clock, defaultTtlMs: 50 });

		expect(await cache.run("key", loader)).toBe("old");
		clock = 100;
		expect(await cache.run("key", loader)).toBe("new");
		expect(await cache.run("key", loader)).toBe("newest");
		expect(loader).toHaveBeenCalledTimes(3);
	});

	it("deletes and retries when a 304 revalidation carries no-store", async () => {
		let clock = 0;
		const loader = vi
			.fn()
			.mockResolvedValueOnce(response("old", { etag: '"v1"' }))
			.mockResolvedValueOnce(
				response(
					null as never,
					{
						etag: '"v1"',
						"cache-control": "no-store",
					},
					304,
				),
			)
			.mockResolvedValueOnce(response("new", { etag: '"v2"' }));
		const cache = createResponseCache({ now: () => clock, defaultTtlMs: 50 });

		expect(await cache.run("key", loader)).toBe("old");
		clock = 100;
		expect(await cache.run("key", loader)).toBe("new");
		expect(loader).toHaveBeenCalledTimes(3);
		expect(loader.mock.calls[1][0]).toEqual({ ifNoneMatch: '"v1"' });
		expect(loader.mock.calls[2][0]).toEqual({});
		expect(await cache.run("key", loader)).toBe("new");
		expect(loader).toHaveBeenCalledTimes(3);
	});

	it("coalesces concurrent loads with SingleFlight", async () => {
		const pending = Promise.withResolvers<CacheResponse<string>>();
		const loader = vi.fn(() => pending.promise);
		const cache = createResponseCache({ defaultTtlMs: 1000 });

		const first = cache.run("key", loader);
		const second = cache.run("key", loader);
		expect(loader).toHaveBeenCalledTimes(1);

		pending.resolve(response("shared"));
		expect(await Promise.all([first, second])).toEqual(["shared", "shared"]);
		expect(loader).toHaveBeenCalledTimes(1);
	});

	it("does not store a flight that was invalidated while loading", async () => {
		const pending = Promise.withResolvers<CacheResponse<string>>();
		const loader = vi
			.fn()
			.mockImplementationOnce(() => pending.promise)
			.mockResolvedValueOnce(response("fresh"));
		const cache = createResponseCache({ defaultTtlMs: 1000 });

		const first = cache.run("key", loader, { tags: ["items"] });
		cache.invalidateTags("items");
		pending.resolve(response("stale"));
		expect(await first).toBe("stale");

		expect(await cache.run("key", loader, { tags: ["items"] })).toBe("fresh");
		expect(loader).toHaveBeenCalledTimes(2);
	});

	it("invalidates by key, prefix, tag and clear", async () => {
		let calls = 0;
		const loader = vi.fn(async () => response((calls += 1)));
		const cache = createResponseCache({ defaultTtlMs: 1000 });
		const fill = async () => {
			await cache.run("/items", loader, { tags: ["items"] });
			await cache.run("/items/1", loader, { tags: ["items", "detail"] });
			await cache.run("/other", loader, { tags: ["other"] });
		};

		await fill();
		expect(calls).toBe(3);

		cache.invalidateKey("/items");
		expect(await cache.run("/items", loader, { tags: ["items"] })).toBe(4);
		expect(await cache.run("/items/1", loader, { tags: ["items", "detail"] })).toBe(2);
		expect(await cache.run("/other", loader, { tags: ["other"] })).toBe(3);

		cache.invalidatePrefix("/items");
		expect(await cache.run("/items", loader, { tags: ["items"] })).toBe(5);
		expect(await cache.run("/items/1", loader, { tags: ["items", "detail"] })).toBe(6);
		expect(await cache.run("/other", loader, { tags: ["other"] })).toBe(3);

		cache.invalidateTags("detail");
		expect(await cache.run("/items", loader, { tags: ["items"] })).toBe(5);
		expect(await cache.run("/items/1", loader, { tags: ["items", "detail"] })).toBe(7);

		cache.clear();
		expect(await cache.run("/other", loader, { tags: ["other"] })).toBe(8);
		expect(await cache.run("/items", loader, { tags: ["items"] })).toBe(9);
	});

	it("scopes keys by custom owner generation and clears on change", async () => {
		let owner = "owner-a";
		let calls = 0;
		const loader = vi.fn(async () => response((calls += 1)));
		const cache = createResponseCache({
			scope: () => owner,
			defaultTtlMs: 1000,
		});

		expect(await cache.run("key", loader)).toBe(1);
		expect(await cache.run("key", loader)).toBe(1);
		owner = "owner-b";
		expect(await cache.run("key", loader)).toBe(2);
		expect(await cache.run("key", loader)).toBe(2);
	});

	it("keeps cached entries across a same-session token refresh", async () => {
		const session = createSessionCoordinator({
			refresh: async () => ({ accessToken: "next", sessionId: "same" }),
		});
		session.setSession({ accessToken: "first", sessionId: "same" });
		let calls = 0;
		const loader = vi.fn(async () => response((calls += 1)));
		const cache = createResponseCache({ session, defaultTtlMs: 1000 });

		expect(await cache.run("key", loader)).toBe(1);
		await session.refresh();
		expect(session.getAccessToken()).toBe("next");
		expect(await cache.run("key", loader)).toBe(1);
		expect(loader).toHaveBeenCalledTimes(1);
	});

	it("clears on session logout, replacement, and revocation", async () => {
		const session = createSessionCoordinator({
			refresh: async () => ({ accessToken: "replacement", sessionId: "s2" }),
		});
		session.setSession({ accessToken: "a", sessionId: "s1" });
		let calls = 0;
		const loader = vi.fn(async () => response((calls += 1)));
		const cache = createResponseCache({
			session,
			defaultTtlMs: 1000,
		});

		expect(await cache.run("key", loader)).toBe(1);
		expect(await cache.run("key", loader)).toBe(1);

		await session.refresh();
		expect(await cache.run("key", loader)).toBe(2);
		expect(await cache.run("key", loader)).toBe(2);

		await session.logout();
		expect(await cache.run("key", loader)).toBe(3);
		expect(await cache.run("key", loader)).toBe(3);

		session.setSession({ accessToken: "b", sessionId: "s2" });
		expect(await cache.run("key", loader)).toBe(4);
		expect(await cache.run("key", loader)).toBe(4);

		const revoking = createSessionCoordinator({
			refresh: async () => {
				throw new UnderlayHttpError(401, "No.", {
					error: { code: "auth.session_revoked", message: "No." },
				});
			},
		});
		revoking.setSession({ accessToken: "c", sessionId: "s3" });
		cache.bindSession(revoking);
		expect(await cache.run("key", loader)).toBe(5);
		await revoking.refresh();
		expect(await cache.run("key", loader)).toBe(6);
		expect(await cache.run("key", loader)).toBe(6);
	});
});
