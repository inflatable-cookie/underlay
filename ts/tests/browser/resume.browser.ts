import { describe, expect, it } from "vitest";
import { mailed, person, shows, visit } from "./visitor";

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
