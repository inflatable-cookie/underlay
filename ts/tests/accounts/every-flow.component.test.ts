import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AccountCalls, AccountsClient } from "../../src/client/accounts";
import * as flows from "../../src/runtime/accounts";
import { fakeAccounts, refused } from "./fake-accounts";

vi.mock("../../src/runtime/accounts/passkey", () => ({
	usePasskey: async (start: () => Promise<{ challenge_id: string }>) => ({
		challenge_id: (await start()).challenge_id,
		credential: "signed",
	}),
	makePasskey: async (start: () => Promise<{ challenge_id: string }>) => ({
		challenge_id: (await start()).challenge_id,
		credential: "made",
	}),
}));

type AnyFlow = flows.Flow<any>;
type Accounts = AccountsClient<any, any>;
type Row = [
	what: string,
	call: keyof AccountCalls,
	make: (accounts: Accounts) => AnyFlow,
	press: (flow: any) => Promise<void>,
	/** The step it is pressed in, and how to get there. */
	from?: string,
	before?: (flow: any) => Promise<void>,
];

const signIn = (accounts: Accounts) => new flows.SignIn(accounts);
const reset = (accounts: Accounts) => new flows.PasswordReset(accounts);
const raise = (accounts: Accounts) => new flows.Raise(accounts);
const proof = (accounts: Accounts) => new flows.ActionProof(accounts, "product.export");
const sendCode = (flow: any) => flow.sendCode("robin@acme.example");
const password = (flow: any) => flow.password("robin@acme.example", "a green bicycle");
const prove = (flow: any) => flow.proveByPassword("a green bicycle");

/** Every thing a page can ask of a flow, and the call it makes. */
const EVERY: Row[] = [
	["send a sign-in code", "emailEntryStart", signIn, sendCode],
	["finish with it", "emailEntryFinish", signIn, (f) => f.finishCode("1"), "code", sendCode],
	["password", "passwordSignIn", signIn, password],
	["second factor", "secondFactor", signIn, (f) => f.secondFactor("1"), "second_factor", password],
	[
		"second factor by email",
		"secondFactorByEmail",
		signIn,
		(f) => f.secondFactorByEmail(),
		"second_factor",
		password,
	],
	["passkey", "passkeyStart", signIn, (f) => f.passkey()],
	["Google", "googleStart", signIn, (f) => f.google(() => {})],
	["send a reset code", "resetStart", reset, sendCode],
	["finish with it", "resetVerify", reset, (f) => f.finishCode("1"), "code", sendCode],
	["raise", "raiseByAuthenticator", raise, (f) => f.authenticator("1")],
	["raise by passkey", "raiseByPasskeyStart", raise, (f) => f.passkey()],
	["send a raise code", "raiseByEmailStart", raise, (f) => f.sendCode()],
	["finish", "raiseByEmailFinish", raise, (f) => f.finishCode("1"), "code", (f) => f.sendCode()],
	["verify", "verifyEmailStart", (a) => new flows.VerifyEmail(a), (f) => f.sendCode()],
	["send a proof code", "requestCode", proof, (f) => f.sendProofCode(), "prove"],
	["prove by code", "proveByCode", proof, (f) => f.proveByCode("1"), "prove"],
	[
		"prove by authenticator",
		"proveByAuthenticator",
		proof,
		(f) => f.proveByAuthenticator("1"),
		"prove",
	],
	["prove by password", "proveByPassword", proof, prove, "prove"],
	["prove by passkey", "proveByPasskeyStart", proof, (f) => f.proveByPasskey(), "prove"],
	["add a passkey", "passkeyAddStart", (a) => new flows.AddPasskey(a), (f) => f.add()],
	["authenticator", "authenticatorStart", (a) => new flows.AddAuthenticator(a), (f) => f.start()],
	["link", "googleAddStart", (a) => new flows.LinkGoogle(a), (f) => f.start(() => {})],
	[
		"unlink",
		"googleRemove",
		(a) => new flows.RemoveMethod(a, "google"),
		(f) => f.remove(),
		"proved",
		prove,
	],
	["set", "passwordSet", (a) => new flows.SetPassword(a), (f) => f.set("new")],
	["change", "passwordChange", (a) => new flows.ChangePassword(a), (f) => f.change("new", "old")],
	[
		"address",
		"emailChangeStart",
		(a) => new flows.ChangeEmail(a),
		(f) => f.change("new@acme.example", '"1"'),
		"proved",
		prove,
	],
	["methods", "methods", (a) => new flows.Methods(a), (f) => f.load()],
	["sessions", "sessions", (a) => new flows.Sessions(a), (f) => f.load()],
];

const REPLIES = {
	emailEntryStart: { attempt_id: "attempt" },
	resetStart: { attempt_id: "attempt" },
	passwordSignIn: { status: "second_factor", login_state_id: "l", choices: ["totp", "email_totp"] },
	proveByPassword: { proof_id: "proof" },
};

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

describe.each(EVERY)("%s (%s)", (_, call, make, press, from = "start", before) => {
	async function ready(reply: unknown) {
		const accounts = fakeAccounts({ ...REPLIES, [call]: reply });
		const flow = make(accounts);
		if (before) await before(flow);
		expect(flow.state.step).toBe(from);
		accounts[call].mockClear();
		return { accounts, flow };
	}

	it("sends one request for a double press", async () => {
		const { accounts, flow } = await ready(new Promise(() => {}));
		void press(flow);
		void press(flow);
		await vi.advanceTimersByTimeAsync(0);
		expect(accounts[call]).toHaveBeenCalledOnce();
		expect(flow.busy).toBe(true);
	});

	it("shows a refusal, and stays to try again", async () => {
		const { accounts, flow } = await ready(refused("app.no", 40));
		await press(flow);
		expect(flow.refusal).toEqual({ code: "app.no", message: "No.", status: 422, retryAfter: 40 });
		expect(flow.busy).toBe(false);
		expect(flow.state.step).toBe(from);
		if (flow.resendIn > 0) await vi.advanceTimersByTimeAsync(40_000);
		void press(flow);
		await vi.advanceTimersByTimeAsync(0);
		expect(accounts[call]).toHaveBeenCalledTimes(2);
	});

	it.each([
		["reply", REPLIES[call as keyof typeof REPLIES] ?? {}],
		["refusal", refused("auth.late")],
	])("is changed by no late %s once it was left", async (_, late) => {
		const { promise, resolve } = Promise.withResolvers();
		const { flow } = await ready(promise);
		const first = make(fakeAccounts()).state;
		const pressed = press(flow);
		await vi.advanceTimersByTimeAsync(0);
		flow.leave();
		// A new attempt is busy when the old reply comes.
		const again = flow as unknown as { run(work: () => Promise<never>): void };
		again.run(() => new Promise(() => {}));
		resolve(late);
		await vi.advanceTimersByTimeAsync(0);
		if (call !== "googleStart" && call !== "googleAddStart") await pressed;
		expect(flow).toMatchObject({ busy: true, refusal: null, resendIn: 0 });
		expect(flow.state).toEqual(first);
	});
});
