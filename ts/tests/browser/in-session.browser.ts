import { describe, expect, it } from "vitest";
import { mailed, person, shows, sql, visit, wrong } from "./visitor";

/** The sign-in is no longer fresh. */
const grown = (id: string) =>
	sql(
		`UPDATE auth.session SET authenticated_at = now() - interval '16 minutes' WHERE user_id = '${id}'`,
	);

describe("in a session", () => {
	it("raises it once for every tab, while another tab refreshes", () =>
		visit(async (robin) => {
			const who = await person("member", { authenticator: true });
			await robin.signIn(who.address);
			const other = await robin.context.newPage();
			await other.goto(robin.page.url());
			const { session_id } = (await robin.state()).session;
			const refresh = () =>
				other.evaluate(async () => {
					const outcome = await app.accounts.session.refresh();
					return [outcome.status, app.accounts.session.getSessionId()];
				});
			expect(await refresh()).toEqual(["success", session_id]);

			await robin.show("Raise");
			await robin.does("authenticator", wrong(await shows(who.secret)));
			await robin.sees("start", "auth.2fa_invalid");
			const code = await shows(who.secret);
			const [, ...refreshed] = await Promise.all([
				robin.does("authenticator", code),
				refresh(),
				refresh(),
			]);
			expect(refreshed).toEqual([
				["success", session_id],
				["success", session_id],
			]);
			await robin.sees("done");
			const raised = (await robin.state()).session;
			expect(raised.session_id).toBe(session_id);
			expect(raised.second_factor.until).toBeTruthy();

			// The cookie is the newest one, so it still works after the replay window.
			await sql(
				`UPDATE auth.session SET refresh_token_expires_at = refresh_token_expires_at - interval '1 minute' WHERE id = '${session_id}'`,
			);
			expect(await refresh()).toEqual(["success", session_id]);
			expect(await robin.reload()).toBe("success");
		}));

	it("raises it by email and by passkey", () =>
		visit(async (robin) => {
			const who = await person("member");
			await robin.hasDevice();
			// An emailed code raises only a session that began with a password.
			await robin.show("SignIn");
			await robin.does("password", who.address, who.password);
			await robin.sees("done");
			await robin.show("Raise");
			await robin.does("sendCode");
			await robin.sees("code");
			await robin.does("finishCode", await mailed(who.address));
			await robin.sees("done");

			await robin.show("AddPasskey");
			await robin.does("add", "Blue key");
			await robin.sees("done");
			expect((await robin.state()).session.second_factor.enrolled).toBe(true);
			await robin.signIn(who.address);
			await robin.show("Raise");
			await robin.does("passkey");
			await robin.sees("done");
			expect((await robin.state()).session.second_factor.until).toBeTruthy();
		}));

	it("asks for a proof once the sign-in is old, and adds and removes a passkey", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.hasDevice();
			await robin.signIn(who.address);
			await grown(who.id);
			await robin.show("AddPasskey");
			await robin.does("add", "Blue key");
			await robin.sees("prove", "auth.recent_sign_in_required");
			await robin.does("sendProofCode");
			await robin.sees("prove_code");
			await robin.does("proveByCode", await mailed(who.address));
			await robin.sees("proved");
			await robin.does("add", "Blue key");
			await robin.sees("done");

			await robin.show("Methods");
			await robin.does("load");
			const found = (await robin.state()).methods.find((m: any) => m.method === "passkey");
			expect(found.label).toBe("Blue key");
			await robin.does("renamePasskey", found.passkey_id, "Red key");
			await robin.sees("loaded");
			expect(JSON.stringify((await robin.state()).methods)).toContain("Red key");

			await robin.show("RemoveMethod", { passkey_id: found.passkey_id });
			await robin.sees("prove");
			await robin.does("proveByPasskey");
			await robin.sees("proved");
			await robin.does("remove");
			await robin.sees("done");
		}));

	it("turns an authenticator on and off", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.signIn(who.address);
			await robin.show("AddAuthenticator");
			await robin.does("start");
			await robin.sees("authenticator");
			const { secret } = (await robin.state()).authenticator;
			await robin.does("finish", wrong(await shows(secret)));
			await robin.sees("authenticator", "auth.2fa_invalid");
			await robin.does("finish", await shows(secret));
			await robin.sees("done");
			expect((await robin.state()).recovery_codes).toHaveLength(10);

			await robin.show("RemoveMethod", "authenticator");
			await robin.does("proveByAuthenticator", await shows(secret, 1));
			await robin.sees("proved");
			await robin.does("remove");
			await robin.sees("done");
			expect(await robin.reload()).toBe("success");
		}));

	it("sets a first password and changes it, which signs the person out", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await sql(`DELETE FROM auth.credential WHERE user_id = '${who.id}'`);
			await robin.signIn(who.address);
			await robin.show("SetPassword");
			await robin.does("set", "a purple tricycle");
			await robin.sees("done");
			await robin.show("ChangePassword");
			await robin.does("change", "an orange unicycle", "not this one");
			await robin.sees("start", "auth.wrong_password");
			await robin.does("change", "an orange unicycle", "a purple tricycle");
			await robin.sees("done");
			expect(await robin.drawn("who")).toBe("");
			expect(await robin.reload()).toBe("revoked");
		}));

	it("moves the account to another address", () =>
		visit(async (robin) => {
			const who = await person("learner");
			const next = `moved-${who.address}`;
			await robin.signIn(who.address);
			await robin.show("Methods");
			await robin.does("load");
			const { etag } = await robin.state();
			await robin.show("ChangeEmail");
			await robin.does("proveByPassword", who.password);
			await robin.does("change", next, '"an old one"');
			await robin.sees("proved", "resource.precondition_failed");
			await robin.does("change", next, etag);
			await robin.sees("code");
			await robin.does("finish", wrong(await mailed(next)));
			await robin.sees("code", "auth.email_totp.invalid_code");
			await robin.does("finish", await mailed(next));
			await robin.sees("done");
			expect(await robin.reload()).toBe("success");
			expect(await robin.drawn("who")).toBe(next);
		}));

	it("verifies the address", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await sql(`UPDATE auth.users SET email_verified_at = NULL WHERE id = '${who.id}'`);
			await robin.show("SignIn");
			await robin.does("password", who.address, who.password);
			expect((await robin.state()).session.user.email_verified).toBe(false);
			await robin.show("VerifyEmail");
			await robin.does("sendCode");
			await robin.sees("code");
			await robin.does("finishCode", await mailed(who.address));
			await robin.sees("done");
		}));

	it("lists sessions, ends the others and then all of them", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.signIn(who.address);
			await robin.signIn(who.address);
			await robin.signIn(who.address);
			await robin.show("Sessions");
			await robin.does("load");
			const { sessions } = await robin.state();
			expect(sessions.map((s: any) => s.current)).toEqual([true, false, false]);
			await robin.does("end", sessions[1].session_id);
			expect((await robin.state()).sessions).toHaveLength(2);
			await robin.does("endOthers");
			expect((await robin.state()).sessions).toHaveLength(1);
			expect(await robin.drawn("who")).toBe(who.address);
			await robin.page.evaluate(() => app.accounts.signOutEverywhere({}));
			await robin.page.locator('output[data-who=""]').waitFor({ state: "attached" });
			expect(await robin.reload()).toBe("revoked");
		}));
});
