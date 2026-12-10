#!/usr/bin/env bun

import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative, resolve } from "node:path";
import { parseArgs } from "node:util";
import {
	readManifest,
	rewriteCargo,
	type Manifest,
	type RustPin,
} from "../src/tools/migrate-0.14/cargo.js";
import { rewritePackagePins, type PackagePins } from "../src/tools/migrate-0.14/pins.js";
import { rewriteRust } from "../src/tools/migrate-0.14/rust.js";

const help = `Usage: underlay-migrate-0.14 [options] WORKSPACE_ROOT

  --dry-run          Print a unified diff and summary
  --check            Exit 1 if any files would change
  --rust-tag TAG     Rust tag (default rust-v0.14.0)
  --ts-tag REF       TypeScript Git ref (default ts-v0.14.0)
  --config-tag REF   Standalone config Git ref (default config-v0.14.0)
  --rust-rev SHA     Pin Rust to a Git commit for pre-release proof
  --ts-path PATH     Use a local TypeScript package for pre-release proof
  --config-path PATH Use a local standalone config package for pre-release proof
`;

interface Change {
	path: string;
	before: string;
	after: string;
}

const skipDirectories = new Set(["node_modules", "target", "dist", "coverage", "vendor"]);

function* filesIn(directory: string, root: string): Generator<string> {
	const entries = readdirSync(directory, { withFileTypes: true });
	if (directory !== root && entries.some((entry) => entry.name === ".git")) return;
	for (const entry of entries.sort((a, b) => a.name.localeCompare(b.name))) {
		const path = join(directory, entry.name);
		if (entry.isDirectory() && !entry.name.startsWith(".") && !skipDirectories.has(entry.name)) {
			yield* filesIn(path, root);
		} else if (
			entry.isFile() &&
			(entry.name.endsWith(".rs") || ["Cargo.toml", "package.json"].includes(entry.name))
		) {
			yield path;
		}
	}
}

function migrate(root: string, rustPin: RustPin, packagePins: PackagePins) {
	const paths = [...filesIn(root, root)];
	const manifests = new Map<string, Manifest>();
	const changes: Change[] = [];
	const issues: string[] = [];
	const notes: string[] = [];
	for (const path of paths) {
		if (basename(path) === "Cargo.toml")
			manifests.set(path, readManifest(path, readFileSync(path, "utf8")));
	}
	for (const path of paths) {
		if (basename(path) === "Cargo.toml") continue;
		const source = readFileSync(path, "utf8");
		if (basename(path) === "package.json") {
			const { text, patched } = rewritePackagePins(source, packagePins);
			if (source !== text) changes.push({ path, before: source, after: text });
			if (patched)
				notes.push(
					`${relative(root, path)}: Review patchedDependencies against the new Underlay pins.`,
				);
			continue;
		}
		let directory = dirname(path);
		while (directory !== root && !manifests.has(join(directory, "Cargo.toml")))
			directory = dirname(directory);
		const manifest = manifests.get(join(directory, "Cargo.toml"));
		if (!manifest) continue;
		const result = rewriteRust(source);
		manifest.files.push({ path, result });
		for (const { offset, message } of result.diagnostics) {
			const line = source.slice(0, offset).split("\n").length;
			issues.push(`${relative(root, path)}:${line}: ${message}`);
		}
		if (result.text !== source) changes.push({ path, before: source, after: result.text });
	}

	const { results, errors } = rewriteCargo(manifests, rustPin);
	issues.push(
		...errors.map((error) => (error.startsWith(root + "/") ? error.slice(root.length + 1) : error)),
	);
	const crates = new Map<string, Set<string>>();
	for (const [path, result] of results) {
		const before = manifests.get(path)?.source;
		if (before === undefined || result.text === before) continue;
		changes.push({ path, before, after: result.text });
		for (const [crate, features] of result.crates) {
			const combined = crates.get(crate) ?? new Set<string>();
			for (const feature of features) combined.add(feature);
			crates.set(crate, combined);
		}
	}
	return { changes: changes.sort((a, b) => a.path.localeCompare(b.path)), issues, notes, crates };
}

