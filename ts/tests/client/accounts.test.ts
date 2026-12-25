import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createAccountsClient, type AccountsClientOptions } from "../../src/client/accounts";

const paths = {
	csrfToken: "/auth/csrf",
	refresh: "/auth/refresh",
	signOut: "/auth/out",
	signOutEverywhere: "/auth/out/all",
	passwordSignIn: "/auth/in",
	emailEntryStart: "/auth/entry",
	raiseByAuthenticator: "/auth/raise",
	passkeyRemove: "DELETE /auth/keys/{id}",
	passwordChange: "/auth/password",
	endSession: "DELETE /auth/sessions/{id}",
	methods: "/auth/methods",
	emailChangeStart: "/auth/email",
};

function signedIn(token: string) {
	return {
		access_token: token,
		access_token_expires_at: new Date(Date.now() + 900_000).toISOString(),
		refresh_token_expires_at: "2030-01-01T00:00:00Z",
		refresh_token: "never for a page",
		session_id: "session-1",
		user: { id: "user-1", email: "robin@acme.example", email_verified: true },
		roles: ["member"],
		second_factor: { enrolled: false, proved_at: null, until: null },
		shop: "Acme",
	};
}

type Answer = { status?: number; data?: unknown; code?: string; headers?: Record<string, string> };
type Asked = { method: string; path: string; headers: Headers; body: any };

/** A server that answers each path in turn, and the calls it got. */
function server(answers: Record<string, Answer | ((asked: Asked) => Answer | Promise<Answer>)>) {
	const calls: Asked[] = [];
	const fetch = async (url: RequestInfo | URL, init: RequestInit = {}) => {
		const asked = {
			method: init.method ?? "GET",
			path: String(url).replace("https://api.acme.example", ""),
			headers: new Headers(init.headers),
			body: init.body ? JSON.parse(init.body as string) : undefined,
		};
		calls.push(asked);
		const found = answers[asked.path] ?? { status: 404, code: "test.no_route" };
		const {
			status = 200,
			data,
			code,
			headers,
		} = await (typeof found === "function" ? found(asked) : found);
		const body = code ? { error: { code, message: "No." } } : { data };
		return new Response(status === 204 ? null : JSON.stringify(body), {
			status,
			headers: { "content-type": "application/json", ...headers },
		});
	};
	const client = (more: Partial<AccountsClientOptions<{ shop: string }>> = {}) =>
		createAccountsClient<{ shop: string }>({
			baseUrl: "https://api.acme.example",
			paths,
			fetch: fetch as typeof globalThis.fetch,
			...more,
		});
	return { calls, client, asked: () => calls.map(({ method, path }) => `${method} ${path}`) };
}

const PASSWORD = { email: "robin@acme.example", password: "a green bicycle" };
const csrf = { data: { csrf_token: "csrf-1" } };

beforeEach(() => vi.stubGlobal("window", {}));
afterEach(() => vi.unstubAllGlobals());

