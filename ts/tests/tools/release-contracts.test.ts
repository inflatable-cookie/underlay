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
	edit(
		cwd,
		"package.json",
		`"config": { "epoch": ${epoch}, "revision": ${revision} }`,
		`"config": { "epoch": ${epoch}, "revision": ${revision + 1} }`,
	);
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

function releaseFixture(rust: string, ts: string, rustNotes = "", tsNotes = ""): string {
	const cwd = mkdtempSync(path.join(tmpdir(), "underlay-release-"));
	fixture = cwd;
	mkdirSync(path.join(cwd, "ts"));
	mkdirSync(path.join(cwd, "rust"));
	writeFileSync(
		path.join(cwd, "Cargo.toml"),
		`[workspace]\nmembers = []\n[workspace.package]\nversion = "${rust}"\n`,
	);
	writeFileSync(path.join(cwd, "Cargo.lock"), "package = []\n");
	writeFileSync(path.join(cwd, "package.json"), JSON.stringify({ version: ts }));
	for (const [train, version, notes] of [
		["rust", rust, rustNotes],
		["ts", ts, tsNotes],
	]) {
		writeFileSync(
			path.join(cwd, train, "CHANGELOG.md"),
			`# Changelog\n\n## [Unreleased]\n\n${notes ? `${notes}\n\n` : ""}## [${version}] - 2026-12-09\n\n### Changed\n\n- **Breaking:** An older change.\n`,
		);
	}
	return cwd;
}

function releaseCommand(cwd: string, script: string, ...args: string[]) {
	const result = spawnSync("bun", [path.join(repo, "ts/scripts", script), ...args], {
		cwd,
		encoding: "utf8",
	});
	if (result.error) throw result.error;
	return result;
}

it.each([{ args: [] }, { args: ["--tag", "rust-v0.16.0"] }, { args: ["--tag", "ts-v0.17.1"] }])(
	"rejects mismatched versions even if a tag matches one manifest ($args)",
	({ args }) => {
		const cwd = releaseFixture("0.16.0", "0.17.1");
		const result = releaseCommand(cwd, "check-release-version-sync.ts", ...args);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("Rust 0.16.0, TypeScript 0.17.1");
	},
);

const fix = "### Fixed\n\n- Fix an error.";
it.each([
	{
		rust: "0.18.0",
		ts: "0.18.0",
		rustNotes: fix,
		tsNotes: "### Changed\n\n- **Breaking:** Change the client API.",
		next: "0.19.0",
	},
	{
		rust: "0.18.0",
		ts: "0.18.0",
		rustNotes: fix,
		tsNotes: "### Changed\n\n- **Breaking.** Change the client API.",
		next: "0.19.0",
	},
	{
		rust: "0.18.0",
		ts: "0.18.0",
		rustNotes: "### Breaking\n\n- Change the Rust API.",
		tsNotes: fix,
		next: "0.19.0",
	},
	{ rust: "0.18.0", ts: "0.18.0", rustNotes: fix, tsNotes: fix, next: "0.18.1" },
	{ rust: "0.18.0", ts: "0.18.0", rustNotes: "", tsNotes: fix, next: "0.18.1" },
	{ rust: "0.16.0", ts: "0.17.1", rustNotes: "", tsNotes: fix, next: "0.18.0" },
])(
	"plans both tags at $next from $rust / $ts with notes $rustNotes and $tsNotes",
	({ rust, ts, rustNotes, tsNotes, next }) => {
		const cwd = releaseFixture(rust, ts, rustNotes, tsNotes);
		const result = releaseCommand(cwd, "plan-release-train.ts", "--plan");
		expect(result.status, result.stderr).toBe(0);
		expect(result.stdout).toContain(`Next: ${next} (rust-v${next}, ts-v${next}).`);
		expect(result.stdout).toContain(
			"Prepare: Cargo.toml, Cargo.lock, package.json, rust/CHANGELOG.md, ts/CHANGELOG.md.",
		);
		const marker = `No changes in this train; released in lockstep at ${next}.`;
		if (rustNotes) expect(result.stdout).not.toContain(marker);
		else expect(result.stdout).toContain(`rust/CHANGELOG.md (### Changed): ${marker}`);
	},
	30_000,
);

it("rejects Svelte peers and internal Svelte imports in core files", () => {
	const cwd = mkdtempSync(path.join(tmpdir(), "underlay-package-layers-"));
	fixture = cwd;
	copy(cwd, "package.json");
	mkdirSync(path.join(cwd, "ts/src/client"), { recursive: true });
	writeFileSync(
		path.join(cwd, "ts/src/client/http.ts"),
		[
			'// import "vite";',
			'import type { Readable } from "svelte/store";',
			'export * from "../runtime/navigation";',
			'const editor = import("@inflatable-cookie/underlay/nightfire/editor");',
			'type Schema = import("zod").ZodType;',
			'import { goto } from "$app/navigation";',
			'import { query } from "./query";',
		].join("\n"),
	);
	const result = releaseCommand(cwd, "check-package-layers.ts");
	expect(result.status).toBe(1);
	expect(result.stderr.trim().split("\n")).toEqual(
		[
			"svelte/store",
			"../runtime/navigation",
			"@inflatable-cookie/underlay/nightfire/editor",
			"zod",
			"$app/navigation",
		].map(
			(specifier, index) =>
				`ts/src/client/http.ts:${index + 2} core source imports Svelte-layer module ${specifier}.`,
		),
	);
});
