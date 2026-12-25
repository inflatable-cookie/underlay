import { describe, expect, it, vi } from "vitest";
import { createApiTransport } from "../../src/client/transport";
import { UnderlayHttpError } from "../../src/client/errors";
import { createSessionCoordinator } from "../../src/client/session";

const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { "content-type": "application/json", ...headers },
	});
const mutation = { method: "POST", path: "/thing", auth: "required" } as const;
const get = { method: "GET", path: "/thing", auth: "required" } as const;

describe("API transport", () => {
	it("caches CSRF, retries one invalid token and clears on 401", async () => {
		const csrf = vi
			.fn()
			.mockResolvedValueOnce("one")
			.mockResolvedValueOnce("two")
			.mockResolvedValueOnce("three");
		const fetch = vi
			.fn()
			.mockResolvedValueOnce(
				json(403, { error: { code: "auth.csrf.invalid", message: "invalid" } }),
			)
			.mockResolvedValueOnce(json(200, {}))
			.mockResolvedValueOnce(json(401, { error: { code: "auth", message: "no" } }))
			.mockResolvedValueOnce(json(200, {}));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			session: false,
		});
		await transport.execute(mutation);
		await expect(transport.execute(mutation)).rejects.toBeInstanceOf(UnderlayHttpError);
		await transport.execute(mutation);
		expect(csrf).toHaveBeenCalledTimes(3);
		expect(new Headers(fetch.mock.calls[1][1].headers).get("x-csrf-token")).toBe("two");
	});
	it("skips CSRF on GET", async () => {
		const csrf = vi.fn().mockResolvedValue("token");
		const fetch = vi.fn().mockImplementation(async () => json(200, {}));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			session: false,
		});
		await transport.execute(get);
		expect(csrf).not.toHaveBeenCalled();
		const headers = new Headers(fetch.mock.calls[0][1].headers);
		expect(headers.has("x-csrf-token")).toBe(false);
	});
	it("keeps bearer auth, renewal, and CSRF when credentials are omitted", async () => {
		const session = createSessionCoordinator({
			refresh: async () => ({ accessToken: "renewed" }),
		});
		session.setSession({ accessToken: "initial", refreshToken: "refresh" });
		const csrf = vi.fn().mockResolvedValue("csrf-token");
		const fetch = vi
			.fn()
			.mockImplementationOnce(async () =>
				json(401, { error: { code: "auth.token_expired", message: "expired" } }),
			)
			.mockImplementationOnce(async () => json(200, { ok: true }));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			session,
			defaultHeaders: { Cookie: "session=secret" },
		});
		expect(
			await transport.execute(
				mutation,
				{ name: "x" },
				{ credentials: "omit", headers: { Cookie: "explicit=secret" } },
			),
		).toEqual({ ok: true });
		expect(fetch).toHaveBeenCalledTimes(2);
		for (const [, init] of fetch.mock.calls) {
			expect(init.credentials).toBe("omit");
			const headers = new Headers(init.headers);
			expect(headers.has("cookie")).toBe(false);
			expect(headers.get("x-csrf-token")).toBe("csrf-token");
		}
		expect(new Headers(fetch.mock.calls[0][1].headers).get("authorization")).toBe("Bearer initial");
		expect(new Headers(fetch.mock.calls[1][1].headers).get("authorization")).toBe("Bearer renewed");
	});
	it.each(["options", "operation"] as const)(
		"keeps session bearer auth when credentials omit comes from %s",
		async (source) => {
			const session = createSessionCoordinator();
			session.setSession({ accessToken: "session-token" });
			const fetch = vi.fn(async () => json(200, {}));
			const operation = {
				method: "GET",
				path: "/thing",
				auth: "required",
				...(source === "operation" ? { credentials: "omit" as const } : {}),
			} as const;
			const transport = createApiTransport({
				baseUrl: "https://example.test",
				fetch,
				session,
				...(source === "options" ? { credentials: "omit" as const } : {}),
			});
			await transport.execute(operation);
			expect(fetch.mock.calls[0][1].credentials).toBe("omit");
			expect(new Headers(fetch.mock.calls[0][1].headers).get("authorization")).toBe(
				"Bearer session-token",
			);
		},
	);
	it("sends explicit bearer auth and CSRF when credentials are omitted", async () => {
		const csrf = vi.fn().mockResolvedValue("token");
		const fetch = vi.fn(async () => json(200, {}));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			session: false,
		});
		await transport.execute(mutation, {}, { credentials: "omit", accessToken: "explicit" });
		expect(fetch.mock.calls[0][1].credentials).toBe("omit");
		expect(new Headers(fetch.mock.calls[0][1].headers).get("authorization")).toBe(
			"Bearer explicit",
		);
		expect(new Headers(fetch.mock.calls[0][1].headers).get("x-csrf-token")).toBe("token");
	});
	it("sends optional bearer auth only when signed in and still omits credentials", async () => {
		const session = createSessionCoordinator({
			refresh: async () => ({ accessToken: "renewed" }),
		});
		session.setSession({ accessToken: "signed-in-token" });
		const fetch = vi.fn(async () => json(200, {}));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session,
		});
		const optionalGet = {
			method: "GET",
			path: "/thing",
			auth: "optional",
			credentials: "omit",
		} as const;
		await transport.execute(optionalGet);
		await session.logout();
		await transport.execute(optionalGet);
		expect(fetch).toHaveBeenCalledTimes(2);
		expect(fetch.mock.calls[0][1].credentials).toBe("omit");
		expect(fetch.mock.calls[1][1].credentials).toBe("omit");
		expect(new Headers(fetch.mock.calls[0][1].headers).get("authorization")).toBe(
			"Bearer signed-in-token",
		);
		expect(new Headers(fetch.mock.calls[1][1].headers).has("authorization")).toBe(false);
	});
	it("forces anonymous posture only for auth none and strips auth headers", async () => {
		const session = createSessionCoordinator();
		session.setSession({ accessToken: "session-token" });
		const csrf = vi.fn().mockResolvedValue("token");
		const fetch = vi.fn(async () => json(200, {}));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			session,
			credentials: "include",
			defaultHeaders: {
				"X-Client": "test",
				Cookie: "secret",
				Authorization: "secret",
				"x-csrf-token": "secret",
			},
		});
		await transport.execute(
			{ method: "POST", path: "/public", auth: "none", credentials: "include" },
			{},
			{
				credentials: "include",
				accessToken: "explicit",
				headers: { Authorization: "secret", Cookie: "secret", "x-csrf-token": "secret" },
			},
		);
		expect(csrf).not.toHaveBeenCalled();
		expect(fetch.mock.calls[0][1].credentials).toBe("omit");
		const headers = new Headers(fetch.mock.calls[0][1].headers);
		expect(headers.get("x-client")).toBe("test");
		expect(headers.has("authorization")).toBe(false);
		expect(headers.has("cookie")).toBe(false);
		expect(headers.has("x-csrf-token")).toBe(false);
	});
	it.each([
		["7", undefined, 7],
		["http-date", undefined, 60],
		[undefined, 9, 9],
	])("surfaces retry after", async (header, fallback, expected) => {
		const useHttpDate = header === "http-date";
		try {
			if (useHttpDate) {
				vi.useFakeTimers();
				vi.setSystemTime(new Date("2026-12-25T00:00:00.000Z"));
			}
			const retryAfter = useHttpDate ? new Date(Date.now() + 60_000).toUTCString() : header;
			const fetch = vi
				.fn()
				.mockImplementation(async () =>
					json(
						429,
						{ error: { code: "limited", message: "wait", retry_after_secs: fallback } },
						retryAfter ? { "retry-after": retryAfter, "x-request-id": "id" } : {},
					),
				);
			const observer = vi.fn();
			const transport = createApiTransport({
				baseUrl: "https://example.test",
				fetch,
				session: false,
				onRateLimit: observer,
			});
			try {
				await transport.execute(get);
				throw new Error("expected failure");
			} catch (error) {
				expect(error).toBeInstanceOf(UnderlayHttpError);
				expect((error as UnderlayHttpError).retryAfter).toBe(expected);
				if (retryAfter) expect((error as UnderlayHttpError).requestId).toBe("id");
			}
			expect(fetch).toHaveBeenCalledTimes(1);
			expect(observer).toHaveBeenCalledTimes(1);
		} finally {
			if (useHttpDate) vi.useRealTimers();
		}
	});
	it("retries 429 only when GET retries are enabled", async () => {
		const fetch = vi
			.fn()
			.mockResolvedValueOnce(
				json(429, { error: { code: "limited", message: "wait" } }, { "retry-after": "0" }),
			)
			.mockResolvedValueOnce(json(200, { ok: true }));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			rateLimitRetry: { maxRetries: 1, maxRetryAfterSeconds: 1 },
		});
		expect(await transport.execute(get)).toEqual({ ok: true });
		expect(fetch).toHaveBeenCalledTimes(2);
	});
	it.each(["cached-with-retry", "fresh", "cookie"] as const)(
		"coalesces and retries %s tokens once",
		async (mode) => {
			let resolve!: (value: string) => void;
			const csrf = vi
				.fn()
				.mockImplementationOnce(
					() =>
						new Promise<string>((r) => {
							resolve = r;
						}),
				)
				.mockResolvedValue("new");
			const fetch = vi.fn().mockImplementation(async () => json(200, {}));
			const transport = createApiTransport({
				baseUrl: "https://example.test",
				fetch,
				csrf: { mode, getToken: csrf },
			});
			const a = transport.execute(mutation);
			const b = transport.execute(mutation);
			await Promise.resolve();
			await Promise.resolve();
			expect(csrf).toHaveBeenCalledTimes(1);
			resolve("old");
			await Promise.all([a, b]);
			fetch.mockImplementation(async () =>
				json(403, { error: { code: "auth.csrf.invalid", message: "invalid" } }),
			);
			await expect(transport.execute(mutation)).rejects.toBeInstanceOf(UnderlayHttpError);
			expect(fetch).toHaveBeenCalledTimes(4);
		},
	);
	it("passes headers and maps errors in an SSR-safe default session", async () => {
		const fetch = vi
			.fn()
			.mockImplementation(async () => json(400, { error: { code: "bad", message: "bad" } }));
		const mapped = new Error("mapped");
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			apiVersion: "v1",
			mapError: () => mapped,
		});
		await expect(
			transport.execute(get, undefined, {
				requestId: "req",
				ifMatch: "a",
				ifNoneMatch: "b",
				idempotencyKey: "key",
			}),
		).rejects.toBe(mapped);
		const headers = new Headers(fetch.mock.calls[0][1].headers);
		expect([
			headers.get("x-api-version"),
			headers.get("x-request-id"),
			headers.get("if-match"),
			headers.get("if-none-match"),
			headers.get("idempotency-key"),
		]).toEqual(["v1", "req", "a", "b", "key"]);
	});
});
