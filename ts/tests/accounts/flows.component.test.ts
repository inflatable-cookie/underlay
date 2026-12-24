import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "@testing-library/svelte";
import * as flows from "../../src/runtime/accounts";
import { usePasskey, makePasskey } from "../../src/runtime/accounts/passkey";
import Leaves from "./Leaves.svelte";
import { fakeAccounts, refused } from "./fake-accounts";

vi.mock("../../src/runtime/accounts/passkey", () => ({
	usePasskey: vi.fn(async (start: () => Promise<{ challenge_id: string }>) => {
		return { challenge_id: (await start()).challenge_id, credential: "signed" };
	}),
	makePasskey: vi.fn(async (start: () => Promise<{ challenge_id: string }>, _: unknown, name) => {
		return { challenge_id: (await start()).challenge_id, credential: "made", name };
	}),
}));

const ROBIN = "robin@acme.example";
const SESSION = { session_id: "session" };
const PENDING = { login_state_id: "login", choices: ["totp", "email_totp"] };
const cancelled = Object.assign(new Error("Cancelled"), { code: "cancelled", cause: "dismissed" });

beforeEach(() => void vi.useFakeTimers());
afterEach(() => {
	vi.useRealTimers();
	history.replaceState(null, "", "/");
	sessionStorage.clear();
});

describe("resend timer", () => {
	it("does not start on a password refusal", async () => {
		const accounts = fakeAccounts({ passwordSignIn: refused("auth.rate_limited", 60, 429) });
		const flow = new flows.SignIn(accounts);
		await flow.password(ROBIN, "password");
		expect(flow.refusal?.retryAfter).toBe(60);
		expect(flow.resendIn).toBe(0);
	});
	it("counts down, holds a resend back and replaces the last attempt", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		const flow = new flows.SignIn(accounts, { resendAfter: 3 });
		await flow.sendCode(ROBIN);
		expect(flow.resendIn).toBe(3);
		await vi.advanceTimersByTimeAsync(1000);
		expect(flow.resendIn).toBe(2);
		await flow.resendCode();
		expect(accounts.emailEntryStart).toHaveBeenCalledOnce();
		await vi.advanceTimersByTimeAsync(2000);
		expect(flow.resendIn).toBe(0);
		await flow.resendCode();
		expect(accounts.emailEntryStart).toHaveBeenLastCalledWith(
			{ email: ROBIN, resend: "attempt-1" },
			expect.anything(),
		);
		expect(flow.resendIn).toBe(3);
	});

	it("waits as long as a limit says, and only for what sends a code", async () => {
		const accounts = fakeAccounts({
			raiseByEmailStart: refused("auth.rate_limited", 600, 429),
			raiseByAuthenticator: refused("auth.rate_limited", 900, 429),
		});
		const flow = new flows.Raise(accounts);
		await flow.sendCode();
		expect(flow.resendIn).toBe(600);
		await flow.authenticator("123456");
		expect(flow.refusal?.retryAfter).toBe(900);
		expect(flow.resendIn).toBe(600);
	});
});

it("is left with the component that made it", async () => {
	const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt" } });
	let flow!: flows.SignIn;
	const page = render(Leaves, { make: () => (flow = new flows.SignIn(accounts)) });
	await flow.sendCode(ROBIN);
	expect(flow.state.step).toBe("code");
	page.unmount();
	expect(flow).toMatchObject({ state: { step: "start" }, resendIn: 0 });
	expect(vi.getTimerCount()).toBe(0);
});

