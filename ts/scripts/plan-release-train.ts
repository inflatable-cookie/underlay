import { execFileSync } from "node:child_process";
import { field } from "../src/tools/contract-versions.js";
import {
	plannedVersion,
	readReleaseVersion,
	trainNames,
	trains,
	type Train,
} from "./release-trains.js";

function analyzeTrain(train: Train) {
	const { manifest, changelog } = trains[train];
	const version = readReleaseVersion(train);
	execFileSync("effigy", ["changelog", "validate", changelog], { stdio: "inherit" });
	const analysis: unknown = JSON.parse(
		execFileSync("effigy", ["changelog", "analyze", changelog, "--json"], { encoding: "utf8" }),
	);
	const result = field(analysis, "result");
	const empty = field(result, "unreleased_is_empty");
	const lastRelease = field(result, "current_version");
	if (typeof empty !== "boolean")
		throw new Error(`Effigy did not return a changelog analysis for ${changelog}.`);
	if (lastRelease !== null && lastRelease !== version) {
		throw new Error(
			`${changelog} last released ${String(lastRelease)}, but ${manifest} declares ${version}.`,
		);
	}

	const breaking =
		!empty &&
		(Boolean(field(result, "unreleased", "breaking")) ||
			/^- \*\*Breaking[:.]\*\*/m.test(
				execFileSync("effigy", ["changelog", "extract", changelog, "--version", "Unreleased"], {
					encoding: "utf8",
				}),
			));
	return { manifest, changelog, version, empty, breaking };
}

function main(): void {
	const args = process.argv.slice(2);
	if (args.length !== 1 || args[0] !== "--plan") {
		throw new Error("Usage: effigy release:plan -- --plan");
	}

	const [rust, ts] = trainNames.map(analyzeTrain);
	console.log(`Current: Rust ${rust.version}, TypeScript ${ts.version}.`);
	const next = plannedVersion(rust.version, ts.version, rust.breaking || ts.breaking);
	console.log(`Next: ${next} (rust-v${next}, ts-v${next}).`);
	console.log(
		`Prepare: ${rust.manifest}, Cargo.lock, ${ts.manifest}, ${rust.changelog}, ${ts.changelog}.`,
	);
	for (const { changelog, empty } of [rust, ts]) {
		if (empty) {
			console.log(
				`${changelog} (### Changed): No changes in this train; released in lockstep at ${next}.`,
			);
		}
	}
}

try {
	main();
} catch (error) {
	console.error(error instanceof Error ? error.message : String(error));
	process.exitCode = 1;
}
