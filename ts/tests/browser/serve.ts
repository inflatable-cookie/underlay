import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { chromium, type BrowserServer } from "playwright-core";
import { build } from "vite";
import type { TestProject } from "vitest/node";

declare module "vitest" {
	export interface ProvidedContext {
		site: string;
		api: string;
		browser: string;
	}
}

/** Build the page, start the handlers and a browser, and stop them afterwards. */
export default async function serve(project: TestProject) {
	const page = await mkdtemp(path.join(tmpdir(), "underlay-browser-"));
	await build({
		configFile: false,
		logLevel: "error",
		plugins: [svelte()],
		build: {
			outDir: page,
			lib: {
				entry: path.join(import.meta.dirname, "page.ts"),
				formats: ["es"],
				fileName: () => "page.js",
			},
		},
	});

	const test = ["--lib", "accounts::browser_server::serve", "--", "--ignored", "--nocapture"];
	const server = spawn("oxide", ["test", "-p", "underlay-auth", "--all-features", ...test], {
		env: { ...process.env, UNDERLAY_BROWSER_PAGE: page },
		stdio: ["ignore", "pipe", "pipe"],
	});
	const ended = new Promise<void>((resolve) => server.once("exit", () => resolve()));
	let said = "";
	const at = await new Promise<{ site: string; api: string }>((resolve, reject) => {
		const read = (chunk: Buffer) => {
			said += chunk;
			const found = said.match(/^serving (.+)$/m);
			if (found) resolve(JSON.parse(found[1]));
		};
		server.stdout.on("data", read);
		server.stderr.on("data", read);
		server.once("error", reject);
		server.once("exit", () => reject(new Error(`The server did not start:\n${said}`)));
	});
	const browser: BrowserServer = await chromium.launchServer();
	project.provide("site", at.site);
	project.provide("api", at.api);
	project.provide("browser", browser.wsEndpoint());

	return async () => {
		await browser.close();
		await fetch(`${at.api}/test/stop`, { method: "POST" });
		await ended;
		if (said.includes("panicked")) console.error(said);
		await rm(page, { recursive: true });
	};
}
