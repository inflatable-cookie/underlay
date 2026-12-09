import { execFileSync } from "node:child_process";
import { field } from "../src/tools/contract-versions.js";
import { isTrain, plannedVersion, readReleaseVersion, trains } from "./release-trains.js";

function main(): void {
	const [train, option, ...rest] = process.argv.slice(2);
	if (!train || !isTrain(train) || (option !== undefined && option !== "--plan") || rest.length) {
		throw new Error("Usage: effigy release:<rust|ts|config> -- --plan");
	}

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

	console.log(`${train}: ${version} (${manifest}), notes in ${changelog}.`);
	if (empty) {
		console.log("No unreleased entries.");
		return;
	}
	const breaking =
		Boolean(field(result, "unreleased", "breaking")) ||
		/^- \*\*Breaking[:.]\*\*/m.test(
			execFileSync("effigy", ["changelog", "extract", changelog, "--version", "Unreleased"], {
				encoding: "utf8",
			}),
		);
	const next = plannedVersion(version, breaking);
	console.log(`Next: ${train}-v${next}.`);
	console.log(`Prepare: ${manifest}, ${changelog}${train === "rust" ? ", Cargo.lock" : ""}.`);
	if (train === "config")
		console.log("Publish the tag from a standalone commit of the ts/config tree.");
}

try {
	main();
} catch (error) {
	console.error(error instanceof Error ? error.message : String(error));
	process.exitCode = 1;
}
