import { readFileSync } from "node:fs";
import { cp, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { execFile } from "node:child_process";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterEach, describe, expect, it } from "vitest";
import {
	checkEnvAuthority,
	checkLiveEnvAuthority,
	ENV_AUTHORITY_RULE_IDS,
	formatEnvAuthorityReport,
	migrateEnvAuthority,
} from "@inflatable-cookie/underlay/tools/env-authority";
import { ENV_SECRET_BINDINGS } from "../../config/schema.js";
import { STANDARD_ENV_KEYS } from "../../config/tools/env-authority/types.js";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const fixturesRoot = path.join(
	path.dirname(fileURLToPath(import.meta.url)),
	"../fixtures/env-authority",
);
const manifest = JSON.parse(readFileSync(path.join(repoRoot, "package.json"), "utf8"));
const publishedBin = path.join(repoRoot, manifest.bin["underlay-env-authority"]);
const execFileAsync = promisify(execFile);

const tempDirs: string[] = [];

async function makeTempDir(): Promise<string> {
	const dir = await mkdtemp(path.join(tmpdir(), "underlay-env-authority-"));
	tempDirs.push(dir);
	return dir;
}

async function loadFixture(name: string): Promise<string> {
	const dir = await makeTempDir();
	await cp(path.join(fixturesRoot, name), dir, { recursive: true });
	return dir;
}

afterEach(async () => {
	await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
});

describe("tools/env-authority (legacy .txt mode & general)", () => {
	it("accepts a declared legacy .txt env/secret inventory with a deprecation warning", async () => {
		const violations = await checkEnvAuthority(await loadFixture("compliant"));
		expect(violations.filter((v) => v.severity === "error")).toEqual([]);
		expect(violations.map((v) => v.ruleId)).toEqual([
			ENV_AUTHORITY_RULE_IDS.LEGACY_MANIFEST_DEPRECATED,
		]);
		expect(violations[0]?.severity).toBe("warning");
	});

	it("accepts an empty required-secrets file with a deprecation warning", async () => {
		const violations = await checkEnvAuthority(await loadFixture("empty-required-ok"));
		expect(violations.filter((v) => v.severity === "error")).toEqual([]);
		expect(violations.map((v) => v.ruleId)).toEqual([
			ENV_AUTHORITY_RULE_IDS.LEGACY_MANIFEST_DEPRECATED,
		]);
	});

	it("accepts a tree with no runtime env reader and no authority files", async () => {
		const violations = await checkEnvAuthority(await loadFixture("no-env-reader"));
		expect(violations).toEqual([]);
	});

	it("ignores env-reader mentions that live only in comments", async () => {
		const violations = await checkEnvAuthority(await loadFixture("comment-only-reader"));
		expect(violations).toEqual([]);
	});

	it("ignores env reads that live only in tests", async () => {
		const violations = await checkEnvAuthority(await loadFixture("test-only-reader"));
		expect(violations).toEqual([]);
	});

	it("ignores env reads that live only in fixtures", async () => {
		const violations = await checkEnvAuthority(await loadFixture("fixture-only-reader"));
		expect(violations).toEqual([]);
	});

	it("flags a runtime env reader with no env-manifest in legacy mode", async () => {
		const violations = await checkEnvAuthority(await loadFixture("missing-manifest"));
		expect(violations.map((v) => v.ruleId)).toContain(ENV_AUTHORITY_RULE_IDS.ENV_MANIFEST_MISSING);
		expect(
			violations.find((v) => v.ruleId === ENV_AUTHORITY_RULE_IDS.ENV_MANIFEST_MISSING)?.detail,
		).toContain("apps/api/src/main.rs");
	});

	it("flags a runtime env reader with no required-secrets file in legacy mode", async () => {
		const violations = await checkEnvAuthority(await loadFixture("missing-required-secrets"));
		expect(violations.map((v) => v.ruleId)).toContain(
			ENV_AUTHORITY_RULE_IDS.REQUIRED_SECRETS_MISSING,
		);
	});

	it("flags a TypeScript process.env reader without any authority files", async () => {
		const violations = await checkEnvAuthority(await loadFixture("process-env-reader"));
		expect(violations.map((v) => v.ruleId)).toEqual([ENV_AUTHORITY_RULE_IDS.ENV_AUTHORITY_MISSING]);
	});

	it("flags value assignments in both legacy authority files without echoing secrets", async () => {
		const dir = await loadFixture("invalid-manifest");
		const violations = await checkEnvAuthority(dir);
		const ruleIds = violations.map((v) => v.ruleId);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.ENV_MANIFEST_INVALID);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.REQUIRED_SECRETS_INVALID);

		const report = formatEnvAuthorityReport(dir, violations);
		const details = violations.map((v) => v.detail).join("\n");
		expect(details).toContain("line 1: DATABASE_URL has a value");
		expect(details).toContain("line 1: AUTH_JWT_PRIVATE_KEY has a value");
		expect(details).not.toContain("super-secret-value");
		expect(report).not.toContain("super-secret-value");
	});

	it("flags required secrets that are not declared in the legacy manifest", async () => {
		const violations = await checkEnvAuthority(await loadFixture("undeclared-required-secret"));
		expect(violations.map((v) => v.ruleId)).toContain(
			ENV_AUTHORITY_RULE_IDS.REQUIRED_SECRET_UNDECLARED,
		);
	});

	it("does not read secret values from .env files", async () => {
		const dir = await loadFixture("secret-file-ignored");
		await writeFile(
			path.join(dir, ".env"),
			"DATABASE_URL=super-secret-value\nAUTH_JWT_PRIVATE_KEY=do-not-print-me\n",
		);
		const violations = await checkEnvAuthority(dir);
		expect(violations.filter((v) => v.severity === "error")).toEqual([]);

		const report = formatEnvAuthorityReport(dir, violations);
		expect(report).not.toContain("super-secret-value");
		expect(report).not.toContain("do-not-print-me");
	});

	it("returns deterministic sorted diagnostics (errors before warnings)", async () => {
		const violations = await checkEnvAuthority(await loadFixture("invalid-manifest"));
		const sorted = [...violations].sort((a, b) => {
			if (a.severity !== b.severity) return a.severity === "error" ? -1 : 1;
			if (a.ruleId !== b.ruleId) return a.ruleId.localeCompare(b.ruleId);
			if (a.path !== b.path) return a.path.localeCompare(b.path);
			return a.detail.localeCompare(b.detail);
		});
		expect(violations).toEqual(sorted);
	});

	it("runs through the published underlay-env-authority bin entry for legacy .txt with exit 0", async () => {
		const fixtureDir = await loadFixture("compliant");
		const { stdout } = await execFileAsync("bun", [publishedBin, fixtureDir], {
			cwd: repoRoot,
		});

		expect(stdout).toContain("WARN  legacy-manifest-deprecated");
		expect(stdout).toContain("All env authority checks passed with 1 warning(s).");
	});
});

