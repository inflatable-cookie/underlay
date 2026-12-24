import { afterEach, describe, expect, it, vi } from "vitest";
import { UnderlayHttpError } from "../../src/client/errors";
import { createHttpClient } from "../../src/client/http";
import {
	configureSessionCoordinator,
	createSessionCoordinator,
	getSessionCoordinator,
	type SessionTokens,
} from "../../src/client/session";

function deferred<T>() {
	const { promise, resolve, reject } = Promise.withResolvers<T>();
	return { promise, resolve, reject };
}

function jsonResponse(status: number, body: unknown): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { "content-type": "application/json" },
	});
}

function errorResponse(status: number, code: string, message = `HTTP ${status}`): Response {
	return jsonResponse(status, { error: { code, message } });
}

function authHeader(init?: RequestInit): string | null {
	const headers = init?.headers as Record<string, string> | Headers | undefined;
	if (!headers) return null;
	if (headers instanceof Headers) return headers.get("authorization");
	return headers.Authorization ?? headers.authorization ?? null;
}

afterEach(() => {
	if (typeof window !== "undefined") {
		try {
			configureSessionCoordinator(null);
		} catch {
			// ignore cleanup when a test leaves window unusable
		}
	}
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
});

describe("client/session HTTP integration", () => {
	it("shares one refresh across many parallel 401s from per-call clients", async () => {
		vi.stubGlobal("window", {});
		vi.stubGlobal("navigator", {});
		const refresh = vi.fn(async () => {
			await new Promise((resolve) => setTimeout(resolve, 5));
			return { accessToken: "new-access", refreshToken: "new-refresh" };
		});
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession({ accessToken: "old-access", refreshToken: "old-refresh" });
		configureSessionCoordinator(coordinator, { origins: ["https://api.test"] });

		const seenAuth: string[] = [];
		const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			const path = new URL(String(input)).pathname;
			const auth = authHeader(init);
			if (auth) seenAuth.push(auth);
			if (auth === "Bearer old-access") {
				return errorResponse(401, "auth.token_expired");
			}
			if (auth === "Bearer new-access") {
				return jsonResponse(200, { data: { path } });
			}
			return errorResponse(500, "unexpected");
		});

		const clients = Array.from({ length: 8 }, (_value, index) =>
			createHttpClient({
				baseUrl: "https://api.test",
				fetch: fetchMock,
				defaultHeaders: { "x-call": String(index) },
			}),
		);
		const results = await Promise.all(
			clients.map((client, index) => client.get<{ data: { path: string } }>(`/item/${index}`)),
		);

		expect(refresh).toHaveBeenCalledTimes(1);
		expect(results.map((result) => result.data.path)).toEqual(
			Array.from({ length: 8 }, (_value, index) => `/item/${index}`),
		);
		expect(seenAuth.filter((value) => value === "Bearer old-access")).toHaveLength(8);
		expect(seenAuth.filter((value) => value === "Bearer new-access")).toHaveLength(8);
		expect(coordinator.getAccessToken()).toBe("new-access");
	});

	it("opts public and auth clients out of the bound coordinator and token injection", async () => {
		vi.stubGlobal("window", {});
		vi.stubGlobal("navigator", {});
		const refresh = vi.fn(async () => ({ accessToken: "new-access" }));
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession({ accessToken: "bound-access", refreshToken: "bound-refresh" });
		configureSessionCoordinator(coordinator, { origins: ["https://api.test"] });

		const observedAuth: Array<string | null> = [];
		const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
			observedAuth.push(authHeader(init));
			return errorResponse(401, "auth.token_expired");
		});

		const optedOut = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: false,
		});
		await expect(optedOut.post("/auth/refresh", {})).rejects.toMatchObject({ status: 401 });
		expect(observedAuth).toEqual([null]);
		expect(refresh).not.toHaveBeenCalled();

		const authDisabled = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			auth: false,
		});
		await expect(authDisabled.post("/auth/login", {})).rejects.toMatchObject({ status: 401 });
		expect(observedAuth).toEqual([null, null]);
		expect(refresh).not.toHaveBeenCalled();
		expect(coordinator.getAccessToken()).toBe("bound-access");
	});

	it("lets the refresh callback use an opted-out client without recursing", async () => {
		vi.stubGlobal("window", {});
		vi.stubGlobal("navigator", {});
		let refreshRequests = 0;
		let refreshAuthorization: string | null = null;

		const refresh = async (context: { refreshToken: string | null }) => {
			refreshRequests += 1;
			const rawHttp = createHttpClient({
				baseUrl: "https://api.test",
				fetch: fetchMock,
				session: false,
			});
			const response = await rawHttp.post<{
				data: { accessToken: string; refreshToken: string };
			}>("/auth/refresh", { refreshToken: context.refreshToken });
			return response.data;
		};
		const coordinator = createSessionCoordinator({ refresh, transport: "body" });
		coordinator.setSession({ accessToken: "expired-access", refreshToken: "refresh-1" });

		const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			const path = new URL(String(input)).pathname;
			const auth = authHeader(init);
			if (path === "/auth/refresh") {
				refreshAuthorization = auth;
				const body = JSON.parse(String(init?.body ?? "{}")) as { refreshToken?: string };
				if (body.refreshToken !== "refresh-1") {
					return errorResponse(401, "auth.session_revoked");
				}
				return jsonResponse(200, {
					data: { accessToken: "fresh-access", refreshToken: "refresh-2" },
				});
			}
			if (auth === "Bearer expired-access") {
				return errorResponse(401, "auth.token_expired");
			}
			if (auth === "Bearer fresh-access") {
				return jsonResponse(200, { data: { ok: true } });
			}
			return errorResponse(500, "unexpected");
		});

		const http = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});
		const result = await http.get<{ data: { ok: boolean } }>("/protected");

		expect(result).toEqual({ data: { ok: true } });
		expect(refreshRequests).toBe(1);
		expect(refreshAuthorization).toBeNull();
		expect(coordinator.getAccessToken()).toBe("fresh-access");
	});

	it("keeps the session and exposes 429 when a bound coordinator refresh is rate limited", async () => {
		vi.stubGlobal("window", {});
		vi.stubGlobal("navigator", {});
		const rateLimited = new UnderlayHttpError(429, "Too many requests", {
			error: { code: "auth.rate_limited", message: "Too many requests" },
		});
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({
			refresh: async () => {
				throw rateLimited;
			},
			onLogout,
		});
		coordinator.setSession({ accessToken: "bound-access", refreshToken: "bound-refresh" });
		configureSessionCoordinator(coordinator, { origins: ["https://api.test"] });

		const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
			if (authHeader(init) === "Bearer bound-access") {
				return errorResponse(401, "auth.token_expired");
			}
			return errorResponse(500, "unexpected");
		});
		const http = createHttpClient({ baseUrl: "https://api.test", fetch: fetchMock });

		await expect(http.get("/protected")).rejects.toBe(rateLimited);
		expect(coordinator.getState()).toMatchObject({
			accessToken: "bound-access",
			refreshFailure: "transient",
			rateLimited: true,
		});
		expect(onLogout).not.toHaveBeenCalled();
	});

	it("does not share tokens between two server-side requests", async () => {
		vi.stubGlobal("navigator", {});
		expect(typeof window).toBe("undefined");
		const onLogoutA = vi.fn();
		const onLogoutB = vi.fn();
		const coordinatorA = createSessionCoordinator({
			refresh: async () => ({ accessToken: "user-a-refreshed", refreshToken: "refresh-a-2" }),
			onLogout: onLogoutA,
		});
		const coordinatorB = createSessionCoordinator({
			refresh: async () => ({ accessToken: "user-b-refreshed", refreshToken: "refresh-b-2" }),
			onLogout: onLogoutB,
		});
		coordinatorA.setSession({ accessToken: "user-a", refreshToken: "refresh-a-1" });
		coordinatorB.setSession({ accessToken: "user-b", refreshToken: "refresh-b-1" });

		const seen: Array<{ path: string; auth: string | null }> = [];
		const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			const path = new URL(String(input)).pathname;
			const auth = authHeader(init);
			seen.push({ path, auth });
			if (auth === "Bearer user-a" || auth === "Bearer user-b") {
				return errorResponse(401, "auth.token_expired");
			}
			if (auth === "Bearer user-a-refreshed") {
				return jsonResponse(200, { data: { user: "a", path } });
			}
			if (auth === "Bearer user-b-refreshed") {
				return jsonResponse(200, { data: { user: "b", path } });
			}
			return errorResponse(500, "unexpected");
		});

		const clientA = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinatorA,
		});
		const clientB = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinatorB,
		});

		const [resultA, resultB] = await Promise.all([
			clientA.get<{ data: { user: string; path: string } }>("/a/profile"),
			clientB.get<{ data: { user: string; path: string } }>("/b/profile"),
		]);

		expect(resultA.data).toEqual({ user: "a", path: "/a/profile" });
		expect(resultB.data).toEqual({ user: "b", path: "/b/profile" });
		expect(coordinatorA.getAccessToken()).toBe("user-a-refreshed");
		expect(coordinatorB.getAccessToken()).toBe("user-b-refreshed");
		expect(seen).toContainEqual({ path: "/a/profile", auth: "Bearer user-a" });
		expect(seen).toContainEqual({ path: "/a/profile", auth: "Bearer user-a-refreshed" });
		expect(seen).toContainEqual({ path: "/b/profile", auth: "Bearer user-b" });
		expect(seen).toContainEqual({ path: "/b/profile", auth: "Bearer user-b-refreshed" });

		await coordinatorA.logout();
		expect(coordinatorA.getAccessToken()).toBeNull();
		expect(coordinatorB.getAccessToken()).toBe("user-b-refreshed");
		expect(onLogoutA).toHaveBeenCalledTimes(1);
		expect(onLogoutB).not.toHaveBeenCalled();
	});

	it("ignores a browser binding while rendering on the server", async () => {
		vi.stubGlobal("window", {});
		const browser = createSessionCoordinator({
			refresh: async () => ({ accessToken: "browser-refreshed" }),
		});
		browser.setSession({ accessToken: "browser-token", refreshToken: "browser-refresh" });
		configureSessionCoordinator(browser, { origins: ["https://api.test"] });

		vi.stubGlobal("window", undefined);
		expect(getSessionCoordinator()).toBeNull();
		const observed: Array<string | null> = [];
		const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
			observed.push(authHeader(init));
			return jsonResponse(200, { data: { ok: true } });
		});
		const serverClient = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
		});
		await serverClient.get("/server");
		expect(observed).toEqual([null]);

		vi.stubGlobal("window", {});
		configureSessionCoordinator(null);
	});

	it("uses the coordinator token provider for proactive expiry refresh before requests", async () => {
		vi.stubGlobal("navigator", {});
		let clock = 1_000;
		const refresh = vi.fn(async () => ({ accessToken: "fresh-token", expiresIn: 300 }));
		const coordinator = createSessionCoordinator({
			now: () => clock,
			refreshBufferSeconds: 60,
			refresh,
		});
		coordinator.setSession({
			accessToken: "expiring-token",
			refreshToken: "refresh-1",
			expiresIn: 120,
		});

		const observed: Array<string | null> = [];
		const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
			observed.push(authHeader(init));
			return jsonResponse(200, { data: { ok: true } });
		});
		const http = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		clock += 70_000;
		await http.get("/protected");
		expect(refresh).toHaveBeenCalledTimes(1);
		expect(observed).toEqual(["Bearer fresh-token"]);
	});

	it("rejects a delayed 401 after logout without refreshing or restoring the session", async () => {
		vi.stubGlobal("navigator", {});
		const slowStarted = deferred<void>();
		const slowResponse = deferred<Response>();
		const refresh = vi.fn(async () => ({
			accessToken: "restored-token",
			refreshToken: "restored-refresh",
		}));
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({ refresh, onLogout });
		coordinator.setSession({ accessToken: "old-access", refreshToken: "old-refresh" });

		const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
			if (authHeader(init) === "Bearer old-access") {
				slowStarted.resolve();
				return slowResponse.promise;
			}
			return errorResponse(500, "unexpected");
		});
		const http = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		const pending = http.get("/slow");
		await slowStarted.promise;
		await coordinator.logout(async () => {
			throw new Error("logout request failed");
		});
		slowResponse.resolve(errorResponse(401, "auth.token_expired"));

		await expect(pending).rejects.toMatchObject({ status: 401 });
		expect(refresh).not.toHaveBeenCalled();
		expect(fetchMock).toHaveBeenCalledTimes(1);
		expect(coordinator.getAccessToken()).toBeNull();
		expect(onLogout).toHaveBeenCalledTimes(1);
	});

	it("rejects a delayed 401 from a replaced session without retrying or refreshing", async () => {
		vi.stubGlobal("navigator", {});
		const slowStarted = deferred<void>();
		const slowResponse = deferred<Response>();
		const refresh = vi.fn(async () => ({ accessToken: "unused-refresh" }));
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({ refresh, onLogout });
		coordinator.setSession({ accessToken: "old-access", refreshToken: "old-refresh" });

		const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
			if (authHeader(init) === "Bearer old-access") {
				slowStarted.resolve();
				return slowResponse.promise;
			}
			return errorResponse(500, "unexpected");
		});
		const http = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		const pending = http.get("/slow");
		await slowStarted.promise;
		await coordinator.login(async () => ({
			accessToken: "new-user-access",
			refreshToken: "new-user-refresh",
		}));
		slowResponse.resolve(errorResponse(401, "auth.token_expired"));

		await expect(pending).rejects.toMatchObject({ status: 401 });
		expect(refresh).not.toHaveBeenCalled();
		expect(fetchMock).toHaveBeenCalledTimes(1);
		expect(coordinator.getAccessToken()).toBe("new-user-access");
		expect(onLogout).not.toHaveBeenCalled();
	});

	it("rejects a mutation if the session is replaced during a proactive token refresh", async () => {
		vi.stubGlobal("navigator", {});
		let clock = 1_000;
		const refreshStarted = deferred<void>();
		const finishRefresh = deferred<SessionTokens>();
		const refresh = vi.fn(async () => {
			refreshStarted.resolve();
			return finishRefresh.promise;
		});
		const coordinator = createSessionCoordinator({
			now: () => clock,
			refreshBufferSeconds: 60,
			refresh,
		});
		coordinator.setSession({
			accessToken: "user-a-expired",
			refreshToken: "refresh-a",
			expiresIn: 120,
		});
		clock += 130_000;
		const fetchMock = vi.fn(async () => jsonResponse(200, { data: { ok: true } }));
		const http = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		const pendingMutation = http.post("/mutate", { value: 1 });
		await refreshStarted.promise;
		await coordinator.login(async () => ({
			accessToken: "user-b-access",
			refreshToken: "refresh-b",
			expiresIn: 120,
		}));
		finishRefresh.resolve({
			accessToken: "stale-user-a-refreshed",
			refreshToken: "refresh-a-2",
			expiresIn: 120,
		});

		await expect(pendingMutation).rejects.toMatchObject({
			status: 0,
			message: "Session changed while preparing request",
			envelope: { error: { code: "session_changed" } },
		});
		expect(fetchMock).not.toHaveBeenCalled();
		expect(coordinator.getAccessToken()).toBe("user-b-access");
		expect(coordinator.getRefreshToken()).toBeNull();
	});

	it("rejects a request if logout happens during a proactive token refresh", async () => {
		vi.stubGlobal("navigator", {});
		let clock = 1_000;
		const refreshStarted = deferred<void>();
		const finishRefresh = deferred<SessionTokens>();
		const refresh = vi.fn(async () => {
			refreshStarted.resolve();
			return finishRefresh.promise;
		});
		const coordinator = createSessionCoordinator({
			now: () => clock,
			refreshBufferSeconds: 60,
			refresh,
		});
		coordinator.setSession({
			accessToken: "user-a-expired",
			refreshToken: "refresh-a",
			expiresIn: 120,
		});
		clock += 130_000;
		const fetchMock = vi.fn(async () => jsonResponse(200, { data: { ok: true } }));
		const http = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		const pending = http.get("/protected");
		await refreshStarted.promise;
		await coordinator.logout();
		finishRefresh.resolve({
			accessToken: "stale-user-a-refreshed",
			refreshToken: "refresh-a-2",
			expiresIn: 120,
		});

		await expect(pending).rejects.toMatchObject({
			status: 0,
			message: "Session changed while preparing request",
			envelope: { error: { code: "session_changed" } },
		});
		expect(fetchMock).not.toHaveBeenCalled();
		expect(coordinator.getAccessToken()).toBeNull();
	});

	it("does not send tokens to or refresh on 401 from a third-party client", async () => {
		vi.stubGlobal("window", {});
		vi.stubGlobal("navigator", {});
		const refresh = vi.fn(async () => ({ accessToken: "new-access" }));
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession({ accessToken: "secret-user-token", refreshToken: "refresh-1" });
		configureSessionCoordinator(coordinator, { origins: ["https://api.test"] });

		const seen: Array<{ url: string; auth: string | null }> = [];
		const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			seen.push({ url: String(input), auth: authHeader(init) });
			return errorResponse(401, "auth.token_expired");
		});

		for (const baseUrl of [
			"https://third-party.test",
			"http://api.test",
			"https://api.test:8443",
		]) {
			const client = createHttpClient({ baseUrl, fetch: fetchMock });
			await expect(client.get("/resource")).rejects.toMatchObject({ status: 401 });
		}

		expect(seen).toEqual([
			{ url: "https://third-party.test/resource", auth: null },
			{ url: "http://api.test/resource", auth: null },
			{ url: "https://api.test:8443/resource", auth: null },
		]);
		expect(refresh).not.toHaveBeenCalled();
		expect(coordinator.getAccessToken()).toBe("secret-user-token");
	});

	it("applies automatic binding to all configured origins and explicit session to any baseUrl", async () => {
		vi.stubGlobal("window", {});
		vi.stubGlobal("navigator", {});
		const refresh = vi.fn(async () => ({ accessToken: "refreshed-token" }));
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession({ accessToken: "user-token" });
		configureSessionCoordinator(coordinator, {
			origins: ["https://api.test", "https://billing.test/v1"],
		});

		const seen: Array<{ url: string; auth: string | null }> = [];
		const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			seen.push({ url: String(input), auth: authHeader(init) });
			return jsonResponse(200, { data: { ok: true } });
		});

		const billingClient = createHttpClient({ baseUrl: "https://billing.test", fetch: fetchMock });
		await billingClient.get("/invoices");

		const explicitClient = createHttpClient({
			baseUrl: "https://explicit.test",
			fetch: fetchMock,
			session: coordinator,
		});
		await explicitClient.get("/data");
		await explicitClient.get("https://other.test/leak");

		expect(seen).toEqual([
			{ url: "https://billing.test/invoices", auth: "Bearer user-token" },
			{ url: "https://explicit.test/data", auth: "Bearer user-token" },
			{ url: "https://other.test/leak", auth: null },
		]);
	});

	it.each(["Pat", "Robin"])(
		"does not replay Robin's delayed request after revocation and %s signs in",
		async (person) => {
			vi.stubGlobal("navigator", {});
			const response = deferred<Response>();
			const refresh = vi
				.fn()
				.mockRejectedValueOnce(new UnderlayHttpError(401, "revoked"))
				.mockResolvedValueOnce({ accessToken: "new-token", sessionId: "new-session" });
			const onSessionReplaced = vi.fn();
			const coordinator = createSessionCoordinator({ refresh, onSessionReplaced });
			coordinator.setSession({ accessToken: "robin-token", sessionId: "old-session" });
			const fetchMock = vi.fn(() => response.promise);
			const client = createHttpClient({
				baseUrl: "https://api.test",
				fetch: fetchMock,
				session: coordinator,
			});
			const request = client.get("/private");
			await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
			expect((await coordinator.refresh()).status).toBe("revoked");
			expect(coordinator.getSessionId()).toBeNull();
			expect((await coordinator.refresh()).status).toBe("replaced");
			response.resolve(errorResponse(401, "auth.token_expired"));
			await expect(request).rejects.toMatchObject({ status: 401 });
			expect(fetchMock).toHaveBeenCalledTimes(1);
			expect(onSessionReplaced).toHaveBeenCalledTimes(1);
		},
	);

	it("does not replay a POST or parallel callers when a 401 refresh returns a different sessionId", async () => {
		vi.stubGlobal("window", {});
		vi.stubGlobal("navigator", {});
		const onSessionReplaced = vi.fn();
		const finishRefresh = deferred<SessionTokens>();
		const refresh = vi.fn(() => finishRefresh.promise);
		const coordinator = createSessionCoordinator({ refresh, onSessionReplaced });
		coordinator.setSession({ accessToken: "user-a-access", sessionId: "sess-a" });
		configureSessionCoordinator(coordinator, { origins: ["https://api.test"] });

		const calls: Array<{ method: string; path: string; auth: string | null }> = [];
		const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			calls.push({
				method: init?.method ?? "GET",
				path: new URL(String(input)).pathname,
				auth: authHeader(init),
			});
			if (authHeader(init) === "Bearer user-a-access") {
				return errorResponse(401, "auth.token_expired");
			}
			return jsonResponse(200, { data: { replayedAsWrongUser: true } });
		});

		const client = createHttpClient({ baseUrl: "https://api.test", fetch: fetchMock });
		const pendingPost = client.post("/transfers", { amount: 100 });
		const pendingGet = client.get("/balance");

		// Wait until both requests triggered the shared refresh.
		await Promise.resolve();
		await vi.waitFor(() => expect(refresh).toHaveBeenCalledTimes(1));

		finishRefresh.resolve({ accessToken: "user-b-access", sessionId: "sess-b" });

		await expect(pendingPost).rejects.toMatchObject({ status: 401 });
		await expect(pendingGet).rejects.toMatchObject({ status: 401 });
		expect(calls).toEqual([
			{ method: "POST", path: "/transfers", auth: "Bearer user-a-access" },
			{ method: "GET", path: "/balance", auth: "Bearer user-a-access" },
		]);
		expect(onSessionReplaced).toHaveBeenCalledTimes(1);
		expect(onSessionReplaced).toHaveBeenCalledWith({
			previousSessionId: "sess-a",
			sessionId: "sess-b",
			result: { accessToken: "user-b-access", sessionId: "sess-b" },
			tokens: { accessToken: "user-b-access", sessionId: "sess-b" },
		});
		expect(coordinator.getAccessToken()).toBe("user-b-access");
		expect(coordinator.getSessionId()).toBe("sess-b");
	});

	it("rejects parallel proactive requests without sending when refresh returns a different sessionId", async () => {
		vi.stubGlobal("navigator", {});
		let clock = 1_000;
		const finishRefresh = deferred<SessionTokens>();
		const refresh = vi.fn(() => finishRefresh.promise);
		const onSessionReplaced = vi.fn();
		const coordinator = createSessionCoordinator({
			now: () => clock,
			refreshBufferSeconds: 60,
			refresh,
			onSessionReplaced,
		});
		coordinator.setSession({
			accessToken: "user-a-expired",
			sessionId: "sess-a",
			expiresIn: 120,
		});
		clock += 130_000;

		const fetchMock = vi.fn(async () => jsonResponse(200, { data: { ok: true } }));
		const client = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		const p1 = client.post("/mutate", { value: 1 });
		const p2 = client.get("/profile");
		await vi.waitFor(() => expect(refresh).toHaveBeenCalledTimes(1));

		finishRefresh.resolve({
			accessToken: "user-b-access",
			sessionId: "sess-b",
			expiresIn: 120,
		});

		await expect(p1).rejects.toMatchObject({
			status: 0,
			envelope: { error: { code: "session_changed" } },
		});
		await expect(p2).rejects.toMatchObject({
			status: 0,
			envelope: { error: { code: "session_changed" } },
		});
		expect(fetchMock).not.toHaveBeenCalled();
		expect(onSessionReplaced).toHaveBeenCalledTimes(1);
	});

	it("stops waiting for a proactive token when a request aborts without cancelling the refresh for others", async () => {
		vi.stubGlobal("navigator", {});
		let clock = 1_000;
		const finishRefresh = deferred<SessionTokens>();
		const refresh = vi.fn(() => finishRefresh.promise);
		const coordinator = createSessionCoordinator({
			now: () => clock,
			refreshBufferSeconds: 60,
			refresh,
		});
		coordinator.setSession({
			accessToken: "expiring",
			expiresIn: 120,
		});
		clock += 130_000;

		const seen: Array<{ path: string; auth: string | null }> = [];
		const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			const path = new URL(String(input)).pathname;
			seen.push({ path, auth: authHeader(init) });
			return jsonResponse(200, { data: { path } });
		});
		const client = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		const abortController = new AbortController();
		const abortedReq = client.getWithMeta("/aborted", undefined, {
			signal: abortController.signal,
		});
		const waitingReq = client.getWithMeta("/kept");

		await vi.waitFor(() => expect(refresh).toHaveBeenCalledTimes(1));
		abortController.abort();

		await expect(abortedReq).rejects.toMatchObject({
			status: 0,
			envelope: { error: { code: "aborted" } },
		});

		finishRefresh.resolve({ accessToken: "fresh-token", expiresIn: 120 });
		await expect(waitingReq).resolves.toMatchObject({
			status: 200,
			body: { data: { path: "/kept" } },
		});
		expect(refresh).toHaveBeenCalledTimes(1);
		expect(seen).toEqual([{ path: "/kept", auth: "Bearer fresh-token" }]);
	});

	it("stops waiting for a 401 refresh when a request aborts without cancelling the refresh for others", async () => {
		vi.stubGlobal("navigator", {});
		const finishRefresh = deferred<SessionTokens>();
		const refresh = vi.fn(() => finishRefresh.promise);
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession({ accessToken: "old-token" });

		const seen: Array<{ path: string; auth: string | null }> = [];
		const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			const path = new URL(String(input)).pathname;
			const auth = authHeader(init);
			seen.push({ path, auth });
			if (auth === "Bearer old-token") return errorResponse(401, "auth.token_expired");
			return jsonResponse(200, { data: { path } });
		});
		const client = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		const abortController = new AbortController();
		const abortedReq = client.getWithMeta("/aborted", undefined, {
			signal: abortController.signal,
		});
		const waitingReq = client.getWithMeta("/kept");

		await vi.waitFor(() => expect(refresh).toHaveBeenCalledTimes(1));
		abortController.abort();

		await expect(abortedReq).rejects.toMatchObject({
			status: 0,
			envelope: { error: { code: "aborted" } },
		});

		finishRefresh.resolve({ accessToken: "fresh-token" });
		await expect(waitingReq).resolves.toMatchObject({
			status: 200,
			body: { data: { path: "/kept" } },
		});
		expect(refresh).toHaveBeenCalledTimes(1);
		expect(seen).toContainEqual({ path: "/aborted", auth: "Bearer old-token" });
		expect(seen).not.toContainEqual({ path: "/aborted", auth: "Bearer fresh-token" });
		expect(seen).toContainEqual({ path: "/kept", auth: "Bearer fresh-token" });
	});

	it("releases an HTTP request waiting on a started locked 401 refresh when logout or login runs", async () => {
		const locks = {
			request: vi.fn((_name: string, _options: unknown, cb: () => Promise<unknown>) => cb()),
		};
		vi.stubGlobal("navigator", { locks });

		const refreshStarted = deferred<void>();
		const refresh = vi.fn(() => {
			refreshStarted.resolve();
			return new Promise<SessionTokens>(() => undefined);
		});
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession({ accessToken: "old-token" });

		const fetchMock = vi.fn(async () => errorResponse(401, "auth.token_expired"));
		const client = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		const pending = client.get("/protected");
		await refreshStarted.promise;
		await coordinator.logout();

		await expect(pending).rejects.toMatchObject({ status: 401 });
		expect(fetchMock).toHaveBeenCalledTimes(1);
		expect(coordinator.getAccessToken()).toBeNull();
	});

	it("keeps the 401 error instead of surfacing an error thrown by onSessionReplaced", async () => {
		vi.stubGlobal("navigator", {});
		const coordinator = createSessionCoordinator({
			refresh: async () => ({ accessToken: "user-b-access", sessionId: "sess-b" }),
			onSessionReplaced: () => {
				throw new Error("reload boom");
			},
		});
		coordinator.setSession({ accessToken: "user-a-access", sessionId: "sess-a" });

		const fetchMock = vi.fn(async () => errorResponse(401, "auth.token_expired"));
		const client = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			session: coordinator,
		});

		await expect(client.get("/protected")).rejects.toMatchObject({ status: 401 });
		expect(fetchMock).toHaveBeenCalledTimes(1);
		expect(coordinator.getAccessToken()).toBe("user-b-access");
		expect(coordinator.getSessionId()).toBe("sess-b");
	});

	it("stops waiting on legacy auth.getAccessToken for initial and post-refresh token fetches when aborted", async () => {
		const initialToken = deferred<string | null>();
		const fetchMock = vi.fn(async () => errorResponse(401, "auth.token_expired"));
		const legacyInitialClient = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			auth: {
				getAccessToken: () => initialToken.promise,
			},
		});

		const initialAbort = new AbortController();
		const pendingInitial = legacyInitialClient.getWithMeta("/protected", undefined, {
			signal: initialAbort.signal,
		});
		initialAbort.abort();

		await expect(pendingInitial).rejects.toMatchObject({
			status: 0,
			envelope: { error: { code: "aborted" } },
		});
		expect(fetchMock).not.toHaveBeenCalled();
		initialToken.resolve("too-late");

		let getCount = 0;
		const retryTokenRequested = deferred<void>();
		const retryToken = deferred<string | null>();
		const retryAbort = new AbortController();
		const refreshMock = vi.fn(async () => ({ success: true, accessToken: "fresh" }));
		const legacyRetryClient = createHttpClient({
			baseUrl: "https://api.test",
			fetch: fetchMock,
			auth: {
				getAccessToken: () => {
					getCount += 1;
					if (getCount <= 2) return "old-token";
					retryTokenRequested.resolve();
					return retryToken.promise;
				},
				refresh: refreshMock,
			},
		});

		const pendingRetry = legacyRetryClient.getWithMeta("/protected", undefined, {
			signal: retryAbort.signal,
		});
		await retryTokenRequested.promise;
		retryAbort.abort();

		await expect(pendingRetry).rejects.toMatchObject({
			status: 0,
			envelope: { error: { code: "aborted" } },
		});
		expect(refreshMock).toHaveBeenCalledTimes(1);
		expect(getCount).toBe(3);
		retryToken.resolve("never-sent");
	});
});
