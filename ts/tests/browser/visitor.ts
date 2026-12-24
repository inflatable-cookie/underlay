import {
	chromium,
	type Browser,
	type BrowserContext,
	type CDPSession,
	type Page,
} from "playwright-core";
import { expect, inject } from "vitest";
import type { App } from "./page";

declare global {
	var app: App;
	var api: string;
}

const site = inject("site");
const api = inject("api");
let browser: Promise<Browser> | undefined;

/** Do something on the server that no page could. */
export async function act<Reply = any>(what: string, ask: object): Promise<Reply> {
	const reply = await fetch(`${api}/test/${what}`, {
		method: "POST",
		headers: { "content-type": "application/json" },
		body: JSON.stringify(ask),
	});
	expect(reply.status, what).toBe(200);
	return reply.json();
}

export const sql = (text: string) => act("sql", { sql: text });
export const mailed = async (address: string): Promise<string> =>
	(await act("mailed", { address })).code;
export const shows = async (secret: string, step = 0): Promise<string> =>
	(await act("shows", { secret, step })).code;
export const wrong = (code: string) => String((Number(code) + 1) % 1_000_000).padStart(6, "0");

let people = 0;
/** Someone with an account, and a name of their own. */
export async function person(role: string, more: { authenticator?: boolean } = {}) {
	const name = `p${process.pid}-${(people += 1)}`;
	const made = await act<{ id: string; password: string; secret: string; recovery: string[] }>(
		"person",
		{ name, role, ...more },
	);
	return { ...made, address: `${name}@acme.example` };
}

/** Names of what must not be left anywhere. */
const SECRET = new Set([
	"access_token",
	"refresh_token",
	"code",
	"second_factor_code",
	"password",
	"current_password",
	"proof_id",
	"recovery_codes",
	"secret",
	"state",
]);

function secretsIn(value: unknown, name = ""): string[] {
	if (typeof value === "string") return SECRET.has(name) && value !== "" ? [value] : [];
	if (typeof value !== "object" || value === null) return [];
	return Object.entries(value).flatMap(([key, inner]) =>
		secretsIn(inner, Array.isArray(value) ? name : key),
	);
}

/** Someone's browser, on an IP of its own. */
export class Visitor {
	/** Every secret that went over the wire, and everything that could give one away. */
	readonly #secrets = new Set<string>();
	readonly #seen: string[] = [];
	readonly #reading: Promise<unknown>[] = [];
	/** The path of each call to the server. */
	readonly calls: string[] = [];

	private constructor(
		readonly context: BrowserContext,
		readonly page: Page,
		readonly devices: CDPSession,
	) {}

	static async arrive(path = "/"): Promise<Visitor> {
		browser ??= chromium.connect(inject("browser"));
		const context = await (
			await browser
		).newContext({
			extraHTTPHeaders: { "x-test-ip": `10.${process.pid % 250}.${(people += 1) % 250}.7` },
		});
		await context.addInitScript(`globalThis.api = ${JSON.stringify(api)}`);
		const page = await context.newPage();
		const devices = await context.newCDPSession(page);
		const visitor = new Visitor(context, page, devices);
		visitor.#watch();
		await page.goto(site + path);
		return visitor;
	}

