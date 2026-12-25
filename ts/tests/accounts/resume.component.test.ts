import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "@testing-library/svelte";
import * as flows from "../../src/runtime/accounts";
import {
	CODE_LIFE_MS,
	PASSWORD_RESET_NOTE,
	SIGN_IN_NOTE,
} from "../../src/runtime/accounts/code-note";
import { fakeAccounts, refused } from "./fake-accounts";
import Form from "./Form.svelte";
import Leaves from "./Leaves.svelte";

const ROBIN = "robin@acme.example";
const SESSION = { session_id: "session" };
const NOW = 1_700_000_000_000;

const readNote = (key: string) => JSON.parse(sessionStorage.getItem(key) ?? "null");

beforeEach(() => {
	vi.useFakeTimers();
	vi.setSystemTime(NOW);
	sessionStorage.clear();
	history.replaceState(null, "", "/");
});

afterEach(() => {
	vi.restoreAllMocks();
	vi.useRealTimers();
	sessionStorage.clear();
});

describe("emailed-code notes", () => {
	it("saves only the method, address if known, attempt id and send time", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		const flow = new flows.SignIn(accounts, { resendAfter: 30 });
		expect(sessionStorage.length).toBe(0);

		await flow.sendCode(ROBIN);
		expect(sessionStorage.length).toBe(1);
		expect(readNote(SIGN_IN_NOTE)).toEqual({
			by: "email",
			email: ROBIN,
			attempt_id: "attempt-1",
			sent_at: NOW,
		});
		expect(JSON.stringify({ ...sessionStorage })).not.toMatch(
			/"(code|password|token|proof|answers)"/,
		);
	});

	it("gives each flow its own key", async () => {
		const accounts = fakeAccounts({
			emailEntryStart: { attempt_id: "sign-in" },
			resetStart: { attempt_id: "reset" },
		});
		const signIn = new flows.SignIn(accounts);
		const reset = new flows.PasswordReset(accounts);
		await signIn.sendCode(ROBIN);
		await reset.sendCode(ROBIN);
		expect(Object.keys(sessionStorage).sort()).toEqual([PASSWORD_RESET_NOTE, SIGN_IN_NOTE].sort());

		const resumedSignIn = new flows.SignIn(accounts);
		const resumedReset = new flows.PasswordReset(accounts);
		resumedSignIn.resume();
		resumedReset.resume();
		expect(resumedSignIn.state).toEqual({
			step: "code",
			by: "email",
			email: ROBIN,
			attempt_id: "sign-in",
		});
		expect(resumedReset.state).toEqual({
			step: "code",
			email: ROBIN,
			attempt_id: "reset",
		});
	});

	it("keeps a sign-in note when the component that made it is discarded", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		let flow!: flows.SignIn;
		const page = render(Leaves, { make: () => (flow = new flows.SignIn(accounts)) });
		await flow.sendCode(ROBIN);
		expect(readNote(SIGN_IN_NOTE).attempt_id).toBe("attempt-1");

		page.unmount();
		expect(flow.state).toEqual({ step: "start" });
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).not.toBeNull();
		const fresh = new flows.SignIn(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({
			step: "code",
			by: "email",
			email: ROBIN,
			attempt_id: "attempt-1",
		});
	});

	it("does not read storage when created, and stays safe without storage", () => {
		const getItem = vi.spyOn(Storage.prototype, "getItem");
		const signIn = new flows.SignIn(fakeAccounts());
		const reset = new flows.PasswordReset(fakeAccounts());
		expect(getItem).not.toHaveBeenCalled();
		expect(signIn.state).toEqual({ step: "start" });
		expect(reset.state).toEqual({ step: "start" });

		vi.stubGlobal("sessionStorage", undefined);
		try {
			const alone = new flows.SignIn(fakeAccounts());
			const resetAlone = new flows.PasswordReset(fakeAccounts());
			expect(() => alone.resume()).not.toThrow();
			expect(() => resetAlone.resume()).not.toThrow();
			expect(() => alone.leave()).not.toThrow();
			expect(() => resetAlone.leave()).not.toThrow();
		} finally {
			vi.unstubAllGlobals();
		}
	});

	it("resumes a sign-in code without sending a request, and a Google code too", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		const flow = new flows.SignIn(accounts);
		await flow.sendCode(ROBIN);
		accounts.emailEntryStart.mockClear();

		const fresh = new flows.SignIn(accounts);
		expect(fresh.state).toEqual({ step: "start" });
		fresh.resume();
		expect(fresh.state).toEqual({
			step: "code",
			by: "email",
			email: ROBIN,
			attempt_id: "attempt-1",
		});
		expect(accounts.emailEntryStart).not.toHaveBeenCalled();

		const state = `google-${process.pid}`;
		const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(state));
		const hash = Array.from(new Uint8Array(bytes), (byte) => byte.toString(16).padStart(2, "0"));
		sessionStorage.setItem("underlay.google", `sign_in ${hash.join("")}`);
		history.replaceState(null, "", `/?state=${state}&code=code-1`);
		const google = fakeAccounts({
			googleFinish: { status: "email_code", attempt_id: "attempt-g" },
			googleConfirm: SESSION,
		});
		const returning = new flows.SignIn(google);
		await returning.returnFromGoogle();
		expect(returning.state).toEqual({
			step: "code",
			by: "google",
			attempt_id: "attempt-g",
		});
		expect(readNote(SIGN_IN_NOTE)).toEqual({
			by: "google",
			attempt_id: "attempt-g",
			sent_at: NOW,
		});

		const resumed = new flows.SignIn(google);
		resumed.resume();
		expect(resumed.state).toEqual({
			step: "code",
			by: "google",
			attempt_id: "attempt-g",
		});
		await resumed.finishCode("123456");
		expect(google.googleConfirm.mock.calls[0][0]).toEqual({
			attempt_id: "attempt-g",
			code: "123456",
		});
		expect(resumed.state).toEqual({ step: "done", session: SESSION });
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
	});

	it("replaces a sign-in note on resend and restores the rest of the wait", async () => {
		const accounts = fakeAccounts();
		accounts.emailEntryStart
			.mockResolvedValueOnce({ attempt_id: "attempt-1" })
			.mockResolvedValueOnce({ attempt_id: "attempt-2" });
		const flow = new flows.SignIn(accounts, { resendAfter: 30 });
		await flow.sendCode(ROBIN);
		expect(flow.resendIn).toBe(30);
		await vi.advanceTimersByTimeAsync(10_000);
		expect(flow.resendIn).toBe(20);
		expect(readNote(SIGN_IN_NOTE).attempt_id).toBe("attempt-1");
		expect(readNote(SIGN_IN_NOTE).sent_at).toBe(NOW);

		const fresh = new flows.SignIn(accounts, { resendAfter: 30 });
		fresh.resume();
		expect(fresh.state).toMatchObject({ step: "code", attempt_id: "attempt-1" });
		expect(fresh.resendIn).toBe(20);

		await vi.advanceTimersByTimeAsync(20_000);
		expect(fresh.resendIn).toBe(0);
		await fresh.resendCode();
		expect(accounts.emailEntryStart).toHaveBeenLastCalledWith(
			{ email: ROBIN, resend: "attempt-1" },
			expect.anything(),
		);
		expect(fresh.resendIn).toBe(30);
		expect(readNote(SIGN_IN_NOTE)).toEqual({
			by: "email",
			email: ROBIN,
			attempt_id: "attempt-2",
			sent_at: NOW + 30_000,
		});
	});

	it("clears a sign-in note on done, leave() and a refusal that ends the attempt", async () => {
		const accounts = fakeAccounts({
			emailEntryStart: { attempt_id: "attempt-1" },
			emailEntryFinish: SESSION,
		});
		const flow = new flows.SignIn(accounts);
		await flow.sendCode(ROBIN);
		await flow.finishCode("123456");
		expect(flow.state.step).toBe("done");
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();

		flow.leave();
		await flow.sendCode(ROBIN);
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).not.toBeNull();
		flow.leave();
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();

		accounts.emailEntryFinish.mockRejectedValueOnce(refused("auth.email_entry.invalid"));
		await flow.sendCode(ROBIN);
		await flow.finishCode("wrong");
		expect(flow.state.step).toBe("code");
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).not.toBeNull();

		accounts.emailEntryFinish.mockRejectedValueOnce(refused("auth.challenge_invalid"));
		await flow.finishCode("123456");
		expect(flow.state.step).toBe("start");
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
	});

	it("clears a sign-in note when an emailed code runs out at the second factor", async () => {
		const accounts = fakeAccounts({
			emailEntryStart: { attempt_id: "attempt-1" },
			emailEntryFinish: refused("auth.2fa_required"),
		});
		const flow = new flows.SignIn(accounts);
		await flow.sendCode(ROBIN);
		await flow.finishCode("123456");
		expect(flow.state.step).toBe("second_factor");
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).not.toBeNull();

		accounts.emailEntryFinish.mockRejectedValueOnce(refused("auth.email_entry.invalid"));
		await flow.secondFactor("654321");
		expect(flow.state.step).toBe("start");
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
	});

	it("keeps a sign-in note across a second factor, then types the code again after resume", async () => {
		const accounts = fakeAccounts({
			emailEntryStart: { attempt_id: "attempt-1" },
		});
		accounts.emailEntryFinish
			.mockRejectedValueOnce(refused("auth.2fa_required"))
			.mockRejectedValueOnce(refused("auth.2fa_required"))
			.mockResolvedValueOnce(SESSION);
		const flow = new flows.SignIn(accounts);
		await flow.sendCode(ROBIN);
		await flow.finishCode("123456");
		expect(flow.state).toEqual({ step: "second_factor", choices: ["totp"] });
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).not.toBeNull();

		const fresh = new flows.SignIn(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({
			step: "code",
			by: "email",
			email: ROBIN,
			attempt_id: "attempt-1",
		});
		await fresh.finishCode("123456");
		expect(fresh.state).toEqual({ step: "second_factor", choices: ["totp"] });
		await fresh.secondFactor("654321");
		expect(accounts.emailEntryFinish).toHaveBeenLastCalledWith(
			{ attempt_id: "attempt-1", code: "123456", second_factor_code: "654321" },
			expect.anything(),
		);
		expect(fresh.state).toEqual({ step: "done", session: SESSION });
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
	});

	it("drops stale, malformed and unknown sign-in notes without an error", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		const flow = new flows.SignIn(accounts);
		await flow.sendCode(ROBIN);

		const stale = readNote(SIGN_IN_NOTE);
		stale.sent_at = NOW - CODE_LIFE_MS;
		sessionStorage.setItem(SIGN_IN_NOTE, JSON.stringify(stale));
		const afterStale = new flows.SignIn(accounts);
		expect(() => afterStale.resume()).not.toThrow();
		expect(afterStale.state).toEqual({ step: "start" });
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();

		for (const text of [
			"{not json",
			JSON.stringify({ by: "email", attempt_id: "attempt-1", sent_at: NOW }),
			JSON.stringify({ by: "passkey", email: ROBIN, attempt_id: "attempt-1", sent_at: NOW }),
			JSON.stringify({
				by: "email",
				email: ROBIN,
				attempt_id: "attempt-1",
				sent_at: NOW,
				code: "123456",
			}),
		]) {
			sessionStorage.setItem(SIGN_IN_NOTE, text);
			const fresh = new flows.SignIn(accounts);
			expect(() => fresh.resume()).not.toThrow();
			expect(fresh.state).toEqual({ step: "start" });
			expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
		}
	});

	it("loses only the resume when sign-in storage throws", async () => {
		const accounts = fakeAccounts({
			emailEntryStart: { attempt_id: "attempt-1" },
			emailEntryFinish: SESSION,
		});
		vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
			throw new Error("denied");
		});
		vi.spyOn(Storage.prototype, "removeItem").mockImplementation(() => {
			throw new Error("denied");
		});
		const flow = new flows.SignIn(accounts);
		await expect(flow.sendCode(ROBIN)).resolves.toBeUndefined();
		expect(flow.state.step).toBe("code");
		const fresh = new flows.SignIn(accounts);
		expect(() => fresh.resume()).not.toThrow();
		expect(fresh.state.step).toBe("start");
		await flow.finishCode("123456");
		expect(flow.state.step).toBe("done");
		expect(() => flow.leave()).not.toThrow();
	});
});

