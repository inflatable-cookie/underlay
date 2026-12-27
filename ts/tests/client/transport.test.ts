import { describe, expect, it, vi } from "vitest";
import { createApiTransport } from "../../src/client/transport";
import { UnderlayHttpError } from "../../src/client/errors";
import { createSessionCoordinator, type SessionTokens } from "../../src/client/session";

const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { "content-type": "application/json", ...headers },
	});
const mutation = { method: "POST", path: "/thing", auth: "required" } as const;
const get = { method: "GET", path: "/thing", auth: "required" } as const;
const revokeSession = async (): Promise<SessionTokens> => {
	throw new UnderlayHttpError(401, "Session revoked", {
		error: { code: "auth.session_revoked", message: "Session revoked" },
	});
};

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
			refresh: async () => ({ accessToken: "A-renewed", sessionId: "session-a" }),
		});
		session.setSession({ accessToken: "A-initial", sessionId: "session-a" });
		const csrf = vi.fn(() => (session.getAccessToken() === "A-renewed" ? "CSRF-2" : "CSRF-1"));
		const fetch = vi.fn(async (_url: string, init: RequestInit) => {
			const headers = new Headers(init.headers);
			if (headers.get("authorization") === "Bearer A-initial")
				return json(401, { error: { code: "auth.token_expired", message: "expired" } });
			if (headers.get("x-csrf-token") !== "CSRF-2")
				return json(403, { error: { code: "auth.csrf.invalid", message: "invalid" } });
			return json(200, { ok: true });
		});
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			session,
			defaultHeaders: { Cookie: "session=secret" },
		});
		expect(
			await transport.execute(
				{ ...mutation, method: "PUT" },
				{ name: "x" },
				{ credentials: "omit", headers: { Cookie: "explicit=secret" } },
			),
		).toEqual({ ok: true });
		expect(fetch).toHaveBeenCalledTimes(2);
		expect(csrf).toHaveBeenCalledTimes(2);
		for (const [, init] of fetch.mock.calls) {
			expect(init.method).toBe("PUT");
			expect(init.credentials).toBe("omit");
			expect(new Headers(init.headers).has("cookie")).toBe(false);
		}
		expect(
			fetch.mock.calls.map(([, init]) => {
				const headers = new Headers(init.headers);
				return [headers.get("authorization"), headers.get("x-csrf-token")];
			}),
		).toEqual([
			["Bearer A-initial", "CSRF-1"],
			["Bearer A-renewed", "CSRF-2"],
		]);
	});
	it.each([
		[403, "auth.csrf.invalid"],
		[401, "auth.token_expired"],
	])(
		"rejects a delayed %s after account replacement without replaying the mutation",
		async (status, code) => {
			const refresh = vi.fn(async () => ({ accessToken: "unused" }));
			const session = createSessionCoordinator({ refresh });
			session.setSession({ accessToken: "A", sessionId: "session-a" });
			const dispatched = Promise.withResolvers<void>();
			const response = Promise.withResolvers<Response>();
			const fetch = vi
				.fn<(url: string, init: RequestInit) => Promise<Response>>()
				.mockImplementationOnce(() => {
					dispatched.resolve();
					return response.promise;
				})
				.mockImplementation(async () => json(200, {}));
			const csrf = vi.fn(() => "csrf-" + session.getAccessToken());
			const transport = createApiTransport({
				baseUrl: "https://example.test",
				fetch,
				session,
				csrf: { mode: "cached-with-retry", getToken: csrf },
			});
			const pending = transport.execute(mutation, { owner: "A" });
			await dispatched.promise;
			session.setSession({ accessToken: "B", sessionId: "session-b" });
			await transport.execute(mutation, { owner: "B" });
			response.resolve(json(status, { error: { code, message: "retry" } }));
			await expect(pending).rejects.toMatchObject({ code: "session_changed" });
			expect(fetch).toHaveBeenCalledTimes(2);
			expect(refresh).not.toHaveBeenCalled();

			await transport.execute(mutation, { owner: "B", again: true });
			expect(csrf).toHaveBeenCalledTimes(2);
			expect(
				fetch.mock.calls.map(([, init]) => {
					const headers = new Headers(init.headers);
					return [init.body, headers.get("authorization"), headers.get("x-csrf-token")];
				}),
			).toEqual([
				['{"owner":"A"}', "Bearer A", "csrf-A"],
				['{"owner":"B"}', "Bearer B", "csrf-B"],
				['{"owner":"B","again":true}', "Bearer B", "csrf-B"],
			]);
		},
	);
	it("discards an in-flight CSRF token when the session changes", async () => {
		const session = createSessionCoordinator();
		session.setSession({ accessToken: "A" });
		const started = Promise.withResolvers<void>();
		const token = Promise.withResolvers<string>();
		const csrf = vi
			.fn()
			.mockImplementationOnce(() => {
				started.resolve();
				return token.promise;
			})
			.mockResolvedValue("csrf-B");
		const fetch = vi.fn(async () => json(200, {}));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session,
			csrf: { mode: "cached-with-retry", getToken: csrf },
		});
		const pending = transport.execute(mutation);
		await started.promise;
		session.setSession({ accessToken: "B" });
		token.resolve("csrf-A");
		await expect(pending).rejects.toMatchObject({ code: "session_changed" });
		expect(fetch).not.toHaveBeenCalled();
		await transport.execute(mutation);
		expect(new Headers(fetch.mock.calls[0][1].headers).get("x-csrf-token")).toBe("csrf-B");
	});
	it("discards cached CSRF when a separate refresh revokes the session", async () => {
		const session = createSessionCoordinator({ refresh: revokeSession });
		session.setSession({ accessToken: "A" });
		const csrf = vi.fn(() => (session.getAccessToken() ? "csrf-A" : null));
		const fetch = vi.fn(async (_url: string, _init: RequestInit) => json(200, {}));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session,
			csrf: { mode: "cached-with-retry", getToken: csrf },
		});
		const operation = { ...mutation, auth: "optional" } as const;
		await transport.execute(operation);
		expect(new Headers(fetch.mock.calls[0][1].headers).get("x-csrf-token")).toBe("csrf-A");

		expect(await session.refresh()).toMatchObject({ status: "revoked" });

		await transport.execute(operation);
		expect(csrf).toHaveBeenCalledTimes(2);
		const headers = new Headers(fetch.mock.calls[1][1].headers);
		expect(headers.has("authorization")).toBe(false);
		expect(headers.has("x-csrf-token")).toBe(false);
	});
	it("reports session_changed when a 401 renewal revokes the session", async () => {
		const refresh = vi.fn(revokeSession);
		const session = createSessionCoordinator({ refresh });
		session.setSession({ accessToken: "A" });
		const fetch = vi.fn(async () =>
			json(401, { error: { code: "auth.token_expired", message: "expired" } }),
		);
		const transport = createApiTransport({ baseUrl: "https://example.test", fetch, session });

		await expect(transport.execute(mutation)).rejects.toMatchObject({ code: "session_changed" });
		expect(refresh).toHaveBeenCalledTimes(1);
		expect(fetch).toHaveBeenCalledTimes(1);
	});
	it.each([
		[429, "logout"],
		[502, "logout"],
		[503, "logout"],
		[504, "logout"],
		[429, "revocation"],
		[503, "revocation"],
	])("aborts a %s retry if the session ends by %s during backoff", async (status, ending) => {
		vi.useFakeTimers();
		try {
			const session = createSessionCoordinator({ refresh: revokeSession });
			session.setSession({ accessToken: "A" });
			const fetch = vi.fn(async () => json(status, {}, { "retry-after": "1" }));
			const transport = createApiTransport({
				baseUrl: "https://example.test",
				fetch,
				session,
				rateLimitRetry: { maxRetries: 1, maxRetryAfterSeconds: 1 },
			});
			const outcome = transport.execute(get).catch((error: unknown) => error);
			await vi.advanceTimersByTimeAsync(0);
			expect(vi.getTimerCount()).toBe(1);
			if (ending === "revocation") {
				expect(await session.refresh()).toMatchObject({ status: "revoked" });
			} else {
				await session.logout();
			}
			await vi.advanceTimersByTimeAsync(1000);
			expect(await outcome).toMatchObject({ code: "session_changed" });
			expect(fetch).toHaveBeenCalledTimes(1);
		} finally {
			vi.useRealTimers();
		}
	});
	it.each(["https://example.test/api", "https://example.test/api/"])(
		"resolves operations under the mount at %s",
		async (baseUrl) => {
			const fetch = vi.fn(async () => json(200, {}));
			const transport = createApiTransport({ baseUrl, fetch });
			await transport.execute({ ...get, path: "/v1/consent?x=1" });
			expect(fetch).toHaveBeenCalledExactlyOnceWith(
				"https://example.test/api/v1/consent?x=1",
				expect.objectContaining({ method: "GET" }),
			);
		},
	);
	it.each([
		"https://evil.test/v1/consent",
		"//evil.test/v1/consent",
		"/../v1/consent",
		"/%2e%2e/v1/consent",
		"https://example.test/api-other/v1/consent",
	])(
		"rejects an operation outside the origin or mount at %s before requesting CSRF",
		async (path) => {
			const csrf = vi.fn();
			const fetch = vi.fn();
			const transport = createApiTransport({
				baseUrl: "https://example.test/api",
				fetch,
				csrf: { mode: "cached-with-retry", getToken: csrf },
			});
			await expect(transport.execute({ ...mutation, path })).rejects.toThrow(
				/origin|mount|Protocol-relative/,
			);
			expect(csrf).not.toHaveBeenCalled();
			expect(fetch).not.toHaveBeenCalled();
		},
	);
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

	it("passes the operation to mapError as a second argument", async () => {
		const fetch = vi
			.fn()
			.mockImplementation(async () => json(400, { error: { code: "bad", message: "bad" } }));
		const mapError = vi.fn((error: unknown, operation: unknown) => ({ error, operation }));
		const transport = createApiTransport({ baseUrl: "https://example.test", fetch, mapError });
		const rejected = await transport.execute(mutation).catch((error: unknown) => error);
		expect(mapError).toHaveBeenCalledTimes(1);
		expect(mapError.mock.calls[0][0]).toBeInstanceOf(UnderlayHttpError);
		expect(mapError.mock.calls[0][1]).toBe(mutation);
		expect(rejected).toEqual({ error: mapError.mock.calls[0][0], operation: mutation });

		// A single-argument mapper written before the operation parameter still works.
		const legacy = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			mapError: (error) => ({ wrapped: error }),
		});
		await expect(legacy.execute(get)).rejects.toMatchObject({ wrapped: expect.anything() });
	});

	it("calls onWriteSettled once per settled mutation after internal retries", async () => {
		const settled = vi.fn();
		const fetch = vi
			.fn()
			.mockResolvedValueOnce(
				json(403, { error: { code: "auth.csrf.invalid", message: "invalid" } }),
			)
			.mockResolvedValueOnce(json(200, { ok: 1 }))
			.mockResolvedValueOnce(json(400, { error: { code: "bad", message: "bad" } }));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			csrf: { mode: "cached-with-retry", getToken: async () => "t" },
			session: false,
			onWriteSettled: settled,
		});
		await expect(transport.execute(mutation, { a: 1 })).resolves.toEqual({ ok: 1 });
		expect(fetch).toHaveBeenCalledTimes(2);
		expect(settled).toHaveBeenCalledTimes(1);
		expect(settled).toHaveBeenLastCalledWith({ operation: mutation, ok: true, value: { ok: 1 } });

		const failure = await transport.execute(mutation).catch((error: unknown) => error);
		expect(failure).toBeInstanceOf(UnderlayHttpError);
		expect(settled).toHaveBeenCalledTimes(2);
		expect(settled).toHaveBeenLastCalledWith({ operation: mutation, ok: false, error: failure });
	});

	it("reports the mapped error to onWriteSettled and skips reads", async () => {
		const settled = vi.fn();
		const mapped = new Error("mapped");
		const fetch = vi
			.fn()
			.mockImplementation(async () => json(500, { error: { code: "x", message: "x" } }));
		const transport = createApiTransport({
			baseUrl: "https://example.test",
			fetch,
			session: false,
			mapError: () => mapped,
			onWriteSettled: settled,
		});
		await expect(transport.execute(get)).rejects.toBe(mapped);
		expect(settled).not.toHaveBeenCalled();
		await expect(transport.execute({ ...mutation, method: "DELETE" })).rejects.toBe(mapped);
		expect(settled).toHaveBeenCalledTimes(1);
		expect(settled.mock.calls[0][0]).toMatchObject({ ok: false, error: mapped });
	});

	it("does not let a throwing or rejecting onWriteSettled change the call outcome", async () => {
		const fetch = vi.fn().mockImplementation(async () => json(200, { ok: 1 }));
		for (const onWriteSettled of [
			() => {
				throw new Error("hook");
			},
			async () => {
				throw new Error("hook");
			},
		]) {
			const transport = createApiTransport({
				baseUrl: "https://example.test",
				fetch,
				session: false,
				onWriteSettled,
			});
			await expect(transport.execute(mutation)).resolves.toEqual({ ok: 1 });
		}
	});

	it("applies timeoutForMethod: GET times out, a slow PUT settles, caller abort still cancels", async () => {
		vi.useFakeTimers();
		try {
			const hanging = (onSignal?: (signal: AbortSignal | null | undefined) => void) =>
				vi.fn(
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
			const slowOk = (delayMs: number) =>
				vi.fn(
					(_url: string, init?: RequestInit) =>
						new Promise<Response>((resolve, reject) => {
							const signal = init?.signal;
							const timer = setTimeout(() => resolve(json(200, { ok: true })), delayMs);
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
			const put = { method: "PUT", path: "/thing", auth: "required" } as const;
			const options = {
				baseUrl: "https://example.test",
				session: false,
				timeoutMs: 5000,
				timeoutForMethod: (method: string) => (method === "GET" || method === "DELETE" ? 50 : null),
			} as const;

			// GET uses the numeric 50 ms timeout.
			const getTransport = createApiTransport({ ...options, fetch: hanging() });
			const getRejection = expect(getTransport.execute(get)).rejects.toMatchObject({
				status: 0,
				envelope: { error: { code: "timeout" } },
			});
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(50);
			await getRejection;

			// PUT has no client deadline: with timeoutMs at 50, a response at
			// 100 ms still succeeds (it would time out if null fell back).
			const putTransport = createApiTransport({
				...options,
				timeoutMs: 50,
				fetch: slowOk(100),
			});
			const putPending = putTransport.execute(put, {});
			await vi.advanceTimersByTimeAsync(0);
			await vi.advanceTimersByTimeAsync(100);
			await expect(putPending).resolves.toEqual({ ok: true });

			// Caller cancellation still aborts a deadline-free PUT immediately.
			const caller = new AbortController();
			let fetchSignal: AbortSignal | null | undefined;
			const abortTransport = createApiTransport({
				...options,
				fetch: hanging((signal) => {
					fetchSignal = signal;
				}),
			});
			const abortPending = abortTransport.execute(put, {}, { signal: caller.signal });
			const abortRejection = expect(abortPending).rejects.toMatchObject({
				status: 0,
				envelope: { error: { code: "aborted" } },
			});
			await vi.advanceTimersByTimeAsync(0);
			caller.abort();
			await abortRejection;
			expect(fetchSignal?.aborted).toBe(true);
		} finally {
			vi.useRealTimers();
		}
	});
});
