import { execFileSync, spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, expect, it } from "vitest";

const repo = path.resolve(import.meta.dirname, "../../..");
const lock = "contracts/contracts.lock.json";
let fixture: string | undefined;

function git(cwd: string, ...args: string[]): string {
	return execFileSync(
		"git",
		[
			"-c",
			"user.name=Fixture",
			"-c",
			"user.email=fixture@example.invalid",
			"-c",
			"commit.gpgsign=false",
			...args,
		],
		{ cwd, encoding: "utf8" },
	).trim();
}

function copy(cwd: string, file: string): void {
	const target = path.join(cwd, file);
	mkdirSync(path.dirname(target), { recursive: true });
	cpSync(path.join(repo, file), target, { recursive: true });
}

function gate(cwd: string, ...args: string[]) {
	const result = spawnSync("bun", [path.join(repo, "ts/scripts/check-contracts.ts"), ...args], {
		cwd,
		encoding: "utf8",
	});
	if (result.error) throw result.error;
	return result;
}

function edit(cwd: string, file: string, from: string, to: string): void {
	const target = path.join(cwd, file);
	const text = readFileSync(target, "utf8");
	expect(text).toContain(from);
	writeFileSync(target, text.replace(from, to));
}

afterEach(() => {
	if (fixture) rmSync(fixture, { recursive: true, force: true });
	fixture = undefined;
});

function contractFixture() {
	const cwd = mkdtempSync(path.join(tmpdir(), "underlay-contracts-"));
	fixture = cwd;
	for (const file of [
		"Cargo.toml",
		"package.json",
		"contracts/openapi",
		"rust/crates/underlay-auth/src",
		"rust/crates/underlay-core/src",
		"rust/crates/underlay-http/src",
		"ts/config/fixtures",
		"ts/config/package.json",
		"ts/config/standard-env-keys.json",
		"ts/src/client",
	]) {
		copy(cwd, file);
	}
	git(cwd, "init", "-q", "-b", "main");
	git(cwd, "add", ".");
	git(cwd, "commit", "-qm", "Before the first contract lock");
	const introduction = git(cwd, "rev-parse", "HEAD");
	copy(cwd, lock);
	git(cwd, "add", lock);
	git(cwd, "commit", "-qm", "Record the contract lock");
	return { cwd, introduction };
}

it("requires the changed artifact's contract version and a refreshed lock", () => {
	const { cwd, introduction } = contractFixture();
	expect(gate(cwd, "--base", "HEAD").status).toBe(0);

	edit(
		cwd,
		"ts/config/standard-env-keys.json",
		'"keys": {',
		'"keys": { "EXAMPLE_FEATURE_ENABLED": "runtime-env",',
	);
	const unbumped = gate(cwd, "--base", "HEAD");
	expect(unbumped.status).toBe(1);
	expect(unbumped.stderr).toContain("config artifacts changed at");

	// A freshly computed digest alone must still fail against the locked base.
	expect(gate(cwd, "--write-lock", "--base", introduction).status).toBe(0);
	expect(gate(cwd, "--base", "HEAD").stderr).toContain("config artifacts changed at");

	const lockBefore = JSON.parse(readFileSync(path.join(repo, lock), "utf8"));
	const { epoch, revision } = lockBefore.config;
	edit(
		cwd,
		"Cargo.toml",
		`config = { epoch = ${epoch}, revision = ${revision} }`,
		`config = { epoch = ${epoch}, revision = ${revision + 1} }`,
	);
	for (const file of ["package.json", "ts/config/package.json"]) {
		edit(
			cwd,
			file,
			`"config": { "epoch": ${epoch}, "revision": ${revision} }`,
			`"config": { "epoch": ${epoch}, "revision": ${revision + 1} }`,
		);
	}
	edit(
		cwd,
		"rust/crates/underlay-core/src/contracts.rs",
		`const CONFIG: ContractVersion = ContractVersion {\n    epoch: ${epoch},\n    revision: ${revision},`,
		`const CONFIG: ContractVersion = ContractVersion {\n    epoch: ${epoch},\n    revision: ${revision + 1},`,
	);

	const stale = gate(cwd, "--base", "HEAD");
	expect(stale.status).toBe(1);
	expect(stale.stderr).toContain("contracts.lock.json is stale");
	expect(gate(cwd, "--write-lock", "--base", "HEAD").status).toBe(0);
	expect(gate(cwd, "--base", "HEAD").status).toBe(0);

	const lockAfter = JSON.parse(readFileSync(path.join(cwd, lock), "utf8"));
	expect(lockAfter.wire).toEqual(lockBefore.wire);
	expect(lockAfter.config.revision).toBe(revision + 1);
	expect(lockAfter.config.sha256).not.toBe(lockBefore.config.sha256);
}, 30_000);

it("rejects a change to the default wire cookie prefix without a wire bump", () => {
	const { cwd } = contractFixture();
	expect(gate(cwd, "--base", "HEAD").status).toBe(0);

	edit(
		cwd,
		"rust/crates/underlay-http/src/cookies/config.rs",
		"            cookie_prefix: String::new(),",
		'            cookie_prefix: "changed_".to_string(),',
	);
	const unbumped = gate(cwd, "--base", "HEAD");
	expect(unbumped.status).toBe(1);
	expect(unbumped.stderr).toContain("wire artifacts changed at");
}, 30_000);

it.each([
	["### Changed\n\n- **Breaking:** Change the client API.", "0.15.0"],
	["### Changed\n\n- **Breaking.** Change the client API.", "0.15.0"],
	["### Breaking\n\n- Change the client API.", "0.15.0"],
	["### Fixed\n\n- Fix a client error.", "0.14.1"],
])(
	"plans a TypeScript release for the unreleased notes %j",
	(notes, next) => {
		const cwd = mkdtempSync(path.join(tmpdir(), "underlay-release-plan-"));
		fixture = cwd;
		mkdirSync(path.join(cwd, "ts"));
		writeFileSync(path.join(cwd, "package.json"), '{"version":"0.14.0"}\n');
		writeFileSync(
			path.join(cwd, "ts/CHANGELOG.md"),
			`# Changelog\n\n## [Unreleased]\n\n${notes}\n\n## [0.14.0] - 2026-12-09\n\n### Changed\n\n- **Breaking:** An older change.\n`,
		);

		const result = spawnSync(
			"bun",
			[path.join(repo, "ts/scripts/plan-release-train.ts"), "ts", "--plan"],
			{
				cwd,
				encoding: "utf8",
			},
		);
		if (result.error) throw result.error;
		expect(result.status, result.stderr).toBe(0);
		expect(result.stdout).toContain(`Next: ts-v${next}.`);
	},
	30_000,
);