describe("password reset notes", () => {
	it("saves and resumes the code note without sending a request", async () => {
		const accounts = fakeAccounts({ resetStart: { attempt_id: "attempt-1" } });
		const flow = new flows.PasswordReset(accounts, { resendAfter: 30 });
		expect(sessionStorage.length).toBe(0);

		await flow.sendCode(ROBIN);
		expect(sessionStorage.length).toBe(1);
		expect(readNote(PASSWORD_RESET_NOTE)).toEqual({
			by: "email",
			email: ROBIN,
			attempt_id: "attempt-1",
			sent_at: NOW,
		});
		accounts.resetStart.mockClear();

		const fresh = new flows.PasswordReset(accounts, { resendAfter: 30 });
		expect(fresh.state).toEqual({ step: "start" });
		fresh.resume();
		expect(fresh.state).toEqual({
			step: "code",
			email: ROBIN,
			attempt_id: "attempt-1",
		});
		expect(accounts.resetStart).not.toHaveBeenCalled();
	});

	it("keeps a reset note when the component that made it is discarded", async () => {
		const accounts = fakeAccounts({ resetStart: { attempt_id: "attempt-1" } });
		let flow!: flows.PasswordReset;
		const page = render(Leaves, { make: () => (flow = new flows.PasswordReset(accounts)) });
		await flow.sendCode(ROBIN);
		expect(readNote(PASSWORD_RESET_NOTE).attempt_id).toBe("attempt-1");

		page.unmount();
		expect(flow.state).toEqual({ step: "start" });
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).not.toBeNull();
		const fresh = new flows.PasswordReset(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({
			step: "code",
			email: ROBIN,
			attempt_id: "attempt-1",
		});
	});

	it("replaces a reset note on resend and restores the rest of the wait", async () => {
		const accounts = fakeAccounts();
		accounts.resetStart
			.mockResolvedValueOnce({ attempt_id: "attempt-1" })
			.mockResolvedValueOnce({ attempt_id: "attempt-2" });
		const flow = new flows.PasswordReset(accounts, { resendAfter: 30 });
		await flow.sendCode(ROBIN);
		await vi.advanceTimersByTimeAsync(10_000);

		const fresh = new flows.PasswordReset(accounts, { resendAfter: 30 });
		fresh.resume();
		expect(fresh.state).toMatchObject({ step: "code", attempt_id: "attempt-1" });
		expect(fresh.resendIn).toBe(20);

		await vi.advanceTimersByTimeAsync(20_000);
		await fresh.resendCode();
		expect(accounts.resetStart).toHaveBeenLastCalledWith(
			{ email: ROBIN, resend: "attempt-1" },
			expect.anything(),
		);
		expect(fresh.resendIn).toBe(30);
		expect(readNote(PASSWORD_RESET_NOTE)).toEqual({
			by: "email",
			email: ROBIN,
			attempt_id: "attempt-2",
			sent_at: NOW + 30_000,
		});
	});

	it("clears a reset note on done, leave() and a refusal that ends the attempt", async () => {
		const accounts = fakeAccounts({
			resetStart: { attempt_id: "attempt-1" },
			resetVerify: { proof_id: "proof" },
		});
		const flow = new flows.PasswordReset(accounts);
		await flow.sendCode(ROBIN);
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).not.toBeNull();
		flow.leave();
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).toBeNull();

		accounts.resetVerify.mockRejectedValueOnce(refused("auth.password_reset.invalid_code"));
		await flow.sendCode(ROBIN);
		await flow.finishCode("wrong");
		expect(flow.state.step).toBe("code");
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).not.toBeNull();

		accounts.resetVerify.mockRejectedValueOnce(refused("auth.challenge_invalid"));
		await flow.finishCode("123456");
		expect(flow.state.step).toBe("start");
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).toBeNull();

		await flow.sendCode(ROBIN);
		await flow.finishCode("123456");
		await flow.setPassword("a purple tricycle");
		expect(flow.state.step).toBe("done");
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).toBeNull();
	});

	it("clears a reset note when verification consumes the code, so a reload there does not resume", async () => {
		const accounts = fakeAccounts({
			resetStart: { attempt_id: "attempt-1" },
			resetVerify: { proof_id: "proof" },
		});
		const flow = new flows.PasswordReset(accounts);
		await flow.sendCode(ROBIN);
		await flow.finishCode("123456");
		expect(flow.state).toEqual({ step: "password", proof_id: "proof" });
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).toBeNull();

		const fresh = new flows.PasswordReset(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({ step: "start" });
	});

	it("drops stale, malformed and unknown reset notes without an error", async () => {
		const accounts = fakeAccounts({ resetStart: { attempt_id: "attempt-1" } });
		const flow = new flows.PasswordReset(accounts);
		await flow.sendCode(ROBIN);

		const stale = readNote(PASSWORD_RESET_NOTE);
		stale.sent_at = NOW - CODE_LIFE_MS - 1;
		sessionStorage.setItem(PASSWORD_RESET_NOTE, JSON.stringify(stale));
		const afterStale = new flows.PasswordReset(accounts);
		expect(() => afterStale.resume()).not.toThrow();
		expect(afterStale.state).toEqual({ step: "start" });
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).toBeNull();

		for (const text of [
			"[]",
			JSON.stringify({ by: "email", email: ROBIN, attempt_id: "", sent_at: NOW }),
			JSON.stringify({ by: "google", attempt_id: "attempt-1", sent_at: NOW }),
			JSON.stringify({
				by: "email",
				email: ROBIN,
				attempt_id: "attempt-1",
				sent_at: NOW,
				answers: { age: 40 },
			}),
		]) {
			sessionStorage.setItem(PASSWORD_RESET_NOTE, text);
			const fresh = new flows.PasswordReset(accounts);
			expect(() => fresh.resume()).not.toThrow();
			expect(fresh.state).toEqual({ step: "start" });
			expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).toBeNull();
		}
	});

	it("loses only the resume when reset storage throws", async () => {
		const accounts = fakeAccounts({
			resetStart: { attempt_id: "attempt-1" },
			resetVerify: { proof_id: "proof" },
		});
		vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
			throw new Error("denied");
		});
		vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
			throw new Error("denied");
		});
		vi.spyOn(Storage.prototype, "removeItem").mockImplementation(() => {
			throw new Error("denied");
		});
		const flow = new flows.PasswordReset(accounts);
		await expect(flow.sendCode(ROBIN)).resolves.toBeUndefined();
		expect(flow.state.step).toBe("code");
		const fresh = new flows.PasswordReset(accounts);
		expect(() => fresh.resume()).not.toThrow();
		expect(fresh.state.step).toBe("start");
		await flow.finishCode("123456");
		await flow.setPassword("a purple tricycle");
		expect(flow.state.step).toBe("done");
		expect(() => flow.leave()).not.toThrow();
	});
});