describe("SignIn", () => {
	it("keeps the code while the app asks for answers", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt" } });
		accounts.emailEntryFinish
			.mockRejectedValueOnce(refused("acme.age_needed"))
			.mockResolvedValueOnce(SESSION);
		const flow = new flows.SignIn<object, { age: number }>(accounts);
		await flow.sendCode(ROBIN);
		await flow.finishCode("123456");
		expect(flow).toMatchObject({ state: { step: "code" }, refusal: { code: "acme.age_needed" } });
		await flow.finishCode("123456", { age: 40 });
		expect(accounts.emailEntryFinish).toHaveBeenLastCalledWith(
			{ attempt_id: "attempt", code: "123456", answers: { age: 40 } },
			expect.anything(),
		);
		expect(flow.state).toEqual({ step: "done", session: SESSION });
	});

	it("sends the emailed code again beside the second factor, and starts over once it ran out", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt" } });
		accounts.emailEntryFinish
			.mockRejectedValueOnce(refused("auth.2fa_required"))
			.mockRejectedValueOnce(refused("auth.2fa_invalid"))
			.mockRejectedValueOnce(refused("auth.email_entry.invalid"));
		const flow = new flows.SignIn(accounts);
		await flow.sendCode(ROBIN);
		await flow.finishCode("123456");
		expect(flow.state).toEqual({ step: "second_factor", choices: ["totp"] });
		expect(flow.refusal).toBeNull();
		await flow.secondFactor("654321");
		expect(accounts.emailEntryFinish).toHaveBeenLastCalledWith(
			{ attempt_id: "attempt", code: "123456", second_factor_code: "654321" },
			expect.anything(),
		);
		expect(flow.state.step).toBe("second_factor");
		await flow.secondFactor("654321");
		expect(flow.state.step).toBe("start");
	});

	it("goes from a password to an emailed code and in, or back when that sign-in ran out", async () => {
		const accounts = fakeAccounts({
			passwordSignIn: { status: "second_factor", ...PENDING },
			secondFactorByEmail: { login_state_id: "login-2", choices: ["email_totp"] },
		});
		accounts.secondFactor
			.mockResolvedValueOnce({ status: "signed_in", ...SESSION })
			.mockRejectedValueOnce(refused("auth.challenge_invalid"));
		const flow = new flows.SignIn(accounts);
		await flow.password(ROBIN, "a green bicycle");
		expect(flow.resendIn).toBe(0);
		await flow.secondFactorByEmail();
		expect(flow.resendIn).toBe(30);
		await flow.secondFactor("123456");
		expect(accounts.secondFactor.mock.calls[0][0]).toEqual({
			login_state_id: "login-2",
			code: "123456",
		});
		expect(flow.state).toEqual({ step: "done", session: SESSION });

		flow.leave();
		await flow.password(ROBIN, "a green bicycle");
		await flow.secondFactor("123456");
		expect(flow).toMatchObject({
			state: { step: "start" },
			refusal: { code: "auth.challenge_invalid" },
		});
	});

	it("counts the code that a password sign-in sent by itself", async () => {
		const sent = { status: "second_factor", login_state_id: "login", choices: ["email_totp"] };
		const flow = new flows.SignIn(fakeAccounts({ passwordSignIn: sent }));
		await flow.password(ROBIN, "a green bicycle");
		expect(flow.resendIn).toBe(30);
	});

	it("sets up a second factor before anybody is signed in", async () => {
		const setup = { setup_state_id: "setup-2", secret: "SECRET" };
		const accounts = fakeAccounts({
			passwordSignIn: { status: "factor_setup", setup_state_id: "setup" },
			firstAuthenticatorStart: setup,
			firstAuthenticatorFinish: { session: SESSION, recovery_codes: ["one"] },
			firstPasskeyStart: { challenge_id: "challenge" },
			firstPasskeyFinish: { passkey_id: "key", session: SESSION },
		});
		const flow = new flows.SignIn(accounts);
		await flow.password(ROBIN, "a green bicycle");
		await flow.setUpAuthenticator();
		expect(flow.state).toEqual({
			step: "factor_setup",
			setup_state_id: "setup",
			authenticator: setup,
		});
		await flow.finishAuthenticator("123456");
		expect(accounts.firstAuthenticatorFinish.mock.calls[0][0]).toEqual({
			setup_state_id: "setup-2",
			code: "123456",
		});
		expect(flow.state).toEqual({ step: "done", session: SESSION, recovery_codes: ["one"] });

		flow.leave();
		await flow.password(ROBIN, "a green bicycle");
		await flow.addPasskey("Blue key");
		expect(accounts.firstPasskeyFinish.mock.calls[0][0]).toEqual({
			challenge_id: "challenge",
			credential: "made",
			name: "Blue key",
		});
		expect(flow.state).toEqual({ step: "done", session: SESSION });
	});

	it("tells a passkey the person refused from one the server refused", async () => {
		const flow = new flows.SignIn(fakeAccounts());
		vi.mocked(usePasskey).mockRejectedValueOnce(cancelled);
		await flow.passkey();
		expect(flow.refusal?.code).toBe("passkey.cancelled");
		const wrapped = Object.assign(new Error("No."), {
			code: "unknown",
			cause: refused("auth.rate_limited", 5, 429),
		});
		vi.mocked(usePasskey).mockRejectedValueOnce(wrapped);
		await flow.passkey();
		expect(flow.refusal).toMatchObject({ code: "auth.rate_limited", retryAfter: 5 });
	});
});

