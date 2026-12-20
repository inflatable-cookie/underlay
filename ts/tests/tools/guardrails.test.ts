import { spawnSync } from "node:child_process";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { scanFiles } from "@inflatable-cookie/underlay/tools/guardrails";
import { loadConfig } from "@inflatable-cookie/underlay/tools/guardrails-config";
import { scanModuleScopeBrowserApis } from "../../src/tools/guardrails/scanner";
import { moduleScopeChecks } from "@inflatable-cookie/underlay/tools/templates/sveltekit-ssr";
import { bannedPatterns } from "@inflatable-cookie/underlay/tools/templates/banned-apis";

const tempDirs: string[] = [];

async function makeTempDir(): Promise<string> {
	const dir = await mkdtemp(path.join(tmpdir(), "underlay-guardrails-"));
	tempDirs.push(dir);
	return dir;
}

afterEach(async () => {
	vi.restoreAllMocks();
	await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
});

describe("tools/guardrails", () => {
	it("detects module-scope browser APIs while allowing guarded and function-local access", async () => {
		const dir = await makeTempDir();
		await writeFile(
			path.join(dir, "sample.ts"),
			[
				"const width = window.innerWidth;",
				'const safe = typeof window !== "undefined" ? window.innerWidth : 0;',
				"function handler() { return window.innerWidth; }",
			].join("\n"),
		);
		vi.spyOn(console, "error").mockImplementation(() => undefined);

		const failures = await scanFiles({
			srcDir: dir,
			extensions: [".ts"],
			bannedPatterns: [],
			moduleScopeChecks,
			suppressionPrefix: "guardrails-disable",
		});

		expect(failures).toBe(1);
	});

	it("flags module-scope configureAuth/configureNightfireStrategies/configureSessionCoordinator calls but not declarations or guarded calls", async () => {
		const dir = await makeTempDir();
		await writeFile(
			path.join(dir, "sample.ts"),
			[
				// declaration: must NOT be flagged
				"export function configureAuth(cfg: unknown) { return cfg; }",
				// guarded call: must NOT be flagged
				'if (typeof window !== "undefined") { configureAuth({}); }',
				// function-local call: must NOT be flagged",
				"function setup() { configureNightfireStrategies({}); }",
				// unguarded module-scope calls: 3 flagged
				"configureAuth({});",
				"configureNightfireStrategies({});",
				"configureSessionCoordinator(null);",
			].join("\n"),
		);
		vi.spyOn(console, "error").mockImplementation(() => undefined);

		const failures = await scanFiles({
			srcDir: dir,
			extensions: [".ts"],
			bannedPatterns: [],
			moduleScopeChecks,
			suppressionPrefix: "guardrails-disable",
		});

		expect(failures).toBe(3);
	});

	it("honors suppressions for TypeScript and scans Svelte script blocks", async () => {
		const dir = await makeTempDir();
		await writeFile(
			path.join(dir, "suppressed.ts"),
			[
				"// guardrails-disable-next-line module-scope-browser-api",
				"const width = window.innerWidth;",
			].join("\n"),
		);
		await writeFile(
			path.join(dir, "Component.svelte"),
			"<script>const saved = localStorage.getItem('x');</script>",
		);
		vi.spyOn(console, "error").mockImplementation(() => undefined);

		const failures = await scanFiles({
			srcDir: dir,
			extensions: [".ts", ".svelte"],
			bannedPatterns: [],
			moduleScopeChecks,
			suppressionPrefix: "guardrails-disable",
		});

		expect(failures).toBe(1);
	});

	it("loads package-style templates from config", async () => {
		const dir = await makeTempDir();
		const configPath = path.join(dir, "guardrails.json");
		await writeFile(
			configPath,
			JSON.stringify({
				srcDir: dir,
				extensions: [".ts", ".svelte"],
				bannedPatterns: "@inflatable-cookie/underlay/tools/templates/banned-apis",
				moduleScopeChecks: "@inflatable-cookie/underlay/tools/templates/sveltekit-ssr",
			}),
		);

		const config = await loadConfig(configPath);

		expect(config.srcDir).toBe(dir);
		expect(config.bannedPatterns.map((rule) => rule.name)).toContain(["window", "alert"].join("."));
		expect(config.moduleScopeChecks.map((rule) => rule.name)).toContain("window.*");
	});

	it.each([".guardrailsrc.json", "package.json"])("rejects malformed %s", async (file) => {
		const dir = await makeTempDir();
		if (file === ".guardrailsrc.json") {
			await writeFile(path.join(dir, "package.json"), '{"guardrails":{"srcDir":"./src"}}');
		}
		await writeFile(path.join(dir, file), "{ invalid");

		// Change cwd after Bun starts so the config loader reads the malformed file.
		const result = spawnSync(
			"bun",
			[
				"-e",
				`import { loadConfig } from "./ts/src/tools/guardrails-config.ts";
				process.chdir(process.argv[1]);
				await loadConfig();`,
				dir,
			],
			{ encoding: "utf8" },
		);

		expect(result.status).toBe(1);
		expect(result.stderr).toContain(`Could not load config from ${file}: invalid JSON`);
	});

	it("applies banned API template rules", async () => {
		const dir = await makeTempDir();
		await writeFile(path.join(dir, "sample.ts"), `${["window", "alert"].join(".")}('stop');`);
		vi.spyOn(console, "error").mockImplementation(() => undefined);

		const failures = await scanFiles({
			srcDir: dir,
			extensions: [".ts"],
			bannedPatterns,
			moduleScopeChecks: [],
			suppressionPrefix: "guardrails-disable",
		});

		expect(failures).toBe(1);
	});

	it("passes custom suppressionPrefix through to suppression checks", async () => {
		const dir = await makeTempDir();
		const bannedRule = ["window", "alert"].join(".");
		await writeFile(
			path.join(dir, "sample.ts"),
			[
				"// custom-ignore-next-line module-scope-browser-api",
				"const okWidth = window.innerWidth;",
				"function notify() {",
				`  // custom-ignore-next-line ${bannedRule}`,
				`  ${bannedRule}('suppressed');`,
				`  // guardrails-disable-next-line ${bannedRule}`,
				`  ${bannedRule}('unsuppressed');`,
				"}",
				"// guardrails-disable-next-line module-scope-browser-api",
				"const badWidth = window.innerWidth;",
			].join("\n"),
		);
		vi.spyOn(console, "error").mockImplementation(() => undefined);

		const failures = await scanFiles({
			srcDir: dir,
			extensions: [".ts"],
			bannedPatterns,
			moduleScopeChecks,
			suppressionPrefix: "custom-ignore",
		});

		expect(failures).toBe(2);
	});

	it("fails closed when explicit config file is missing or template import fails", async () => {
		const dir = await makeTempDir();
		const missingConfig = path.join(dir, "missing.json");
		await expect(loadConfig(missingConfig)).rejects.toThrow(/Could not load config/);

		const badTemplateConfig = path.join(dir, "bad-template.json");
		await writeFile(
			badTemplateConfig,
			JSON.stringify({
				srcDir: dir,
				bannedPatterns: "@inflatable-cookie/underlay/tools/templates/does-not-exist",
			}),
		);
		await expect(loadConfig(badTemplateConfig)).rejects.toThrow(
			/Could not load bannedPatterns template/,
		);

		const badSsrTemplateConfig = path.join(dir, "bad-ssr-template.json");
		await writeFile(
			badSsrTemplateConfig,
			JSON.stringify({
				srcDir: dir,
				moduleScopeChecks: "@inflatable-cookie/underlay/tools/templates/does-not-exist",
			}),
		);
		await expect(loadConfig(badSsrTemplateConfig)).rejects.toThrow(
			/Could not load moduleScopeChecks template/,
		);

		const cliMissing = spawnSync(
			"bun",
			[path.resolve("ts/src/tools/guardrails.ts"), "--config", missingConfig],
			{ encoding: "utf8" },
		);
		expect(cliMissing.status).not.toBe(0);

		const cliBadTemplate = spawnSync(
			"bun",
			[path.resolve("ts/src/tools/guardrails.ts"), "--config", badTemplateConfig],
			{ encoding: "utf8" },
		);
		expect(cliBadTemplate.status).not.toBe(0);
	});

	it("skips node_modules, dist, and build directories", async () => {
		const dir = await makeTempDir();
		await writeFile(path.join(dir, "ok.ts"), "export const ok = 1;\n");
		for (const skipped of ["node_modules", "dist", "build"]) {
			const skippedDir = path.join(dir, skipped, "nested");
			await mkdir(skippedDir, { recursive: true });
			await writeFile(path.join(skippedDir, "bad.ts"), "const w = window.innerWidth;\n");
		}
		vi.spyOn(console, "error").mockImplementation(() => undefined);

		const failures = await scanFiles({
			srcDir: dir,
			extensions: [".ts"],
			bannedPatterns: [],
			moduleScopeChecks,
			suppressionPrefix: "guardrails-disable",
		});

		expect(failures).toBe(0);
	});

	it("terminates on non-global and zero-width banned patterns", async () => {
		const dir = await makeTempDir();
		await writeFile(path.join(dir, "sample.ts"), "debugger;\n");
		vi.spyOn(console, "error").mockImplementation(() => undefined);

		const nonGlobal = await scanFiles({
			srcDir: dir,
			extensions: [".ts"],
			bannedPatterns: [{ name: "non-global", regex: /debugger/, message: "no debugger" }],
			moduleScopeChecks: [],
			suppressionPrefix: "guardrails-disable",
		});
		expect(nonGlobal).toBe(1);

		const zeroWidth = await scanFiles({
			srcDir: dir,
			extensions: [".ts"],
			bannedPatterns: [{ name: "zero-width", regex: /(?=debugger)/g, message: "no debugger" }],
			moduleScopeChecks: [],
			suppressionPrefix: "guardrails-disable",
		});
		expect(zeroWidth).toBe(0);
	});

	it("continues past zero-width Unicode matches at astral characters", async () => {
		const dir = await makeTempDir();
		const rulesPath = path.join(dir, "rules.mjs");
		const configPath = path.join(dir, "guardrails.json");
		await writeFile(path.join(dir, "sample.ts"), '// "😀"\ndebugger;\n');
		await writeFile(
			rulesPath,
			`export const bannedPatterns = [
				{ name: "unicode", regex: /(?=😀)|debugger/gu, message: "no debugger" },
				{ name: "unicode-sets", regex: /(?=😀)|debugger/gv, message: "no debugger" },
			];`,
		);
		await writeFile(
			configPath,
			JSON.stringify({ srcDir: dir, extensions: [".ts"], bannedPatterns: rulesPath }),
		);

		// A subprocess timeout bounds the test if a scan gets stuck in the regex loop.
		const result = spawnSync("bun", ["ts/src/tools/guardrails.ts", "--config", configPath], {
			encoding: "utf8",
			timeout: 3_000,
		});
		expect(result.error).toBeUndefined();
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("sample.ts:2: banned unicode.");
		expect(result.stderr).toContain("sample.ts:2: banned unicode-sets.");
		expect(result.stderr).toContain("2 issue(s) found");
	});

	it("does not flag prefix checks on member access of another object", () => {
		const issues = scanModuleScopeBrowserApis(
			[
				"const a = obj.window.foo;",
				"const b = el.location.href;",
				"const c = window.innerWidth;",
			].join("\n"),
			0,
			[
				{ name: "window.*", kind: "prefix", value: "window.", message: "no browser globals" },
				{ name: "location.*", kind: "prefix", value: "location.", message: "no browser globals" },
			],
		);

		expect(issues.map((issue) => issue.name)).toEqual(["window.*"]);
	});

	it("still scans a top-level control block after a function declaration", () => {
		const source = [
			"function helper(value = ')'): number { return window.innerWidth; }",
			"if (enabled) { window.innerHeight; }",
		].join("\n");

		const issues = scanModuleScopeBrowserApis(source, 0, moduleScopeChecks);

		expect(issues.map(({ index }) => index)).toEqual([source.indexOf("window.innerHeight")]);
	});

	it("handles inline object type literals in function return types and typeof storage guards", () => {
		const source = [
			"async function session(): Promise<{ token: string; fetchFn: typeof fetch } | null> {",
			"  return window.location ? { token: 'a', fetchFn: fetch } : null;",
			"}",
			"function readStoredCredential(): { credential: string; sessionId: string } | null {",
			'  if (typeof sessionStorage === "undefined") return null;',
			'  return sessionStorage.getItem("k") ? { credential: "a", sessionId: "b" } : null;',
			"}",
			"function pair(): { a: { nested: number }; b: string } {",
			"  return { a: { nested: window.innerWidth }, b: document.title };",
			"}",
			"function makeFactory(): (x: number) => { y: string } {",
			"  return () => ({ y: window.name });",
			"}",
			"function overloaded(x: string): { a: number };",
			"const guardedSession = typeof sessionStorage !== 'undefined' ? sessionStorage.getItem('k') : null;",
			"const guardedLocal = typeof localStorage !== 'undefined' ? localStorage.getItem('k') : null;",
			"const leaked = window.innerHeight;",
		].join("\n");

		const issues = scanModuleScopeBrowserApis(source, 0, moduleScopeChecks);

		expect(issues.map(({ index }) => index)).toEqual([source.indexOf("window.innerHeight")]);
	});

	it("skips regex literals while still scanning division and real browser API accesses", () => {
		const source = [
			String.raw`const pattern = /['"/\\]window.innerWidth\//gi;`,
			String.raw`if (enabled) /'window.innerWidth/.test(text);`,
			"const ratio = total / window.innerHeight / count;",
			"const quotient = async function () {} / window.devicePixelRatio / divisor;",
			"const width = window.outerWidth;",
		].join("\n");

		const issues = scanModuleScopeBrowserApis(source, 0, moduleScopeChecks);

		expect(issues.map(({ index }) => index)).toEqual([
			source.indexOf("window.innerHeight"),
			source.indexOf("window.devicePixelRatio"),
			source.indexOf("window.outerWidth"),
		]);
	});

	it("tracks nested template interpolations across literals, comments, and function bodies", () => {
		const source = [
			'const result = `window.text ${`nested ${"}" + /* } */ window.first} window.text`} ${',
			"  { fn() { return `local ${window.local}`; }, value: window.second }",
			"} window.text`;",
			"const after = window.third;",
		].join("\n");
		const baseIndex = 17;

		const issues = scanModuleScopeBrowserApis(source, baseIndex, moduleScopeChecks);

		expect(issues.map(({ index }) => index)).toEqual(
			["window.first", "window.second", "window.third"].map(
				(match) => baseIndex + source.indexOf(match),
			),
		);
	});

	it("scans directories with spaces/special chars and runs CLI via symlink, relative path, and spaces", async () => {
		const dir = await makeTempDir();
		const srcWithSpaces = path.join(dir, "src with spaces", "sub#dir");
		await mkdir(srcWithSpaces, { recursive: true });
		await writeFile(path.join(srcWithSpaces, "clean#file.ts"), "export const ok = 1;\n");
		await writeFile(path.join(srcWithSpaces, "bad file.ts"), "const w = window.innerWidth;\n");
		vi.spyOn(console, "error").mockImplementation(() => undefined);

		const failures = await scanFiles({
			srcDir: path.join(dir, "src with spaces"),
			extensions: [".ts"],
			bannedPatterns: [],
			moduleScopeChecks,
			suppressionPrefix: "guardrails-disable",
		});
		expect(failures).toBe(1);

		const cleanDir = path.join(dir, "clean src");
		await mkdir(cleanDir, { recursive: true });
		await writeFile(path.join(cleanDir, "ok.ts"), "export const ok = 1;\n");

		const linkDir = path.join(dir, "bin dir");
		await mkdir(linkDir, { recursive: true });
		const linkPath = path.join(linkDir, "guardrails-link.ts");
		await symlink(path.resolve("ts/src/tools/guardrails.ts"), linkPath);

		const viaRelative = spawnSync("bun", ["ts/src/tools/guardrails.ts", "--src", cleanDir], {
			encoding: "utf8",
		});
		expect(viaRelative.status).toBe(0);
		expect(viaRelative.stdout).toContain("Guardrails passed");

		const viaSymlinkWithSpaces = spawnSync("bun", [linkPath, "--src", cleanDir], {
			encoding: "utf8",
		});
		expect(viaSymlinkWithSpaces.status).toBe(0);
		expect(viaSymlinkWithSpaces.stdout).toContain("Guardrails passed");
	});
});
