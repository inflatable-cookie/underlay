import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { UnderlayHttpError } from "../../src/client/errors";
import { createSessionCoordinator, type SessionTokens } from "../../src/client/session";

beforeEach(() => vi.stubGlobal("window", {}));
afterEach(() => vi.unstubAllGlobals());

const refused = (status: number, code: string) =>
	new UnderlayHttpError(status, "No.", { error: { code, message: "No." } });

function signedIn(refresh = async (): Promise<SessionTokens> => ({ accessToken: "refreshed" })) {
	const session = createSessionCoordinator({ refresh });
	session.setSession({ accessToken: "first" });
	return session;
}

it("puts new tokens in the same session", async () => {
	const session = signedIn();
	const generation = session.getSessionGeneration();
	await session.renew(async (token) => ({ accessToken: `${token}, raised` }));
	expect(session.getAccessToken()).toBe("first, raised");
	expect(session.getSessionGeneration()).toBe(generation);
});

it("leaves the session as it was for null, and for a refusal", async () => {
	const session = signedIn();
	await session.renew(async () => null);
	const no = refused(422, "auth.2fa_invalid");
	await expect(session.renew(() => Promise.reject(no))).rejects.toBe(no);
	expect(session.getAccessToken()).toBe("first");
});

it("refreshes and tries once more after a 401", async () => {
	const session = signedIn();
	const tried: string[] = [];
	const no = refused(401, "auth.invalid_token");
	const operation = async (token: string) => {
		tried.push(token);
		throw no;
	};
	await expect(session.renew(operation)).rejects.toBe(no);
	expect(tried).toEqual(["first", "refreshed"]);
});

it.each(["revoked", "replaced"])(
	"reports session_changed when its refresh is %s",
	async (ending) => {
		const session = createSessionCoordinator({
			refresh: async () => {
				if (ending === "revoked") throw refused(401, "auth.session_revoked");
				return { accessToken: "new", sessionId: "new" };
			},
		});
		session.setSession({ accessToken: "old", sessionId: "old" });
		const operation = vi.fn(async () => {
			throw refused(401, "auth.invalid_token");
		});
		await expect(session.renew(operation)).rejects.toMatchObject({ code: "session_changed" });
		expect(operation).toHaveBeenCalledOnce();
	},
);

it.each([
	["with", undefined],
	["without", {}],
])("does not bring back a session that ended meanwhile, %s Web Locks", async (_, browser) => {
	if (browser) vi.stubGlobal("navigator", browser);
	const session = signedIn();
	const { promise, resolve } = Promise.withResolvers<SessionTokens>();
	const operation = vi.fn(() => promise);
	const raise = session.renew(operation);
	await vi.waitFor(() => expect(operation).toHaveBeenCalled());
	session.logout();
	resolve({ accessToken: "too late" });
	await expect(raise).rejects.toMatchObject({ code: "session_changed" });
	expect(session.getAccessToken()).toBeNull();
	await expect(session.renew(() => promise)).rejects.toMatchObject({ code: "session_changed" });
});

it("takes turns with a refresh", async () => {
	const order: string[] = [];
	const queue = { last: Promise.resolve() as Promise<unknown> };
	vi.stubGlobal("navigator", {
		locks: {
			request: (_: string, second: unknown, third?: unknown) => {
				const work = (third ?? second) as () => Promise<unknown>;
				return (queue.last = queue.last.then(work, work));
			},
		},
	});
	const slow = (name: string) => async () => {
		order.push(`${name} starts`);
		await new Promise((resolve) => setTimeout(resolve, 5));
		order.push(`${name} ends`);
		return { accessToken: name };
	};
	const session = signedIn(slow("refresh"));
	await Promise.all([session.refresh(), session.renew(slow("raise"))]);
	expect(order).toEqual(["refresh starts", "refresh ends", "raise starts", "raise ends"]);
	expect(session.getAccessToken()).toBe("raise");
});
