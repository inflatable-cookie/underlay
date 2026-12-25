import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "@testing-library/svelte";
import * as flows from "../../src/runtime/accounts";
import {
	ACTION_PROOF_NOTE,
	CODE_LIFE_MS,
	PASSWORD_RESET_NOTE,
	RAISE_NOTE,
	VERIFY_EMAIL_NOTE,
} from "../../src/runtime/accounts/code-note";
import { fakeAccounts, refused, type FakeAccounts } from "./fake-accounts";
import Form from "./Form.svelte";
import Leaves from "./Leaves.svelte";

const SESSION = { session_id: "session-1" };
const NOW = 1_700_000_000_000;
const NEW_ADDRESS = "robin@new.acme.example";
/** Names of what a note must never hold. */
const SECRET = /^(code|password|token|proof_id|etag|secret|recovery_codes|answers)/;

const readNote = (key: string) => JSON.parse(sessionStorage.getItem(key) ?? "null");
const signedInAs = (accounts: FakeAccounts, id: string | null) =>
	vi.mocked(accounts.session.getSessionId).mockReturnValue(id);

beforeEach(() => {
	vi.useFakeTimers();
	vi.setSystemTime(NOW);
	sessionStorage.clear();
});

afterEach(() => {
	vi.restoreAllMocks();
	vi.useRealTimers();
	sessionStorage.clear();
});

/** The flows that email a code to the account's own address, in the same shape. */
const KINDS = [
	{
		name: "VerifyEmail",
		key: VERIFY_EMAIL_NOTE,
		note: { session_id: "session-1", sent_at: NOW },
		replies: { verifyEmailStart: {}, verifyEmailFinish: {} },
		make: (accounts: FakeAccounts) => new flows.VerifyEmail(accounts),
		send: (flow: any) => flow.sendCode(),
		send_call: "verifyEmailStart",
		finish: (flow: any, code = "123456") => flow.finishCode(code),
		finish_call: "verifyEmailFinish",
		code: { step: "code" },
		done: { step: "done" },
	},
	{
		name: "Raise",
		key: RAISE_NOTE,
		note: { session_id: "session-1", sent_at: NOW },
		replies: { raiseByEmailStart: {}, raiseByEmailFinish: SESSION },
		make: (accounts: FakeAccounts) => new flows.Raise(accounts),
		send: (flow: any) => flow.sendCode(),
		send_call: "raiseByEmailStart",
		finish: (flow: any, code = "123456") => flow.finishCode(code),
		finish_call: "raiseByEmailFinish",
		code: { step: "code" },
		done: { step: "done", session: SESSION },
	},
	{
		name: "ActionProof",
		key: ACTION_PROOF_NOTE,
		note: { session_id: "session-1", purpose: "password_set", sent_at: NOW },
		replies: { requestCode: {}, proveByCode: { proof_id: "proof" } },
		make: (accounts: FakeAccounts) => new flows.ActionProof(accounts, "password_set"),
		send: (flow: any) => flow.sendProofCode(),
		send_call: "requestCode",
		finish: (flow: any, code = "123456") => flow.proveByCode(code),
		finish_call: "proveByCode",
		code: { step: "prove_code" },
		done: { step: "proved", proof_id: "proof" },
	},
] as const;

