import { describe, expect, it } from "vitest";
import { mailed, person, shows, sql, visit } from "./visitor";

describe("resuming an emailed code after a reload", () => {
	it("signs in with the same code after a real reload", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.show("SignIn");
			await robin.does("sendCode", who.address);
			await robin.sees("code");
			const code = await mailed(who.address);

			await robin.reload();
			await robin.show("SignIn");
			await robin.does("resume");
			await robin.sees("code");
			await robin.does("finishCode", code);
			await robin.sees("done");
			expect(await robin.drawn("who")).toBe(who.address);
		}));

	it("resets a password with the same code after a real reload", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.show("PasswordReset");
			await robin.does("sendCode", who.address);
			await robin.sees("code");
			const code = await mailed(who.address);

			await robin.reload();
			await robin.show("PasswordReset");
			await robin.does("resume");
			await robin.sees("code");
			await robin.does("finishCode", code);
			await robin.sees("password");
			await robin.does("setPassword", "a purple tricycle");
			await robin.sees("done");
		}));

	it("resumes nothing after signing in and reloading", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.show("SignIn");
			await robin.does("sendCode", who.address);
			await robin.does("finishCode", await mailed(who.address));
			await robin.sees("done");

			await robin.reload();
			await robin.show("SignIn");
			await robin.does("resume");
			await robin.sees("start");
			expect(await robin.page.evaluate(() => Object.keys(sessionStorage))).toEqual([]);
		}));

	it("does not resume a used reset code after reloading at the password step", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.show("PasswordReset");
			await robin.does("sendCode", who.address);
			const code = await mailed(who.address);
			await robin.does("finishCode", code);
			await robin.sees("password");
			expect(await robin.page.evaluate(() => Object.keys(sessionStorage))).toEqual([]);

			await robin.reload();
			await robin.show("PasswordReset");
			await robin.does("resume");
			await robin.sees("start");
		}));

	it("resumes nothing after resetting a password and reloading", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.show("PasswordReset");
			await robin.does("sendCode", who.address);
			await robin.does("finishCode", await mailed(who.address));
			await robin.does("setPassword", "a purple tricycle");
			await robin.sees("done");

			await robin.reload();
			await robin.show("PasswordReset");
			await robin.does("resume");
			await robin.sees("start");
			expect(await robin.page.evaluate(() => Object.keys(sessionStorage))).toEqual([]);
		}));

	it("does not resume a code used when the page closed the sign-in form on success", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.page.evaluate(() => app.showClosing("SignIn"));
			await robin.does("sendCode", who.address);
			await robin.sees("code");
			const code = await mailed(who.address);
			await robin.does("finishCode", code);
			await robin.page.locator(`output[data-who="${who.address}"]`).waitFor({ state: "attached" });

			await robin.page.evaluate(() => app.accounts.signOut());
			await robin.page.locator('output[data-who=""]').waitFor({ state: "attached" });
			await robin.show("SignIn");
			await robin.does("resume");
			await robin.sees("start");
			expect(await robin.page.evaluate(() => Object.keys(sessionStorage))).toEqual([]);
		}));

	it("types the emailed code again after a reload when an authenticator is also needed", () =>
		visit(async (robin) => {
			const who = await person("learner", { authenticator: true });
			await robin.show("SignIn");
			await robin.does("sendCode", who.address);
			const code = await mailed(who.address);
			await robin.does("finishCode", code);
			await robin.sees("second_factor");

			await robin.reload();
			await robin.show("SignIn");
			await robin.does("resume");
			await robin.sees("code");
			await robin.does("finishCode", code);
			await robin.sees("second_factor");
			await robin.does("secondFactor", await shows(who.secret));
			await robin.sees("done");
		}));
});

describe("resuming an emailed code inside a session after a reload", () => {
	it("verifies the address with the same code after a real reload", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await sql(`UPDATE auth.users SET email_verified_at = NULL WHERE id = '${who.id}'`);
			await robin.show("SignIn");
			await robin.does("password", who.address, who.password);
			await robin.sees("done");
			await robin.show("VerifyEmail");
			await robin.does("sendCode");
			await robin.sees("code");
			const code = await mailed(who.address);

			expect(await robin.reload()).toBe("success");
			await robin.show("VerifyEmail");
			await robin.does("resume");
			await robin.sees("code");
			await robin.does("finishCode", code);
			await robin.sees("done");
		}));

	it("raises the session with the same code after a real reload", () =>
		visit(async (robin) => {
			const who = await person("member");
			await robin.show("SignIn");
			await robin.does("password", who.address, who.password);
			await robin.sees("done");
			await robin.show("Raise");
			await robin.does("sendCode");
			await robin.sees("code");
			const code = await mailed(who.address);

			expect(await robin.reload()).toBe("success");
			await robin.show("Raise");
			await robin.does("resume");
			await robin.sees("code");
			await robin.does("finishCode", code);
			await robin.sees("done");
			expect((await robin.state()).session.second_factor.until).toBeTruthy();
		}));

	it("changes the address with the same code after a real reload", () =>
		visit(async (robin) => {
			const who = await person("learner");
			const next = `moved-${who.address}`;
			await robin.signIn(who.address);
			await robin.show("Methods");
			await robin.does("load");
			const { etag } = await robin.state();
			await robin.show("ChangeEmail");
			await robin.does("proveByPassword", who.password);
			await robin.does("change", next, etag);
			await robin.sees("code");
			const code = await mailed(next);

			expect(await robin.reload()).toBe("success");
			await robin.show("ChangeEmail");
			await robin.does("resume");
			await robin.sees("code");
			expect(await robin.state()).toMatchObject({ email: next });
			await robin.does("finish", code);
			await robin.sees("done");
			expect(await robin.reload()).toBe("success");
			expect(await robin.drawn("who")).toBe(next);
		}));

	it("proves an action with the same code after a real reload, and not another action", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await sql(`DELETE FROM auth.credential WHERE user_id = '${who.id}'`);
			await robin.signIn(who.address);
			await sql(
				`UPDATE auth.session SET authenticated_at = now() - interval '16 minutes' WHERE user_id = '${who.id}'`,
			);
			await robin.show("SetPassword");
			await robin.does("set", "a purple tricycle");
			await robin.sees("prove", "auth.recent_sign_in_required");
			await robin.does("sendProofCode");
			await robin.sees("prove_code");
			const code = await mailed(who.address);

			expect(await robin.reload()).toBe("success");
			await robin.show("AddAuthenticator");
			await robin.does("resume");
			await robin.sees("start");
			await robin.show("SetPassword");
			await robin.does("resume");
			await robin.sees("prove_code");
			await robin.does("proveByCode", code);
			await robin.sees("proved");
			await robin.does("set", "a purple tricycle");
			await robin.sees("done");
		}));
});
