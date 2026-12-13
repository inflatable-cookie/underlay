import { readFileSync } from "node:fs";
import { parse } from "smol-toml";
import { field } from "../src/tools/contract-versions.js";

export const trains = {
	rust: { manifest: "Cargo.toml", changelog: "rust/CHANGELOG.md" },
	ts: { manifest: "package.json", changelog: "ts/CHANGELOG.md" },
} as const;

export type Train = keyof typeof trains;
export const trainNames = ["rust", "ts"] as const;
const versionPattern = "(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)";
const versionRegex = new RegExp(`^${versionPattern}$`);
const tagRegex = new RegExp(`^(rust|ts)-v(${versionPattern})$`);

export function isTrain(value: string): value is Train {
	return Object.hasOwn(trains, value);
}

export function readReleaseVersion(train: Train): string {
	const { manifest } = trains[train];
	const source = readFileSync(manifest, "utf8");
	const version =
		train === "rust"
			? field(parse(source), "workspace", "package", "version")
			: field(JSON.parse(source), "version");
	if (typeof version !== "string" || !versionRegex.test(version)) {
		throw new Error(`${manifest} must declare a stable X.Y.Z release version.`);
	}
	return version;
}

export function parseReleaseTag(tag: string): { train: Train; version: string } {
	const match = tag.match(tagRegex);
	if (!match || !isTrain(match[1])) {
		throw new Error(
			`Invalid Underlay release tag ${JSON.stringify(tag)}. Use rust-vX.Y.Z or ts-vX.Y.Z.`,
		);
	}
	return { train: match[1], version: match[2] };
}

export function plannedVersion(rust: string, ts: string, breaking: boolean): string {
	const compare = (left: string, right: string): number => {
		const [major, minor, patch] = left.split(".").map(Number);
		const [otherMajor, otherMinor, otherPatch] = right.split(".").map(Number);
		return major - otherMajor || minor - otherMinor || patch - otherPatch;
	};
	const higher = compare(rust, ts) >= 0 ? rust : ts;
	const [major, minor, patch] = higher.split(".").map(Number);

	if (rust !== ts) return `${major}.${minor + 1}.0`;
	if (!breaking) return `${major}.${minor}.${patch + 1}`;
	return major === 0 ? `0.${minor + 1}.0` : `${major + 1}.0.0`;
}