describe.each(KINDS)("$name code note", (kind) => {
	const accounts = (more = {}) => fakeAccounts({ ...kind.replies, ...more });

	it("holds the session, what the code is for and when it was sent, and nothing secret", async () => {
		const flow = kind.make(accounts());
		expect(sessionStorage.length).toBe(0);
		await kind.send(flow);
		expect(sessionStorage.length).toBe(1);
		expect(readNote(kind.key)).toEqual(kind.note);
		expect(Object.keys(readNote(kind.key))).not.toContainEqual(expect.stringMatching(SECRET));
	});

	it("resumes at the code step without a request, and with the rest of the wait", async () => {
		const first = accounts();
		const flow = kind.make(first);
		await kind.send(flow);
		await vi.advanceTimersByTimeAsync(10_000);
		first[kind.send_call].mockClear();

		const fresh = kind.make(first);
		expect(fresh.state.step).not.toBe(kind.code.step);
		expect(sessionStorage.length).toBe(1);
		fresh.resume();
		expect(fresh.state).toEqual(kind.code);
		expect(fresh.resendIn).toBe(20);
		expect(first[kind.send_call]).not.toHaveBeenCalled();
		await vi.advanceTimersByTimeAsync(20_000);
		expect(fresh.resendIn).toBe(0);

		await kind.finish(fresh, "123456");
		expect(first[kind.finish_call]).toHaveBeenCalledOnce();
		expect(fresh.state).toEqual(kind.done);
	});

	it("is not offered a note by the constructor, and only a fresh flow resumes", async () => {
		const first = accounts();
		await kind.send(kind.make(first));
		const getItem = vi.spyOn(Storage.prototype, "getItem");
		const fresh = kind.make(first);
		expect(getItem).not.toHaveBeenCalled();

		await kind.send(fresh);
		await vi.advanceTimersByTimeAsync(10_000);
		fresh.resume();
		expect(fresh.state).toEqual(kind.code);
		expect(fresh.resendIn).toBe(20);
	});

	it("is removed by leave(), by completion and by a refusal that ends the attempt", async () => {
		const first = accounts();
		const flow = kind.make(first);
		await kind.send(flow);
		flow.leave();
		expect(sessionStorage.getItem(kind.key)).toBeNull();

		await kind.send(flow);
		first[kind.finish_call].mockRejectedValueOnce(refused("auth.2fa_invalid"));
		await kind.finish(flow, "wrong");
		expect(flow.state).toEqual(kind.code);
		expect(sessionStorage.getItem(kind.key)).not.toBeNull();

		await kind.finish(flow);
		expect(flow.state).toEqual(kind.done);
		expect(sessionStorage.getItem(kind.key)).toBeNull();

		flow.leave();
		await kind.send(flow);
		first[kind.finish_call].mockRejectedValueOnce(refused("auth.challenge_invalid"));
		await kind.finish(flow);
		expect(flow.state.step).not.toBe(kind.code.step);
		expect(sessionStorage.getItem(kind.key)).toBeNull();
	});

	it("is kept when the component that made the flow is discarded", async () => {
		const first = accounts();
		let flow!: any;
		const page = render(Leaves, { make: () => (flow = kind.make(first)) });
		await kind.send(flow);
		expect(sessionStorage.getItem(kind.key)).not.toBeNull();

		page.unmount();
		expect(flow.state.step).not.toBe(kind.code.step);
		expect(sessionStorage.getItem(kind.key)).not.toBeNull();
		const fresh = kind.make(first);
		fresh.resume();
		expect(fresh.state).toEqual(kind.code);
	});

	it("is dropped when stale, malformed or unknown, without an error", async () => {
		const first = accounts();
		await kind.send(kind.make(first));
		const saved = readNote(kind.key);

		for (const note of [
			{ ...saved, sent_at: NOW - CODE_LIFE_MS },
			{ ...saved, sent_at: NOW + 1 },
			{ ...saved, code: "123456" },
			{ ...saved, by: "email" },
			{ ...saved, session_id: "" },
			{ ...saved, session_id: undefined },
			{ ...saved, sent_at: "now" },
		]) {
			sessionStorage.setItem(kind.key, JSON.stringify(note));
			const fresh = kind.make(first);
			expect(() => fresh.resume()).not.toThrow();
			expect(fresh.state.step).not.toBe(kind.code.step);
			expect(sessionStorage.getItem(kind.key)).toBeNull();
		}
		sessionStorage.setItem(kind.key, "{not json");
		const fresh = kind.make(first);
		expect(() => fresh.resume()).not.toThrow();
		expect(sessionStorage.getItem(kind.key)).toBeNull();
	});

	it("loses only the resume when storage throws", async () => {
		const first = accounts();
		vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
			throw new Error("denied");
		});
		vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
			throw new Error("denied");
		});
		vi.spyOn(Storage.prototype, "removeItem").mockImplementation(() => {
			throw new Error("denied");
		});
		const flow = kind.make(first);
		await expect(kind.send(flow)).resolves.toBeUndefined();
		expect(flow.state).toEqual(kind.code);
		const fresh = kind.make(first);
		expect(() => fresh.resume()).not.toThrow();
		expect(fresh.state.step).not.toBe(kind.code.step);
		await kind.finish(flow);
		expect(flow.state).toEqual(kind.done);
		expect(() => flow.leave()).not.toThrow();
	});

	it("is not resumed by another person who signs in in the same tab", async () => {
		const first = accounts();
		signedInAs(first, "session-1");
		await kind.send(kind.make(first));

		signedInAs(first, "session-2");
		const second = kind.make(first);
		second.resume();
		expect(second.state.step).not.toBe(kind.code.step);
		expect(sessionStorage.getItem(kind.key)).toBeNull();

		// And not by the first person's next session either.
		signedInAs(first, "session-1");
		const again = kind.make(first);
		again.resume();
		expect(again.state.step).not.toBe(kind.code.step);
	});

	it("waits for a session that is not restored yet, and keeps the note", async () => {
		const first = accounts();
		signedInAs(first, "session-1");
		await kind.send(kind.make(first));

		signedInAs(first, null);
		const fresh = kind.make(first);
		fresh.resume();
		expect(fresh.state.step).not.toBe(kind.code.step);
		expect(sessionStorage.getItem(kind.key)).not.toBeNull();

		signedInAs(first, "session-1");
		fresh.resume();
		expect(fresh.state).toEqual(kind.code);

		// A session that proves to be another person's drops it, once it is there.
		signedInAs(first, "session-2");
		const other = kind.make(first);
		other.resume();
		expect(other.state.step).not.toBe(kind.code.step);
		expect(sessionStorage.getItem(kind.key)).toBeNull();
	});

	it("is not saved without a session to tie it to", async () => {
		const first = accounts();
		signedInAs(first, null);
		const flow = kind.make(first);
		await kind.send(flow);
		expect(flow.state).toEqual(kind.code);
		expect(sessionStorage.length).toBe(0);
	});
});

