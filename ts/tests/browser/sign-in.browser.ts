import { describe, expect, it } from "vitest";
import { mailed, person, shows, sql, visit, wrong } from "./visitor";

describe("signing in", () => {
	it("creates an account with an emailed code, and finds it again after a reload", () =>
		visit(async (robin) => {
			const address = `new-${process.pid}@acme.example`;
			await robin.show("SignIn");
			await robin.page.evaluate((address) => {
				const flow = app.flow as InstanceType<typeof app.runtime.SignIn>;
				void flow.sendCode(address);
				void flow.sendCode(address);
			}, address);
			await robin.sees("code");
			expect(robin.calls).toEqual(["/entry"]);
			expect(Number(await robin.drawn("wait"))).toBeGreaterThan(25);
			await robin.does("resendCode");
			expect(robin.calls).toEqual(["/entry"]);

			const code = await mailed(address);
			await robin.does("finishCode", wrong(code));
			await robin.sees("code", "auth.email_entry.invalid");
			await robin.does("finishCode", code);
			await robin.sees("code", "acme.age_needed");
			await robin.does("finishCode", code, { role: "member" });
			await robin.sees("done");
			const { session } = await robin.state();
			expect(session).toMatchObject({ auth_outcome: "signup", shop: "shop of member" });
			expect(session).not.toHaveProperty("access_token");

			expect(await robin.reload()).toBe("success");
			expect(await robin.drawn("who")).toBe(address);
			await robin.page.evaluate(() => app.accounts.signOut());
			await robin.page.locator('output[data-who=""]').waitFor({ state: "attached" });
			expect(await robin.reload()).toBe("revoked");
		}));

	it("asks for the authenticator after an emailed code", () =>
		visit(async (robin) => {
			const who = await person("learner", { authenticator: true });
			await robin.show("SignIn");
			await robin.does("sendCode", who.address);
			await robin.does("finishCode", await mailed(who.address));
			await robin.sees("second_factor");
			await robin.does("secondFactor", wrong(await shows(who.secret)));
			await robin.sees("second_factor", "auth.2fa_invalid");
			await robin.does("secondFactor", await shows(who.secret));
			await robin.sees("done");
		}));

	it("takes a password and then an authenticator, a recovery code or an emailed code", () =>
		visit(async (robin) => {
			const who = await person("learner", { authenticator: true });
			await robin.show("SignIn");
			await robin.does("password", who.address, "not this one");
			await robin.sees("start", "auth.wrong_credentials");
			for (const code of [() => shows(who.secret), async () => who.recovery[0]]) {
				await robin.does("password", who.address, who.password);
				await robin.sees("second_factor");
				expect((await robin.state()).choices).toEqual(["totp", "email_totp"]);
				await robin.does("secondFactor", await code());
				await robin.sees("done");
				await robin.does("leave");
			}
			await robin.does("password", who.address, who.password);
			await robin.does("secondFactorByEmail");
			await robin.sees("second_factor");
			expect((await robin.state()).choices).toEqual(["email_totp"]);
			await robin.does("secondFactor", await mailed(who.address));
			await robin.sees("done");
		}));

	it("tells how long a lock lasts, across origins", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.show("SignIn");
			for (let guess = 0; guess < 5; guess += 1) {
				await robin.does("password", who.address, `guess ${guess}`);
			}
			await robin.does("password", who.address, who.password);
			await robin.sees("start", "auth.rate_limited");
			const wait = await robin.page.evaluate(() => (app.flow as any).refusal.retryAfter);
			expect(wait).toBeGreaterThan(800);
		}));

	it("signs nobody in after they left", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.show("SignIn");
			await robin.page.evaluate(
				([address, password]) => {
					const flow = app.flow as InstanceType<typeof app.runtime.SignIn>;
					void flow.password(address, password);
					setTimeout(() => flow.leave(), 5);
				},
				[who.address, who.password],
			);
			await robin.page.waitForTimeout(700);
			await robin.sees("start");
			expect(await robin.drawn("who")).toBe("");
			await robin.does("password", who.address, "not this one");
			await robin.sees("start", "auth.wrong_credentials");
		}));

	it("sets up a first authenticator on the way in", () =>
		visit(async (robin) => {
			const who = await person("staff");
			await sql(
				`UPDATE auth.users SET factor_setup_until = now() + interval '1 hour' WHERE id = '${who.id}'`,
			);
			await robin.show("SignIn");
			await robin.does("password", who.address, who.password);
			await robin.sees("second_factor");
			expect(Number(await robin.drawn("wait"))).toBeGreaterThan(25);
			await robin.does("secondFactor", await mailed(who.address));
			await robin.sees("factor_setup");
			await robin.does("setUpAuthenticator");
			const { authenticator } = await robin.state();
			expect(authenticator.qr_svg).toContain("<svg");
			await robin.does("finishAuthenticator", await shows(authenticator.secret));
			await robin.sees("done");
			const { recovery_codes, session } = await robin.state();
			expect(recovery_codes).toHaveLength(10);
			expect(session.second_factor.enrolled).toBe(true);
		}));

	it("adds a first passkey on the way in, and signs in with it", () =>
		visit(async (robin) => {
			const who = await person("staff");
			await sql(
				`UPDATE auth.users SET factor_setup_until = now() + interval '1 hour' WHERE id = '${who.id}'`,
			);
			await robin.show("SignIn");
			await robin.does("password", who.address, who.password);
			await robin.does("secondFactor", await mailed(who.address));
			const authenticatorId = await robin.hasDevice();
			await robin.does("addPasskey", "Blue key");
			await robin.sees("done");
			for (const address of [undefined, who.address]) {
				await robin.does("leave");
				await robin.does("passkey", address);
				await robin.sees("done");
				expect((await robin.state()).session.user.email).toBe(who.address);
			}
			// Leaving takes the browser's question away, so that the next one can be asked.
			const answers = (enabled: boolean) =>
				robin.devices.send("WebAuthn.setAutomaticPresenceSimulation", { authenticatorId, enabled });
			await robin.does("leave");
			await answers(false);
			await robin.page.evaluate(() => void (app.flow as any).passkey());
			await robin.page.locator("output[data-busy=true]").waitFor({ state: "attached" });
			await robin.does("leave");
			await answers(true);
			await robin.sees("start");
			await robin.does("passkey");
			await robin.sees("done");
		}));

	it("resets a password, also from the link in a message", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.show("PasswordReset");
			await robin.does("sendCode", who.address);
			await robin.sees("code");
			await robin.does("finishCode", wrong(await mailed(who.address)));
			await robin.sees("code", "auth.password_reset.invalid_code");
			await robin.does("finishCode", await mailed(who.address));
			await robin.sees("password");
			await robin.does("setPassword", "12345678");
			await robin.sees("password", "auth.password_weak");
			await robin.does("setPassword", "a purple tricycle");
			await robin.sees("done");

			await robin.show("PasswordReset");
			await robin.does("sendCode", who.address);
			const { attempt_id } = await robin.state();
			const code = await mailed(who.address);
			await robin.show("PasswordReset", { attempt_id });
			await robin.sees("code");
			await robin.does("finishCode", code);
			await robin.does("setPassword", "an orange unicycle");
			await robin.sees("done");

			await robin.show("SignIn");
			await robin.does("password", who.address, "an orange unicycle");
			await robin.sees("done");
		}));
});