describe("tools/env-authority (config/env.toml rules)", () => {
	it("keeps standard-env-keys.json secret classes aligned with schema.ts ENV_SECRET_BINDINGS", () => {
		for (const key of Object.keys(ENV_SECRET_BINDINGS)) {
			expect(STANDARD_ENV_KEYS.get(key)).toBe("secret");
		}
	});

	it("passes a fully compliant config/env.toml workspace with zero violations", async () => {
		const dir = await loadFixture("toml-compliant");
		const violations = await checkEnvAuthority(dir);
		expect(violations).toEqual([]);

		const { stdout } = await execFileAsync("bun", [publishedBin, dir], { cwd: repoRoot });
		expect(stdout).toContain("All env authority checks passed.");
	});

	it("resolves Rust const keys across files and annotations for dynamic allowlists", async () => {
		const dir = await makeTempDir();
		await mkdir(path.join(dir, "config"), { recursive: true });
		await mkdir(path.join(dir, "apps/api/src"), { recursive: true });
		await writeFile(
			path.join(dir, "config/env.toml"),
			`
version = 1
[scan]
sources = ["apps"]
[keys.CONST_KEY]
class = "secret"
[keys.LOOKUP_KEY]
class = "runtime-env"
[keys.ARRAY_KEY]
class = "runtime-env"
[keys.UNUSED_KEY]
class = "runtime-env"
`,
		);
		await writeFile(
			path.join(dir, "apps/api/src/keys.rs"),
			`
pub const SECRET: &str = "CONST_KEY";
pub const LOOKUP: &str = "LOOKUP_KEY";
pub const UNUSED: &str = "UNUSED_KEY";
`,
		);
		await writeFile(
			path.join(dir, "apps/api/src/main.rs"),
			`
const ALLOWED: &[&str] = &["ARRAY_KEY"];
const KEYS: &[EnvKey] = &[EnvKey::secret(keys::SECRET)];
fn read() {
    let _ = std::env::var(keys::LOOKUP);
    for key in ALLOWED {
        // env-authority: keys ARRAY_KEY
        let _ = std::env::var(key);
    }
}
`,
		);
		const violations = await checkEnvAuthority(dir);
		expect(violations.map((v) => [v.ruleId, v.detail])).toEqual([
			[ENV_AUTHORITY_RULE_IDS.DECLARED_KEY_UNUSED, expect.stringContaining("UNUSED_KEY")],
		]);
	});

	it("fails when both config/env.toml and legacy .txt files exist", async () => {
		const violations = await checkEnvAuthority(await loadFixture("toml-conflict"));
		expect(violations.map((v) => v.ruleId)).toEqual([ENV_AUTHORITY_RULE_IDS.AUTHORITY_CONFLICT]);
		expect(violations[0]?.severity).toBe("error");
	});

	it("Rule 1: flags schema violations and standard-key class mismatches", async () => {
		const violations = await checkEnvAuthority(await loadFixture("rule1-bad-schema"));
		const ruleIds = violations.map((v) => v.ruleId);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.STANDARD_KEY_CLASS_MISMATCH);
		expect(
			violations.find((v) => v.ruleId === ENV_AUTHORITY_RULE_IDS.STANDARD_KEY_CLASS_MISMATCH)
				?.detail,
		).toContain("DATABASE_URL");
	});

	it("Rule 2: flags undeclared Rust, TS, SvelteKit, optional-chained, aliased, and bare-object env reads", async () => {
		const violations = await checkEnvAuthority(await loadFixture("rule2-undeclared-read"));
		const details = violations.map((v) => `${v.ruleId}:${v.detail}`);
		for (const expectedKey of [
			"UNDECLARED_RUST",
			"UNDECLARED_TS",
			"UNDECLARED_SVELTE",
			"UNDECLARED_OPTCHAIN",
			"UNDECLARED_OPTCHAIN_BRACKET",
			"UNDECLARED_ALIAS",
		]) {
			expect(
				details.some((d) => d.includes("undeclared-source-read") && d.includes(expectedKey)),
			).toBe(true);
		}
		const dynamicDetails = violations
			.filter((v) => v.ruleId === ENV_AUTHORITY_RULE_IDS.DYNAMIC_ENV_READ_UNANNOTATED)
			.map((v) => v.detail);
		expect(dynamicDetails.some((d) => d.includes("process.env[]"))).toBe(true);
		expect(dynamicDetails.some((d) => d.includes("process.env object enumeration/spread"))).toBe(
			true,
		);
		expect(dynamicDetails.some((d) => d.includes("Bun.env object enumeration/spread"))).toBe(true);
	});

	it("Rule 3: warns on declared app keys that are never read in scanned sources", async () => {
		const violations = await checkEnvAuthority(await loadFixture("rule3-unused-key"));
		expect(violations.filter((v) => v.severity === "error")).toEqual([]);
		expect(violations).toHaveLength(1);
		expect(violations[0]?.ruleId).toBe(ENV_AUTHORITY_RULE_IDS.DECLARED_KEY_UNUSED);
		expect(violations[0]?.severity).toBe("warning");
		expect(violations[0]?.detail).toContain("NEVER_READ_APP_KEY");
	});

	it("Rule 4: flags two-way drift between infra/secrets.toml and config/env.toml", async () => {
		const violations = await checkEnvAuthority(await loadFixture("rule4-secrets-drift"));
		const ruleIds = violations.map((v) => v.ruleId);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_UNDECLARED);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_TARGET_MISMATCH);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_MISSING_KEY);
	});

	it("Rule 5: flags undeclared blueprint keys, plaintext/empty-fromGroup secrets without echoing values, and missing required service keys", async () => {
		const dir = await loadFixture("rule5-blueprint-drift");
		const violations = await checkEnvAuthority(dir);
		const ruleIds = violations.map((v) => v.ruleId);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.BLUEPRINT_KEY_UNDECLARED);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.BLUEPRINT_SECRET_PLAINTEXT);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.BLUEPRINT_REQUIRED_KEY_MISSING);

		const plaintextSecrets = violations
			.filter((v) => v.ruleId === ENV_AUTHORITY_RULE_IDS.BLUEPRINT_SECRET_PLAINTEXT)
			.map((v) => v.detail);
		expect(plaintextSecrets.some((d) => d.includes("API_SECRET"))).toBe(true);
		expect(plaintextSecrets.some((d) => d.includes("EMPTY_GROUP_SECRET"))).toBe(true);

		const report = formatEnvAuthorityReport(dir, violations);
		expect(report).not.toContain("super-secret-do-not-echo");
	});

	it("Rule 6: flags non-neutral default.toml entries and secret fields in deployed overlays without echoing values", async () => {
		const dir = await loadFixture("rule6-non-neutral-default-and-overlay-secret");
		const violations = await checkEnvAuthority(dir);
		const ruleIds = violations.map((v) => v.ruleId);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.DEFAULT_CONFIG_NOT_NEUTRAL);
		expect(ruleIds).toContain(ENV_AUTHORITY_RULE_IDS.OVERLAY_SECRET_VALUE);

		const report = formatEnvAuthorityReport(dir, violations);
		expect(report).not.toContain("leaked-secret");
	});

	it("checks --live --consumer <name> presence without printing values", async () => {
		const dir = await loadFixture("toml-compliant");
		const missing = await checkLiveEnvAuthority(dir, {
			consumer: "api",
			env: { ENVIRONMENT: "production" },
		});
		expect(missing.map((v) => v.ruleId)).toEqual([
			ENV_AUTHORITY_RULE_IDS.LIVE_REQUIRED_KEY_MISSING,
			ENV_AUTHORITY_RULE_IDS.LIVE_REQUIRED_KEY_MISSING,
		]);
		const missingText = missing.map((v) => v.detail).join("\n");
		expect(missingText).toContain("ACME_API_SECRET");
		expect(missingText).toContain("DATABASE_URL");

		const ok = await checkLiveEnvAuthority(dir, {
			consumer: "api",
			env: {
				ENVIRONMENT: "production",
				DATABASE_URL: "postgres://never-print-this",
				ACME_API_SECRET: "also-never-print-this",
			},
		});
		expect(ok).toEqual([]);
	});

	it("round-trips migrate: drafted config/env.toml passes the new rules with consumer warnings only", async () => {
		const dir = await loadFixture("migrate-roundtrip");
		const drafted = await migrateEnvAuthority(dir);

		await rm(path.join(dir, "config/env-manifest.txt"));
		await rm(path.join(dir, "config/required-secrets.txt"));
		await writeFile(path.join(dir, "config/env.toml"), drafted, "utf8");

		const violations = await checkEnvAuthority(dir);
		expect(violations.filter((v) => v.severity === "error")).toEqual([]);
		expect(
			violations.every((v) => v.ruleId === ENV_AUTHORITY_RULE_IDS.REQUIRED_KEY_NO_CONSUMERS),
		).toBe(true);
	});

	it("refuses migrate --write when config/env.toml already exists unless --force is passed", async () => {
		const dir = await loadFixture("toml-conflict");
		const envTomlPath = path.join(dir, "config/env.toml");
		const original = readFileSync(envTomlPath, "utf8");

		let failed = false;
		try {
			await execFileAsync("bun", [publishedBin, "migrate", "--write", dir], { cwd: repoRoot });
		} catch (error) {
			failed = true;
			const stderr = (error as { stderr?: string }).stderr ?? "";
			expect(stderr).toContain("already exists");
		}
		expect(failed).toBe(true);
		expect(readFileSync(envTomlPath, "utf8")).toBe(original);

		const { stdout } = await execFileAsync(
			"bun",
			[publishedBin, "migrate", "--write", "--force", dir],
			{ cwd: repoRoot },
		);
		expect(stdout).toContain("Wrote config/env.toml");
		expect(readFileSync(envTomlPath, "utf8")).toContain(
			"Drafted by `underlay-env-authority migrate`",
		);
	});

	it("scans SvelteKit $app/env/private and $app/env/public imports", async () => {
		const dir = await mkdtemp(path.join(tmpdir(), "underlay-app-env-"));
		tempDirs.push(dir);
		await mkdir(path.join(dir, "config"), { recursive: true });
		await writeFile(
			path.join(dir, "config/env.toml"),
			[
				"version = 1",
				"",
				"[keys.CSP_REPORT_ONLY]",
				'class = "runtime-env"',
				'consumers = ["front"]',
				"",
				"[keys.PUBLIC_FEATURE_FLAG]",
				'class = "runtime-env"',
				'consumers = ["front"]',
				"",
			].join("\n"),
			"utf8",
		);
		const frontDir = path.join(dir, "front/src");
		await mkdir(frontDir, { recursive: true });
		await writeFile(
			path.join(frontDir, "hooks.server.ts"),
			[
				'import { CSP_REPORT_ONLY } from "$app/env/private";',
				'import * as pubEnv from "$app/env/public";',
				"export const reportOnly = CSP_REPORT_ONLY === 'true';",
				"export const flag = pubEnv.PUBLIC_FEATURE_FLAG;",
				"",
			].join("\n"),
			"utf8",
		);

		const clean = await checkEnvAuthority(dir);
		expect(clean).toEqual([]);

		// An undeclared $app/env/private or $app/env/public import must fail.
		await writeFile(
			path.join(frontDir, "undeclared.ts"),
			[
				'import { UNDECLARED_PRIVATE } from "$app/env/private";',
				'import { UNDECLARED_PUBLIC } from "$app/env/public";',
				"export const both = [UNDECLARED_PRIVATE, UNDECLARED_PUBLIC];",
				"",
			].join("\n"),
			"utf8",
		);

		const violations = await checkEnvAuthority(dir);
		const undeclared = violations.filter(
			(v) => v.ruleId === ENV_AUTHORITY_RULE_IDS.UNDECLARED_SOURCE_READ,
		);
		expect(undeclared.map((v) => v.detail)).toEqual(
			expect.arrayContaining([
				expect.stringContaining("UNDECLARED_PRIVATE"),
				expect.stringContaining("UNDECLARED_PUBLIC"),
			]),
		);
	});

	it("migrate infers conditional shared keys, folds bridged aliases, and drafts consumers", async () => {
		const dir = await mkdtemp(path.join(tmpdir(), "underlay-migrate-smart-"));
		tempDirs.push(dir);

		await mkdir(path.join(dir, "config"), { recursive: true });
		await mkdir(path.join(dir, "infra/render"), { recursive: true });
		await mkdir(path.join(dir, "api/src"), { recursive: true });
		await mkdir(path.join(dir, "front/src"), { recursive: true });

		await writeFile(
			path.join(dir, "config/env-manifest.txt"),
			[
				"ENVIRONMENT",
				"ENVIRONMENT_NAME",
				"ACME_ENV",
				"DATABASE_URL",
				"ACME_DATABASE_URL",
				"ENCRYPTION_KEY",
				"CSP_REPORT_ONLY",
				"ORPHAN_KEY",
				"",
			].join("\n"),
			"utf8",
		);
		await writeFile(
			path.join(dir, "config/required-secrets.txt"),
			["DATABASE_URL", "ENCRYPTION_KEY", ""].join("\n"),
			"utf8",
		);
		await writeFile(
			path.join(dir, "infra/render/prod.render.yaml"),
			[
				"services:",
				"  - name: acme-api",
				"    envVars:",
				"      - key: DATABASE_URL",
				"        fromDatabase:",
				"          name: acme-db",
				"      - key: ENCRYPTION_KEY",
				"        sync: false",
				"  - name: acme-front",
				"    envVars:",
				"      - key: CSP_REPORT_ONLY",
				'        value: "false"',
				"",
			].join("\n"),
			"utf8",
		);
		await writeFile(
			path.join(dir, "front/src/hooks.server.ts"),
			'import { CSP_REPORT_ONLY } from "$app/env/private";\nexport const x = CSP_REPORT_ONLY;\n',
			"utf8",
		);

		const drafted = await migrateEnvAuthority(dir);

		// Bridged aliases are folded onto canonical keys, not emitted as separate tables.
		expect(drafted).not.toContain("[keys.ACME_ENV]");
		expect(drafted).not.toContain("[keys.ENVIRONMENT_NAME]");
		expect(drafted).not.toContain("[keys.ACME_DATABASE_URL]");
		expect(drafted).toContain('aliases = ["ACME_ENV", "ENVIRONMENT_NAME"]');
		expect(drafted).toContain('aliases = ["ACME_DATABASE_URL"]');

		// Shared conditional keys get required = "conditional" with a when placeholder.
		expect(drafted).toMatch(
			/\[keys\.DATABASE_URL\][\s\S]*?required = "conditional"\nwhen = "TODO:[^"]+"/,
		);
		expect(drafted).toMatch(
			/\[keys\.ENCRYPTION_KEY\][\s\S]*?required = "conditional"\nwhen = "TODO:[^"]+"/,
		);

		// Consumers are drafted from blueprints and source locations, with TODO when unknown.
		expect(drafted).toContain("[blueprint_services]");
		expect(drafted).toMatch(/\[keys\.DATABASE_URL\][\s\S]*?consumers = \["acme-api"\]/);
		expect(drafted).toMatch(
			/\[keys\.CSP_REPORT_ONLY\][\s\S]*?consumers = \["acme-front", "front"\]/,
		);
		expect(drafted).toMatch(/\[keys\.ORPHAN_KEY\][\s\S]*?# TODO: set consumers/);
	});
});