describe("ActionProof code note", () => {
	const make = (accounts: FakeAccounts, purpose: any, target?: string) =>
		new flows.ActionProof(accounts, purpose, { target });

	it("holds the purpose and target, and resumes only for the same two", async () => {
		const accounts = fakeAccounts({ requestCode: {} });
		await make(accounts, "passkey_remove", "key-1").sendProofCode();
		expect(readNote(ACTION_PROOF_NOTE)).toEqual({
			session_id: "session-1",
			purpose: "passkey_remove",
			target: "key-1",
			sent_at: NOW,
		});

		for (const [purpose, target] of [
			["password_set", undefined],
			["passkey_add", "key-1"],
			["passkey_remove", "key-2"],
			["passkey_remove", undefined],
		] as const) {
			const other = make(accounts, purpose, target);
			other.resume();
			expect(other.state.step).toBe("prove");
		}
		// What is not theirs stays for the flow it is for.
		expect(sessionStorage.getItem(ACTION_PROOF_NOTE)).not.toBeNull();
		const same = make(accounts, "passkey_remove", "key-1");
		same.resume();
		expect(same.state).toEqual({ step: "prove_code" });

		const removing = new flows.RemoveMethod(accounts, { passkey_id: "key-1" });
		removing.resume();
		expect(removing.state).toEqual({ step: "prove_code" });
		const removingOther = new flows.RemoveMethod(accounts, { passkey_id: "key-2" });
		removingOther.resume();
		expect(removingOther.state).toEqual({ step: "prove" });
	});

	it("is left alone by the end of another action, and removed by the end of its own", async () => {
		const accounts = fakeAccounts({ requestCode: {} });
		await make(accounts, "passkey_remove", "key-1").sendProofCode();

		const other = make(accounts, "passkey_remove", "key-2");
		other.leave();
		expect(sessionStorage.getItem(ACTION_PROOF_NOTE)).not.toBeNull();
		accounts.requestCode.mockRejectedValueOnce(refused("auth.challenge_invalid"));
		await other.sendProofCode();
		expect(sessionStorage.getItem(ACTION_PROOF_NOTE)).not.toBeNull();

		make(accounts, "passkey_remove", "key-1").leave();
		expect(sessionStorage.getItem(ACTION_PROOF_NOTE)).toBeNull();
	});

	it("is replaced by the code of the action that sent last", async () => {
		const accounts = fakeAccounts({ requestCode: {} });
		await make(accounts, "passkey_remove", "key-1").sendProofCode();
		await make(accounts, "password_set").sendProofCode();
		expect(readNote(ACTION_PROOF_NOTE).purpose).toBe("password_set");
		const first = make(accounts, "passkey_remove", "key-1");
		first.resume();
		expect(first.state).toEqual({ step: "prove" });
	});

	it("does not resume a proof, and keeps no proof ID", async () => {
		const accounts = fakeAccounts({ requestCode: {}, proveByCode: { proof_id: "proof-9" } });
		const flow = new flows.SetPassword(accounts);
		await flow.sendProofCode();
		await flow.proveByCode("123456");
		expect(flow.state).toEqual({ step: "proved", proof_id: "proof-9" });
		expect(sessionStorage.length).toBe(0);

		const fresh = new flows.SetPassword(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({ step: "start" });
	});

	it("resumes the shared actions that email a code, whatever step they start at", async () => {
		const accounts = fakeAccounts({ requestCode: {} });
		const adding = new flows.AddPasskey(accounts);
		await adding.sendProofCode();
		const fresh = new flows.AddPasskey(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({ step: "prove_code" });
		const other = new flows.AddAuthenticator(accounts);
		other.resume();
		expect(other.state).toEqual({ step: "start" });
	});

	it("goes back to prove when the sign-in is too old again", async () => {
		const accounts = fakeAccounts({ requestCode: {}, proveByCode: {} });
		const flow = new flows.AddPasskey(accounts);
		await flow.sendProofCode();
		accounts.proveByCode.mockRejectedValueOnce(refused("auth.recent_sign_in_required"));
		await flow.proveByCode("123456");
		expect(flow.state).toEqual({ step: "prove" });
		expect(sessionStorage.length).toBe(0);
	});
});

describe("ChangeEmail code note", () => {
	const change = async (accounts: FakeAccounts) => {
		const flow = new flows.ChangeEmail(accounts);
		await flow.sendProofCode();
		await flow.proveByCode("123456");
		await flow.change(NEW_ADDRESS, '"7"');
		return flow;
	};
	const replies = {
		requestCode: {},
		proveByCode: { proof_id: "proof" },
		emailChangeStart: { challenge_id: "challenge-1" },
		emailChangeFinish: {},
	};

	it("resumes its proof step like any action", async () => {
		const accounts = fakeAccounts(replies);
		await new flows.ChangeEmail(accounts).sendProofCode();
		expect(readNote(ACTION_PROOF_NOTE).purpose).toBe("email_change");
		const fresh = new flows.ChangeEmail(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({ step: "prove_code" });
	});

	it("keeps the new address and challenge ID at the code, and nothing it proved with", async () => {
		const accounts = fakeAccounts(replies);
		const flow = await change(accounts);
		expect(flow.state).toEqual({ step: "code", email: NEW_ADDRESS, challenge_id: "challenge-1" });
		expect(sessionStorage.length).toBe(1);
		expect(readNote(ACTION_PROOF_NOTE)).toEqual({
			session_id: "session-1",
			purpose: "email_change",
			email: NEW_ADDRESS,
			challenge_id: "challenge-1",
			sent_at: NOW,
		});
		expect(Object.keys(readNote(ACTION_PROOF_NOTE))).not.toContainEqual(
			expect.stringMatching(SECRET),
		);
		expect(sessionStorage.getItem(ACTION_PROOF_NOTE)).not.toMatch(/proof_id|"7"|123456/);
	});

	it("resumes at the code with no request and finishes with the same challenge", async () => {
		const accounts = fakeAccounts(replies);
		await change(accounts);
		accounts.emailChangeStart.mockClear();
		await vi.advanceTimersByTimeAsync(5000);

		const fresh = new flows.ChangeEmail(accounts);
		fresh.resume();
		expect(fresh.state).toEqual({ step: "code", email: NEW_ADDRESS, challenge_id: "challenge-1" });
		// It never waited between codes, and does not start to now.
		expect(fresh.resendIn).toBe(0);
		expect(accounts.emailChangeStart).not.toHaveBeenCalled();

		await fresh.finish("654321");
		expect(accounts.emailChangeFinish).toHaveBeenCalledExactlyOnceWith(
			{ challenge_id: "challenge-1", code: "654321" },
			expect.anything(),
		);
		expect(fresh.state).toEqual({ step: "done" });
		expect(sessionStorage.length).toBe(0);
	});

	it("is removed by leave() and a refusal that ends the attempt, and kept by a wrong code", async () => {
		const accounts = fakeAccounts(replies);
		const flow = await change(accounts);
		accounts.emailChangeFinish.mockRejectedValueOnce(refused("auth.email_totp.invalid_code"));
		await flow.finish("wrong");
		expect(flow.state.step).toBe("code");
		expect(sessionStorage.length).toBe(1);

		accounts.emailChangeFinish.mockRejectedValueOnce(refused("auth.challenge_invalid"));
		await flow.finish("123456");
		expect(flow.state.step).toBe("prove");
		expect(sessionStorage.length).toBe(0);

		const again = await change(accounts);
		again.leave();
		expect(sessionStorage.length).toBe(0);
	});

	it("is kept when the component is discarded, and not resumed by another session", async () => {
		const accounts = fakeAccounts(replies);
		let flow!: flows.ChangeEmail;
		const page = render(Leaves, { make: () => (flow = new flows.ChangeEmail(accounts)) });
		await flow.sendProofCode();
		await flow.proveByCode("123456");
		await flow.change(NEW_ADDRESS, '"7"');
		page.unmount();
		expect(sessionStorage.length).toBe(1);

		signedInAs(accounts, null);
		const waiting = new flows.ChangeEmail(accounts);
		waiting.resume();
		expect(waiting.state.step).toBe("prove");
		signedInAs(accounts, "session-2");
		waiting.resume();
		expect(waiting.state.step).toBe("prove");
		expect(sessionStorage.length).toBe(0);
	});

	it("drops a note with an address and no challenge", async () => {
		const accounts = fakeAccounts(replies);
		sessionStorage.setItem(
			ACTION_PROOF_NOTE,
			JSON.stringify({
				session_id: "session-1",
				purpose: "email_change",
				email: NEW_ADDRESS,
				sent_at: NOW,
			}),
		);
		const fresh = new flows.ChangeEmail(accounts);
		fresh.resume();
		expect(fresh.state.step).toBe("prove");
		expect(sessionStorage.length).toBe(0);
	});
});

describe("PasswordReset made from a link", () => {
	it("keeps the code of the link, whatever note there is", async () => {
		const accounts = fakeAccounts({ resetStart: { attempt_id: "attempt-1" } });
		await new flows.PasswordReset(accounts).sendCode("robin@acme.example");
		const fromLink = new flows.PasswordReset(accounts, { attempt_id: "from-link" });
		fromLink.resume();
		expect(fromLink.state).toEqual({ step: "code", attempt_id: "from-link" });
	});
});

describe("SignIn teardown", () => {
	it("clears the typed code and answers it held for a second factor, and keeps the note", async () => {
		const accounts = fakeAccounts({ emailEntryStart: { attempt_id: "attempt-1" } });
		accounts.emailEntryFinish
			.mockRejectedValueOnce(refused("auth.2fa_required"))
			.mockResolvedValue(SESSION);
		// A flow that can be put at the step where it would use what it held.
		class Probe extends flows.SignIn<object, { age: number }> {
			atSecondFactor() {
				this.restore({ step: "second_factor", choices: ["totp"] }, Date.now());
			}
		}
		let flow!: Probe;
		const page = render(Leaves, { make: () => (flow = new Probe(accounts)) });
		await flow.sendCode("robin@acme.example");
		await flow.finishCode("123456", { age: 40 });
		expect(flow.state.step).toBe("second_factor");

		page.unmount();
		expect(sessionStorage.getItem("underlay.sign-in.code")).not.toBeNull();
		flow.atSecondFactor();
		await flow.secondFactor("654321");
		expect(accounts.emailEntryFinish).toHaveBeenLastCalledWith(
			{ second_factor_code: "654321" },
			expect.anything(),
		);
	});
});

describe("a page that closes the form when the session appears or the reply arrives", () => {
	it("clears a raise note when the form closes as the session is renewed", async () => {
		const accounts = fakeAccounts({ raiseByEmailStart: {} });
		signedInAs(accounts, "session-1");
		let flow!: flows.Raise;
		const page = render(Form, { make: () => (flow = new flows.Raise(accounts)) });
		await flow.sendCode();
		expect(readNote(RAISE_NOTE)).toMatchObject({ session_id: "session-1" });
		accounts.raiseByEmailFinish.mockImplementationOnce(async () => {
			await page.rerender({ make: () => flow, open: false });
			signedInAs(accounts, "session-2");
			return SESSION;
		});
		await flow.finishCode("123456");
		expect(sessionStorage.getItem(RAISE_NOTE)).toBeNull();
	});

	it("clears a verify note when the form is torn down during the reply, even after the session changes", async () => {
		const accounts = fakeAccounts({ verifyEmailStart: {} });
		signedInAs(accounts, "session-1");
		let flow!: flows.VerifyEmail;
		const page = render(Form, { make: () => (flow = new flows.VerifyEmail(accounts)) });
		await flow.sendCode();
		let resolve!: (value: unknown) => void;
		accounts.verifyEmailFinish.mockImplementationOnce(
			() => new Promise((done) => (resolve = done)),
		);
		const pending = flow.finishCode("123456");
		await page.rerender({ make: () => flow, open: false });
		signedInAs(accounts, "session-2");
		resolve({});
		await pending;
		expect(sessionStorage.getItem(VERIFY_EMAIL_NOTE)).toBeNull();
	});

	it("clears a verify note on a refusal that ends a torn-down attempt", async () => {
		const accounts = fakeAccounts({ verifyEmailStart: {} });
		signedInAs(accounts, "session-1");
		let flow!: flows.VerifyEmail;
		const page = render(Form, { make: () => (flow = new flows.VerifyEmail(accounts)) });
		await flow.sendCode();
		accounts.verifyEmailFinish.mockImplementationOnce(async () => {
			await page.rerender({ make: () => flow, open: false });
			throw refused("auth.challenge_invalid");
		});
		await flow.finishCode("123456");
		expect(sessionStorage.getItem(VERIFY_EMAIL_NOTE)).toBeNull();
	});

	it("keeps a verify note when a torn-down request is aborted with an unknown result", async () => {
		const accounts = fakeAccounts({ verifyEmailStart: {} });
		signedInAs(accounts, "session-1");
		let flow!: flows.VerifyEmail;
		const page = render(Form, { make: () => (flow = new flows.VerifyEmail(accounts)) });
		await flow.sendCode();
		let fail!: (error: unknown) => void;
		accounts.verifyEmailFinish.mockImplementationOnce(
			() => new Promise((_, reject) => (fail = reject)),
		);
		const pending = flow.finishCode("123456");
		await page.rerender({ make: () => flow, open: false });
		fail(refused("aborted"));
		await pending;
		expect(readNote(VERIFY_EMAIL_NOTE).session_id).toBe("session-1");
	});

	it("clears a reset note when the form is torn down while verification succeeds", async () => {
		const accounts = fakeAccounts({ resetStart: { attempt_id: "attempt-1" } });
		let flow!: flows.PasswordReset;
		const page = render(Form, { make: () => (flow = new flows.PasswordReset(accounts)) });
		await flow.sendCode(NEW_ADDRESS);
		let resolve!: (value: unknown) => void;
		accounts.resetVerify.mockImplementationOnce(() => new Promise((done) => (resolve = done)));
		const pending = flow.finishCode("123456");
		await page.rerender({ make: () => flow, open: false });
		resolve({ proof_id: "proof" });
		await pending;
		expect(sessionStorage.getItem(PASSWORD_RESET_NOTE)).toBeNull();
	});

	it("clears an action note when the form is torn down while proving by code succeeds", async () => {
		const accounts = fakeAccounts({ requestCode: {}, proveByCode: { proof_id: "proof" } });
		signedInAs(accounts, "session-1");
		let flow!: flows.ActionProof;
		const page = render(Form, {
			make: () => (flow = new flows.ActionProof(accounts, "password_set")),
		});
		await flow.sendProofCode();
		let resolve!: (value: unknown) => void;
		accounts.proveByCode.mockImplementationOnce(() => new Promise((done) => (resolve = done)));
		const pending = flow.proveByCode("123456");
		await page.rerender({ make: () => flow, open: false });
		signedInAs(accounts, "session-2");
		resolve({ proof_id: "proof" });
		await pending;
		expect(sessionStorage.getItem(ACTION_PROOF_NOTE)).toBeNull();
	});

	it("leaves a newer action note alone even when the older reply was for the same action", async () => {
		const accounts = fakeAccounts({ requestCode: {}, proveByCode: { proof_id: "proof" } });
		signedInAs(accounts, "session-1");
		let flow!: flows.ActionProof;
		const page = render(Form, {
			make: () => (flow = new flows.ActionProof(accounts, "password_set")),
		});
		await flow.sendProofCode();
		let resolve!: (value: unknown) => void;
		accounts.proveByCode.mockImplementationOnce(() => new Promise((done) => (resolve = done)));
		const pending = flow.proveByCode("123456");
		await page.rerender({ make: () => flow, open: false });
		const newer = new flows.ActionProof(accounts, "password_set");
		await newer.sendProofCode();
		resolve({ proof_id: "proof" });
		await pending;
		expect(readNote(ACTION_PROOF_NOTE).purpose).toBe("password_set");
		newer.resume();
		expect(newer.state).toEqual({ step: "prove_code" });
	});

	it("clears a change-email note when the form is torn down while finishing succeeds", async () => {
		const accounts = fakeAccounts({
			requestCode: {},
			proveByCode: { proof_id: "proof" },
			emailChangeStart: { challenge_id: "challenge-1" },
		});
		signedInAs(accounts, "session-1");
		let flow!: flows.ChangeEmail;
		const page = render(Form, { make: () => (flow = new flows.ChangeEmail(accounts)) });
		await flow.sendProofCode();
		await flow.proveByCode("123456");
		await flow.change(NEW_ADDRESS, '"7"');
		expect(readNote(ACTION_PROOF_NOTE).email).toBe(NEW_ADDRESS);
		let resolve!: (value: unknown) => void;
		accounts.emailChangeFinish.mockImplementationOnce(
			() => new Promise((done) => (resolve = done)),
		);
		const pending = flow.finish("654321");
		await page.rerender({ make: () => flow, open: false });
		resolve({});
		await pending;
		expect(sessionStorage.getItem(ACTION_PROOF_NOTE)).toBeNull();
	});
});
