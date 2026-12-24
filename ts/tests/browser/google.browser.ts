import { describe, expect, it } from "vitest";
import { mailed, person, sql, visit, Visitor } from "./visitor";

describe("Google", () => {
	it("creates an account, and signs in to it again", () =>
		visit(async (robin) => {
			const address = `gmail-${process.pid}@gmail.com`;
			for (const outcome of ["signup", "signin"]) {
				await robin.show("SignIn");
				await robin.agreesAtGoogle({ id: `g-${process.pid}`, address, hosted: true });
				await robin.show("SignIn");
				await robin.does("returnFromGoogle", {});
				await robin.sees("done");
				expect((await robin.state()).session).toMatchObject({ auth_outcome: outcome });
				expect(new URL(robin.page.url()).search).toBe("");
			}
		}));

	it("asks for a code where Google does not speak for the address", () =>
		visit(async (robin) => {
			const address = `robin-${process.pid}@elsewhere.example`;
			await robin.show("SignIn");
			await robin.agreesAtGoogle({ id: `e-${process.pid}`, address, hosted: false });
			await robin.show("SignIn");
			await robin.does("returnFromGoogle", {});
			await robin.sees("code");
			await robin.does("finishCode", await mailed(address), {});
			await robin.sees("done");
			expect(await robin.drawn("who")).toBe(address);
		}));

	it("links an account, in the session that started it", () =>
		visit(async (robin) => {
			const who = await person("learner");
			await robin.signIn(who.address);
			await robin.show("LinkGoogle");
			await robin.page.evaluate(() => {
				(app.flow as any).google = (app.flow as any).start;
			});
			await robin.agreesAtGoogle({ id: `l-${who.id}`, address: "robin@gmail.com", hosted: true });
			await robin.show("SignIn");
			await robin.does("returnFromGoogle");
			await robin.sees("linked");
			await robin.show("Methods");
			await robin.does("load");
			const { methods } = await robin.state();
			expect(methods).toContainEqual(
				expect.objectContaining({ method: "oauth_google", label: "robin@gmail.com" }),
			);

			await robin.show("RemoveMethod", "google");
			await robin.does("proveByPassword", who.password);
			await robin.does("remove");
			await robin.sees("done");
		}));

	it("finishes nothing that another browser started", () =>
		visit(async (robin) => {
			const thief = await Visitor.arrive();
			await thief.show("SignIn");
			await thief.page.route("**/google?**", (route) => route.abort());
			const link = await thief
				.agreesAtGoogle({ id: "g-thief", address: "thief@gmail.com", hosted: true })
				.catch(() => "");
			await thief.context.close();

			await robin.show("SignIn");
			await robin.page.goto(link || `${robin.page.url()}google?state=theirs&code=theirs`);
			await robin.show("SignIn");
			await robin.does("returnFromGoogle", {});
			await robin.sees("start", "auth.challenge_invalid");
			expect(robin.calls).toEqual([]);
			// So that there is a secret to look for.
			await robin.does("password", "nobody@acme.example", "a password");
			await sql("SELECT 1");
		}));
});
