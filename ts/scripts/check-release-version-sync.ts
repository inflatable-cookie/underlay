import { readFileSync } from "node:fs";
import { parse } from "smol-toml";
import { field } from "../src/tools/contract-versions.js";
import {
	isTrain,
	parseReleaseTag,
	readReleaseVersion,
	trainNames,
	type Train,
} from "./release-trains.js";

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

function checkVersion(train: Train): string {
	const version = readReleaseVersion(train);
	if (train === "rust") checkRustWorkspace(version);
	return version;
}

function main(): void {
	const args = process.argv.slice(2);
	if (args[0] === "--tag" && args.length <= 2) {
		const tag =
			args[1] ?? (process.env.GITHUB_REF_TYPE === "tag" ? process.env.GITHUB_REF_NAME : undefined);
		if (!tag) throw new Error("Supply a release tag after --tag, or run on a GitHub tag ref.");
		const { train, version } = parseReleaseTag(tag);
		const declared = checkVersion(train);
		if (version !== declared)
			throw new Error(`${tag} does not match the ${train} manifest version ${declared}.`);
		console.log(`Release tag ${tag} matches the ${train} version.`);
		return;
	}

	if (args.length > 1 || (args.length === 1 && !isTrain(args[0]))) {
		throw new Error("Usage: effigy check:release-version-sync -- [rust|ts|config]");
	}
	const selected = args.filter(isTrain);
	console.log(
		`Underlay release versions: ${(selected.length ? selected : trainNames)
			.map((train) => `${train} ${checkVersion(train)}`)
			.join(", ")}.`,
	);
}

try {
	main();
} catch (error) {
	console.error(error instanceof Error ? error.message : String(error));
	process.exitCode = 1;
}