describe("a page that closes the sign-in form when the session appears", () => {
	const state = `google-close-${process.pid}`;
	async function cameBackFromGoogle() {
		const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(state));
		const hash = Array.from(new Uint8Array(bytes), (byte) => byte.toString(16).padStart(2, "0"));
		sessionStorage.setItem("underlay.google", `sign_in ${hash.join("")}`);
		history.replaceState(null, "", `/?state=${state}&code=code-1`);
	}

	it("clears the note after an emailed sign-in code succeeds", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		let flow!: flows.SignIn;
		const page = render(Form, { make: () => (flow = new flows.SignIn(accounts)) });
		await flow.sendCode(ROBIN);
		accounts.emailEntryFinish.mockImplementationOnce(async () => {
			await page.rerender({ make: () => flow, open: false });
			return SESSION;
		});
		await flow.finishCode("123456");
		expect(flow.state).toEqual({ step: "start" });
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
		const fresh = new flows.SignIn(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({ step: "start" });
	});

	it("clears the note after a Google-sent code succeeds", async () => {
		await cameBackFromGoogle();
		const accounts = fakeAccounts({
			googleFinish: { status: "email_code", attempt_id: "attempt-g" },
		});
		let flow!: flows.SignIn;
		const page = render(Form, { make: () => (flow = new flows.SignIn(accounts)) });
		await flow.returnFromGoogle();
		expect(readNote(SIGN_IN_NOTE).by).toBe("google");
		accounts.googleConfirm.mockImplementationOnce(async () => {
			await page.rerender({ make: () => flow, open: false });
			return SESSION;
		});
		await flow.finishCode("123456");
		expect(flow.state).toEqual({ step: "start" });
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
	});

	it("clears the note after the second factor finishes", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		accounts.emailEntryFinish.mockRejectedValueOnce(refused("auth.2fa_required"));
		let flow!: flows.SignIn;
		const page = render(Form, { make: () => (flow = new flows.SignIn(accounts)) });
		await flow.sendCode(ROBIN);
		await flow.finishCode("123456");
		expect(flow.state).toEqual({ step: "second_factor", choices: ["totp"] });
		accounts.emailEntryFinish.mockImplementationOnce(async () => {
			await page.rerender({ make: () => flow, open: false });
			return SESSION;
		});
		await flow.secondFactor("654321");
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
	});

	it("keeps the note when a torn-down reply reaches second_factor", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		let flow!: flows.SignIn;
		const page = render(Form, { make: () => (flow = new flows.SignIn(accounts)) });
		await flow.sendCode(ROBIN);
		accounts.passwordSignIn.mockImplementationOnce(async () => {
			await page.rerender({ make: () => flow, open: false });
			return {
				status: "second_factor",
				login_state_id: "login",
				choices: ["totp", "email_totp"],
			};
		});
		await flow.password(ROBIN, "a purple tricycle");
		expect(flow.state).toEqual({ step: "start" });
		expect(readNote(SIGN_IN_NOTE).attempt_id).toBe("attempt-1");
	});

	it("leaves a newer sign-in note alone when an older reply arrives after teardown", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		const other = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-2" } });
		let flow!: flows.SignIn;
		const page = render(Form, { make: () => (flow = new flows.SignIn(accounts)) });
		await flow.sendCode(ROBIN);
		accounts.emailEntryFinish.mockImplementationOnce(async () => {
			await page.rerender({ make: () => flow, open: false });
			await new flows.SignIn(other).sendCode(ROBIN);
			return SESSION;
		});
		await flow.finishCode("123456");
		expect(readNote(SIGN_IN_NOTE).attempt_id).toBe("attempt-2");
	});

	it("clears the note when a torn-down request is refused and ends the attempt", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		let flow!: flows.SignIn;
		const page = render(Form, { make: () => (flow = new flows.SignIn(accounts)) });
		await flow.sendCode(ROBIN);
		accounts.emailEntryFinish.mockImplementationOnce(async () => {
			await page.rerender({ make: () => flow, open: false });
			throw refused("auth.challenge_invalid");
		});
		await flow.finishCode("123456");
		expect(flow.state).toEqual({ step: "start" });
		expect(sessionStorage.getItem(SIGN_IN_NOTE)).toBeNull();
	});

	it("keeps the note when a torn-down request is aborted with an unknown result", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		let flow!: flows.SignIn;
		const page = render(Form, { make: () => (flow = new flows.SignIn(accounts)) });
		await flow.sendCode(ROBIN);
		let fail!: (error: unknown) => void;
		accounts.emailEntryFinish.mockImplementationOnce(
			() => new Promise((_, reject) => (fail = reject)),
		);
		const pending = flow.finishCode("123456");
		await page.rerender({ make: () => flow, open: false });
		fail(refused("aborted"));
		await pending;
		expect(readNote(SIGN_IN_NOTE).attempt_id).toBe("attempt-1");
	});
});