describe("Google", () => {
	const authorization_url = "https://accounts.google.com/o/oauth2/v2/auth?state=state-1";
	const back = (query = "?state=state-1&code=code-1") => history.replaceState(null, "", query);

	/** Go to Google. The flow stays busy, because the page goes. */
	async function goes(start: (go: (url: string) => void) => unknown) {
		vi.useRealTimers();
		const url = await new Promise<string>((resolve) => start(resolve));
		expect(url).toBe(authorization_url);
	}

	it("keeps no state, code or token, finishes once and clears the address bar", async () => {
		const accounts = fakeAccounts({
			googleStart: { authorization_url },
			googleFinish: { status: "signed_in", ...SESSION },
		});
		await goes((go) => new flows.SignIn(accounts).google(go));
		expect(JSON.stringify({ ...sessionStorage })).not.toContain("state-1");

		back();
		const flow = new flows.SignIn(accounts);
		await flow.returnFromGoogle({ age: 40 });
		expect(location.search).toBe("");
		expect(sessionStorage).toHaveLength(0);
		expect(accounts.googleFinish.mock.calls[0][0]).toEqual({
			state: "state-1",
			code: "code-1",
			answers: { age: 40 },
		});
		expect(flow.state).toEqual({ step: "done", session: SESSION });

		back();
		await new flows.SignIn(accounts).returnFromGoogle();
		expect(accounts.googleFinish).toHaveBeenCalledOnce();
	});

	it("finishes linking as linking", async () => {
		const accounts = fakeAccounts({ googleAddStart: { authorization_url } });
		await goes((go) => new flows.LinkGoogle(accounts).start(go));
		back();
		const flow = new flows.SignIn(accounts);
		await flow.returnFromGoogle();
		expect(accounts.session.initialize).toHaveBeenCalledOnce();
		expect(accounts.googleAddFinish).toHaveBeenCalledOnce();
		expect(accounts.googleFinish).not.toHaveBeenCalled();
		expect(flow.state).toEqual({ step: "linked" });
	});

	it("sends nothing for what another browser started, and leaves its own trip", async () => {
		const accounts = fakeAccounts({ googleStart: { authorization_url } });
		await goes((go) => new flows.SignIn(accounts).google(go));
		back("?state=theirs&code=theirs");
		const flow = new flows.SignIn(accounts);
		await flow.returnFromGoogle();
		expect(flow.refusal?.code).toBe("auth.challenge_invalid");
		expect(accounts.googleFinish).not.toHaveBeenCalled();
		expect(sessionStorage).toHaveLength(1);
	});

	it("does nothing on a page Google did not send the browser to", async () => {
		const flow = new flows.SignIn(fakeAccounts());
		await flow.returnFromGoogle();
		expect(flow).toMatchObject({ state: { step: "start" }, refusal: null });
	});

	it("proves the address with a code", async () => {
		const accounts = fakeAccounts({
			googleStart: { authorization_url },
			googleFinish: { status: "email_code", attempt_id: "attempt" },
			googleConfirm: SESSION,
		});
		await goes((go) => new flows.SignIn(accounts).google(go));
		back();
		const flow = new flows.SignIn(accounts);
		await flow.returnFromGoogle();
		expect(flow.state).toEqual({ step: "code", by: "google", attempt_id: "attempt" });
		await flow.resendCode();
		expect(accounts.emailEntryStart).not.toHaveBeenCalled();
		await flow.finishCode("123456");
		expect(accounts.googleConfirm.mock.calls[0][0]).toEqual({
			attempt_id: "attempt",
			code: "123456",
		});
		expect(flow.state.step).toBe("done");
	});

	it("is not busy when the back button brings the page back", async () => {
		const flow = new flows.SignIn(fakeAccounts({ googleStart: { authorization_url } }));
		await goes((go) => flow.google(go));
		expect(flow.busy).toBe(true);
		dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true }));
		expect(flow.busy).toBe(false);
	});
});

