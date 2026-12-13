import { readFileSync } from "node:fs";
import { parse } from "smol-toml";
import { field } from "../src/tools/contract-versions.js";
import { parseReleaseTag, readReleaseVersion } from "./release-trains.js";

function parseToml(file: string) {
	return parse(readFileSync(file, "utf8"));
}

function checkRustWorkspace(version: string): void {
	const members = field(parseToml("Cargo.toml"), "workspace", "members");
	const locked = field(parseToml("Cargo.lock"), "package");
	if (!Array.isArray(members) || !Array.isArray(locked)) {
		throw new Error("Cargo workspace members or Cargo.lock packages are missing.");
	}

	const localVersions = new Map<string, unknown>();
	for (const entry of locked) {
		const name = field(entry, "name");
		if (typeof name === "string" && field(entry, "source") === undefined) {
			localVersions.set(name, field(entry, "version"));
		}
	}

	for (const member of members) {
		if (typeof member !== "string") throw new Error("Cargo.toml has an invalid workspace member.");
		const manifests = new Bun.Glob(`${member}/Cargo.toml`).scanSync();
		for (const file of manifests) {
			const pkg = field(parseToml(file), "package");
			const name = field(pkg, "name");
			const inherited = field(pkg, "version", "workspace") === true;
			if (typeof name !== "string" || (!inherited && field(pkg, "version") !== version)) {
				throw new Error(`${file} must use the Rust workspace version ${version}.`);
			}
			if (localVersions.get(name) !== version) {
				throw new Error(
					`Cargo.lock must record ${name} at ${version}. Run oxide update --workspace --quiet.`,
				);
			}
		}
	}
}

function main(): void {
	const args = process.argv.slice(2);
	const rust = readReleaseVersion("rust");
	const ts = readReleaseVersion("ts");
	const versions = `Rust ${rust}, TypeScript ${ts}`;

	if (args[0] === "--tag" && args.length <= 2) {
		const tag =
			args[1] ?? (process.env.GITHUB_REF_TYPE === "tag" ? process.env.GITHUB_REF_NAME : undefined);
		if (!tag) throw new Error("Supply a release tag after --tag, or run on a GitHub tag ref.");
		const { version } = parseReleaseTag(tag);
		if (version !== rust || version !== ts) {
			throw new Error(`Release tag ${tag} must match both manifests (${versions}).`);
		}
		checkRustWorkspace(rust);
		console.log(`Release tag ${tag} matches both manifests (${versions}).`);
		return;
	}

	if (args.length) throw new Error("Usage: effigy check:release-version-sync");
	if (rust !== ts) throw new Error(`Underlay release versions must match (${versions}).`);
	checkRustWorkspace(rust);
	console.log(`Underlay release versions: ${versions}.`);
}

try {
	main();
} catch (error) {
	console.error(error instanceof Error ? error.message : String(error));
	process.exitCode = 1;
}
