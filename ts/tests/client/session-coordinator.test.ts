import { afterEach, describe, expect, it, vi } from "vitest";
import { UnderlayHttpError } from "../../src/client/errors";
import {
	configureSessionCoordinator,
	createSessionCoordinator,
	getSessionCoordinator,
	type SessionState,
	type SessionTokens,
} from "../../src/client/session";

function httpError(status: number, code = "auth.unknown"): UnderlayHttpError {
	return new UnderlayHttpError(status, `HTTP ${status}`, {
		error: { code, message: `HTTP ${status}` },
	});
}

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

const SESSION: SessionTokens = { accessToken: "access-old", refreshToken: "refresh-old" };

afterEach(() => {
	if (typeof window !== "undefined") {
		try {
			configureSessionCoordinator(null);
		} catch {
			// ignore cleanup when the test left window unusable
		}
	}
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
});

describe("client/session coordinator", () => {
	it("takes turns across tabs through configurable Web Locks", async () => {
		const queues = new Map<string, Promise<unknown>>();
		const lockCalls: Array<{ name: string; hasOptions: boolean }> = [];
		let active = 0;
		let maxActive = 0;

		const locks = {
			request: vi.fn((name: string, optionsOrCallback: unknown, maybeCallback?: unknown) => {
				const callback =
					typeof optionsOrCallback === "function"
						? (optionsOrCallback as () => Promise<unknown>)
						: (maybeCallback as () => Promise<unknown>);
				lockCalls.push({
					name,
					hasOptions: typeof optionsOrCallback !== "function",
				});
				const previous = queues.get(name) ?? Promise.resolve();
				const run = previous
					.catch(() => undefined)
					.then(async () => {
						active += 1;
						maxActive = Math.max(maxActive, active);
						try {
							await new Promise((resolve) => setTimeout(resolve, 5));
							return await callback();
						} finally {
							active -= 1;
						}
					});
				queues.set(name, run);
				return run;
			}),
		};
		vi.stubGlobal("navigator", { locks });
		vi.stubGlobal("window", {});

		const first = createSessionCoordinator({
			lockName: "app-one-refresh",
			refresh: async () => ({ accessToken: "tab-one-access" }),
		});
		const second = createSessionCoordinator({
			lockName: "app-one-refresh",
			refresh: async () => ({ accessToken: "tab-two-access" }),
		});
		first.setSession(SESSION);
		second.setSession({ ...SESSION, accessToken: "second-old" });

		const [firstOutcome, secondOutcome] = await Promise.all([first.refresh(), second.refresh()]);

		expect(firstOutcome).toMatchObject({ status: "success", accessToken: "tab-one-access" });
		expect(secondOutcome).toMatchObject({ status: "success", accessToken: "tab-two-access" });
		expect(lockCalls).toHaveLength(2);
		expect(lockCalls.every((call) => call.name === "app-one-refresh")).toBe(true);
		expect(maxActive).toBe(1);
	});

	it("defaults to the generic lock name and binds an app-wide coordinator for configured origins", () => {
		vi.stubGlobal("window", {});
		const coordinator = createSessionCoordinator({ refresh: async () => SESSION });
		configureSessionCoordinator(coordinator, { origins: ["https://api.test/v1"] });
		expect(getSessionCoordinator()).toBe(coordinator);
		expect(getSessionCoordinator("https://API.TEST:443/v2")).toBe(coordinator);
		expect(getSessionCoordinator("https://third-party.test")).toBeNull();
		expect(getSessionCoordinator("http://api.test")).toBeNull();
		expect(getSessionCoordinator("https://api.test:8443")).toBeNull();
		expect(coordinator.lockName).toBe("underlay-auth-refresh");

		configureSessionCoordinator(null);
		expect(getSessionCoordinator()).toBeNull();
	});

	it("rejects empty or invalid origin lists without disturbing an existing binding", () => {
		vi.stubGlobal("window", {});
		const coordinator = createSessionCoordinator({ refresh: async () => SESSION });
		configureSessionCoordinator(coordinator, { origins: ["https://api.test"] });

		const badInputs: unknown[] = [
			undefined,
			{},
			{ origins: [] },
			{ origins: [""] },
			{ origins: ["   "] },
			{ origins: ["/api"] },
			{ origins: ["not-a-url"] },
			{ origins: ["mailto:user@example.com"] },
			{ origins: ["data:text/plain,hi"] },
			{ origins: ["file:///etc/passwd"] },
			{ origins: ["ftp://api.test"] },
			{ origins: ["https://api.test", "invalid"] },
		];

		for (const input of badInputs) {
			expect(() =>
				configureSessionCoordinator(coordinator, input as { origins: string[] }),
			).toThrow();
		}

		expect(getSessionCoordinator()).toBe(coordinator);
		expect(getSessionCoordinator("https://api.test")).toBe(coordinator);
	});

	it("supports multiple bound origins", () => {
		vi.stubGlobal("window", {});
		const coordinator = createSessionCoordinator({ refresh: async () => SESSION });
		configureSessionCoordinator(coordinator, {
			origins: ["https://api.test", "https://billing.test/api"],
		});

		expect(getSessionCoordinator("https://api.test")).toBe(coordinator);
		expect(getSessionCoordinator("https://billing.test")).toBe(coordinator);
		expect(getSessionCoordinator("https://other.test")).toBeNull();
	});

	it("works without Web Locks and still shares one refresh", async () => {
		vi.stubGlobal("navigator", {});
		const refresh = vi.fn(async () => {
			await new Promise((resolve) => setTimeout(resolve, 5));
			return { accessToken: "new-access", refreshToken: "new-refresh" };
		});
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession(SESSION);

		const [one, two, three] = await Promise.all([
			coordinator.refresh(),
			coordinator.refresh(),
			coordinator.refresh(),
		]);

		expect(refresh).toHaveBeenCalledTimes(1);
		expect(one).toMatchObject({ status: "success", accessToken: "new-access" });
		expect(two).toMatchObject({ status: "success", accessToken: "new-access" });
		expect(three).toMatchObject({ status: "success", accessToken: "new-access" });
	});

	it("retries once after losing a cookie rotation race on auth.token_invalid", async () => {
		vi.stubGlobal("navigator", {});
		const refresh = vi
			.fn()
			.mockRejectedValueOnce(httpError(401, "auth.token_invalid"))
			.mockResolvedValueOnce({ accessToken: "winner-access", refreshToken: "winner-refresh" });
		const coordinator = createSessionCoordinator({ refresh, transport: "cookie" });
		coordinator.setSession(SESSION);

		const outcome = await coordinator.refresh();

		expect(outcome).toMatchObject({
			status: "success",
			accessToken: "winner-access",
			state: { refreshFailure: null },
		});
		expect(refresh).toHaveBeenCalledTimes(2);
	});

	it.each(["success", "csrf", "token"])("handles CSRF then %s with one retry", async (second) => {
		const onLogout = vi.fn();
		const refresh = vi.fn().mockRejectedValueOnce(httpError(403, "auth.csrf.invalid"));
		if (second === "success") refresh.mockResolvedValueOnce({ accessToken: "new" });
		else
			refresh.mockRejectedValueOnce(
				second === "csrf"
					? httpError(403, "auth.csrf.invalid")
					: httpError(401, "auth.token_invalid"),
			);
		const coordinator = createSessionCoordinator({ refresh, onLogout, transport: "body" });
		coordinator.setSession(SESSION);
		const outcome = await coordinator.refresh();
		expect(outcome.status).toBe(
			second === "success" ? "success" : second === "csrf" ? "temporary" : "revoked",
		);
		expect(refresh).toHaveBeenCalledTimes(2);
		if (second !== "token") {
			expect(coordinator.getAccessToken()).toBe(second === "success" ? "new" : "access-old");
			expect(onLogout).not.toHaveBeenCalled();
		}
	});

	it("does not retry a CSRF refusal after a token invalid retry", async () => {
		const refresh = vi
			.fn()
			.mockRejectedValueOnce(httpError(401, "auth.token_invalid"))
			.mockRejectedValueOnce(httpError(403, "auth.csrf.invalid"));
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession(SESSION);
		expect((await coordinator.refresh()).status).toBe("temporary");
		expect(refresh).toHaveBeenCalledTimes(2);
	});

	it.each(["login", "logout"])(
		"returns stale when %s occurs during a CSRF retry",
		async (action) => {
			const started = deferred<void>();
			const finish = deferred<SessionTokens>();
			const refresh = vi
				.fn()
				.mockRejectedValueOnce(httpError(403, "auth.csrf.invalid"))
				.mockImplementationOnce(() => {
					started.resolve();
					return finish.promise;
				});
			const coordinator = createSessionCoordinator({ refresh });
			coordinator.setSession(SESSION);
			const pending = coordinator.refresh();
			await started.promise;
			if (action === "login") coordinator.setSession({ accessToken: "new-session" });
			else await coordinator.logout();
			finish.resolve({ accessToken: "old-result" });
			expect((await pending).status).toBe("stale");
			expect(refresh).toHaveBeenCalledTimes(2);
		},
	);

	it("treats a second auth.token_invalid as revoked rather than retrying again", async () => {
		vi.stubGlobal("navigator", {});
		const onLogout = vi.fn();
		const refresh = vi.fn().mockRejectedValue(httpError(401, "auth.token_invalid"));
		const coordinator = createSessionCoordinator({ refresh, onLogout });
		coordinator.setSession(SESSION);

		const outcome = await coordinator.refresh();

		expect(outcome).toMatchObject({ status: "revoked" });
		expect(refresh).toHaveBeenCalledTimes(2);
		expect(coordinator.getAccessToken()).toBeNull();
		expect(onLogout).toHaveBeenCalledWith({
			reason: "revoked",
			error: expect.any(UnderlayHttpError),
		});
	});

	it.each([400, 401, 403])(
		"treats refresh status %s as revoked and advances the cleared session's generation",
		async (statusCode) => {
			vi.stubGlobal("navigator", {});
			const onLogout = vi.fn();
			const refresh = vi.fn(async () => {
				throw httpError(statusCode, "auth.session_revoked");
			});
			const coordinator = createSessionCoordinator({ refresh, onLogout });
			coordinator.setSession(SESSION);
			const generation = coordinator.getSessionGeneration();

			const outcome = await coordinator.refresh();

			expect(outcome).toMatchObject({ status: "revoked" });
			expect(coordinator.getSessionGeneration()).toBeGreaterThan(generation);
			expect(refresh).toHaveBeenCalledTimes(1);
			expect(coordinator.getState()).toMatchObject({
				accessToken: null,
				refreshToken: null,
				refreshFailure: "revoked",
				rateLimited: false,
			});
			expect(onLogout).toHaveBeenCalledTimes(1);
		},
	);

	it.each([
		{ label: "5xx", error: httpError(503, "infra.unavailable"), rateLimited: false },
		{ label: "network", error: new TypeError("Failed to fetch"), rateLimited: false },
		{ label: "429", error: httpError(429, "auth.rate_limited"), rateLimited: true },
	])("keeps the session on a temporary $label refresh failure", async ({ error, rateLimited }) => {
		vi.stubGlobal("navigator", {});
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({
			refresh: async () => {
				throw error;
			},
			onLogout,
		});
		coordinator.setSession(SESSION);

		const outcome = await coordinator.refresh();

		expect(outcome).toMatchObject({
			status: "temporary",
			error,
			rateLimited,
			state: {
				accessToken: "access-old",
				refreshFailure: "transient",
				rateLimited,
			},
		});
		expect(onLogout).not.toHaveBeenCalled();
		expect(coordinator.getAccessToken()).toBe("access-old");
	});

	it("keeps the session on statusless transport and abort failures", async () => {
		vi.stubGlobal("navigator", {});
		for (const error of [
			new Error("transport failed"),
			new DOMException("Aborted", "AbortError"),
		]) {
			const onLogout = vi.fn();
			const coordinator = createSessionCoordinator({
				refresh: async () => {
					throw error;
				},
				onLogout,
			});
			coordinator.setSession(SESSION);

			const outcome = await coordinator.refresh();

			expect(outcome).toMatchObject({
				status: "temporary",
				error,
				rateLimited: false,
				state: { accessToken: "access-old", refreshFailure: "transient" },
			});
			expect(onLogout).not.toHaveBeenCalled();
		}
	});

	it("clears rate-limited state after a later successful refresh", async () => {
		vi.stubGlobal("navigator", {});
		const refresh = vi
			.fn()
			.mockRejectedValueOnce(httpError(429, "auth.rate_limited"))
			.mockResolvedValueOnce({ accessToken: "recovered", refreshToken: "refresh-next" });
		const coordinator = createSessionCoordinator({ refresh });
		coordinator.setSession(SESSION);

		await expect(coordinator.refresh()).resolves.toMatchObject({
			status: "temporary",
			rateLimited: true,
		});
		expect(coordinator.getState().rateLimited).toBe(true);

		await expect(coordinator.refresh()).resolves.toMatchObject({
			status: "success",
			accessToken: "recovered",
		});
		expect(coordinator.getState()).toMatchObject({
			refreshFailure: null,
			rateLimited: false,
			accessToken: "recovered",
		});
	});

	it("supports body-token mode, sends the stored refresh token, and rotates it", async () => {
		vi.stubGlobal("navigator", {});
		const contexts: Array<{
			accessToken: string | null;
			refreshToken: string | null;
			transport: string;
		}> = [];
		const refresh = vi.fn(async (context: (typeof contexts)[number]) => {
			contexts.push(context);
			return {
				accessToken: `access-${contexts.length}`,
				refreshToken: `refresh-${contexts.length}`,
			};
		});
		const coordinator = createSessionCoordinator({ refresh, transport: "body" });
		coordinator.setSession({ accessToken: "access-0", refreshToken: "refresh-0" });

		expect(coordinator.getRefreshToken()).toBe("refresh-0");
		await coordinator.refresh();
		await coordinator.refresh();

		expect(contexts).toEqual([
			{ accessToken: "access-0", refreshToken: "refresh-0", transport: "body" },
			{ accessToken: "access-1", refreshToken: "refresh-1", transport: "body" },
		]);
		expect(coordinator.getRefreshToken()).toBe("refresh-2");
	});

	it("clears the previous body refresh token when a replacement session omits it", async () => {
		vi.stubGlobal("navigator", {});
		const contexts: Array<string | null> = [];
		const refresh = vi.fn(async (context) => {
			contexts.push(context.refreshToken);
			return { accessToken: "b-access-refreshed", refreshToken: "b-refresh-rotated" };
		});
		const coordinator = createSessionCoordinator({ refresh, transport: "body" });

		await coordinator.login(async () => ({
			accessToken: "a-access",
			refreshToken: "a-refresh",
		}));
		expect(coordinator.getRefreshToken()).toBe("a-refresh");

		await coordinator.login(async () => ({ accessToken: "b-access" }));
		expect(coordinator.getRefreshToken()).toBeNull();

		await expect(coordinator.refresh()).resolves.toMatchObject({ status: "success" });
		expect(contexts).toEqual([null]);
		expect(coordinator.getRefreshToken()).toBe("b-refresh-rotated");
	});

	it("preserves the body refresh token when a same-session refresh omits it", async () => {
		vi.stubGlobal("navigator", {});
		const contexts: Array<string | null> = [];
		const refresh = vi.fn(async (context) => {
			contexts.push(context.refreshToken);
			return { accessToken: `access-${contexts.length}` };
		});
		const coordinator = createSessionCoordinator({ refresh, transport: "body" });
		coordinator.setSession({ accessToken: "access-0", refreshToken: "refresh-keep" });

		await expect(coordinator.refresh()).resolves.toMatchObject({ status: "success" });
		await expect(coordinator.refresh()).resolves.toMatchObject({ status: "success" });

		expect(contexts).toEqual(["refresh-keep", "refresh-keep"]);
		expect(coordinator.getRefreshToken()).toBe("refresh-keep");
	});

	it("keeps cookie-mode refresh tokens out of JavaScript and sends no body token", async () => {
		vi.stubGlobal("navigator", {});
		const contexts: Array<{
			accessToken: string | null;
			refreshToken: string | null;
			transport: string;
		}> = [];
		const coordinator = createSessionCoordinator({
			transport: "cookie",
			refresh: async (context) => {
				contexts.push(context);
				return { accessToken: "cookie-access", refreshToken: "response-refresh" };
			},
		});
		coordinator.setSession({ accessToken: "old", refreshToken: "login-refresh" });

		expect(coordinator.getRefreshToken()).toBeNull();
		expect(coordinator.getState().refreshToken).toBeNull();
		await coordinator.refresh();

		expect(contexts).toEqual([{ accessToken: "old", refreshToken: null, transport: "cookie" }]);
		expect(coordinator.getState().refreshToken).toBeNull();
	});

	it("keeps app types and routes in callbacks with custom token extraction", async () => {
		vi.stubGlobal("navigator", {});
		interface AppSession {
			access_token: string;
			refresh_token: string;
			expires_in: number;
			user: { id: string };
		}
		const coordinator = createSessionCoordinator<AppSession>({
			transport: "body",
			extractTokens: (session) => ({
				accessToken: session.access_token,
				refreshToken: session.refresh_token,
				expiresIn: session.expires_in,
			}),
			refresh: async () => ({
				access_token: "refreshed",
				refresh_token: "refreshed-refresh",
				expires_in: 120,
				user: { id: "user-refresh" },
			}),
		});

		const loginResult = await coordinator.login(async () => ({
			access_token: "logged-in",
			refresh_token: "logged-in-refresh",
			expires_in: 120,
			user: { id: "user-login" },
		}));
		expect(loginResult.user.id).toBe("user-login");
		expect(coordinator.getAccessToken()).toBe("logged-in");

		const outcome = await coordinator.refresh();
		expect(outcome.status).toBe("success");
		if (outcome.status === "success") {
			expect(outcome.result.user.id).toBe("user-refresh");
		}
		expect(coordinator.getAccessToken()).toBe("refreshed");
		expect(coordinator.getRefreshToken()).toBe("refreshed-refresh");
	});

	it("ignores a late refresh success after logout", async () => {
		vi.stubGlobal("navigator", {});
		const started = deferred<void>();
		const finishRefresh = deferred<SessionTokens>();
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({
			refresh: async () => {
				started.resolve();
				return finishRefresh.promise;
			},
			onLogout,
		});
		coordinator.setSession(SESSION);

		const pendingRefresh = coordinator.refresh();
		await started.promise;
		await coordinator.logout();
		finishRefresh.resolve({ accessToken: "stale-access", refreshToken: "stale-refresh" });

		await expect(pendingRefresh).resolves.toMatchObject({ status: "stale" });
		expect(coordinator.getState()).toMatchObject({
			accessToken: null,
			refreshToken: null,
			refreshFailure: null,
		});
		expect(onLogout).toHaveBeenCalledTimes(1);
		expect(onLogout).toHaveBeenCalledWith({ reason: "logout" });
	});

	it("ignores a late refresh success after a replacement login", async () => {
		vi.stubGlobal("navigator", {});
		const started = deferred<void>();
		const finishRefresh = deferred<SessionTokens>();
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({
			transport: "body",
			refresh: async () => {
				started.resolve();
				return finishRefresh.promise;
			},
			onLogout,
		});
		coordinator.setSession(SESSION);

		const pendingRefresh = coordinator.refresh();
		await started.promise;
		const loginResult = await coordinator.login(async () => ({
			accessToken: "login-access",
			refreshToken: "login-refresh",
		}));
		finishRefresh.resolve({ accessToken: "stale-access", refreshToken: "stale-refresh" });

		expect(loginResult.accessToken).toBe("login-access");
		await expect(pendingRefresh).resolves.toMatchObject({ status: "stale" });
		expect(coordinator.getAccessToken()).toBe("login-access");
		expect(coordinator.getRefreshToken()).toBe("login-refresh");
		expect(coordinator.getState().refreshFailure).toBeNull();
		expect(onLogout).not.toHaveBeenCalled();
	});

	it("ignores a late refresh refusal after login replacement or logout", async () => {
		vi.stubGlobal("navigator", {});
		const started = deferred<void>();
		const finishRefresh = deferred<SessionTokens>();
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({
			refresh: async () => {
				started.resolve();
				return finishRefresh.promise;
			},
			onLogout,
		});
		coordinator.setSession(SESSION);

		const pendingRefresh = coordinator.refresh();
		await started.promise;
		coordinator.setSession({ accessToken: "replacement", refreshToken: "replacement-refresh" });
		finishRefresh.reject(httpError(401, "auth.session_revoked"));

		await expect(pendingRefresh).resolves.toMatchObject({ status: "stale" });
		expect(coordinator.getAccessToken()).toBe("replacement");
		expect(coordinator.getState().refreshFailure).toBeNull();
		expect(onLogout).not.toHaveBeenCalled();
	});

	it("keeps logout authoritative across a failed login and ignores refresh during logout", async () => {
		vi.stubGlobal("navigator", {});
		const logoutRequest = deferred<void>();
		const onLogout = vi.fn();
		const refresh = vi.fn(async () => ({ accessToken: "too-late" }));
		const coordinator = createSessionCoordinator({ refresh, onLogout });
		coordinator.setSession(SESSION);

		const logoutPromise = coordinator.logout(() => logoutRequest.promise);
		await expect(
			coordinator.login(async () => {
				throw new Error("bad login");
			}),
		).rejects.toThrow("bad login");
		await expect(coordinator.refresh()).resolves.toMatchObject({ status: "stale" });
		await expect(coordinator.getTokenProvider()()).resolves.toBeNull();

		logoutRequest.resolve();
		await logoutPromise;

		expect(refresh).not.toHaveBeenCalled();
		expect(coordinator.getAccessToken()).toBeNull();
		expect(onLogout).toHaveBeenCalledTimes(1);
		expect(onLogout).toHaveBeenCalledWith({ reason: "logout" });
	});

	it("lets a successful replacement login survive a pending logout", async () => {
		vi.stubGlobal("navigator", {});
		const logoutRequest = deferred<void>();
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({ transport: "body", onLogout });
		coordinator.setSession(SESSION);

		const logoutPromise = coordinator.logout(() => logoutRequest.promise);
		await coordinator.login(async () => ({
			accessToken: "replacement-access",
			refreshToken: "replacement-refresh",
		}));
		logoutRequest.resolve();
		await logoutPromise;

		expect(coordinator.getAccessToken()).toBe("replacement-access");
		expect(coordinator.getRefreshToken()).toBe("replacement-refresh");
		expect(coordinator.getState().refreshFailure).toBeNull();
		expect(onLogout).not.toHaveBeenCalled();
	});

	it("does not let a slow or missing Web Lock block login or logout", async () => {
		vi.stubGlobal("navigator", {
			locks: { request: vi.fn(() => new Promise(() => undefined)) },
		});
		const refresh = vi.fn(async () => ({ accessToken: "unreachable" }));
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({ refresh, onLogout });
		coordinator.setSession(SESSION);

		const pendingRefresh = coordinator.refresh();
		const loginResult = await coordinator.login(async () => ({
			accessToken: "login-during-stuck-lock",
		}));
		expect(loginResult.accessToken).toBe("login-during-stuck-lock");
		await expect(pendingRefresh).resolves.toMatchObject({ status: "stale" });
		expect(refresh).not.toHaveBeenCalled();

		const pendingLogoutRefresh = coordinator.refresh();
		await coordinator.logout();
		await expect(pendingLogoutRefresh).resolves.toMatchObject({ status: "stale" });
		expect(coordinator.getAccessToken()).toBeNull();
		expect(onLogout).toHaveBeenCalledTimes(1);
	});

	it("restores with initialize without calling onLogout on refusal", async () => {
		vi.stubGlobal("navigator", {});
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({
			refresh: async () => {
				throw httpError(401, "auth.session_revoked");
			},
			onLogout,
		});

		const outcome = await coordinator.initialize();
		expect(outcome).toMatchObject({ status: "revoked" });
		expect(onLogout).not.toHaveBeenCalled();
		expect(coordinator.getState().refreshFailure).toBe("revoked");
	});

	it("owns expiry and refreshes proactively through the token provider", async () => {
		vi.stubGlobal("navigator", {});
		let clock = 1_000;
		const refresh = vi.fn(async () => ({ accessToken: "fresh", expiresIn: 120 }));
		const coordinator = createSessionCoordinator({
			now: () => clock,
			refreshBufferSeconds: 60,
			refresh,
		});
		coordinator.setSession({ accessToken: "initial", refreshToken: "refresh-1", expiresIn: 120 });

		expect(coordinator.isAuthenticated()).toBe(true);
		expect(coordinator.isExpired(60)).toBe(false);

		clock += 70_000;
		expect(coordinator.isExpired(60)).toBe(true);
		await expect(coordinator.getTokenProvider()()).resolves.toBe("fresh");
		expect(refresh).toHaveBeenCalledTimes(1);
	});

	it("clears a synchronously failed refresh promise so a later explicit operation can run", async () => {
		vi.stubGlobal("navigator", {});
		let clock = 1_000;
		const coordinator = createSessionCoordinator({
			now: () => clock,
			refreshBufferSeconds: 60,
		});
		coordinator.setSession({ accessToken: "expired", refreshToken: "refresh-1", expiresIn: 120 });

		clock += 130_000;
		await expect(coordinator.getTokenProvider()()).resolves.toBeNull();

		const operation = vi.fn(async () => ({
			accessToken: "recovered",
			refreshToken: "refresh-2",
			expiresIn: 120,
		}));
		const outcome = await coordinator.refresh(operation);

		expect(operation).toHaveBeenCalledTimes(1);
		expect(outcome).toMatchObject({ status: "success", accessToken: "recovered" });
		expect(coordinator.getAccessToken()).toBe("recovered");
	});

	it("returns no token for an expired temporary failure but keeps the session", async () => {
		vi.stubGlobal("navigator", {});
		let clock = 1_000;
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({
			now: () => clock,
			refreshBufferSeconds: 60,
			refresh: async () => {
				throw httpError(503, "infra.unavailable");
			},
			onLogout,
		});
		coordinator.setSession({ accessToken: "initial", refreshToken: "refresh-1", expiresIn: 120 });

		clock += 130_000;
		await expect(coordinator.getTokenProvider()()).resolves.toBeNull();
		expect(coordinator.getAccessToken()).toBe("initial");
		expect(coordinator.getState()).toMatchObject({
			refreshFailure: "transient",
			rateLimited: false,
		});
		expect(onLogout).not.toHaveBeenCalled();
	});

	it("notifies subscribers with immutable snapshots", async () => {
		vi.stubGlobal("navigator", {});
		const coordinator = createSessionCoordinator();
		const seen: SessionState[] = [];
		const unsubscribe = coordinator.subscribe((state) => seen.push(state));

		coordinator.setSession(SESSION);
		unsubscribe();
		await coordinator.logout();

		expect(seen[0].accessToken).toBeNull();
		expect(seen[1].accessToken).toBe("access-old");
		expect(seen).toHaveLength(2);
	});

	it("throws when configuring a browser-wide coordinator during SSR", () => {
		expect(typeof window).toBe("undefined");
		const coordinator = createSessionCoordinator();
		expect(() =>
			configureSessionCoordinator(coordinator, { origins: ["https://api.test"] }),
		).toThrow(/SSR/);
		expect(getSessionCoordinator()).toBeNull();
	});

	it("treats the first sessionId seen on refresh as success, not replacement", async () => {
		vi.stubGlobal("navigator", {});
		const onSessionReplaced = vi.fn();
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({
			refresh: async () => ({
				accessToken: "access-1",
				sessionId: "sess-a",
			}),
			onSessionReplaced,
			onLogout,
		});
		coordinator.setSession({ accessToken: "access-0" });

		const outcome = await coordinator.refresh();

		expect(outcome).toMatchObject({ status: "success", accessToken: "access-1" });
		expect(coordinator.getSessionId()).toBe("sess-a");
		expect(coordinator.getState().sessionId).toBe("sess-a");
		expect(onSessionReplaced).not.toHaveBeenCalled();
		expect(onLogout).not.toHaveBeenCalled();
	});

	it("keeps the same session and preserves known sessionId when refresh omits it", async () => {
		vi.stubGlobal("navigator", {});
		const onSessionReplaced = vi.fn();
		const refresh = vi
			.fn()
			.mockResolvedValueOnce({ accessToken: "access-1", sessionId: "sess-a" })
			.mockResolvedValueOnce({ accessToken: "access-2" });
		const coordinator = createSessionCoordinator({ refresh, onSessionReplaced });
		coordinator.setSession({ accessToken: "access-0", sessionId: "sess-a" });
		const initialGeneration = coordinator.getSessionGeneration();

		await expect(coordinator.refresh()).resolves.toMatchObject({
			status: "success",
			accessToken: "access-1",
		});
		await expect(coordinator.refresh()).resolves.toMatchObject({
			status: "success",
			accessToken: "access-2",
		});

		expect(coordinator.getSessionId()).toBe("sess-a");
		expect(coordinator.getSessionGeneration()).toBe(initialGeneration);
		expect(onSessionReplaced).not.toHaveBeenCalled();
	});

	it("reports replaced session, bumps generation, holds new tokens, and notifies callback", async () => {
		vi.stubGlobal("navigator", {});
		const onSessionReplaced = vi.fn();
		const onLogout = vi.fn();
		const refresh = vi.fn(async () => ({
			accessToken: "user-b-access",
			sessionId: "sess-b",
			expiresIn: 300,
		}));
		const coordinator = createSessionCoordinator({
			transport: "body",
			refresh,
			onSessionReplaced,
			onLogout,
		});
		coordinator.setSession({
			accessToken: "user-a-access",
			refreshToken: "user-a-refresh",
			sessionId: "sess-a",
		});
		const oldGeneration = coordinator.getSessionGeneration();

		const [one, two] = await Promise.all([coordinator.refresh(), coordinator.refresh()]);

		expect(refresh).toHaveBeenCalledTimes(1);
		expect(one).toMatchObject({
			status: "replaced",
			previousSessionId: "sess-a",
			sessionId: "sess-b",
			accessToken: "user-b-access",
			state: {
				accessToken: "user-b-access",
				refreshToken: null,
				sessionId: "sess-b",
				refreshFailure: null,
				rateLimited: false,
			},
		});
		expect(two).toBe(one);
		expect(coordinator.getSessionGeneration()).toBeGreaterThan(oldGeneration);
		expect(coordinator.getAccessToken()).toBe("user-b-access");
		expect(coordinator.getRefreshToken()).toBeNull();
		expect(coordinator.getSessionId()).toBe("sess-b");
		expect(onSessionReplaced).toHaveBeenCalledTimes(1);
		expect(onSessionReplaced).toHaveBeenCalledWith({
			previousSessionId: "sess-a",
			sessionId: "sess-b",
			result: { accessToken: "user-b-access", sessionId: "sess-b", expiresIn: 300 },
			tokens: { accessToken: "user-b-access", sessionId: "sess-b", expiresIn: 300 },
		});
		expect(onLogout).not.toHaveBeenCalled();
	});

	it("keeps the replaced outcome and new session state if onSessionReplaced throws", async () => {
		vi.stubGlobal("navigator", {});
		const coordinator = createSessionCoordinator({
			refresh: async () => ({
				accessToken: "user-b-access",
				sessionId: "sess-b",
			}),
			onSessionReplaced: () => {
				throw new Error("reload failed");
			},
		});
		coordinator.setSession({ accessToken: "user-a-access", sessionId: "sess-a" });

		await expect(coordinator.refresh()).resolves.toMatchObject({
			status: "replaced",
			previousSessionId: "sess-a",
			sessionId: "sess-b",
			accessToken: "user-b-access",
		});
		expect(coordinator.getAccessToken()).toBe("user-b-access");
		expect(coordinator.getSessionId()).toBe("sess-b");
		expect(coordinator.getState().refreshFailure).toBeNull();
	});

	it("makes parallel proactive token provider callers return null when sessionId changes", async () => {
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
			accessToken: "user-a-access",
			sessionId: "sess-a",
			expiresIn: 120,
		});

		clock += 130_000;
		const provider = coordinator.getTokenProvider();
		const p1 = provider();
		const p2 = provider();
		finishRefresh.resolve({
			accessToken: "user-b-access",
			sessionId: "sess-b",
			expiresIn: 120,
		});

		await expect(Promise.all([p1, p2])).resolves.toEqual([null, null]);
		expect(coordinator.getAccessToken()).toBe("user-b-access");
		expect(coordinator.getSessionId()).toBe("sess-b");
		expect(onSessionReplaced).toHaveBeenCalledTimes(1);
	});

	it("clears sessionId on logout and does not treat explicit login or post-logout init as replacement", async () => {
		vi.stubGlobal("navigator", {});
		const onSessionReplaced = vi.fn();
		const coordinator = createSessionCoordinator({
			refresh: async () => ({ accessToken: "init-b", sessionId: "sess-b" }),
			onSessionReplaced,
		});

		coordinator.setSession({ accessToken: "a", sessionId: "sess-a" });
		await coordinator.login(async () => ({ accessToken: "b", sessionId: "sess-b" }));
		expect(onSessionReplaced).not.toHaveBeenCalled();

		await coordinator.logout();
		expect(coordinator.getSessionId()).toBeNull();

		const outcome = await coordinator.initialize();
		expect(outcome).toMatchObject({ status: "success", accessToken: "init-b" });
		expect(coordinator.getSessionId()).toBe("sess-b");
		expect(onSessionReplaced).not.toHaveBeenCalled();
	});

	it("bounds Web Lock wait to 10s by default and refreshes without running twice if lock later releases", async () => {
		vi.useFakeTimers();
		try {
			let capturedSignal: AbortSignal | undefined;
			let capturedCallback: (() => Promise<unknown>) | undefined;
			let abortedOnTimeout = false;
			const locks = {
				request: vi.fn(
					(_name: string, options: { signal?: AbortSignal }, cb: () => Promise<unknown>) => {
						capturedSignal = options.signal;
						capturedCallback = cb;
						return new Promise(() => {
							options.signal?.addEventListener("abort", () => {
								abortedOnTimeout = true;
							});
						});
					},
				),
			};
			vi.stubGlobal("navigator", { locks });

			const refresh = vi.fn(async () => ({ accessToken: "unlocked-access" }));
			const coordinator = createSessionCoordinator({ refresh });
			coordinator.setSession(SESSION);

			const pending = coordinator.refresh();
			await vi.advanceTimersByTimeAsync(9_999);
			expect(refresh).not.toHaveBeenCalled();
			expect(abortedOnTimeout).toBe(false);

			await vi.advanceTimersByTimeAsync(1);
			await expect(pending).resolves.toMatchObject({
				status: "success",
				accessToken: "unlocked-access",
			});
			expect(refresh).toHaveBeenCalledTimes(1);
			expect(capturedSignal?.aborted).toBe(true);
			expect(abortedOnTimeout).toBe(true);

			// Even if the browser ignores the abort and invokes the lock callback later,
			// refresh must not run a second time.
			await capturedCallback?.();
			expect(refresh).toHaveBeenCalledTimes(1);
		} finally {
			vi.useRealTimers();
		}
	});

	it("supports configurable lockWaitTimeoutMs and does not cut short a refresh that already started", async () => {
		vi.useFakeTimers();
		try {
			const finishRefresh = deferred<SessionTokens>();
			const locks = {
				request: vi.fn((_name: string, _options: unknown, cb: () => Promise<unknown>) => cb()),
			};
			vi.stubGlobal("navigator", { locks });

			const refresh = vi.fn(() => finishRefresh.promise);
			const coordinator = createSessionCoordinator({
				lockWaitTimeoutMs: 50,
				refresh,
			});
			coordinator.setSession(SESSION);

			const pending = coordinator.refresh();
			await vi.advanceTimersByTimeAsync(200);
			expect(refresh).toHaveBeenCalledTimes(1);

			finishRefresh.resolve({ accessToken: "slow-but-started" });
			await expect(pending).resolves.toMatchObject({
				status: "success",
				accessToken: "slow-but-started",
			});
		} finally {
			vi.useRealTimers();
		}
	});

	it("cancels a bounded lock wait on login or logout without running the stale refresh after timeout", async () => {
		vi.useFakeTimers();
		try {
			const locks = {
				request: vi.fn((_name: string, options: { signal?: AbortSignal }) => {
					return new Promise((_resolve, reject) => {
						options.signal?.addEventListener("abort", () => {
							reject(new DOMException("Aborted", "AbortError"));
						});
					});
				}),
			};
			vi.stubGlobal("navigator", { locks });

			const refresh = vi.fn(async () => ({ accessToken: "should-not-run" }));
			const coordinator = createSessionCoordinator({
				lockWaitTimeoutMs: 50,
				refresh,
			});
			coordinator.setSession(SESSION);

			const pending = coordinator.refresh();
			await coordinator.login(async () => ({ accessToken: "logged-in" }));
			await vi.advanceTimersByTimeAsync(200);

			await expect(pending).resolves.toMatchObject({ status: "stale" });
			expect(refresh).not.toHaveBeenCalled();
			expect(coordinator.getAccessToken()).toBe("logged-in");
		} finally {
			vi.useRealTimers();
		}
	});

	it("rejects negative, non-finite, or overflowing lockWaitTimeoutMs", () => {
		expect(() => createSessionCoordinator({ lockWaitTimeoutMs: -1 })).toThrow();
		expect(() => createSessionCoordinator({ lockWaitTimeoutMs: Number.NaN })).toThrow();
		expect(() =>
			createSessionCoordinator({ lockWaitTimeoutMs: Number.POSITIVE_INFINITY }),
		).toThrow();
		expect(() => createSessionCoordinator({ lockWaitTimeoutMs: 2_147_483_648 })).toThrow();
	});

	it("releases callers as stale when login or logout runs after a locked refresh has started", async () => {
		const locks = {
			request: vi.fn((_name: string, _options: unknown, cb: () => Promise<unknown>) => cb()),
		};
		vi.stubGlobal("navigator", { locks });

		const started = deferred<void>();
		const refresh = vi.fn(() => {
			started.resolve();
			return new Promise<SessionTokens>(() => undefined);
		});
		const onLogout = vi.fn();
		const coordinator = createSessionCoordinator({ refresh, onLogout });
		coordinator.setSession(SESSION);

		const pendingLoginRefresh = coordinator.refresh();
		await started.promise;
		await coordinator.login(async () => ({ accessToken: "logged-in-after-start" }));
		await expect(pendingLoginRefresh).resolves.toMatchObject({ status: "stale" });
		expect(coordinator.getAccessToken()).toBe("logged-in-after-start");

		const secondStarted = deferred<void>();
		refresh.mockImplementationOnce(() => {
			secondStarted.resolve();
			return new Promise<SessionTokens>(() => undefined);
		});
		const pendingLogoutRefresh = coordinator.refresh();
		await secondStarted.promise;
		await coordinator.logout();
		await expect(pendingLogoutRefresh).resolves.toMatchObject({ status: "stale" });
		expect(coordinator.getAccessToken()).toBeNull();
		expect(onLogout).toHaveBeenCalledTimes(1);
		expect(onLogout).toHaveBeenCalledWith({ reason: "logout" });
	});

	it("releases callers as stale when login runs after a timed-out unlocked refresh has started", async () => {
		vi.useFakeTimers();
		try {
			const locks = {
				request: vi.fn(() => new Promise(() => undefined)),
			};
			vi.stubGlobal("navigator", { locks });

			const started = deferred<void>();
			const refresh = vi.fn(() => {
				started.resolve();
				return new Promise<SessionTokens>(() => undefined);
			});
			const coordinator = createSessionCoordinator({ lockWaitTimeoutMs: 25, refresh });
			coordinator.setSession(SESSION);

			const pending = coordinator.refresh();
			await vi.advanceTimersByTimeAsync(25);
			await started.promise;

			await coordinator.login(async () => ({ accessToken: "logged-in-after-unlocked-start" }));
			await expect(pending).resolves.toMatchObject({ status: "stale" });
			expect(coordinator.getAccessToken()).toBe("logged-in-after-unlocked-start");
		} finally {
			vi.useRealTimers();
		}
	});
});