	#watch(): void {
		this.context.on("console", (line) => this.#seen.push(line.text()));
		this.context.on("weberror", (error) => this.#seen.push(`uncaught ${error.error()}`));
		this.context.on("request", (request) => {
			if (!request.url().startsWith(`${api}/v1/auth`)) return;
			this.calls.push(request.url().slice(`${api}/v1/auth`.length));
			this.#seen.push(request.url());
			for (const secret of secretsIn(request.postDataJSON())) this.#secrets.add(secret);
		});
		this.context.on("response", (response) => {
			if (!response.url().startsWith(`${api}/v1/auth`)) return;
			const read = async () => {
				for (const secret of secretsIn(await response.json())) this.#secrets.add(secret);
			};
			this.#reading.push(read().catch(() => {}));
		});
	}

	/** A device that makes passkeys and says yes. */
	async hasDevice(): Promise<string> {
		await this.devices.send("WebAuthn.enable");
		const { authenticatorId } = await this.devices.send("WebAuthn.addVirtualAuthenticator", {
			options: {
				protocol: "ctap2",
				transport: "internal",
				hasResidentKey: true,
				hasUserVerification: true,
				isUserVerified: true,
				automaticPresenceSimulation: true,
			},
		});
		return authenticatorId;
	}

	async show(flow: Exclude<keyof App["runtime"], "toRefusal">, ...rest: unknown[]): Promise<void> {
		await this.page.evaluate(
			([name, args]) => {
				const Shown = app.runtime[name] as unknown as new (...args: any[]) => any;
				app.show(new Shown(app.accounts, ...args));
			},
			[flow, rest] as const,
		);
	}

	/** Call a method of the flow shown, and wait until it is done. */
	async does(method: string, ...args: unknown[]): Promise<void> {
		await this.page.evaluate(([method, args]) => (app.flow as any)[method](...args), [
			method,
			args,
		] as const);
	}

	/** Wait for a step, with this refusal or none, as the page draws it. */
	async sees(step: string, refusal = ""): Promise<void> {
		const drawn = `output[data-step="${step}"][data-busy=false][data-refusal="${refusal}"]`;
		try {
			await this.page.locator(drawn).waitFor({ state: "attached", timeout: 8000 });
		} catch {
			const shown = await this.page.locator("output").evaluate((output) => output.outerHTML);
			throw new Error(`expected ${step} ${refusal}, but the page has ${shown}`);
		}
	}

	async drawn(name: "who" | "wait"): Promise<string | null> {
		return this.page.locator("output").getAttribute(`data-${name}`);
	}

	state(): Promise<any> {
		return this.page.evaluate(() => JSON.parse(JSON.stringify((app.flow as any).state)));
	}

	/** Come back to the site as a new page does, with only the cookies. */
	async reload(path = "/"): Promise<string> {
		await this.page.goto(site + path);
		return this.page.evaluate(async () => (await app.accounts.session.initialize()).status);
	}

	/** In with an emailed code. */
	async signIn(address: string): Promise<void> {
		await this.show("SignIn");
		await this.does("sendCode", address);
		await this.does("finishCode", await mailed(address));
		await this.sees("done");
		expect(await this.drawn("who")).toBe(address);
	}

	/** Go to Google, agree there and come back. */
	async agreesAtGoogle(who: { id: string; address: string; hosted: boolean }): Promise<string> {
		let back = "";
		await this.page.route("https://accounts.google.com/**", async (route) => {
			back = (await act("agree", { url: route.request().url(), ...who })).to;
			await route.fulfill({ status: 302, headers: { location: back } });
		});
		await this.page.evaluate((method) => void (app.flow as any)[method](), "google" as string);
		await this.page.waitForURL((url) => url.searchParams.has("code"));
		return back;
	}

	/** Look everywhere a secret could have been left, and go. */
	async goes(): Promise<void> {
		await Promise.all(this.#reading);
		for (const cookie of await this.context.cookies()) {
			if (cookie.httpOnly) this.#secrets.add(cookie.value);
			else expect(["csrf_token", "logged_in"]).toContain(cookie.name);
		}
		for (const page of this.context.pages()) {
			this.#seen.push(page.url());
			const kept = await page.evaluate(async () => ({
				storage: { ...localStorage, ...sessionStorage },
				databases: await indexedDB.databases(),
				cookies: document.cookie,
			}));
			expect(kept.storage).toEqual({});
			expect(kept.databases).toEqual([]);
			this.#seen.push(kept.cookies);
		}
		expect(this.#secrets.size, "secrets that were watched for").toBeGreaterThan(0);
		const seen = this.#seen.join("\n");
		expect(seen).not.toContain("uncaught");
		for (const secret of this.#secrets) {
			if (seen.includes(secret)) throw new Error(`a secret was left: ${secret}\n${seen}`);
		}
		await this.context.close();
	}
}

/** Someone comes, does this and goes without leaving a secret. */
export async function visit(doing: (visitor: Visitor) => Promise<void>, path?: string) {
	const visitor = await Visitor.arrive(path);
	await doing(visitor);
	await visitor.goes();
}
