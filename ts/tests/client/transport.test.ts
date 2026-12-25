import { describe, expect, it, vi } from "vitest";
import { createApiTransport } from "../../src/client/transport";
import { UnderlayHttpError } from "../../src/client/errors";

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
	it("does not send CSRF or credentials on omitted calls and skips CSRF on GET", async () => {
		const csrf = vi.fn().mockResolvedValue("token");
		const fetch = vi.fn().mockImplementation(async () => json(200, {}));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			defaultHeaders: { "X-Client": "test", Cookie: "secret", Authorization: "secret" },
			session: false,
		});
		await transport.execute(get);
		await transport.execute(
			mutation,
			{},
			{
				credentials: "omit",
				accessToken: "secret",
				headers: { Authorization: "secret", Cookie: "secret", "x-csrf-token": "secret" },
			},
		);
		expect(csrf).not.toHaveBeenCalled();
		expect(new Headers(fetch.mock.calls[1][1].headers).has("authorization")).toBe(false);
		expect(new Headers(fetch.mock.calls[1][1].headers).has("cookie")).toBe(false);
		expect(new Headers(fetch.mock.calls[1][1].headers).get("x-client")).toBe("test");
		expect(new Headers(fetch.mock.calls[1][1].headers).has("x-csrf-token")).toBe(false);
	});
	it.each([
		["7", undefined, 7],
		[new Date(Date.now() + 60000).toUTCString(), undefined, 60],
		[undefined, 9, 9],
	])("surfaces retry after", async (header, fallback, expected) => {
		const fetch = vi
			.fn()
			.mockImplementation(async () =>
				json(
					429,
					{ error: { code: "limited", message: "wait", retry_after_secs: fallback } },
					header ? { "retry-after": header, "x-request-id": "id" } : {},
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
			if (header) expect((error as UnderlayHttpError).requestId).toBe("id");
		}
		expect(fetch).toHaveBeenCalledTimes(1);
		expect(observer).toHaveBeenCalledTimes(1);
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