function run() {
	const { positionals, values } = parseArgs({
		allowPositionals: true,
		options: {
			help: { type: "boolean", short: "h" },
			"dry-run": { type: "boolean" },
			check: { type: "boolean" },
			"rust-tag": { type: "string" },
			"rust-rev": { type: "string" },
			"ts-tag": { type: "string" },
			"ts-path": { type: "string" },
			"config-tag": { type: "string" },
			"config-path": { type: "string" },
		},
	});
	if (values.help) {
		process.stdout.write(help);
		return 0;
	}
	if (positionals.length !== 1) throw new Error(help);
	for (const [tag, alternate] of [
		[values["rust-tag"], values["rust-rev"]],
		[values["ts-tag"], values["ts-path"]],
		[values["config-tag"], values["config-path"]],
	]) {
		if (tag !== undefined && alternate !== undefined)
			throw new Error("Choose one pin per release train");
		if (tag === "" || alternate === "") throw new Error("Pins must be non-empty");
	}
	const root = resolve(positionals[0]);
	const rustPin = values["rust-rev"]
		? { rev: values["rust-rev"] }
		: { tag: values["rust-tag"] ?? "rust-v0.14.0" };
	const packagePins = {
		ts: values["ts-path"]
			? `file:${resolve(values["ts-path"])}`
			: (values["ts-tag"] ?? "ts-v0.14.0"),
		config: values["config-path"]
			? `file:${resolve(values["config-path"])}`
			: (values["config-tag"] ?? "config-v0.14.0"),
	};
	const { changes, issues, notes, crates } = migrate(root, rustPin, packagePins);
	for (const { path, before } of changes) {
		if (readFileSync(path, "utf8") !== before) {
			throw new Error(
				`${relative(root, path)} changed while planning the migration. Run the command again.`,
			);
		}
	}
	if (values["dry-run"]) {
		for (const { path, after } of changes) {
			const name = relative(root, path);
			const diff = spawnSync("diff", ["-u", "-L", `a/${name}`, "-L", `b/${name}`, path, "-"], {
				input: after,
				encoding: "utf8",
				maxBuffer: 32 * 1024 * 1024,
			});
			if (diff.status !== 1)
				throw new Error(diff.error?.message ?? (diff.stderr || `Could not diff ${name}`));
			process.stdout.write(diff.stdout);
		}
	}

	for (const issue of issues) process.stderr.write(`${issue}\n`);
	for (const note of notes) process.stderr.write(`${note}\n`);
	if (issues.length) {
		process.stderr.write(
			"Resolve the reported issues before applying the migration. No files were written.\n",
		);
		return 2;
	}
	const readOnly = values["dry-run"] || values.check;
	if (!readOnly) for (const { path, after } of changes) writeFileSync(path, after);
	const manifests = changes.filter(({ path }) => basename(path) === "Cargo.toml").length;
	const packages = changes.filter(({ path }) => basename(path) === "package.json").length;
	process.stdout.write(
		`${readOnly ? "Would change" : "Changed"} ${changes.length} files (${changes.length - manifests - packages} Rust, ${manifests} Cargo.toml, ${packages} package.json).\n`,
	);
	for (const [crate, features] of [...crates].sort(([a], [b]) => a.localeCompare(b))) {
		const enabled = [...features].sort();
		process.stdout.write(`  ${crate}${enabled.length ? `: ${enabled.join(", ")}` : ""}\n`);
	}
	return values.check && changes.length ? 1 : 0;
}

try {
	process.exitCode = run();
} catch (error) {
	process.stderr.write(`${error instanceof Error ? error.message : error}\n`);
	process.exitCode = 2;
}