describe("client/accounts", () => {
	it("signs in, and tells the app who it is without a token", async () => {
		const { client, calls } = server({
			"/auth/in": { data: { status: "signed_in", ...signedIn("access-1") } },
		});
		const onChange = vi.fn();
		const accounts = client({ onChange });
		const reply = await accounts.passwordSignIn(PASSWORD);
		expect(reply).toMatchObject({ status: "signed_in", shop: "Acme", session_id: "session-1" });
		expect(JSON.stringify([reply, onChange.mock.calls])).not.toMatch(/access-1|never for a page/);
		expect(onChange).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ shop: "Acme" }));
		expect(accounts.session.getAccessToken()).toBe("access-1");
		expect(accounts.session.getSessionId()).toBe("session-1");
		expect(calls[0].body).toEqual(PASSWORD);
		expect(calls[0].headers.has("authorization")).toBe(false);
	});

	it("puts IDs in the path, sends the method given and the version read", async () => {
		const { client, calls } = server({
			"/auth/in": { data: { status: "signed_in", ...signedIn("access-1") } },
			"/auth/keys/a%2Fb": { status: 204 },
			"/auth/methods": { data: { methods: [] }, headers: { etag: '"7"' } },
			"/auth/email": { data: { challenge_id: "c", expires_at: "" } },
		});
		const accounts = client();
		await accounts.passwordSignIn(PASSWORD);
		await accounts.passkeyRemove({ id: "a/b", proof_id: "proof" });
		const { etag } = await accounts.methods();
		await accounts.emailChangeStart({ email: "new@acme.example", proof_id: "proof", etag });
		const [, remove, methods, change] = calls;
		expect(remove).toMatchObject({ method: "DELETE", body: { proof_id: "proof" } });
		expect(remove.headers.get("authorization")).toBe("Bearer access-1");
		expect(methods).toMatchObject({ method: "GET", body: undefined });
		expect(change.headers.get("if-match")).toBe('"7"');
		expect(change.body).toEqual({ email: "new@acme.example", proof_id: "proof" });
	});

	it("gives the shared code for a renamed one, on that handler only, and the wait", async () => {
		const old = { status: 429, code: "login.slow_down", headers: { "retry-after": "90" } };
		const { client } = server({ "/auth/in": old, "/auth/entry": old });
		const accounts = client({
			renames: { passwordSignIn: { "login.slow_down": "auth.rate_limited" } },
		});
		await expect(accounts.passwordSignIn(PASSWORD)).rejects.toMatchObject({
			code: "auth.rate_limited",
			status: 429,
			retryAfter: 90,
			message: "No.",
		});
		await expect(accounts.emailEntryStart({ email: "" })).rejects.toMatchObject({
			code: "login.slow_down",
		});
	});

	it("says so when the app gave no path", async () => {
		const accounts = server({}).client();
		await expect(accounts.googleStart()).rejects.toThrow("No path was given for googleStart");
	});

	it("signs nobody in when the person left first", async () => {
		const left = new AbortController();
		const { client } = server({
			"/auth/in": () => {
				left.abort();
				return { data: { status: "signed_in", ...signedIn("access-1") } };
			},
		});
		const accounts = client();
		const late = accounts.passwordSignIn(PASSWORD, { signal: left.signal });
		await expect(late).rejects.toMatchObject({ code: "aborted" });
		expect(accounts.session.getAccessToken()).toBeNull();
	});

	it("refreshes with a new CSRF token each time", async () => {
		let made = 0;
		const { client, calls } = server({
			"/auth/csrf": () => ({ data: { csrf_token: `csrf-${(made += 1)}` } }),
			"/auth/refresh": () => ({ data: signedIn(`access-${made}`) }),
		});
		const onChange = vi.fn();
		const accounts = client({ onChange });
		expect(await accounts.session.initialize()).toMatchObject({ status: "success" });
		await accounts.session.refresh();
		const sent = calls.filter(({ path }) => path === "/auth/refresh");
		expect(sent.map(({ headers }) => headers.get("x-csrf-token"))).toEqual(["csrf-1", "csrf-2"]);
		expect(accounts.session.getAccessToken()).toBe("access-2");
		expect(onChange).toHaveBeenCalledTimes(2);
	});

	it("tells the app once when refresh replaces a revoked session", async () => {
		let refreshes = 0;
		const { client } = server({
			"/auth/in": { data: { status: "signed_in", ...signedIn("old") } },
			"/auth/csrf": csrf,
			"/auth/refresh": () =>
				++refreshes === 1
					? { status: 401, code: "auth.session_revoked" }
					: {
							data: {
								...signedIn("new"),
								session_id: "session-2",
								user: { id: "pat", email: "pat@acme.example", email_verified: true },
							},
						},
		});
		const onChange = vi.fn();
		const accounts = client({ onChange });
		await accounts.passwordSignIn(PASSWORD);
		expect((await accounts.session.refresh()).status).toBe("revoked");
		expect((await accounts.session.refresh()).status).toBe("replaced");
		expect(onChange).toHaveBeenCalledTimes(3);
		expect(onChange).toHaveBeenLastCalledWith(
			expect.objectContaining({ user: expect.objectContaining({ id: "pat" }) }),
		);
	});

	it("raises the same session, and finishes even if the person left", async () => {
		const left = new AbortController();
		const { client } = server({
			"/auth/in": { data: { status: "signed_in", ...signedIn("access-1") } },
			"/auth/raise": () => {
				left.abort();
				return { data: signedIn("access-2") };
			},
		});
		const accounts = client();
		await accounts.passwordSignIn(PASSWORD);
		const generation = accounts.session.getSessionGeneration();
		await accounts.raiseByAuthenticator({ code: "123456" }, { signal: left.signal });
		expect(accounts.session.getAccessToken()).toBe("access-2");
		expect(accounts.session.getSessionGeneration()).toBe(generation);
	});

	it("keeps the session ID across a refresh and a raise, so a note tied to it stays valid", async () => {
		const { client } = server({
			"/auth/csrf": csrf,
			"/auth/in": { data: { status: "signed_in", ...signedIn("access-1") } },
			"/auth/refresh": { data: signedIn("access-2") },
			"/auth/raise": { data: signedIn("access-3") },
		});
		const accounts = client();
		await accounts.passwordSignIn(PASSWORD);
		expect(accounts.session.getSessionId()).toBe("session-1");
		expect((await accounts.session.refresh()).status).toBe("success");
		expect(accounts.session.getAccessToken()).toBe("access-2");
		expect(accounts.session.getSessionId()).toBe("session-1");
		await accounts.raiseByAuthenticator({ code: "123456" });
		expect(accounts.session.getAccessToken()).toBe("access-3");
		expect(accounts.session.getSessionId()).toBe("session-1");
	});

	it("forgets the session after what ends it on the server", async () => {
		const { client, asked } = server({
			"/auth/in": { data: { status: "signed_in", ...signedIn("access-1") } },
			"/auth/password": { status: 204 },
			"/auth/out/all": { status: 204 },
			"/auth/sessions/session-1": { status: 204 },
			"/auth/sessions/session-2": { status: 204 },
		});
		const onChange = vi.fn();
		const accounts = client({ onChange });
		const token = () => accounts.session.getAccessToken();

		await accounts.passwordSignIn(PASSWORD);
		await accounts.endSession({ id: "session-2" });
		await accounts.signOutEverywhere({ keep_this: true });
		expect(token()).toBe("access-1");
		for (const end of [
			() => accounts.endSession({ id: "session-1" }),
			() => accounts.signOutEverywhere({}),
			() => accounts.passwordChange({ password: "new", current_password: "old" }),
		]) {
			await accounts.passwordSignIn(PASSWORD);
			await end();
			expect(token()).toBeNull();
			expect(onChange).toHaveBeenLastCalledWith(null);
		}
		// The server cleared the cookies, so there is nothing left to sign out of.
		expect(asked()).not.toContain("POST /auth/out");
	});

	it.each([
		["ends it", { status: 204 }, null],
		["found it over already", { status: 401, code: "auth.invalid_token" }, null],
		["could not", { status: 503, code: "server.down" }, "server.down"],
	])("signs out here whether the server %s", async (_, answer, refused) => {
		const { client, calls } = server({
			"/auth/in": { data: { status: "signed_in", ...signedIn("access-1") } },
			"/auth/csrf": csrf,
			"/auth/out": answer,
		});
		const accounts = client();
		await accounts.passwordSignIn(PASSWORD);
		const code = await accounts.signOut().then(
			() => null,
			(error) => error.code,
		);
		expect(code).toBe(refused);
		expect(accounts.session.getAccessToken()).toBeNull();
		expect(calls.at(-1)?.headers.get("x-csrf-token")).toBe("csrf-1");
	});
});
