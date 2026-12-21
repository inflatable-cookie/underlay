import { execFile, spawnSync } from "node:child_process";
import { mkdtemp, mkdir, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterEach, describe, expect, it } from "vitest";

const execFileAsync = promisify(execFile);
const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const securityCli = path.join(repoRoot, "ts/bin/underlay-consumer-security.sh");
const workspaceShapeTool = path.join(repoRoot, "ts/src/tools/workspace-shape.ts");
const envAuthorityTool = path.join(repoRoot, "ts/config/tools/env-authority.ts");

const hasRg = spawnSync("rg", ["--version"]).status === 0;
const hasGit = spawnSync("git", ["--version"]).status === 0;
const cspOnlyEnv = {
	...process.env,
	CONFORMANCE_SKIP:
		"env-fail-closed,db-errors,openapi-gated,seeds-gated,html-sanitized,svg-blacklist,tracked-secrets,totp-cipher,canonical-sessions,role-hierarchy,refresh-recheck,per-row-reorder,row-enrichment-loop,bounded-queries,detail-fanout,cors-canonical,build-env-read",
};
const rowEnrichmentOnlyEnv = {
	...process.env,
	CONFORMANCE_SKIP: cspOnlyEnv.CONFORMANCE_SKIP.split(",")
		.filter((check) => check !== "row-enrichment-loop")
		.join(","),
};
const trackedSecretsOnlyEnv = {
	...process.env,
	CONFORMANCE_SKIP: cspOnlyEnv.CONFORMANCE_SKIP.split(",")
		.filter((check) => check !== "tracked-secrets")
		.join(","),
};

// Every test in this file spawns bash/bun subprocesses; 30s keeps full-suite
// load from flaking the 5s default.
const SUBPROCESS_TIMEOUT_MS = 30_000;

const tempDirs: string[] = [];

async function makeTempDir(): Promise<string> {
	const dir = await mkdtemp(path.join(tmpdir(), "underlay-cli-tools-"));
	tempDirs.push(dir);
	return dir;
}

async function runRowEnrichment(source: string): Promise<string> {
	const dir = await makeTempDir();
	await mkdir(path.join(dir, "src"), { recursive: true });
	await writeFile(path.join(dir, "src/rows.rs"), source);
	try {
		return (await execFileAsync("/bin/bash", [securityCli, dir], { env: rowEnrichmentOnlyEnv }))
			.stdout;
	} catch (error) {
		return (error as { stdout?: string }).stdout ?? "";
	}
}

afterEach(async () => {
	await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
});