describe("PasswordReset", () => {
	it("goes from an address to a new password, or starts over with an old proof", async () => {
		const accounts = fakeAccounts({
			resetStart: { attempt_id: "attempt" },
			resetVerify: { proof_id: "proof" },
		});
		accounts.resetFinish
			.mockRejectedValueOnce(refused("auth.password_weak"))
			.mockResolvedValueOnce({})
			.mockRejectedValueOnce(refused("auth.sensitive_action.proof_invalid"));
		const flow = new flows.PasswordReset(accounts);
		for (const last of ["done", "start"]) {
			flow.leave();
			await flow.sendCode(ROBIN);
			await flow.finishCode("123456");
			if (last === "done") {
				await flow.setPassword("12345678");
				expect(flow.state).toEqual({ step: "password", proof_id: "proof" });
			}
			await flow.setPassword("a purple tricycle");
			expect(flow.state.step).toBe(last);
		}
	});

	it("opens at the code from a link, where nothing can be sent again", async () => {
		const accounts = fakeAccounts({ resetVerify: { proof_id: "proof" } });
		const flow = new flows.PasswordReset(accounts, { attempt_id: "from-link" });
		await flow.resendCode();
		expect(accounts.resetStart).not.toHaveBeenCalled();
		await flow.finishCode("123456");
		expect(accounts.resetVerify.mock.calls[0][0]).toEqual({
			attempt_id: "from-link",
			code: "123456",
		});
	});
});