describe("tools CLI entrypoints and security script", () => {
	it.skipIf(!hasRg)(
		"detects and allows borrowed row loop iterables",
		async () => {
			// All eight cases share one script run over one fixture: the analyzer
			// reports every file in a single pass.
			const iterables = ["&changes", "&mut changes", "changes.iter()", "changes.iter_mut()"];
			const dir = await makeTempDir();
			await mkdir(path.join(dir, "src"), { recursive: true });
			for (let index = 0; index < iterables.length; index += 1) {
				const iterable = iterables[index]!;
				await writeFile(
					path.join(dir, `src/detect-${index}.rs`),
					`pub async fn enrich(mut changes: Vec<Change>, pool: &PgPool) -> Result<()> {\n` +
						`    for change in ${iterable} {\n` +
						"        enrich_one(pool, change).await?;\n" +
						"    }\n    Ok(())\n}\n",
				);
				await writeFile(
					path.join(dir, `src/allow-${index}.rs`),
					`pub async fn enrich(mut changes: Vec<Change>, pool: &PgPool) -> Result<()> {\n` +
						`    // conformance: allow row-enrichment-loop: borrowed iterable ${index}\n` +
						`    for change in ${iterable} {\n` +
						"        enrich_one(pool, change).await?;\n" +
						"    }\n    Ok(())\n}\n",
				);
			}
			let output: string;
			try {
				output = (
					await execFileAsync("/bin/bash", [securityCli, dir], { env: rowEnrichmentOnlyEnv })
				).stdout;
			} catch (error) {
				output = (error as { stdout?: string }).stdout ?? "";
			}
			for (let index = 0; index < iterables.length; index += 1) {
				expect(output).toMatch(new RegExp(`detect-${index}\\.rs:2: await inside a row loop`));
				const allowance = `ALLOW  row-enrichment-loop src/allow-${index}.rs:3: borrowed iterable ${index}`;
				expect(output).toContain(allowance);
				// The allowed file is reported only as an allowance, never as a finding.
				expect(output.split("\n").filter((line) => line.includes(`allow-${index}.rs`))).toEqual([
					`  ${allowance}`,
				]);
			}
		},
		SUBPROCESS_TIMEOUT_MS,
	);

	it.skipIf(!hasRg)(
		"explains when an allowance has no row loop on the following statement",
		async () => {
			const output = await runRowEnrichment(
				"pub fn count_rows(rows: &[Row]) -> usize {\n" +
					"    // conformance: allow row-enrichment-loop: stale marker\n" +
					"    let count = rows.len();\n    count\n}\n",
			);
			expect(output).toContain(
				"rows.rs:2: row-enrichment-loop allowance on line 2: no row-enrichment loop was found on the following statement",
			);
		},
		SUBPROCESS_TIMEOUT_MS,
	);

	it(
		"fails explicitly when rg is missing from PATH in underlay-consumer-security.sh",
		async () => {
			const dir = await makeTempDir();
			let exitCode: number | undefined;
			let stderr = "";

			try {
				await execFileAsync("/bin/bash", [securityCli, dir], {
					env: { PATH: "" },
				});
			} catch (err) {
				const error = err as { code?: number; stderr?: string };
				exitCode = error.code;
				stderr = error.stderr ?? "";
			}

			expect(exitCode).toBe(2);
			expect(stderr).toMatch(/rg/i);
		},
		SUBPROCESS_TIMEOUT_MS,
	);

	it(
		"runs workspace-shape.ts and env-authority.ts via symlinks, relative paths, and paths with spaces",
		async () => {
			const dir = await makeTempDir();
			const targetDir = path.join(dir, "workspace with spaces");
			await mkdir(targetDir, { recursive: true });
			await writeFile(
				path.join(targetDir, "package.json"),
				JSON.stringify({
					name: "@fixture/spaces",
					private: true,
					packageManager: "bun@1.3.14",
					workspaces: [],
				}),
			);
			await writeFile(path.join(targetDir, "bun.lock"), "# fixture\n");
			await writeFile(path.join(targetDir, ".git"), "gitdir: fixture\n");

			const linkDir = path.join(dir, "bin with spaces");
			await mkdir(linkDir, { recursive: true });
			const wsLink = path.join(linkDir, "ws-check.ts");
			const envLink = path.join(linkDir, "env-check.ts");
			await symlink(workspaceShapeTool, wsLink);
			await symlink(envAuthorityTool, envLink);

			const wsRelative = path.relative(repoRoot, workspaceShapeTool);
			const envRelative = path.relative(repoRoot, envAuthorityTool);

			const [wsRelOut, wsLinkOut, envRelOut, envLinkOut] = await Promise.all([
				execFileAsync("bun", [wsRelative, targetDir], { cwd: repoRoot }),
				execFileAsync("bun", [wsLink, targetDir], { cwd: repoRoot }),
				execFileAsync("bun", [envRelative, targetDir], { cwd: repoRoot }),
				execFileAsync("bun", [envLink, targetDir], { cwd: repoRoot }),
			]);

			expect(wsRelOut.stdout).toContain("All workspace shape checks passed.");
			expect(wsLinkOut.stdout).toContain("All workspace shape checks passed.");
			expect(envRelOut.stdout).toContain("All env authority checks passed.");
			expect(envLinkOut.stdout).toContain("All env authority checks passed.");
		},
		SUBPROCESS_TIMEOUT_MS,
	);

	it(
		"exits non-zero with a clear message on unknown flags",
		async () => {
			for (const tool of [workspaceShapeTool, envAuthorityTool]) {
				let exitCode: number | undefined;
				let stderr = "";

				try {
					await execFileAsync("bun", [tool, "--unknown-flag"], { cwd: repoRoot });
				} catch (err) {
					const error = err as { code?: number; stderr?: string };
					exitCode = error.code;
					stderr = error.stderr ?? "";
				}

				expect(exitCode).not.toBe(0);
				expect(stderr).toContain("Unknown option: --unknown-flag");
			}
		},
		SUBPROCESS_TIMEOUT_MS,
	);

	it.skipIf(!hasRg)(
		"accepts SvelteKit csp config as a serving-layer CSP source",
		async () => {
			async function cspServed(files: Record<string, string>): Promise<string> {
				const dir = await makeTempDir();
				for (const [name, body] of Object.entries(files)) {
					const file = path.join(dir, name);
					await mkdir(path.dirname(file), { recursive: true });
					await writeFile(file, body);
				}
				try {
					const { stdout } = await execFileAsync("/bin/bash", [securityCli, dir], {
						env: cspOnlyEnv,
					});
					return stdout;
				} catch (err) {
					return (err as { stdout?: string }).stdout ?? "";
				}
			}

			const kit2 = await cspServed({
				"apps/front/svelte.config.js": "export default { kit: { csp: { mode: 'auto' } } };\n",
			});
			const kit3 = await cspServed({
				"apps/front/vite.config.ts":
					"export default { plugins: [sveltekit({ csp: { mode: 'hash' } })] };\n",
			});
			const shorthand = await cspServed({
				"apps/front/vite.config.ts":
					"const csp = {}; export default { plugins: [sveltekit({ csp })] };",
			});
			const none = await cspServed({
				"apps/front/svelte.config.js": "export default { kit: {} };\n",
			});

			expect(kit2).toMatch(/PASS\s+csp-served/);
			expect(kit3).toMatch(/PASS\s+csp-served/);
			expect(shorthand).toMatch(/PASS\s+csp-served/);
			expect(none).toMatch(/FAIL\s+csp-served/);
		},
		SUBPROCESS_TIMEOUT_MS,
	);
	it.skipIf(!hasRg)(
		"checks CSP separately for each web app",
		async () => {
			async function run(files: Record<string, string>): Promise<string> {
				const dir = await makeTempDir();
				for (const [name, body] of Object.entries(files)) {
					const file = path.join(dir, name);
					await mkdir(path.dirname(file), { recursive: true });
					await writeFile(file, body);
				}
				try {
					return (await execFileAsync("/bin/bash", [securityCli, dir], { env: cspOnlyEnv })).stdout;
				} catch (error) {
					return (error as { stdout?: string }).stdout ?? "";
				}
			}

			const common = {
				"apps/front/package.json": "{}",
				"apps/front/svelte.config.js": "export default { kit: { csp: {} } };",
				"apps/front/tests/browser/vite.config.ts": "export default {};",
				"packages/shared/preview/vite.config.ts": "export default {};",
				"apps/admin/package.json": "{}",
				"apps/admin/vite.config.ts": "export default {};",
				"packages/shared/package.json": "{}",
				"packages/shared/src/headers.ts": "setHeader('Content-Security-Policy', policy);",
			};
			const protectedApps = await run({
				...common,
				"apps/admin/static/_headers": "/*\n  Content-Security-Policy: default-src 'self'\n",
			});
			const unprotectedApp = await run(common);
			expect(protectedApps).toMatch(/PASS\s+csp-served.*apps\/front/);
			expect(protectedApps).toMatch(/PASS\s+csp-served.*apps\/admin/);
			expect(protectedApps).not.toMatch(/FAIL\s+csp-served/);
			expect(protectedApps).not.toMatch(/csp-served[^\n]*tests\/browser|csp-served[^\n]*preview/);
			expect(unprotectedApp).toMatch(/PASS\s+csp-served.*apps\/front/);
			expect(unprotectedApp).toMatch(/FAIL\s+csp-served.*apps\/admin/);
			expect(unprotectedApp).not.toMatch(/csp-served[^\n]*packages\/shared/);
			const serverProtected = await run({
				...common,
				"apps/admin/src/hooks.server.ts": "applyCspHeaders(response);",
			});
			expect(serverProtected).toMatch(/PASS\s+csp-served.*apps\/admin/);
			const nestedConfigOnly = await run({
				...common,
				"apps/admin/tests/vite.config.ts": "sveltekit({ csp: {} });",
			});
			expect(nestedConfigOnly).toMatch(/FAIL\s+csp-served.*apps\/admin/);
			const unrelatedOption = await run({
				...common,
				"apps/admin/vite.config.ts": "export default { plugins: [sveltekit({})], csp: {} };",
			});
			expect(unrelatedOption).toMatch(/FAIL\s+csp-served.*apps\/admin/);
			const staticOnly = await run({
				"site/static/_headers": "/*\n  Content-Security-Policy: default-src 'self'\n",
			});
			expect(staticOnly).toMatch(/PASS\s+csp-served.*site/);
		},
		SUBPROCESS_TIMEOUT_MS,
	);
	it.skipIf(!hasRg)(
		"recognizes entry HTML, Tauri CSP and imported workspace helpers",
		async () => {
			async function run(files: Record<string, string>): Promise<string> {
				const dir = await makeTempDir();
				for (const [name, body] of Object.entries(files)) {
					await mkdir(path.dirname(path.join(dir, name)), { recursive: true });
					await writeFile(path.join(dir, name), body);
				}
				try {
					return (await execFileAsync("/bin/bash", [securityCli, dir], { env: cspOnlyEnv })).stdout;
				} catch (error) {
					return (error as { stdout?: string }).stdout ?? "";
				}
			}
			const base = {
				"apps/desktop/package.json": "{}",
				"apps/desktop/vite.config.ts": "export default {};",
			};
			const meta = `<meta http-equiv="Content-Security-Policy" content="default-src 'self'">`;
			expect(await run({ ...base, "apps/desktop/preview-video.html": meta })).toMatch(
				/FAIL\s+csp-served.*looked for/,
			);
			expect(await run({ ...base, "apps/desktop/preview/index.html": meta })).toMatch(
				/FAIL\s+csp-served/,
			);
			expect(await run({ ...base, "apps/desktop/index.html": meta })).toMatch(/PASS\s+csp-served/);
			expect(
				await run({ ...base, ".gitignore": "dist/\n", "apps/desktop/dist/index.html": meta }),
			).toMatch(/PASS\s+csp-served/);
			expect(
				await run({
					...base,
					"apps/desktop/src-tauri/tauri.conf.json": JSON.stringify({
						app: { security: { csp: "default-src 'self'" } },
					}),
				}),
			).toMatch(/PASS\s+csp-served/);
			expect(
				await run({
					...base,
					"apps/desktop/src-tauri/tauri.conf.json": JSON.stringify({
						app: { security: { csp: null } },
					}),
				}),
			).toMatch(/FAIL\s+csp-served/);
			const shared = {
				...base,
				"apps/desktop/package.json": JSON.stringify({
					dependencies: { "@fixture/security": "workspace:*" },
				}),
				"packages/security/package.json": JSON.stringify({ name: "@fixture/security" }),
				"packages/security/src/headers.ts": "setHeader('Content-Security-Policy', policy);",
			};
			expect(await run(shared)).toMatch(/FAIL\s+csp-served/);
			expect(
				await run({
					...shared,
					"apps/desktop/src/hooks.server.ts": `import { secure } from "@fixture/security"; secure();`,
				}),
			).toMatch(/PASS\s+csp-served/);
		},
		SUBPROCESS_TIMEOUT_MS,
	);

	it.skipIf(!hasRg)(
		"ignores QA scripts but detects SVG blacklists in application source",
		async () => {
			const dir = await makeTempDir();
			await mkdir(path.join(dir, "scripts/tasks"), { recursive: true });
			await mkdir(path.join(dir, "apps/front/src"), { recursive: true });
			await writeFile(path.join(dir, "scripts/tasks/qa-security.sh"), "rg validateQrSvg .");
			const env = {
				...process.env,
				CONFORMANCE_SKIP: cspOnlyEnv.CONFORMANCE_SKIP.replace("svg-blacklist,", "") + ",csp-served",
			};
			expect((await execFileAsync("/bin/bash", [securityCli, dir], { env })).stdout).toMatch(
				/PASS\s+svg-blacklist/,
			);
			await writeFile(path.join(dir, "apps/front/src/svg.ts"), "function validateQrSvg() {} ");
			await expect(execFileAsync("/bin/bash", [securityCli, dir], { env })).rejects.toMatchObject({
				stdout: expect.stringMatching(/FAIL\s+svg-blacklist/),
			});
		},
		SUBPROCESS_TIMEOUT_MS,
	);

	it.skipIf(!hasRg || !hasGit)(
		"allows a tracked .env.schema but still fails other tracked env files",
		async () => {
			async function runTracked(files: string[]): Promise<string> {
				const dir = await makeTempDir();
				await execFileAsync("git", ["-C", dir, "init", "-q"]);
				for (const name of files) {
					const file = path.join(dir, name);
					await mkdir(path.dirname(file), { recursive: true });
					await writeFile(file, "# fixture\n");
				}
				await execFileAsync("git", ["-C", dir, "add", "--", ...files]);
				try {
					return (
						await execFileAsync("/bin/bash", [securityCli, dir], {
							env: trackedSecretsOnlyEnv,
						})
					).stdout;
				} catch (error) {
					return (error as { stdout?: string }).stdout ?? "";
				}
			}

			expect(await runTracked([".env.schema"])).toMatch(/PASS\s+tracked-secrets/);
			expect(await runTracked([".env.example"])).toMatch(/PASS\s+tracked-secrets/);
			for (const name of [".env", ".env.local", ".env.schema.local", "config/local.toml"]) {
				const output = await runTracked([name]);
				expect(output).toMatch(/FAIL\s+tracked-secrets/);
				expect(output).toContain(name);
			}
		},
		SUBPROCESS_TIMEOUT_MS,
	);
});