describe("sensitive actions", () => {
	const PROOF = { proof_id: "proof" };
	const old = refused("auth.recent_sign_in_required", undefined, 403);

	it("asks for a proof only when the sign-in is old, and sends it", async () => {
		const accounts = fakeAccounts({ proveByCode: PROOF });
		accounts.passwordSet.mockRejectedValueOnce(old).mockResolvedValueOnce(undefined);
		const flow = new flows.SetPassword(accounts);
		await flow.set("a purple tricycle");
		expect(flow.state).toEqual({ step: "prove" });
		await flow.sendProofCode();
		expect(accounts.requestCode.mock.calls[0][0]).toEqual({ purpose: "password_set" });
		expect(flow.state).toEqual({ step: "prove_code" });
		await flow.proveByCode("123456");
		await flow.set("a purple tricycle");
		expect(accounts.passwordSet.mock.lastCall?.[0]).toEqual({
			password: "a purple tricycle",
			...PROOF,
		});
		expect(flow.state).toEqual({ step: "done" });
	});

	it("names the passkey it removes, and does nothing before the proof", async () => {
		const accounts = fakeAccounts({
			proveByPasskeyStart: { challenge_id: "challenge" },
			proveByPasskeyFinish: PROOF,
		});
		const flow = new flows.RemoveMethod(accounts, { passkey_id: "key" });
		await flow.remove();
		expect(accounts.passkeyRemove).not.toHaveBeenCalled();
		await flow.proveByPasskey();
		expect(accounts.proveByPasskeyFinish.mock.calls[0][0]).toEqual({
			purpose: "passkey_remove",
			target: "key",
			challenge_id: "challenge",
			credential: "signed",
		});
		await flow.remove();
		expect(accounts.passkeyRemove.mock.calls[0][0]).toEqual({ id: "key", ...PROOF });
		expect(flow.state).toEqual({ step: "done" });
	});

	it("does not send a proof again that the browser's refusal left spent", async () => {
		const accounts = fakeAccounts({ proveByPassword: PROOF });
		accounts.passkeyAddStart.mockRejectedValueOnce(old);
		const flow = new flows.AddPasskey(accounts);
		await flow.add();
		await flow.proveByPassword("a green bicycle");
		vi.mocked(makePasskey).mockImplementationOnce(async (start) => {
			await start();
			throw cancelled;
		});
		await flow.add();
		expect(accounts.passkeyAddStart.mock.lastCall?.[0]).toEqual(PROOF);
		expect(flow).toMatchObject({
			state: { step: "start" },
			refusal: { code: "passkey.cancelled" },
		});
		await flow.add();
		expect(accounts.passkeyAddStart.mock.lastCall?.[0]).toEqual({});
	});

	it("changes a password with the current one or a proof, never both", async () => {
		const accounts = fakeAccounts({ proveByPassword: PROOF });
		await new flows.ChangePassword(accounts).change("new", "old");
		expect(accounts.passwordChange.mock.lastCall?.[0]).toEqual({
			password: "new",
			current_password: "old",
		});
		const flow = new flows.ChangePassword(accounts);
		await flow.proveByPassword("old");
		await flow.change("new", "old");
		expect(accounts.passwordChange.mock.lastCall?.[0]).toEqual({ password: "new", ...PROOF });
	});

	it("changes the address with a proof, the version seen and a code from the new one", async () => {
		const accounts = fakeAccounts({
			proveByPassword: PROOF,
			emailChangeStart: { challenge_id: "challenge" },
		});
		const flow = new flows.ChangeEmail(accounts);
		await flow.proveByPassword("a green bicycle");
		await flow.change("new@acme.example", '"7"');
		expect(accounts.emailChangeStart.mock.calls[0][0]).toEqual({
			email: "new@acme.example",
			etag: '"7"',
			...PROOF,
		});
		await flow.finish("123456");
		expect(accounts.emailChangeFinish.mock.calls[0][0]).toEqual({
			challenge_id: "challenge",
			code: "123456",
		});
		expect(flow.state).toEqual({ step: "done" });
	});

	it("shows an authenticator, and its recovery codes once it is on", async () => {
		const setup = { setup_state_id: "setup", secret: "SECRET" };
		const accounts = fakeAccounts({
			authenticatorStart: setup,
			authenticatorFinish: { recovery_codes: ["one"], session: SESSION },
		});
		const flow = new flows.AddAuthenticator(accounts);
		await flow.start();
		expect(flow.state).toEqual({ step: "authenticator", authenticator: setup });
		await flow.finish("123456");
		expect(flow.state).toEqual({ step: "done", recovery_codes: ["one"], session: SESSION });
	});
});

it("verifies the address with a code", async () => {
	const accounts = fakeAccounts();
	const flow = new flows.VerifyEmail(accounts);
	await flow.finishCode("123456");
	expect(accounts.verifyEmailFinish).not.toHaveBeenCalled();
	await flow.sendCode();
	await flow.finishCode("123456");
	expect(accounts.verifyEmailFinish.mock.calls[0][0]).toEqual({ code: "123456" });
	expect(flow.state).toEqual({ step: "done" });
});

it("loads the lists again after a change", async () => {
	const accounts = fakeAccounts({ sessions: [SESSION], methods: { etag: '"7"', methods: [] } });
	const sessions = new flows.Sessions(accounts);
	await sessions.end("other");
	expect(accounts.endSession.mock.calls[0][0]).toEqual({ id: "other" });
	expect(sessions.state).toEqual({ step: "loaded", sessions: [SESSION] });
	await sessions.endOthers();
	expect(accounts.signOutEverywhere.mock.calls[0][0]).toEqual({ keep_this: true });
	const methods = new flows.Methods(accounts);
	await methods.renamePasskey("key", "Red key");
	expect(accounts.passkeyRename.mock.calls[0][0]).toEqual({ id: "key", name: "Red key" });
	expect(methods.state).toEqual({ step: "loaded", etag: '"7"', methods: [] });
});
